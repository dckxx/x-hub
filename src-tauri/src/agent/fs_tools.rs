//! 文件工具（ADR 0018）：九个工具，根 = 会话所属工作区。路径校验、按行分页读取、文件级快照都在这里。
//!
//! 口径（蓝图 `docs/agent-workspace-plan.md` §4）：
//! - **根校验** `resolve_under_root`：根与目标两侧都 canonicalize（Windows 返回 `\\?\` verbatim 路径，
//!   字面比对永远失败；`..` / 相对路径 / junction 指向根外都靠解析后的真实位置兜住）。
//! - **read_file 按行分页**（默认 2000 行、单行截 2000 字符、256KB 上限、二进制拒绝）——代码文件几十万行，
//!   和笔记不同，必须分页；超出返回首页并提示「传 offset 继续」。
//! - **写删前快照**：无 git 的工作区由调用方注入 `snapshot_dir`，被改动的文件先复制进去（保留相对路径）；
//!   有 git 的工作区由调用方在回合前做 `git stash` 悬空快照，这里不再复制。
//! - **Level**：读 = Read；`mkdir` / `write_file`（新建）/ `edit_file` = WorkspaceWrite（Ask 档免确认）；
//!   `write_file`（`overwrite=true`）/ `rename_path` / `delete_path` = WorkspaceDangerous（Ask 档确认、Full 全免）。
//! - 所有返回给模型的正文过 `cap_for_model`。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::approval::Level;
use super::tools::{cap_for_model, diff_line_counts, AgentTool, FileChange, FileChangeKind, ToolCtx, ToolOutcome};

/// `read_file` 一页默认行数（Claude Code Read 同款）
pub const READ_FILE_DEFAULT_LINES: usize = 2000;
/// `read_file` 一页上限（模型传更大的 limit 也按此截）
pub const READ_FILE_MAX_LINES: usize = 5000;
/// 单行超过此长度截断（压缩 / minified 文件一行几 MB）
pub const LINE_MAX_CHARS: usize = 2000;
/// `read_file` 字节上限：超出只读前 256KB 并注明
pub const READ_FILE_MAX_BYTES: usize = 256 * 1024;
/// `write_file` / `edit_file` 内容上限
pub const WRITE_FILE_MAX_BYTES: usize = 1024 * 1024;
/// `search_dir` / `grep_files` 遍历上限（条目数 / 深度）
pub const SEARCH_MAX_ENTRIES: usize = 5000;
pub const SEARCH_MAX_DEPTH: usize = 8;
/// `grep_files` 最多返回的匹配行数
pub const GREP_MAX_HITS: usize = 200;
/// `grep_files` 跳过大于此尺寸的文件
const GREP_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// 遍历时跳过的目录（体积大且对任务无用）
const SKIP_DIRS: &[&str] = &[".git", "node_modules", ".svn", ".hg", "target", "__pycache__", ".idea", ".vscode"];
/// `grep_files` 跳过的二进制 / 大资源扩展名
const SKIP_EXTS: &[&str] = &[
    "exe", "dll", "so", "dylib", "bin", "obj", "lib", "a", "pdb", "class", "jar", "war",
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tiff", "svgz", "psd", "ai",
    "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", "zst", "whl", "asar",
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "mdb", "accdb", "sqlite", "db",
    "mp3", "wav", "ogg", "flac", "aac", "m4a", "mp4", "mkv", "avi", "mov", "wmv", "webm",
    "woff", "woff2", "ttf", "otf", "eot",
];

// ---------------------------------------------------------------------------
// 路径校验（全部工具共用的唯一入口）
// ---------------------------------------------------------------------------

/// 把模型给的路径解析成根内的绝对真实路径。目标可以不存在（写新文件 / mkdir / rename 的 to）：
/// 此时父目录必须已存在并解析到根内，且文件名不能是 `.` / `..`。错误文案直接回模型（自行纠正）。
pub fn resolve_under_root(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("路径不能为空".into());
    }
    let root_c = std::fs::canonicalize(root).map_err(|e| format!("工作区目录不可用：{e}"))?;
    let given = Path::new(raw);
    let abs: PathBuf = if given.is_absolute() { given.to_path_buf() } else { root_c.join(given) };
    // 词法前置校验（任何文件系统访问之前）：拒绝 UNC / 设备路径（工作区根本身是 UNC 时除外），
    // 并对规范化后的绝对路径比较根前缀——模型给的根外路径 / `..` 不会先触发 SMB / 设备 IO
    let root_plain = plain_path(&root_c);
    if !root_plain.to_lowercase().starts_with("\\\\") {
        let raw_norm = raw.replace('/', "\\");
        if raw_norm.starts_with("\\\\") || raw_norm.starts_with("//") {
            return Err(format!("不支持 UNC / 设备路径：{raw}"));
        }
    }
    {
        let abs_norm = lexical_normalize(&abs);
        let abs_plain = plain_path(&abs_norm).to_lowercase();
        let root_lower = root_plain.to_lowercase();
        let root_orig_lower = plain_path(root).to_lowercase();
        let prefix = format!("{}\\", root_lower.trim_end_matches('\\'));
        let prefix_orig = format!("{}\\", root_orig_lower.trim_end_matches('\\'));
        let inside = abs_plain == root_lower
            || abs_plain.starts_with(&prefix)
            || abs_plain == root_orig_lower
            || abs_plain.starts_with(&prefix_orig);
        if !inside {
            return Err(format!("路径不在工作区内：{raw}（工作区：{}）", disp(&root_c)));
        }
    }
    // 存在（含断链 / junction）：一律解析真实位置再校验——断链走「不存在」分支会在链接目标处建文件逃逸
    match std::fs::symlink_metadata(&abs) {
        Ok(_) => return check_root(&root_c, resolve_existing(&abs)?, raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("路径不可访问：{e}")),
    }
    // 目标不存在：父目录必须已存在并解析到根内；文件名不能是 . / ..
    let name = abs.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty() && *s != "." && *s != "..");
    let Some(name) = name else {
        return Err(format!("路径不能以 . 或 .. 结尾：{raw}"));
    };
    let parent = abs.parent().ok_or_else(|| format!("缺少父目录：{raw}"))?;
    if !parent.exists() {
        return Err(format!(
            "父目录不存在：{}（write_file 会自动创建父目录；其它工具要求父目录已存在）",
            disp(&parent)
        ));
    }
    let mut r = resolve_existing(parent)?;
    r.push(name);
    check_root(&root_c, r, raw)
}

/// 剥掉 Windows `\\?\` verbatim 前缀（`\\?\UNC\server\share` → `\\server\share`）
fn plain_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    }
}

/// 纯词法规范化（折叠 `.` / `..`，不访问文件系统、不解析符号链接）
fn lexical_normalize(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 删除 / 重命名专用：只解析父目录、不解析最终组件（符号链接 / junction 按链接本身处理，
/// 避免 delete_path("link") 删掉真实目标、rename_path 移动目标而不是链接）
fn resolve_entry_under_root(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("路径不能为空".into());
    }
    let root_c = std::fs::canonicalize(root).map_err(|e| format!("工作区目录不可用：{e}"))?;
    let given = Path::new(raw);
    let abs: PathBuf = if given.is_absolute() { given.to_path_buf() } else { root_c.join(given) };
    let abs_norm = lexical_normalize(&abs);
    let abs_plain = plain_path(&abs_norm).to_lowercase();
    let root_plain = plain_path(&root_c).to_lowercase();
    let prefix = format!("{}\\", root_plain.trim_end_matches('\\'));
    if abs_plain == root_plain {
        // 根本身：交给调用方给出「不能删除 / 移动工作区根」的明确错误
        return Ok(root_c.clone());
    }
    if abs_plain != root_plain && !abs_plain.starts_with(&prefix) {
        return Err(format!("路径不在工作区内：{raw}（工作区：{}）", disp(&root_c)));
    }
    let name = abs_norm
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .ok_or_else(|| format!("路径不能以 . 或 .. 结尾：{raw}"))?
        .to_string();
    let parent = abs_norm.parent().ok_or_else(|| format!("缺少父目录：{raw}"))?;
    let parent_c = std::fs::canonicalize(parent)
        .map_err(|e| format!("路径不存在或不可访问（可能已被移动或删除）：{e}"))?;
    if !parent_c.starts_with(&root_c) {
        return Err(format!("路径不在工作区内：{raw}（工作区：{}）", disp(&root_c)));
    }
    Ok(parent_c.join(name))
}

/// 解析一条存在的路径（canonicalize：解析 `..`、符号链接 / junction 到真实位置）
fn resolve_existing(p: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(p).map_err(|e| format!("路径不存在或不可访问（可能已被移动或删除）：{e}"))
}

fn check_root(root_c: &Path, resolved: PathBuf, raw: &str) -> Result<PathBuf, String> {
    if resolved.starts_with(root_c) {
        Ok(resolved)
    } else {
        Err(format!("路径不在工作区内：{raw}（工作区：{}）", disp(&root_c)))
    }
}

/// 写操作前确保父目录存在并在根内（`write_file` 自动建父目录）：对父目录向上找第一个存在的祖先，
/// 先校验它在根内，再 create_dir_all，最后整体再过一次 resolve
fn ensure_parent_dir(root: &Path, abs_parent: &Path) -> Result<PathBuf, String> {
    let root_c = std::fs::canonicalize(root).map_err(|e| format!("工作区目录不可用：{e}"))?;
    let mut anc = abs_parent.to_path_buf();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    while !anc.exists() {
        let name = anc.file_name().map(|s| s.to_os_string()).ok_or("父目录不可解析")?;
        let parent = anc.parent().ok_or("父目录不可解析")?.to_path_buf();
        missing.insert(0, name);
        anc = parent;
    }
    let mut base = resolve_existing(&anc)?;
    if !base.starts_with(&root_c) {
        return Err(format!("父目录不在工作区内：{}", disp(&abs_parent)));
    }
    for seg in missing {
        base.push(seg);
        std::fs::create_dir(&base).map_err(|e| format!("创建目录失败 {}: {e}", disp(&base)))?;
    }
    Ok(base)
}

/// 文件级快照：把将被改动的文件 / 目录复制到 `snapshot_dir` 下（保留相对根的路径）。失败只记日志，
/// 不阻塞操作（快照是回退保障，不是前置条件）
fn snapshot_if_any(ctx: &ToolCtx, target: &Path) {
    let (Some(dir), Some(root)) = (ctx.snapshot_dir, ctx.workspace_root) else { return };
    // target 是 canonicalize 后的 verbatim 路径，root 也得先 canonicalize 才剥得掉前缀
    let Ok(root_c) = std::fs::canonicalize(root) else { return };
    let Ok(rel) = target.strip_prefix(&root_c) else { return };
    // 空相对路径（根本身）不备份：复制整个工作区到数据目录没有意义
    if rel.as_os_str().is_empty() {
        return;
    }
    let dst = dir.join(rel);
    // 同一回合第二次改动同一路径：保留首次快照（回合开始前的原始内容），不覆盖
    if dst.exists() {
        return;
    }
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let r = if target.is_dir() {
        let mut files = 0usize;
        let mut bytes = 0u64;
        copy_dir_recursive(target, &dst, 0, &mut files, &mut bytes)
    } else {
        std::fs::copy(target, &dst).map(|_| ())
    };
    if let Err(e) = r {
        log::warn!("文件级快照失败（不阻塞操作）{}: {e}", disp(&target));
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path, depth: usize, files: &mut usize, bytes: &mut u64) -> std::io::Result<()> {
    // 快照上限：超大目录不整目录复制（避免删除大目录前先把几十 GB 复制进数据目录）
    const MAX_SNAPSHOT_FILES: usize = 2000;
    const MAX_SNAPSHOT_BYTES: u64 = 100 * 1024 * 1024;
    if depth > 32 || *files >= MAX_SNAPSHOT_FILES || *bytes >= MAX_SNAPSHOT_BYTES {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let t = entry.file_type()?;
        // 不跟随符号链接：避免把根外内容复制进快照目录
        if t.is_symlink() {
            continue;
        }
        let d = dst.join(entry.file_name());
        if t.is_dir() {
            copy_dir_recursive(&entry.path(), &d, depth + 1, files, bytes)?;
        } else {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if *files >= MAX_SNAPSHOT_FILES || *bytes + size > MAX_SNAPSHOT_BYTES {
                return Ok(());
            }
            std::fs::copy(entry.path(), &d)?;
            *files += 1;
            *bytes += size;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 工具实现
// ---------------------------------------------------------------------------

fn need_root<'a>(ctx: &ToolCtx<'a>) -> Result<&'a Path, ToolOutcome> {
    ctx.workspace_root.ok_or_else(|| ToolOutcome::err("当前会话没有工作区", "文件工具需要会话所属工作区目录存在"))
}

/// 路径是否落在 `.git` 目录（大小写不敏感；含 `.git/config`、`.git/hooks/...`）：
/// 这些文件可被后续 git 操作执行（hooks、fsmonitor、pager），写入前必须走确认
fn touches_git_dir(args: &Value) -> bool {
    let Some(p) = arg_str(args, "path") else { return false };
    p.replace('\\', "/").split('/').any(|seg| seg.eq_ignore_ascii_case(".git"))
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

fn arg_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn arg_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|n| n as usize)
}

fn fmt_time(t: SystemTime) -> String {
    let Ok(d) = t.duration_since(UNIX_EPOCH) else { return "-".into() };
    let dt = chrono::DateTime::from_timestamp(d.as_secs() as i64, 0)
        .map(|utc| utc.with_timezone(&chrono::Local))
        .map(|d| d.naive_local());
    dt.map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_else(|| "-".into())
}

fn fmt_size(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1}MB", n as f64 / 1048576.0)
    } else if n >= 1024 {
        format!("{:.1}KB", n as f64 / 1024.0)
    } else {
        format!("{n}B")
    }
}

/// 目录遍历（search_dir / grep_files 共用）：跳过 SKIP_DIRS，受条目数与深度双上限约束；触顶置 `capped`
fn walk(
    _root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
    count: &mut usize,
    capped: &mut bool,
    cancelled: &dyn Fn() -> bool,
) {
    if *count >= SEARCH_MAX_ENTRIES || depth > SEARCH_MAX_DEPTH {
        *capped = true;
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if *count % 64 == 0 && cancelled() {
            *capped = true;
            return;
        }
        if *count >= SEARCH_MAX_ENTRIES {
            *capped = true;
            return;
        }
        *count += 1;
        let name = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            out.push(p.clone());
            walk(_root, &p, depth + 1, out, count, capped, cancelled);
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

fn is_text_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|e| !SKIP_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(true)
}

fn rel_display(root: &Path, p: &Path) -> String {
    // 统一用 / 展示（Windows 的反斜杠对模型不友好，且各工具返回的路径要能直接回传）。
    // p 是解析后的真实路径（Windows 为 verbatim 形态）；root 未经 canonicalize 时字面前缀剥不掉，按真实根再剥一次
    let strip = |r: &Path| p.strip_prefix(r).ok().map(|x| x.to_string_lossy().replace('\\', "/"));
    strip(root)
        .or_else(|| std::fs::canonicalize(root).ok().and_then(|c| strip(&c)))
        .unwrap_or_else(|| disp(&p))
}

/// 展示用绝对路径：剥掉 Windows verbatim 前缀（`canonicalize` 产物 `\\?\E:\…`），用户与模型看到的
/// 都是普通形态 `E:\…`；路径校验仍用原路径（`paths::simplify_path` 只在确知语义不变时剥）
fn disp(p: &Path) -> String {
    crate::paths::simplify_path(p).display().to_string()
}

/// 组装产物记录：path 与 summary 口径一致（相对根、/ 分隔），abs 供界面打开与聚合判重；
/// `from_abs`（移动前的绝对路径）是聚合判重的第二把钥匙
fn file_change(
    root: &Path,
    target: &Path,
    kind: FileChangeKind,
    added: usize,
    removed: usize,
    from: Option<String>,
    from_abs: Option<String>,
) -> FileChange {
    FileChange {
        path: rel_display(root, target),
        abs: disp(&target),
        kind,
        added,
        removed,
        from,
        from_abs,
    }
}

/// 文件现有文本（覆盖 / 删除前统计行数用）+ 是否二进制（含 `\0` 或非 UTF-8）。
/// 二进制按 lossy 解码数出的「行数」没有意义（一张 png 能数出几万行），调用方按标记记 0
fn existing_text(path: &Path) -> (String, bool) {
    // 超大文件不整读：删除 / 覆盖几 GB 的视频、压缩包只为统计行数不值得整文件进内存
    const MAX_TEXT_STAT_BYTES: u64 = 4 * 1024 * 1024;
    if let Ok(md) = std::fs::metadata(path) {
        if md.len() > MAX_TEXT_STAT_BYTES {
            return (String::new(), true);
        }
    }
    match std::fs::read(path) {
        Ok(b) if b.contains(&0) => (String::new(), true),
        Ok(b) => match String::from_utf8(b) {
            Ok(s) => (s, false),
            Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), true),
        },
        Err(_) => (String::new(), false),
    }
}

/// 读文本文件：UTF-8（剥 BOM），含 `\0` 判二进制
fn read_text(path: &Path, max_bytes: usize) -> Result<(String, bool), String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("读取失败：{e}"))?;
    let mut bytes = Vec::new();
    f.by_ref()
        .take((max_bytes + 4) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取失败：{e}"))?;
    let truncated = bytes.len() > max_bytes;
    let slice = if truncated { &bytes[..max_bytes] } else { &bytes[..] };
    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(bytes.len() as u64);
    if slice.contains(&0) {
        return Err(format!("该文件疑似二进制（大小 {}），无法作为文本读取", fmt_size(file_size)));
    }
    let s = match std::str::from_utf8(slice) {
        Ok(s) => s,
        // 截断点落在多字节字符中间：回退到最后一个完整字符，不把合法 UTF-8 误判成二进制
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&slice[..e.valid_up_to()]).unwrap_or(""),
        Err(_) => {
            return Err(format!(
                "该文件不是 UTF-8 文本（大小 {}），无法作为文本读取；二进制 / 其它编码不在能力范围内",
                fmt_size(file_size)
            ))
        }
    };
    Ok((s.strip_prefix('\u{feff}').unwrap_or(s).to_string(), truncated))
}

/// 按行流式读取：跳过前 offset-1 行、取最多 limit 行，并统计整个文件的总行数。
/// 大文件不再受「前 256KB 字节」限制（超长行也能读到），内存只与单行 + 返回行数有关
fn read_lines_range(path: &Path, offset: usize, limit: usize) -> Result<(Vec<String>, usize), String> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).map_err(|e| format!("读取失败：{e}"))?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    let mut total = 0usize;
    let mut selected: Vec<String> = Vec::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.contains('\0') {
                    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                    return Err(format!("该文件疑似二进制（大小 {}），无法作为文本读取", fmt_size(size)));
                }
                total += 1;
                if total >= offset && selected.len() < limit {
                    let clean = if total == 1 { line.trim_start_matches('\u{feff}') } else { &line };
                    selected.push(clean.trim_end_matches(['\r', '\n']).to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                return Err(format!(
                    "该文件不是 UTF-8 文本（大小 {}），无法作为文本读取；二进制 / 其它编码不在能力范围内",
                    fmt_size(size)
                ));
            }
            Err(e) => return Err(format!("读取失败：{e}")),
        }
    }
    Ok((selected, total))
}

// ---- list_dir ----

struct ListDir;
impl AgentTool for ListDir {
    fn name(&self) -> &'static str { "list_dir" }
    fn description(&self) -> &'static str {
        "列出工作区内某目录的单层内容（不递归）：名字（目录带斜杠）+ 大小 + 修改时间。先用它看结构再决定读什么；路径只能来自工具返回或工作区路径，不要臆造。"
    }
    fn level(&self) -> Level { Level::Read }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"path":{"type":"string","description":"工作区内某目录（绝对或相对工作区根）；缺省 = 工作区根"}}})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let target = match arg_str(args, "path") {
            Some(p) => match resolve_under_root(root, p) {
                Ok(t) => t,
                Err(e) => return ToolOutcome::err("路径不可用", e),
            },
            None => std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()),
        };
        if !target.is_dir() {
            return ToolOutcome::err("不是目录", format!("{} 是文件，请用 read_file 读取", disp(&target)));
        }
        let Ok(rd) = std::fs::read_dir(&target) else {
            return ToolOutcome::err("无法读取目录", format!("无法打开 {}", disp(&target)));
        };
        let mut items: Vec<(bool, String, u64, SystemTime)> = Vec::new();
        for e in rd.filter_map(|e| e.ok()) {
            let Ok(md) = e.metadata() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            items.push((md.is_dir(), name, if md.is_dir() { 0 } else { md.len() }, md.modified().unwrap_or(UNIX_EPOCH)));
        }
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        let total = items.len();
        let lines: Vec<String> = items
            .iter()
            .take(200)
            .map(|(is_dir, name, size, mt)| {
                format!("{}{}{}\t{}", name, if *is_dir { "/" } else { "" }, if *is_dir { String::new() } else { format!("\t{}", fmt_size(*size)) }, fmt_time(*mt))
            })
            .collect();
        let mut out = lines.join("\n");
        if total > 200 {
            out.push_str(&format!("\n…（还有 {} 项未列出，用 search_dir 找深处的文件）", total - 200));
        }
        if out.is_empty() {
            out = "（空目录）".into();
        }
        ToolOutcome::ok(format!("列出 {} 项", total), cap_for_model(&out))
    }
}

// ---- read_file ----

struct ReadFile;
impl AgentTool for ReadFile {
    fn name(&self) -> &'static str { "read_file" }
    fn description(&self) -> &'static str {
        "按行分页读取工作区内的文本文件（带行号）。默认每次 2000 行；文件更长时返回首页并提示「传 offset 继续」，需要后面的内容就再调一次。二进制文件会报错。"
    }
    fn level(&self) -> Level { Level::Read }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "path":{"type":"string","description":"文件路径（绝对或相对工作区根）"},
            "offset":{"type":"integer","description":"起始行号（从 1 开始，缺省 1）"},
            "limit":{"type":"integer","description":"读取行数（缺省 2000，最多 5000）"}
        },"required":["path"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(p) = arg_str(args, "path") else { return ToolOutcome::err("缺少 path 参数", String::new()) };
        let path = match resolve_under_root(root, p) { Ok(t) => t, Err(e) => return ToolOutcome::err("路径不可用", e) };
        if path.is_dir() {
            return ToolOutcome::err("是目录", format!("{} 是目录，请用 list_dir 列出内容", disp(&path)));
        }
        let offset = arg_usize(args, "offset").unwrap_or(1).max(1);
        let limit = arg_usize(args, "limit").unwrap_or(READ_FILE_DEFAULT_LINES).clamp(1, READ_FILE_MAX_LINES);
        let (selected, total) = match read_lines_range(&path, offset, limit) {
            Ok(t) => t,
            Err(e) => return ToolOutcome::err("无法读取", e),
        };
        if total == 0 {
            return ToolOutcome::ok(format!("已读取 {}（空文件）", rel_display(root, &path)), String::new());
        }
        if offset > total {
            return ToolOutcome::err(
                "offset 超出文件",
                format!("文件共 {total} 行，offset={offset} 已超出；不再有内容"),
            );
        }
        let width = format!("{}", total).len();
        // 按模型侧 50k 字符预算逐行组装：保证「已返回第 x–y 行 / 下一 offset」的提示不被二次截断
        let budget = super::tools::MODEL_RESULT_MAX_CHARS;
        let mut out = String::new();
        let mut returned = 0usize;
        for (i, line) in selected.iter().enumerate() {
            let l = line.as_str();
            let l = if l.chars().count() > LINE_MAX_CHARS {
                let head: String = l.chars().take(LINE_MAX_CHARS).collect();
                format!("{head}…（本行已截断，共 {} 字）", l.chars().count())
            } else {
                l.to_string()
            };
            let formatted = format!("{:>width$}\t{}\n", offset + i, l, width = width);
            if returned > 0 && out.chars().count() + formatted.chars().count() + 160 > budget {
                break;
            }
            out.push_str(&formatted);
            returned += 1;
        }
        let last = offset + returned.saturating_sub(1);
        if last < total {
            out.push_str(&format!(
                "\n…（已返回第 {offset}–{last} 行，共 {total} 行；传 offset={} 继续读取）",
                last + 1
            ));
        }
        ToolOutcome::ok(
            format!("已读取 {}（第 {offset}–{last} 行，共 {total} 行）", rel_display(root, &path)),
            out,
        )
    }
}

// ---- search_dir ----

struct SearchDir;
impl AgentTool for SearchDir {
    fn name(&self) -> &'static str { "search_dir" }
    fn description(&self) -> &'static str {
        "按文件名关键字（不区分大小写的子串）在工作区内递归查找文件与目录，返回相对工作区根的路径。用于「某个文件在哪」；要找文件里的内容用 grep_files。"
    }
    fn level(&self) -> Level { Level::Read }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "query":{"type":"string","description":"文件名关键字（子串，不区分大小写）"},
            "path":{"type":"string","description":"可选：只在该子目录下找；缺省 = 整个工作区"}
        },"required":["query"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(q) = arg_str(args, "query") else { return ToolOutcome::err("缺少 query 参数", String::new()) };
        let base = match arg_str(args, "path") {
            Some(p) => match resolve_under_root(root, p) {
                Ok(t) => t,
                Err(e) => return ToolOutcome::err("路径不可用", e),
            },
            None => std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()),
        };
        if !base.is_dir() {
            return ToolOutcome::err("不是目录", format!("{} 不是目录", disp(&base)));
        }
        let root_c = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let mut all = Vec::new();
        let mut count = 0usize;
        let mut capped = false;
        walk(&root_c, &base, 0, &mut all, &mut count, &mut capped, &|| ctx.cancelled());
        let needle = q.to_lowercase();
        let hits: Vec<String> = all
            .iter()
            .filter(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase().contains(&needle)).unwrap_or(false))
            .take(100)
            .map(|p| format!("{}{}", rel_display(&root_c, p), if p.is_dir() { "/" } else { "" }))
            .collect();
        let n = hits.len();
        let mut out = hits.join("\n");
        if out.is_empty() {
            out = "（没有匹配的文件或目录）".into();
        } else if n >= 100 {
            out.push_str("\n…（只显示前 100 条，换更具体的关键词）");
        }
        if capped {
            out.push_str("\n…（已达到遍历上限，结果可能不全）");
        }
        ToolOutcome::ok(format!("找到 {n} 项"), cap_for_model(&out))
    }
}

// ---- grep_files ----

struct GrepFiles;
impl AgentTool for GrepFiles {
    fn name(&self) -> &'static str { "grep_files" }
    fn description(&self) -> &'static str {
        "在工作区内的文本文件里按关键字逐行搜索（不区分大小写的子串），返回「相对路径:行号: 内容」，最多 200 条。跳过二进制 / 常见构建目录。要按文件名找用 search_dir。"
    }
    fn level(&self) -> Level { Level::Read }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "query":{"type":"string","description":"要搜索的文本（子串，不区分大小写）"},
            "path":{"type":"string","description":"可选：只在该子目录下找；缺省 = 整个工作区"}
        },"required":["query"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(q) = arg_str(args, "query") else { return ToolOutcome::err("缺少 query 参数", String::new()) };
        let base = match arg_str(args, "path") {
            Some(p) => match resolve_under_root(root, p) {
                Ok(t) => t,
                Err(e) => return ToolOutcome::err("路径不可用", e),
            },
            None => std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()),
        };
        if !base.is_dir() {
            return ToolOutcome::err("不是目录", format!("{} 不是目录", disp(&base)));
        }
        let root_c = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let mut files = Vec::new();
        let mut count = 0usize;
        let mut capped = false;
        walk(&root_c, &base, 0, &mut files, &mut count, &mut capped, &|| ctx.cancelled());
        let needle = q.to_lowercase();
        let mut hits: Vec<String> = Vec::new();
        let mut files_scanned = 0usize;
        'outer: for f in files {
            if ctx.cancelled() {
                capped = true;
                break;
            }
            if hits.len() >= GREP_MAX_HITS {
                break;
            }
            if !f.is_file() || !is_text_file(&f) {
                continue;
            }
            let Ok(md) = std::fs::metadata(&f) else { continue };
            if md.len() > GREP_MAX_FILE_BYTES {
                continue;
            }
            files_scanned += 1;
            let Ok((text, _)) = read_text(&f, GREP_MAX_FILE_BYTES as usize) else { continue };
            for (i, line) in text.lines().enumerate() {
                if line.to_lowercase().contains(&needle) {
                    let l: String = line.trim().chars().take(240).collect();
                    hits.push(format!("{}:{}: {}", rel_display(&root_c, &f), i + 1, l));
                    if hits.len() >= GREP_MAX_HITS {
                        break 'outer;
                    }
                }
            }
        }
        let n = hits.len();
        let mut out = hits.join("\n");
        if out.is_empty() {
            out = "（没有匹配的内容）".into();
        } else if n >= GREP_MAX_HITS {
            out.push_str(&format!("\n…（已达 {GREP_MAX_HITS} 条上限，换更具体的关键词或缩小 path 范围）"));
        }
        if capped {
            out.push_str("\n…（遍历已触顶，部分文件未扫描）");
        }
        ToolOutcome::ok(format!("{n} 处匹配（扫描 {files_scanned} 个文件）"), cap_for_model(&out))
    }
}

// ---- write_file ----

struct WriteFile;
impl AgentTool for WriteFile {
    fn name(&self) -> &'static str { "write_file" }
    fn description(&self) -> &'static str {
        "在工作区内新建或整体覆写文本文件（UTF-8，无 BOM）。目标已存在时必须显式传 overwrite=true（会先向用户确认）；修改已有文件优先用 edit_file 做局部替换。内容上限 1MB。"
    }
    fn level(&self) -> Level { Level::WorkspaceWrite }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "path":{"type":"string","description":"文件路径（绝对或相对工作区根）；父目录缺失会自动创建"},
            "content":{"type":"string","description":"完整文件内容"},
            "overwrite":{"type":"boolean","description":"目标已存在时是否覆盖；默认 false（存在即报错，不会静默覆盖）"}
        },"required":["path","content"]})
    }
    fn approval_for(&self, args: &Value) -> (Level, String) {
        if arg_bool(args, "overwrite") || touches_git_dir(args) {
            (Level::WorkspaceDangerous, self.name().to_string())
        } else {
            (Level::WorkspaceWrite, self.name().to_string())
        }
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(p) = arg_str(args, "path") else { return ToolOutcome::err("缺少 path 参数", String::new()) };
        let Some(content) = args.get("content").and_then(|v| v.as_str()) else { return ToolOutcome::err("缺少 content 参数", String::new()) };
        if content.len() > WRITE_FILE_MAX_BYTES {
            return ToolOutcome::err("内容过大", format!("内容 {} 超过上限 {}，请拆成多次 edit_file 或缩小范围", fmt_size(content.len() as u64), fmt_size(WRITE_FILE_MAX_BYTES as u64)));
        }
        // 父目录缺失：先在根内建出来（write_file 的约定），再解析
        let abs = {
            let given = Path::new(p);
            if given.is_absolute() { given.to_path_buf() } else { root.join(given) }
        };
        let target = match resolve_under_root(root, p) {
            Ok(t) => t,
            Err(e) => {
                let parent = abs.parent().map(|x| x.to_path_buf()).unwrap_or_default();
                if !parent.exists() && parent.starts_with(root) {
                    match ensure_parent_dir(root, &parent) {
                        Ok(_) => match resolve_under_root(root, p) { Ok(t) => t, Err(e2) => return ToolOutcome::err("路径不可用", e2) },
                        Err(e2) => return ToolOutcome::err("创建父目录失败", e2),
                    }
                } else if !parent.exists() {
                    // 相对路径拼出的 abs 本身就在根下，但 parent.starts_with(root) 字面比对可能因 verbatim 形态失败：
                    // 走 ensure_parent_dir（内部用 canonicalize 校验）
                    match ensure_parent_dir(root, &parent) {
                        Ok(_) => match resolve_under_root(root, p) { Ok(t) => t, Err(e2) => return ToolOutcome::err("路径不可用", e2) },
                        Err(e2) => return ToolOutcome::err("创建父目录失败", format!("{e}；{e2}")),
                    }
                } else {
                    return ToolOutcome::err("路径不可用", e);
                }
            }
        };
        if target.is_dir() {
            return ToolOutcome::err("是目录", format!("{} 是目录，请换一个文件名", disp(&target)));
        }
        let overwrite = arg_bool(args, "overwrite");
        if target.exists() && !overwrite {
            let md = std::fs::metadata(&target).ok();
            return ToolOutcome::err(
                "文件已存在",
                format!(
                    "{} 已存在（{}，修改于 {}）。不会静默覆盖：确认要覆盖请传 overwrite=true；只改局部请用 edit_file",
                    disp(&target),
                    md.as_ref().map(|m| fmt_size(m.len())).unwrap_or_default(),
                    md.and_then(|m| m.modified().ok()).map(fmt_time).unwrap_or_default()
                ),
            );
        }
        let existed = target.exists();
        if target.exists() {
            snapshot_if_any(&ctx, &target);
        }
        // 旧内容在写回前读出来：覆盖写的增删行数靠前后 diff，新建则整篇都是新增；
        // 旧文件是二进制时行数无意义，只记新增
        let (old_text, old_binary) = if existed { existing_text(&target) } else { (String::new(), false) };
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::write(&target, content) {
            Ok(()) => {
                let (added, removed) = if !existed || old_binary {
                    (content.lines().count(), 0)
                } else {
                    diff_line_counts(&old_text, content)
                };
                let kind = if existed { FileChangeKind::Modified } else { FileChangeKind::Created };
                ToolOutcome::ok(
                    if !existed { format!("已创建 {}", rel_display(root, &target)) } else { format!("已写入 {}", rel_display(root, &target)) },
                    format!("{}（{} 字节）", disp(&target), content.len()),
                )
                .with_file_change(file_change(root, &target, kind, added, removed, None, None))
            }
            Err(e) => ToolOutcome::err("写入失败", format!("写入 {} 失败：{e}", disp(&target))),
        }
    }
}

// ---- edit_file ----

struct EditFile;
impl AgentTool for EditFile {
    fn name(&self) -> &'static str { "edit_file" }
    fn description(&self) -> &'static str {
        "对工作区内的文本文件做精确的局部替换：old_string 必须在文件中恰好出现一次（多次或零次都会报错），替换为 new_string。改已有文件优先用它而不是整体覆写。"
    }
    fn level(&self) -> Level { Level::WorkspaceWrite }
    fn needs_workspace(&self) -> bool { true }
    fn approval_for(&self, args: &Value) -> (Level, String) {
        let old_len = args.get("old_string").and_then(|v| v.as_str()).map(str::len).unwrap_or(0);
        let new_len = args.get("new_string").and_then(|v| v.as_str()).map(str::len).unwrap_or(0);
        // `.git` 内修改，或 old_string 很大（接近整文件覆写）时走确认：
        // 避免用 edit_file 绕过 write_file(overwrite=true) 的确认
        if touches_git_dir(args) || old_len > 4096 || new_len > 4096 {
            (Level::WorkspaceDangerous, self.name().to_string())
        } else {
            (Level::WorkspaceWrite, self.name().to_string())
        }
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "path":{"type":"string","description":"文件路径（绝对或相对工作区根）"},
            "old_string":{"type":"string","description":"要被替换的原文（必须唯一命中；带上足够的上下文行保证唯一）"},
            "new_string":{"type":"string","description":"替换后的文本"}
        },"required":["path","old_string","new_string"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(p) = arg_str(args, "path") else { return ToolOutcome::err("缺少 path 参数", String::new()) };
        let Some(old) = args.get("old_string").and_then(|v| v.as_str()) else { return ToolOutcome::err("缺少 old_string 参数", String::new()) };
        let Some(new) = args.get("new_string").and_then(|v| v.as_str()) else { return ToolOutcome::err("缺少 new_string 参数", String::new()) };
        if old.is_empty() {
            return ToolOutcome::err("old_string 为空", "old_string 不能为空（空白字符也要精确匹配）");
        }
        let path = match resolve_under_root(root, p) { Ok(t) => t, Err(e) => return ToolOutcome::err("路径不可用", e) };
        if !path.is_file() {
            return ToolOutcome::err("文件不存在", format!("{} 不存在，新建文件请用 write_file", disp(&path)));
        }
        let (text, truncated) = match read_text(&path, 4 * READ_FILE_MAX_BYTES) { Ok(t) => t, Err(e) => return ToolOutcome::err("无法读取", e) };
        // 读到的是截断版就不能整体写回——1MB 之后的内容会永久丢失（2027-01-01 审查发现）。宁可拒绝
        if truncated {
            return ToolOutcome::err("文件过大", format!("{} 超过 {}，edit_file 不做整文件替换；请用 bash 工具按段处理", disp(&path), fmt_size(4 * READ_FILE_MAX_BYTES as u64)));
        }
        // 保留原文件的 BOM 与 CRLF：模型给的 old/new 通常是 LF 文本，按原文件行尾归一后再匹配 / 替换
        let had_bom = {
            use std::io::Read;
            let mut head = [0u8; 3];
            std::fs::File::open(&path)
                .and_then(|mut f| f.read_exact(&mut head))
                .map(|_| head == [0xEF, 0xBB, 0xBF])
                .unwrap_or(false)
        };
        let crlf = text.contains("\r\n");
        let norm = |s: &str| -> String {
            let lf = s.replace("\r\n", "\n");
            if crlf { lf.replace('\n', "\r\n") } else { lf }
        };
        let old_m = norm(old);
        let new_m = norm(new);
        let count = text.matches(old_m.as_str()).count();
        if count == 0 {
            return ToolOutcome::err(
                "未找到 old_string",
                format!("文件中找不到要替换的文本。先用 read_file 读取该段确认原文（注意空白与缩进必须逐字一致）"),
            );
        }
        if count > 1 {
            return ToolOutcome::err(
                "old_string 不唯一",
                format!("old_string 在文件中出现了 {count} 次，无法确定替换哪一处：请在 old_string 里多带几行上下文使其唯一"),
            );
        }
        let replaced = text.replacen(old_m.as_str(), new_m.as_str(), 1);
        if replaced.len() > WRITE_FILE_MAX_BYTES {
            return ToolOutcome::err("结果过大", format!("替换后文件 {} 超过上限 {}", fmt_size(replaced.len() as u64), fmt_size(WRITE_FILE_MAX_BYTES as u64)));
        }
        snapshot_if_any(&ctx, &path);
        let write_res = if had_bom {
            let mut out = Vec::with_capacity(3 + replaced.len());
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(replaced.as_bytes());
            std::fs::write(&path, out)
        } else {
            std::fs::write(&path, replaced.as_bytes())
        };
        match write_res {
            Ok(()) => {
                let new_start = text.find(old_m.as_str()).map(|i| text[..i].matches('\n').count() + 1).unwrap_or(0);
                let new_lines = new_m.matches('\n').count() + usize::from(!new_m.is_empty());
                let (added, removed) = diff_line_counts(old, new);
                ToolOutcome::ok(
                    format!("已修改 {}（第 {new_start} 行起）", rel_display(root, &path)),
                    format!("替换了 {} 处（{} 行 → {} 行）", 1, old.matches('\n').count() + 1, new_lines),
                )
                .with_file_change(file_change(root, &path, FileChangeKind::Modified, added, removed, None, None))
            }
            Err(e) => ToolOutcome::err("写入失败", format!("写回 {} 失败：{e}", disp(&path))),
        }
    }
}

// ---- mkdir ----

struct Mkdir;
impl AgentTool for Mkdir {
    fn name(&self) -> &'static str { "mkdir" }
    fn description(&self) -> &'static str { "在工作区内创建目录（含缺失的父级）。已存在同名目录会报错而不是静默成功。" }
    fn level(&self) -> Level { Level::WorkspaceWrite }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"path":{"type":"string","description":"目录路径（绝对或相对工作区根）"}},"required":["path"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(p) = arg_str(args, "path") else { return ToolOutcome::err("缺少 path 参数", String::new()) };
        let abs = { let g = Path::new(p); if g.is_absolute() { g.to_path_buf() } else { root.join(g) } };
        let target = match resolve_under_root(root, p) {
            Ok(t) => t,
            Err(e) => {
                let parent = abs.parent().map(|x| x.to_path_buf()).unwrap_or_default();
                if !parent.exists() {
                    match ensure_parent_dir(root, &parent) {
                        Ok(_) => match resolve_under_root(root, p) { Ok(t) => t, Err(e2) => return ToolOutcome::err("路径不可用", e2) },
                        Err(e2) => return ToolOutcome::err("创建父目录失败", format!("{e}；{e2}")),
                    }
                } else {
                    return ToolOutcome::err("路径不可用", e);
                }
            }
        };
        if target.exists() {
            return ToolOutcome::err("已存在", format!("{} 已存在，不会重复创建", disp(&target)));
        }
        match std::fs::create_dir_all(&target) {
            Ok(()) => ToolOutcome::ok(format!("已创建目录 {}", rel_display(root, &target)), disp(&target)),
            Err(e) => ToolOutcome::err("创建失败", format!("创建 {} 失败：{e}", disp(&target))),
        }
    }
}

// ---- rename_path ----

struct RenamePath;
impl AgentTool for RenamePath {
    fn name(&self) -> &'static str { "rename_path" }
    fn description(&self) -> &'static str { "在工作区内移动 / 重命名文件或目录（from 与 to 都必须在同一工作区内）。目标已存在会报错，不覆盖。" }
    fn level(&self) -> Level { Level::WorkspaceDangerous }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"from":{"type":"string","description":"原路径"},"to":{"type":"string","description":"新路径（父目录必须已存在）"}},"required":["from","to"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let (Some(from), Some(to)) = (arg_str(args, "from"), arg_str(args, "to")) else { return ToolOutcome::err("缺少 from / to 参数", String::new()) };
        // 不解析最终组件：移动的是链接本身而不是它指向的目标
        let src = match resolve_entry_under_root(root, from) { Ok(t) => t, Err(e) => return ToolOutcome::err("原路径不可用", e) };
        if std::fs::canonicalize(root).ok().as_deref() == Some(src.as_path()) {
            return ToolOutcome::err("不能移动工作区根本身", "工作区根目录不能移动");
        }
        if std::fs::symlink_metadata(&src).is_err() {
            return ToolOutcome::err("原路径不存在", format!("{} 不存在", disp(&src)));
        }
        let dst = match resolve_entry_under_root(root, to) { Ok(t) => t, Err(e) => return ToolOutcome::err("目标路径不可用", e) };
        if dst.exists() {
            return ToolOutcome::err("目标已存在", format!("{} 已存在，不会覆盖；换一个名字或先处理目标", disp(&dst)));
        }
        snapshot_if_any(&ctx, &src);
        match std::fs::rename(&src, &dst) {
            Ok(()) => {
                let from = rel_display(root, &src);
                let from_abs = disp(&src);
                ToolOutcome::ok(format!("已移动到 {}", rel_display(root, &dst)), format!("{} → {}", from_abs, disp(&dst)))
                    .with_file_change(file_change(root, &dst, FileChangeKind::Moved, 0, 0, Some(from), Some(from_abs)))
            }
            Err(e) => ToolOutcome::err("移动失败", format!("{} → {} 失败：{e}（跨盘移动请改用复制 + 删除）", disp(&src), disp(&dst))),
        }
    }
}

// ---- delete_path ----

struct DeletePath;
impl AgentTool for DeletePath {
    fn name(&self) -> &'static str { "delete_path" }
    fn description(&self) -> &'static str {
        "永久删除工作区内的文件或目录（不进回收站，不可恢复）。目录非空时必须显式传 recursive=true。删除前务必向用户说明。"
    }
    fn level(&self) -> Level { Level::WorkspaceDangerous }
    fn needs_workspace(&self) -> bool { true }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"path":{"type":"string","description":"要删除的路径"},"recursive":{"type":"boolean","description":"目录非空时是否递归删除；默认 false"}},"required":["path"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let root = match need_root(&ctx) { Ok(r) => r, Err(o) => return o };
        let Some(p) = arg_str(args, "path") else { return ToolOutcome::err("缺少 path 参数", String::new()) };
        // 不解析最终组件：删除的是链接本身而不是它指向的真实目标
        let target = match resolve_entry_under_root(root, p) { Ok(t) => t, Err(e) => return ToolOutcome::err("路径不可用", e) };
        let md = match std::fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(_) => {
                return ToolOutcome::err("不存在", format!("{} 不存在", disp(&target)));
            }
        };
        if std::fs::canonicalize(root).ok().as_deref() == Some(target.as_path()) {
            return ToolOutcome::err("不能删除工作区根本身", "工作区根目录不能删除");
        }
        if md.file_type().is_symlink() {
            // 符号链接 / junction：删链接本身，不跟随目标
            let r = std::fs::remove_file(&target).or_else(|_| std::fs::remove_dir(&target));
            return match r {
                Ok(()) => ToolOutcome::ok(
                    format!("已永久删除链接 {}", rel_display(root, &target)),
                    format!("{}（链接本身，不跟随目标；不进回收站）", disp(&target)),
                )
                .with_file_change(file_change(root, &target, FileChangeKind::Deleted, 0, 0, None, None)),
                Err(e) => ToolOutcome::err("删除失败", format!("删除 {} 失败：{e}", disp(&target))),
            };
        }
        let recursive = arg_bool(args, "recursive");
        if md.is_dir() {
            let children = std::fs::read_dir(&target).map(|n| n.filter_map(|e| e.ok()).filter(|e| e.file_type().map(|t| t.is_file() || t.is_dir()).unwrap_or(false)).count()).unwrap_or(0);
            if children > 0 && !recursive {
                return ToolOutcome::err(
                    "目录非空",
                    format!("{} 内有 {children} 个子项；确认要整体删除请传 recursive=true（永久删除，不进回收站）", disp(&target)),
                );
            }
            snapshot_if_any(&ctx, &target);
            match std::fs::remove_dir_all(&target) {
                Ok(()) => ToolOutcome::ok(format!("已永久删除目录 {}", rel_display(root, &target)), format!("{}（含 {children} 个子项，不进回收站）", disp(&target)))
                    .with_file_change(file_change(root, &target, FileChangeKind::Deleted, 0, 0, None, None)),
                Err(e) => ToolOutcome::err("删除失败", format!("删除 {} 失败：{e}（含只读 / 系统属性文件时会失败，不做属性强改）", disp(&target))),
            }
        } else {
            let (old_text, old_binary) = existing_text(&target);
            let removed = if old_binary { 0 } else { old_text.lines().count() };
            snapshot_if_any(&ctx, &target);
            match std::fs::remove_file(&target) {
                Ok(()) => ToolOutcome::ok(format!("已永久删除文件 {}", rel_display(root, &target)), format!("{}（不进回收站）", disp(&target)))
                    .with_file_change(file_change(root, &target, FileChangeKind::Deleted, 0, removed, None, None)),
                Err(e) => ToolOutcome::err("删除失败", format!("删除 {} 失败：{e}", disp(&target))),
            }
        }
    }
}

/// 注册九个文件工具（顺序固定：工具数组按注册顺序下发，新工具只追加——ADR 0018 缓存优化）
pub fn register_all(reg: &mut super::tools::ToolRegistry) {
    reg.register(Box::new(ListDir));
    reg.register(Box::new(ReadFile));
    reg.register(Box::new(SearchDir));
    reg.register(Box::new(GrepFiles));
    reg.register(Box::new(WriteFile));
    reg.register(Box::new(EditFile));
    reg.register(Box::new(Mkdir));
    reg.register(Box::new(RenamePath));
    reg.register(Box::new(DeletePath));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::ToolRegistry;

    fn tmp_root() -> PathBuf {
        // 每个测试 / 每次调用独立目录：并行测试共用同一目录会互相 remove_dir_all
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("xhub-fs-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ctx_for<'a>(conn: &'a rusqlite::Connection, root: &'a Path, snap: Option<&'a Path>) -> ToolCtx<'a> {
        ToolCtx::new(conn).with_workspace(root, snap)
    }

    fn mem_conn() -> rusqlite::Connection {
        rusqlite::Connection::open_in_memory().unwrap()
    }

    fn run(reg: &ToolRegistry, name: &str, args: Value, ctx: ToolCtx) -> ToolOutcome {
        reg.get(name).unwrap().execute(&args, ctx)
    }

    #[test]
    fn resolve_rejects_escape_and_accepts_relative() {
        let root = tmp_root();
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "hi").unwrap();
        // 相对 / 绝对 / 带子目录都解析到根内
        assert!(resolve_under_root(&root, "sub/a.txt").unwrap().ends_with("a.txt"));
        assert!(resolve_under_root(&root, root.join("sub/a.txt").to_str().unwrap()).is_ok());
        // 不存在的新文件：父目录存在即可
        assert!(resolve_under_root(&root, "sub/new.txt").is_ok());
        // 父目录不存在 → 报错
        assert!(resolve_under_root(&root, "nope/new.txt").is_err());
        // .. 逃逸到根外 → 拒绝（无论目标存在与否）
        assert!(resolve_under_root(&root, "../outside.txt").is_err());
        assert!(resolve_under_root(&root, "sub/../../outside.txt").is_err());
        // 根外的绝对路径 → 拒绝
        let outside = std::env::temp_dir().join("xhub-outside-definitely.txt");
        assert!(resolve_under_root(&root, outside.to_str().unwrap()).is_err());
        // 已存在的 `sub/..` 解析到根本身（合法；根保护由各工具自己做）。带 .. 的不存在路径：
        // Windows 会在 API 层把 `sub\nothing\..` 折叠成 `sub`（存在）——安全属性是「结果要么 Err、要么在根内」
        assert!(resolve_under_root(&root, "sub/..").is_ok());
        let root_c = std::fs::canonicalize(&root).unwrap();
        assert!(resolve_under_root(&root, "sub/nothing/..").map_or(true, |p| p.starts_with(&root_c)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_file_pages_lines_and_rejects_binary() {
        let root = tmp_root();
        let text: String = (1..=50).map(|i| format!("line{i}\n")).collect();
        std::fs::write(root.join("a.txt"), &text).unwrap();
        std::fs::write(root.join("bin.dat"), b"abc\0def").unwrap();
        std::fs::write(root.join("bom.txt"), "\u{feff}hello".to_string()).unwrap();
        let conn = mem_conn();
        let mut reg = ToolRegistry::empty();
        register_all(&mut reg);
        let r = run(&reg, "read_file", json!({"path":"a.txt","offset":10,"limit":5}), ctx_for(&conn, &root, None));
        assert!(r.ok);
        assert!(r.detail.contains("10\tline10"));
        assert!(r.detail.contains("14\tline14"));
        assert!(!r.detail.contains("15\tline15"));
        assert!(r.detail.contains("传 offset=15"),"应提示如何继续：{}", r.detail);
        let b = run(&reg, "read_file", json!({"path":"bin.dat"}), ctx_for(&conn, &root, None));
        assert!(!b.ok && b.detail.contains("二进制"));
        let bom = run(&reg, "read_file", json!({"path":"bom.txt"}), ctx_for(&conn, &root, None));
        assert!(bom.ok && !bom.detail.contains('\u{feff}'), "BOM 应剥离");
        // 目录输入 → 指引 list_dir
        let d = run(&reg, "read_file", json!({"path":"."}), ctx_for(&conn, &root, None));
        assert!(!d.ok && d.detail.contains("list_dir"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_edit_and_snapshot_without_git() {
        let root = tmp_root();
        let snap = tmp_root();
        let conn = mem_conn();
        let mut reg = ToolRegistry::empty();
        register_all(&mut reg);
        // 新建：父目录自动创建
        let w = run(&reg, "write_file", json!({"path":"docs/x.md","content":"# 标题\nhello"}), ctx_for(&conn, &root, Some(&snap)));
        assert!(w.ok, "{}", w.detail);
        assert_eq!(std::fs::read_to_string(root.join("docs/x.md")).unwrap(), "# 标题\nhello");
        // 再写不传 overwrite → 报错且文件不变
        let w2 = run(&reg, "write_file", json!({"path":"docs/x.md","content":"changed"}), ctx_for(&conn, &root, Some(&snap)));
        assert!(!w2.ok && w2.detail.contains("overwrite=true"));
        assert_eq!(std::fs::read_to_string(root.join("docs/x.md")).unwrap(), "# 标题\nhello");
        // overwrite=true 成功，且旧文件进了快照目录（保留相对路径）
        let w3 = run(&reg, "write_file", json!({"path":"docs/x.md","content":"changed","overwrite":true}), ctx_for(&conn, &root, Some(&snap)));
        assert!(w3.ok);
        assert_eq!(std::fs::read_to_string(snap.join("docs/x.md")).unwrap(), "# 标题\nhello");
        // edit：唯一命中替换；多处命中拒绝；零命中拒绝
        let e1 = run(&reg, "edit_file", json!({"path":"docs/x.md","old_string":"changed","new_string":"dup\ndup\nchanged"}), ctx_for(&conn, &root, Some(&snap)));
        assert!(e1.ok, "{}", e1.detail);
        // 两处相同文本 → 不唯一，拒绝
        let e2 = run(&reg, "edit_file", json!({"path":"docs/x.md","old_string":"dup","new_string":"x"}), ctx_for(&conn, &root, Some(&snap)));
        assert!(!e2.ok && e2.summary.contains("不唯一") && e2.detail.contains("2 次"), "{} | {}", e2.summary, e2.detail);
        assert_eq!(std::fs::read_to_string(root.join("docs/x.md")).unwrap(), "dup\ndup\nchanged", "拒绝时文件不得被改动");
        let e3 = run(&reg, "edit_file", json!({"path":"docs/x.md","old_string":"nothing-here","new_string":"x"}), ctx_for(&conn, &root, Some(&snap)));
        assert!(!e3.ok && e3.summary.contains("未找到"), "{}", e3.summary);
        // write_file(overwrite) / delete / rename 是 WorkspaceDangerous；新建 / edit / mkdir 是 WorkspaceWrite
        let (l_overwrite, _) = reg.get("write_file").unwrap().approval_for(&json!({"overwrite":true}));
        let (l_new, _) = reg.get("write_file").unwrap().approval_for(&json!({}));
        assert_eq!(l_overwrite, Level::WorkspaceDangerous);
        assert_eq!(l_new, Level::WorkspaceWrite);
        assert_eq!(reg.get("edit_file").unwrap().level(), Level::WorkspaceWrite);
        assert_eq!(reg.get("delete_path").unwrap().level(), Level::WorkspaceDangerous);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&snap);
    }

    #[test]
    fn list_search_grep_and_delete_semantics() {
        let root = tmp_root();
        let conn = mem_conn();
        let mut reg = ToolRegistry::empty();
        register_all(&mut reg);
        std::fs::create_dir_all(root.join("src/.git")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {\n  let needle = 1;\n}\n// NEEDLE again\n").unwrap();
        std::fs::write(root.join("src/.git/config"), "needle").unwrap();
        let l = run(&reg, "list_dir", json!({}), ctx_for(&conn, &root, None));
        assert!(l.ok && l.detail.contains("src/"), "{}", l.detail);
        let s = run(&reg, "search_dir", json!({"query":"MAIN"}), ctx_for(&conn, &root, None));
        assert!(s.ok && s.detail.contains("src/main.rs"), "{}", s.detail);
        let g = run(&reg, "grep_files", json!({"query":"needle"}), ctx_for(&conn, &root, None));
        assert!(g.ok, "{}", g.detail);
        assert!(g.detail.contains("src/main.rs:2:") && g.detail.contains("src/main.rs:4:"), "{}", g.detail);
        assert!(!g.detail.contains(".git"), "应跳过 .git：{}", g.detail);
        // 非空目录不传 recursive → 拒绝；传了 → 永久删除
        let d1 = run(&reg, "delete_path", json!({"path":"src"}), ctx_for(&conn, &root, None));
        assert!(!d1.ok && d1.detail.contains("recursive=true"));
        let d2 = run(&reg, "delete_path", json!({"path":"src","recursive":true}), ctx_for(&conn, &root, None));
        assert!(d2.ok, "{}", d2.detail);
        assert!(d2.summary.contains("永久删除") && d2.detail.contains("不进回收站"), "{} | {}", d2.summary, d2.detail);
        assert!(!root.join("src").exists());
        // 根本身不可删
        let d3 = run(&reg, "delete_path", json!({"path":".","recursive":true}), ctx_for(&conn, &root, None));
        assert!(!d3.ok && d3.detail.contains("工作区根"));
        // 无工作区的 ToolCtx：一律报错而不是 panic
        let no_ws = run(&reg, "list_dir", json!({}), ToolCtx::new(&conn));
        assert!(!no_ws.ok && no_ws.summary.contains("没有工作区"), "{}", no_ws.summary);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_tools_report_file_changes() {
        use crate::agent::tools::FileChangeKind::*;
        let root = tmp_root();
        let conn = mem_conn();
        let mut reg = ToolRegistry::empty();
        register_all(&mut reg);
        // 新建：整篇都是新增
        let w = run(&reg, "write_file", json!({"path":"a.txt","content":"l1\nl2\nl3"}), ctx_for(&conn, &root, None));
        let fc = w.file_change.expect("write_file 新建应附带 file_change");
        assert_eq!((fc.path.as_str(), fc.kind, fc.added, fc.removed), ("a.txt", Created, 3, 0));
        assert!(fc.abs.ends_with("a.txt"), "{}", fc.abs);
        // 覆盖：按前后 diff 算（l2 改成 L2、末尾加 l4 → +2 -1）
        let w2 = run(&reg, "write_file", json!({"path":"a.txt","content":"l1\nL2\nl3\nl4","overwrite":true}), ctx_for(&conn, &root, None));
        let fc2 = w2.file_change.unwrap();
        assert_eq!((fc2.kind, fc2.added, fc2.removed), (Modified, 2, 1), "{fc2:?}");
        // edit：替换一段 → 被替换的旧行是删除、新行是新增（l3 → l3a\\nl3b：+2 -1）
        let e = run(&reg, "edit_file", json!({"path":"a.txt","old_string":"l3","new_string":"l3a\nl3b"}), ctx_for(&conn, &root, None));
        let fc3 = e.file_change.unwrap();
        assert_eq!((fc3.kind, fc3.added, fc3.removed), (Modified, 2, 1), "{fc3:?}");
        // rename：moved，带原路径，不计行数
        let r = run(&reg, "rename_path", json!({"from":"a.txt","to":"b.txt"}), ctx_for(&conn, &root, None));
        let fc4 = r.file_change.unwrap();
        assert_eq!((fc4.path.as_str(), fc4.kind, fc4.from.as_deref()), ("b.txt", Moved, Some("a.txt")));
        assert!(fc4.from_abs.as_deref().is_some_and(|p| p.ends_with("a.txt")), "移动前绝对路径供聚合判重：{:?}", fc4.from_abs);
        // 非移动的改动不带 from_abs（落库 meta 不输出该键）
        assert!(fc.from_abs.is_none() && fc3.from_abs.is_none());
        // 删文件：被删行数计入 removed；删目录：不计行数
        let d = run(&reg, "delete_path", json!({"path":"b.txt"}), ctx_for(&conn, &root, None));
        // 此时的内容是 l1 / L2 / l3a / l3b / l4 共 5 行
        let fc5 = d.file_change.unwrap();
        assert_eq!((fc5.path.as_str(), fc5.kind, fc5.added, fc5.removed), ("b.txt", Deleted, 0, 5));
        std::fs::create_dir_all(root.join("dir")).unwrap();
        let d2 = run(&reg, "delete_path", json!({"path":"dir"}), ctx_for(&conn, &root, None));
        assert_eq!(d2.file_change.unwrap().kind, Deleted);
        // 删二进制：按 lossy 数出的行数没有意义，记 0
        std::fs::write(root.join("bin.dat"), b"PK\0\x01\x02\0xxxx").unwrap();
        let d3 = run(&reg, "delete_path", json!({"path":"bin.dat"}), ctx_for(&conn, &root, None));
        let fc_bin = d3.file_change.unwrap();
        assert_eq!((fc_bin.kind, fc_bin.added, fc_bin.removed), (Deleted, 0, 0));
        // edit_file 对超过读取上限的文件必须拒绝：读到的是截断版，整体写回会丢掉 1MB 之后的内容
        let big: String = std::iter::repeat("x".repeat(99) + "\n").take(11_000).collect();
        std::fs::write(root.join("big.txt"), &big).unwrap();
        let e_big = run(&reg, "edit_file", json!({"path":"big.txt","old_string":"xxx","new_string":"yyy"}), ctx_for(&conn, &root, None));
        assert!(!e_big.ok && e_big.summary.contains("过大"), "{} | {}", e_big.summary, e_big.detail);
        assert_eq!(std::fs::read_to_string(root.join("big.txt")).unwrap(), big, "拒绝时文件不得被改动");
        let _ = std::fs::write(root.join("c.txt"), "x").unwrap();
        // 失败路径不附带改动记录（文件没动过）：已存在且未传 overwrite
        let w3 = run(&reg, "write_file", json!({"path":"c.txt","content":"x"}), ctx_for(&conn, &root, None));
        assert!(!w3.ok && w3.file_change.is_none());
        // 读工具 / mkdir 不产出改动
        let rd = run(&reg, "read_file", json!({"path":"c.txt"}), ctx_for(&conn, &root, None));
        assert!(rd.ok && rd.file_change.is_none());
        let mk = run(&reg, "mkdir", json!({"path":"sub"}), ctx_for(&conn, &root, None));
        assert!(mk.ok && mk.file_change.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn registry_gates_workspace_tools() {
        let mut reg = ToolRegistry::empty();
        register_all(&mut reg);
        // 无工作区：九个文件工具不下发；有工作区：按权限档过滤（只读档不含写删）
        assert!(reg.schemas_for_in(crate::agent::approval::PermissionMode::Full, false).is_empty());
        let full = reg.schemas_for_in(crate::agent::approval::PermissionMode::Full, true);
        assert_eq!(full.len(), 9);
        let ro = reg.schemas_for_in(crate::agent::approval::PermissionMode::ReadOnly, true);
        assert_eq!(ro.len(), 4, "只读档只暴露 list_dir / read_file / search_dir / grep_files");
    }
}
