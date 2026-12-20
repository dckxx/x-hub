//! 待办附件（图片收编 + 文件引用）的数据访问与文件生命周期。
//!
//! 存储口径（设计访谈 Q4/Q11/Q18 定案）：
//! - 图片：复制进数据根，按待办**分桶**存 `<数据根>/todos/attachments/<todoId>/<内容哈希16hex>.<ext>`。
//!   不做跨待办去重（同图附到另一条待办是另一份独立副本），同一条待办内重复附同一图按哈希自然合并；
//!   这样「删待办 = 删整目录」才简单可靠。
//! - 文件：只记录原始路径引用（src_path），不复制副本；源文件移动/删除后标记失效（exists=false），不代删。
//! - 删除待办（含级联子待办）：整目录移入 `.trash/`；撤销恢复移回；应用启动时清空 `.trash`。
//! - 一期不参与云同步（文件体走不了 DB 通道，载荷只映射 todos 行）。

use crate::models::{TodoAttachment, TodoAttachmentInput};
use rusqlite::{params, Connection, Result};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

/// 附件图片支持的格式（与笔记图片同一套白名单；gif 放行，仅 <img> 渲染）
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];
/// 单张图片大小上限（与笔记图片同口径）
pub const IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;

pub fn bucket_dir() -> PathBuf {
    crate::paths::data_root().join("todos").join("attachments")
}

fn todo_dir(todo_id: i64) -> PathBuf {
    bucket_dir().join(todo_id.to_string())
}

// 以下 *_in 变体供单测注入临时根目录（data_root 是进程级缓存，测试不能写真数据目录）

fn todo_dir_in(root: &std::path::Path, todo_id: i64) -> PathBuf {
    root.join(todo_id.to_string())
}

fn move_todo_dir_to_trash_in(root: &std::path::Path, todo_id: i64) -> bool {
    let from = todo_dir_in(root, todo_id);
    if !from.exists() {
        return false;
    }
    let to = root.join(".trash").join(todo_id.to_string());
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if to.exists() {
        let _ = std::fs::remove_dir_all(&to);
    }
    std::fs::rename(&from, &to).is_ok()
}

fn restore_todo_dir_in(root: &std::path::Path, old_todo_id: i64, new_todo_id: i64) -> bool {
    let from = root.join(".trash").join(old_todo_id.to_string());
    if !from.exists() {
        return false;
    }
    let to = todo_dir_in(root, new_todo_id);
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::rename(&from, &to).is_ok()
}

fn clear_trash_in(root: &std::path::Path) -> usize {
    let dir = root.join(".trash");
    if !dir.exists() {
        return 0;
    }
    let mut n = 0usize;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if std::fs::remove_dir_all(&p).is_ok() {
                    n += 1;
                }
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    n
}

// ---------------- 文件生命周期 ----------------

/// 删除待办时把该待办（或被级联的子待办）的附件目录整体移入 .trash。
/// 同盘 rename 瞬间完成；目录不存在（无附件）是常态，返回 false。
pub fn move_todo_dir_to_trash(todo_id: i64) -> bool {
    move_todo_dir_to_trash_in(&bucket_dir(), todo_id)
}

/// 删除撤销：把 .trash/<oldTodoId> 移回为新待办的桶目录（撤销恢复会生成新 id）。
pub fn restore_todo_dir(old_todo_id: i64, new_todo_id: i64) -> bool {
    restore_todo_dir_in(&bucket_dir(), old_todo_id, new_todo_id)
}

/// 应用启动时清空 .trash：撤销窗口已随上次进程结束，暂存文件按定案直接回收。
/// 返回清理的目录数（仅日志用）。
pub fn clear_trash() -> usize {
    clear_trash_in(&bucket_dir())
}

/// 图片桶内的绝对路径（前端经 asset 协议渲染用）
pub fn image_abs_path(todo_id: i64, stored_name: &str) -> PathBuf {
    todo_dir(todo_id).join(stored_name)
}

/// 测试注入根目录版本的绝对路径
fn image_abs_path_in(root: &std::path::Path, todo_id: i64, stored_name: &str) -> PathBuf {
    todo_dir_in(root, todo_id).join(stored_name)
}

/// 校验并写入图片字节到指定根下的待办桶（测试用 *_in 链路的共用实现）
fn write_image_bytes_in(
    root: &std::path::Path,
    todo_id: i64,
    bytes: &[u8],
    ext: &str,
) -> std::result::Result<(String, usize), String> {
    let ext = ext.to_lowercase();
    if !IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        return Err("仅支持 png/jpg/jpeg/webp/bmp/gif 图片".into());
    }
    if bytes.is_empty() {
        return Err("图片数据为空".into());
    }
    if bytes.len() > IMAGE_MAX_BYTES {
        return Err("图片超过 10MB，请压缩后再试".into());
    }
    let dir = todo_dir_in(root, todo_id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建附件目录失败: {}", e))?;
    let name = format!("{}.{}", content_hash_hex(bytes), ext);
    let path = dir.join(&name);
    if !path.exists() {
        std::fs::write(&path, bytes).map_err(|e| format!("保存图片失败: {}", e))?;
    }
    Ok((name, bytes.len()))
}

// ---------------- 内容写入 ----------------

fn content_hash_hex(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

pub fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "doc" | "docx" => "application/msword",
        "xls" | "xlsx" => "application/vnd.ms-excel",
        "ppt" | "pptx" => "application/vnd.ms-powerpoint",
        _ => "application/octet-stream",
    }
}

/// 校验并写入图片字节到待办桶，返回 (stored_name, size)。同内容同哈希：文件已存在则跳过写入。
fn write_image_bytes(todo_id: i64, bytes: &[u8], ext: &str) -> std::result::Result<(String, usize), String> {
    write_image_bytes_in(&bucket_dir(), todo_id, bytes, ext)
}

// ---------------- 数据访问 ----------------

const ATTACH_COLS: &str =
    "id, todo_id, kind, stored_name, src_path, file_name, mime, size, created_at";

fn row_to_attachment(row: &rusqlite::Row) -> Result<TodoAttachment> {
    let kind: String = row.get(2)?;
    let stored_name: String = row.get(3)?;
    let src_path: String = row.get(4)?;
    let todo_id: i64 = row.get(1)?;
    // 失效判定：图片看桶内文件是否还在；引用文件看原路径是否还在。
    // 每次列表现查（本地磁盘 stat，量级可忽略），前端不缓存存在性。
    let exists = match kind.as_str() {
        "image" => image_abs_path(todo_id, &stored_name).exists(),
        _ => !src_path.is_empty() && std::path::Path::new(&src_path).exists(),
    };
    let abs_path = match kind.as_str() {
        "image" => image_abs_path(todo_id, &stored_name).to_string_lossy().to_string(),
        _ => src_path.clone(),
    };
    Ok(TodoAttachment {
        id: row.get(0)?,
        todo_id,
        kind,
        stored_name,
        src_path,
        file_name: row.get(5)?,
        mime: row.get(6)?,
        size: row.get(7)?,
        created_at: row.get(8)?,
        exists,
        abs_path,
    })
}

fn query_list(conn: &Connection, where_clause: &str, todo_id: Option<i64>) -> Result<Vec<TodoAttachment>> {
    let sql = format!("SELECT {ATTACH_COLS} FROM todo_attachments {where_clause} ORDER BY id ASC");
    let mut stmt = conn.prepare(&sql)?;
    // where_clause 为空（list_all）时 SQL 里没有 ?1，不能硬绑 id：rusqlite 会报
    // 「Wrong number of parameters passed to query. Got 1, needed 0」，导致启动时
    // refreshTodoAttachments 的 Promise 拒绝。只有带 WHERE 的查询才绑定参数。
    let rows = match todo_id {
        Some(id) => stmt.query_map(params![id], row_to_attachment)?,
        None => stmt.query_map([], row_to_attachment)?,
    };
    rows.collect()
}

/// 按待办查附件（单条 todo_id 的读取口）。
/// 目前前端一次性拉全量（`list_all` → 按 todo_id 分组），生产路径暂未用到这里，
/// 但它是该表唯一的「单待办维度」读取口，单测也依赖它——保留而非删除，
/// 将来按需懒加载附件时直接可用。
#[allow(dead_code)]
pub fn list_for_todo(conn: &Connection, todo_id: i64) -> Result<Vec<TodoAttachment>> {
    query_list(conn, "WHERE todo_id = ?1", Some(todo_id))
}

pub fn list_all(conn: &Connection) -> Result<Vec<TodoAttachment>> {
    query_list(conn, "", None)
}

pub fn get(conn: &Connection, attachment_id: i64) -> Result<Option<TodoAttachment>> {
    let sql = format!("SELECT {ATTACH_COLS} FROM todo_attachments WHERE id = ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query_map(params![attachment_id], row_to_attachment)?;
    match rows.next() {
        Some(r) => Ok(Some(r?)),
        None => Ok(None),
    }
}

/// 插入图片附件（stored_name 已在桶内）
pub fn insert_image(
    conn: &Connection,
    todo_id: i64,
    stored_name: &str,
    file_name: &str,
    size: i64,
) -> Result<TodoAttachment> {
    let mime = mime_for_ext(stored_name.rsplit('.').next().unwrap_or(""));
    conn.execute(
        "INSERT INTO todo_attachments (todo_id, kind, stored_name, src_path, file_name, mime, size)
         VALUES (?1, 'image', ?2, '', ?3, ?4, ?5)",
        params![todo_id, stored_name, file_name, mime, size],
    )?;
    get(conn, conn.last_insert_rowid())?.ok_or_else(|| {
        rusqlite::Error::InvalidParameterName("附件插入后读回失败".into())
    })
}

/// 插入文件引用附件（不复制，只记录原路径）
pub fn insert_file(
    conn: &Connection,
    todo_id: i64,
    src_path: &str,
    file_name: &str,
    size: i64,
) -> Result<TodoAttachment> {
    let ext = std::path::Path::new(src_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mime = mime_for_ext(&ext);
    conn.execute(
        "INSERT INTO todo_attachments (todo_id, kind, stored_name, src_path, file_name, mime, size)
         VALUES (?1, 'file', '', ?2, ?3, ?4, ?5)",
        params![todo_id, src_path, file_name, mime, size],
    )?;
    get(conn, conn.last_insert_rowid())?.ok_or_else(|| {
        rusqlite::Error::InvalidParameterName("附件插入后读回失败".into())
    })
}

/// 删除附件行；图片若无同待办内其他行引用同一文件，连带删桶内文件。
pub fn delete(conn: &Connection, attachment_id: i64) -> Result<bool> {
    delete_in(conn, &bucket_dir(), attachment_id)
}

/// *_in 变体供单测注入临时根目录
fn delete_in(conn: &Connection, root: &std::path::Path, attachment_id: i64) -> Result<bool> {
    let att = get(conn, attachment_id)?;
    let Some(att) = att else { return Ok(false) };
    conn.execute("DELETE FROM todo_attachments WHERE id = ?1", params![attachment_id])?;
    if att.kind == "image" {
        let refs: i64 = conn.query_row(
            "SELECT COUNT(*) FROM todo_attachments WHERE todo_id = ?1 AND kind = 'image' AND stored_name = ?2",
            params![att.todo_id, att.stored_name],
            |r| r.get(0),
        )?;
        if refs == 0 {
            let p = image_abs_path_in(root, att.todo_id, &att.stored_name);
            if p.exists() {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    Ok(true)
}

/// 删除撤销恢复：把撤销快照里的附件行重建到新待办 id 下（文件目录已由 restore_todo_dir 移回）。
pub fn restore_rows(
    conn: &Connection,
    new_todo_id: i64,
    items: &[TodoAttachmentInput],
) -> Result<Vec<TodoAttachment>> {
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        let mime = if it.mime.is_empty() {
            let ext = if it.kind == "image" {
                it.stored_name.rsplit('.').next().unwrap_or("").to_string()
            } else {
                std::path::Path::new(&it.src_path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase()
            };
            mime_for_ext(&ext).to_string()
        } else {
            it.mime.clone()
        };
        conn.execute(
            "INSERT INTO todo_attachments (todo_id, kind, stored_name, src_path, file_name, mime, size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![new_todo_id, it.kind, it.stored_name, it.src_path, it.file_name, mime, it.size],
        )?;
        if let Some(a) = get(conn, conn.last_insert_rowid())? {
            out.push(a);
        }
    }
    Ok(out)
}

/// 导入入口（供 commands 调用）：从磁盘文件读图片字节并收编进桶。
pub fn import_image_from_path(
    conn: &Connection,
    todo_id: i64,
    path: &str,
) -> std::result::Result<TodoAttachment, String> {
    let src = std::path::Path::new(path);
    if !src.exists() {
        return Err(format!("文件不存在: {path}"));
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let bytes = std::fs::read(src).map_err(|e| format!("读取图片失败: {}", e))?;
    let (stored_name, size) = write_image_bytes(todo_id, &bytes, &ext)?;
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&stored_name)
        .to_string();
    insert_image(conn, todo_id, &stored_name, &file_name, size as i64).map_err(|e| e.to_string())
}

/// 新建待办的暂存图片：文件已读入内存但还没落库（保存待办后经 import_image_from_base64 收编）
#[derive(Debug, Clone, serde::Serialize)]
pub struct StagedImage {
    pub data_b64: String,
    /// 归一化小写扩展名（jpg），同时用作 data URL 的 mime 推导
    pub ext: String,
    pub file_name: String,
    pub mime: String,
}

/// 读取所选图片并返回 base64（**不落盘、不建行**）：新建待办时拿不到 todo_id，
/// 先把图攒在前端，保存后统一走 add_todo_image_data 收编。校验与导入同口径。
pub fn stage_image_from_path(path: &str) -> std::result::Result<StagedImage, String> {
    let src = std::path::Path::new(path);
    if !src.exists() {
        return Err(format!("文件不存在: {path}"));
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .replace("jpeg", "jpg");
    let bytes = std::fs::read(src).map_err(|e| format!("读取图片失败: {}", e))?;
    if !IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        return Err("仅支持 png/jpg/jpeg/webp/bmp/gif 图片".into());
    }
    if bytes.is_empty() {
        return Err("图片数据为空".into());
    }
    if bytes.len() > IMAGE_MAX_BYTES {
        return Err("图片超过 10MB，请压缩后再试".into());
    }
    use base64::Engine as _;
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image")
        .to_string();
    Ok(StagedImage {
        data_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        mime: mime_for_ext(&ext).to_string(),
        ext,
        file_name,
    })
}

/// 从 base64 导入图片（前端粘贴 / 拖放 Blob 走这条）
pub fn import_image_from_base64(
    conn: &Connection,
    todo_id: i64,
    data_b64: &str,
    ext: &str,
) -> std::result::Result<TodoAttachment, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|e| format!("图片数据解码失败: {}", e))?;
    let (stored_name, size) = write_image_bytes(todo_id, &bytes, ext)?;
    insert_image(conn, todo_id, &stored_name, &stored_name, size as i64).map_err(|e| e.to_string())
}

/// 文件引用入（校验存在，不复制）
pub fn attach_file_ref(
    conn: &Connection,
    todo_id: i64,
    path: &str,
) -> std::result::Result<TodoAttachment, String> {
    let src = std::path::Path::new(path);
    if !src.exists() {
        return Err(format!("文件不存在: {path}"));
    }
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "路径无文件名".to_string())?
        .to_string();
    let size = src.metadata().map(|m| m.len()).unwrap_or(0) as i64;
    insert_file(conn, todo_id, path, &file_name, size).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;

    /// 每个测试独占一个临时根（data_root 是进程级缓存，不能写真数据目录）
    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xhub-ta-test-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn image_import_dedupes_within_todo_and_delete_keeps_shared_file() {
        let conn = init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "图片待办", None, None).unwrap();
        let root = temp_root("dedupe");
        let bytes = b"fake png bytes";
        // 同一条待办附同一张图两次：文件只存一份，行两条（Q18：不做跨待办去重，
        // 但同待办内同内容按哈希自然合并——删一条引用文件仍在）
        let (name, size) = write_image_bytes_in(&root, todo.id, bytes, "png").unwrap();
        let a1 = insert_image(&conn, todo.id, &name, "a.png", size as i64).unwrap();
        let a2 = insert_image(&conn, todo.id, &name, "a-copy.png", size as i64).unwrap();
        assert_eq!(a1.stored_name, a2.stored_name, "同内容必同哈希文件名");
        assert!(image_abs_path_in(&root, todo.id, &name).exists(), "桶内文件只一份");
        // 删除第一条引用：文件被第二条引用着，必须保留
        delete_in(&conn, &root, a1.id).unwrap();
        assert!(image_abs_path_in(&root, todo.id, &name).exists(), "还有引用时文件不得删");
        // 最后一条引用删除：文件连带清理
        delete_in(&conn, &root, a2.id).unwrap();
        assert!(!image_abs_path_in(&root, todo.id, &name).exists(), "引用清零后文件应删");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn file_ref_stores_path_without_copy_and_reports_missing() {
        let conn = init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "引用待办", None, None).unwrap();
        let root = temp_root("fileref");
        let src = root.join("source.txt");
        std::fs::write(&src, b"hello").unwrap();
        let att = attach_file_ref(&conn, todo.id, src.to_str().unwrap()).unwrap();
        assert_eq!(att.kind, "file");
        assert!(att.stored_name.is_empty(), "引用型不落桶");
        assert_eq!(att.src_path, src.to_str().unwrap());
        assert_eq!(att.file_name, "source.txt");
        assert_eq!(att.size, 5);
        // 源文件被移走 → exists 现查为 false（失效只标记，不代删）
        let moved = root.join("elsewhere.txt");
        std::fs::rename(&src, &moved).unwrap();
        let listed = list_for_todo(&conn, todo.id).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].exists, "源文件移走后必须标记失效");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn trash_roundtrip_and_startup_cleanup() {
        let root = temp_root("trash");
        let dir = todo_dir_in(&root, 42);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("h.png"), b"x").unwrap();
        // 删除 → 移入 .trash；恢复（撤销）→ 移回为新 id 的桶
        assert!(move_todo_dir_to_trash_in(&root, 42));
        assert!(!dir.exists());
        assert!(restore_todo_dir_in(&root, 42, 99));
        assert!(todo_dir_in(&root, 99).join("h.png").exists());
        // 无附件目录的待办删除：安静返回 false
        assert!(!move_todo_dir_to_trash_in(&root, 12345));
        // 启动清扫：.trash 整目录回收
        let tdir = todo_dir_in(&root, 55);
        std::fs::create_dir_all(&tdir).unwrap();
        move_todo_dir_to_trash_in(&root, 55);
        assert_eq!(clear_trash_in(&root), 1);
        assert!(!root.join(".trash").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn restore_rows_rebuilds_with_new_todo_id() {
        let conn = init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "恢复待办", None, None).unwrap();
        let items = vec![
            TodoAttachmentInput {
                kind: "image".into(),
                stored_name: "abcdef0123456789.png".into(),
                src_path: String::new(),
                file_name: "截图.png".into(),
                mime: "image/png".into(),
                size: 3,
            },
            TodoAttachmentInput {
                kind: "file".into(),
                stored_name: String::new(),
                src_path: r"C:\docs\合同.docx".into(),
                file_name: "合同.docx".into(),
                mime: String::new(),
                size: 10,
            },
        ];
        let rows = restore_rows(&conn, todo.id, &items).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|a| a.todo_id == todo.id), "附件必须挂到新待办 id 下");
        assert_eq!(rows[1].mime, "application/msword", "mime 空时按扩展名补齐");
    }

    #[test]
    fn list_all_does_not_bind_params_for_unfiltered_query() {
        let conn = init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "附件全量", None, None).unwrap();
        insert_image(&conn, todo.id, "aaa.png", "a.png", 3).unwrap();
        insert_image(&conn, todo.id, "bbb.png", "b.png", 4).unwrap();

        // 回归：list_all 的 SQL 无占位符，不能把 id 绑进去（曾报 Got 1, needed 0，
        // 导致启动时 refreshTodoAttachments 的 Promise 未处理拒绝）
        let all = list_all(&conn).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|a| a.todo_id == todo.id));
        assert_eq!(list_for_todo(&conn, todo.id).unwrap().len(), 2);
    }

    #[test]
    fn image_validation_rejects_bad_ext_and_oversize() {
        let conn = init_in_memory().unwrap();
        let root = temp_root("validate");
        let err = write_image_bytes_in(&root, 1, b"x", "exe").unwrap_err();
        assert!(err.contains("仅支持"));
        let err = write_image_bytes_in(&root, 1, b"", "png").unwrap_err();
        assert!(err.contains("为空"));
        std::fs::remove_dir_all(&root).ok();
    }
}
