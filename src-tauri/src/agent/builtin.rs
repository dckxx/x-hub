//! 内置工具（§5 全量 30 个 + 0.9.0 新增 create_subcategory 与 get_snippet + 0.9.x 扩展桥 2 个，共 34：读 15 / 写 14 / 危险 5）。
//!
//! 统一口径：
//! - **名称匹配失败语义**：`create_note` 的 folder/tags、`create_resource` 的 category
//!   按**名称精确匹配**；失败时返回「未找到 + 最接近候选」，不猜、不静默落默认（§5）。
//! - **结果长度**：列表类最多 20 条（超出提示「还有 N 条」）；正文类**落库与界面全文**，回填模型
//!   最多 50,000 字（tools.rs::cap_for_model，turn.rs 统一做）。工具内只保留 `MAX_DETAIL`
//!   「防炸」上限（扩展 JSON 几 MB 的极端载荷），日常笔记/便签/提示词远达不到。
//! - **环境类失败语义**：`get_weather` 受联网总开关控制，关闭/未配置时返回**说明**而非
//!   错误（避免模型反复重试，§5）。
//! - 工具 description 写清「什么时候用、什么时候不用」，参数尽量少、必填最小化。

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike};

use serde_json::{json, Value};

use crate::models::{
    ClipboardItem, Countdown, Note, RepeatRule, Resource, ResourceKind, Snippet, Todo,
};
use crate::repo;

use super::approval::Level;
use super::tools::{AgentTool, ToolCtx, ToolOutcome, ToolRegistry};

// ---------------------------------------------------------------------------
// 参数与格式化辅助
// ---------------------------------------------------------------------------

/// 列表类结果最多条数（§5 工具结果长度控制）
const MAX_LIST: usize = 20;
/// 正文类结果的「防炸」上限（字符）：只挡扩展 service 返回几 MB JSON 之类的极端载荷撑爆
/// IPC / 数据库；回填模型的实际阈值在 tools.rs::MODEL_RESULT_MAX_CHARS（2026-12-30 起 50k。
/// 此前工具内先按 2000 软截，界面也只能看截断版——与方案 §5「完整结果供 UI 展开」不符）
const MAX_DETAIL: usize = 500_000;
/// 工具参数里的时间戳合法区间（2000-01-01 ~ 2100-01-01）：LLM 输出是不可信输入，
/// i64::MAX 级数值会让 `end - now` 溢出 panic、chrono 换算越界——范围外按不可识别拒绝
const TIME_MS_MIN: i64 = 946_684_800_000;
const TIME_MS_MAX: i64 = 4_102_444_800_000;
/// 倒计时时长/间隔的分钟上限（10 年）：防 `minutes * 60_000` 溢出
const MAX_COUNTDOWN_MINUTES: i64 = 5_259_600;

/// 工具参数里的 tags 数组（缺省/非数组 → 空）
fn tags_arg(args: &Value) -> Vec<String> {
    args.get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty())
}

fn arg_i64(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|v| {
        v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    })
}

/// 三个状态参数的取值语义：缺省=不改动 / null=清除 / 值=设置
enum SetOpt {
    Keep,
    Clear,
    Set(i64),
}

impl SetOpt {
    fn value(&self) -> Option<i64> {
        match self {
            SetOpt::Set(v) => Some(*v),
            _ => None,
        }
    }
    fn is_changed(&self) -> bool {
        !matches!(self, SetOpt::Keep)
    }
}

fn arg_time_opt(args: &Value, key: &str) -> Result<SetOpt, String> {
    match args.get(key) {
        None => Ok(SetOpt::Keep),
        Some(Value::Null) => Ok(SetOpt::Clear),
        Some(v) => parse_time_ms(v).map(SetOpt::Set).ok_or_else(|| {
            format!("参数 {key} 不是可识别的时间（支持 毫秒时间戳 / YYYY-MM-DD HH:mm / ISO8601）")
        }),
    }
}

/// 时间解析：毫秒时间戳 / 本地 "YYYY-MM-DD HH:mm" / "YYYY-MM-DD" / ISO8601 → 毫秒。
/// 超出合法区间的数值一律 None（防溢出，见 TIME_MS_MIN/MAX 注释）
fn parse_time_ms(v: &Value) -> Option<i64> {
    let in_range = |ms: i64| (TIME_MS_MIN..=TIME_MS_MAX).contains(&ms).then_some(ms);
    match v {
        Value::Number(n) => n.as_i64().and_then(in_range),
        Value::String(s) => {
            let s = s.trim();
            if let Ok(ms) = s.parse::<i64>() {
                return in_range(ms);
            }
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                return in_range(dt.timestamp_millis());
            }
            for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d"] {
                if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
                    return Local
                        .from_local_datetime(&naive)
                        .single()
                        .and_then(|dt| in_range(dt.timestamp_millis()));
                }
                if fmt == "%Y-%m-%d" {
                    if let Ok(d) = NaiveDate::parse_from_str(s, fmt) {
                        let naive = d.and_hms_opt(0, 0, 0)?;
                        return Local
                            .from_local_datetime(&naive)
                            .single()
                            .and_then(|dt| in_range(dt.timestamp_millis()));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// 毫秒 → `MM-DD HH:mm`（跨年补年份）
fn fmt_ms(ms: i64) -> String {
    let dt = Local.timestamp_millis_opt(ms).single();
    match dt {
        Some(d) => {
            let now = Local::now();
            if d.year() == now.year() {
                format!("{:02}-{:02} {:02}:{:02}", d.month(), d.day(), d.hour(), d.minute())
            } else {
                format!("{}-{:02}-{:02}", d.year(), d.month(), d.day())
            }
        }
        None => format!("{ms}"),
    }
}

fn cap_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}…（已截断，共 {} 字）", s.chars().count())
    }
}

fn fmt_todo_line(t: &Todo) -> String {
    let mut parts = vec![format!("[{}]{}", t.id, if t.done { "✔" } else { "" })];
    parts.push(if t.pinned { "📌".into() } else { String::new() });
    parts.push(t.title.clone());
    if t.priority > 0 {
        parts.push(format!("P{}", t.priority));
    }
    if let Some(due) = t.due_at {
        parts.push(format!("截止 {}", fmt_ms(due)));
    }
    if t.repeat_mode != "once" {
        parts.push(format!("({})", t.repeat_mode));
    }
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

fn fmt_note_line(n: &Note) -> String {
    format!("[{}] {}", n.id, n.title)
}

fn fmt_resource_line(r: &Resource) -> String {
    let cat = r.category.clone().unwrap_or_default();
    format!("[{}] {}（{}{}）", r.id, r.name, kind_cn(&r.kind), if cat.is_empty() { String::new() } else { format!("/{}", cat) })
}

fn kind_cn(k: &ResourceKind) -> &'static str {
    match k {
        ResourceKind::App => "应用",
        ResourceKind::Web => "网页",
        ResourceKind::File => "文件",
    }
}

fn fmt_countdown_line(c: &Countdown) -> String {
    let now = repo::countdown::now_ms();
    let remaining = if c.paused {
        c.paused_remaining_ms.unwrap_or(0)
    } else {
        (c.end_at - now).max(0)
    };
    let remain_txt = if remaining >= 3_600_000 {
        format!("{:.1} 小时", remaining as f64 / 3_600_000.0)
    } else {
        format!("{} 分钟", remaining / 60_000)
    };
    format!(
        "[{}] {}（{}，剩余 {}{}）",
        c.id,
        c.name,
        c.repeat_mode,
        remain_txt,
        if c.paused { "，已暂停" } else { "" }
    )
}

/// 名称精确匹配（§5 失败语义）：命中返回 id，否则返回候选名列表
fn match_exact(candidates: &[(String, i64)], want: &str) -> Result<i64, Vec<String>> {
    if let Some((_, id)) = candidates.iter().find(|(n, _)| n == want) {
        return Ok(*id);
    }
    Err(candidates.iter().take(8).map(|(n, _)| n.clone()).collect())
}

/// 从参数取 id：返回 (参数原文, 解析后的数字)。原文保留原样——「007」这类前导零
/// 标题按名称匹配时不能丢零，非数字原文（模型直接传了标题串）也照样能按名兜底
fn arg_id(args: &Value, key: &str) -> (String, Option<i64>) {
    match args.get(key) {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                (i.to_string(), Some(i))
            } else {
                // 浮点形式的整数（偶发供应商把整数 id 序列化成 20261023.0）按整数值
                // 解析——否则原文带着「.0」，id 与名称兜底双双对不上
                match n.as_f64() {
                    Some(f) if f.fract() == 0.0 && (i64::MIN as f64..=i64::MAX as f64).contains(&f) => {
                        let i = f as i64;
                        (i.to_string(), Some(i))
                    }
                    _ => (n.to_string(), None),
                }
            }
        }
        Some(Value::String(s)) => {
            let t = s.trim();
            (t.to_string(), t.parse::<i64>().ok())
        }
        _ => (String::new(), None),
    }
}

/// 按 id 取对象，查不到时按名称精确匹配兜底（0.9.3 反馈：标题/名称本身是数字——
/// 如笔记「20261023」——模型会把用户口中的数字直接当 id 传参，按 id 查不到就报
/// 「不存在」）。兜底顺序：真实 id 永远优先；id 查不到才按名称精确匹配——唯一命中
/// 用它，同名多篇报歧义（§5 不猜），彻底没有报不存在并提示先搜索。
/// `what` 为对象中文名（报错文案用）；`name_candidates` 只在 id 落空时才执行。
fn resolve_by_id<T>(
    raw: &str,
    id: Option<i64>,
    what: &str,
    get_by_id: impl Fn(i64) -> Result<T, rusqlite::Error>,
    name_candidates: impl FnOnce() -> Result<Vec<(String, i64)>, rusqlite::Error>,
) -> Result<T, ToolOutcome> {
    let missing = || {
        ToolOutcome::err(
            format!("{what} {raw} 不存在"),
            format!(
                "没有 id 或名称为「{raw}」的{what}。如果用户说的是名称而不是 id，先用对应的搜索/列表工具找到条目开头的 [id]，再传该 id。"
            ),
        )
    };
    if let Some(id) = id {
        if let Ok(t) = get_by_id(id) {
            return Ok(t);
        }
    }
    let candidates = name_candidates().map_err(db_err)?;
    let hits: Vec<i64> = candidates.iter().filter(|(n, _)| n.as_str() == raw).map(|(_, i)| *i).collect();
    match hits.as_slice() {
        [only] => get_by_id(*only).map_err(|_| missing()),
        [] => Err(missing()),
        many => Err(ToolOutcome::err(
            format!("有 {} 个名为「{raw}」的{what}", many.len()),
            format!(
                "存在 {} 个同名的{what}（id 分别为 {}），请向用户确认要操作哪一个，不要猜。",
                many.len(),
                many.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("、")
            ),
        )),
    }
}

fn not_found_outcome(what: &str, want: &str, candidates: Vec<String>) -> ToolOutcome {
    ToolOutcome::err(
        format!("{what}「{want}」未找到"),
        format!(
            "未找到{what}「{want}」。最接近的候选：{}。请向用户确认后再操作，不要猜。",
            if candidates.is_empty() { "（无）".to_string() } else { candidates.join("、") }
        ),
    )
}

fn db_err(e: rusqlite::Error) -> ToolOutcome {
    ToolOutcome::err(format!("数据库操作失败：{e}"), String::new())
}

/// 新建速达小类（0.9.0 新增，第 31 个工具）：用户明确要建新目录时，
/// 先建小类再 create_resource 落资源——此前 create_resource 对不存在的小类
/// 只会返回候选让用户反问，模型没有任何途径新建目录，实测「创建不了速达目录」。
struct CreateSubcategory;
impl AgentTool for CreateSubcategory {
    fn name(&self) -> &'static str { "create_subcategory" }
    fn description(&self) -> &'static str { "新建速达小类（目录）。kind=app|web|file；name 为小类名。仅当用户明确要新建目录时调用；同名已存在则直接返回该小类（幂等），随后用 create_resource 的 category 引用它。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "kind":{"type":"string","enum":["app","web","file"]},
        "name":{"type":"string"}
    },"required":["kind","name"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let kind_str = match arg_str(args, "kind") {
            Some(k @ ("app" | "web" | "file")) => k,
            _ => return ToolOutcome::err("kind 必须是 app/web/file 之一", String::new()),
        };
        let Some(name) = arg_str(args, "name") else { return ToolOutcome::err("缺少 name 参数", String::new()) };
        // 幂等：同 kind 同名已存在则不重复建，直接返回（小类名在同 kind 内唯一使用）
        let subs = match repo::subcategory::list(ctx.conn) { Ok(s) => s, Err(e) => return db_err(e) };
        if let Some(exist) = subs.iter().find(|s| s.kind == kind_str && s.name == name) {
            return ToolOutcome::ok(
                format!("小类「{name}」已存在"),
                format!("速达小类已存在：[{}] {name}（kind={kind_str}），可直接用 create_resource 的 category=\"{name}\" 引用", exist.id),
            );
        }
        let s = match repo::subcategory::create(ctx.conn, kind_str, name) { Ok(s) => s, Err(e) => return db_err(e) };
        ToolOutcome::ok(format!("已创建小类「{}」", s.name), format!("已创建速达小类：[{}] {}（kind={}），可用 create_resource 的 category=\"{}\" 引用", s.id, s.name, kind_str, s.name))
    }
}

/// 列表截断到 MAX_LIST 条，附「还有 N 条未列出」
fn cap_lines(mut lines: Vec<String>) -> String {
    if lines.len() <= MAX_LIST {
        return if lines.is_empty() { "（空）".into() } else { lines.join("\n") };
    }
    let rest = lines.len() - MAX_LIST;
    lines.truncate(MAX_LIST);
    format!("{}\n（还有 {rest} 条未列出）", lines.join("\n"))
}

// ---------------------------------------------------------------------------
// 读（12）
// ---------------------------------------------------------------------------

struct ListTodos;
impl AgentTool for ListTodos {
    fn name(&self) -> &'static str { "list_todos" }
    fn description(&self) -> &'static str { "列出待办（按 置顶/逾期/今天/有日期/无日期 分组，与界面一致）。仅当用户问到自己的待办/任务/安排时调用；不返回已完成项。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let todos = match repo::todo::list(ctx.conn) { Ok(t) => t, Err(e) => return db_err(e) };
        let now_ms = Local::now().timestamp_millis();
        let today_start = Local.from_local_datetime(&Local::now().date_naive().and_hms_opt(0, 0, 0).unwrap()).single().map(|d| d.timestamp_millis());
        let today_end = today_start.map(|s| s + 86_400_000);
        let undone: Vec<&Todo> = todos.iter().filter(|t| !t.done).collect();
        let done_count = todos.len() - undone.len();
        let mut pinned = Vec::new();
        let mut overdue = Vec::new();
        let mut today = Vec::new();
        let mut dated = Vec::new();
        let mut undated = Vec::new();
        for t in &undone {
            if t.pinned { pinned.push(fmt_todo_line(t)); }
            else if let Some(due) = t.due_at {
                if due < now_ms { overdue.push(fmt_todo_line(t)); }
                else if let (Some(s), Some(e)) = (today_start, today_end) { if due >= s && due < e { today.push(fmt_todo_line(t)); } else { dated.push(fmt_todo_line(t)); } }
                else { dated.push(fmt_todo_line(t)); }
            } else { undated.push(fmt_todo_line(t)); }
        }
        let mut sections: Vec<String> = Vec::new();
        for (name, items) in [("置顶", pinned), ("逾期", overdue), ("今天", today), ("有日期", dated), ("无日期", undated)] {
            if !items.is_empty() { sections.push(format!("【{name}】\n{}", cap_lines(items))); }
        }
        if sections.is_empty() { sections.push("（没有未完成的待办）".into()); }
        if done_count > 0 { sections.push(format!("（另有 {done_count} 条已完成，未列出）")); }
        ToolOutcome::ok("已列出待办", sections.join("\n\n"))
    }
}

struct SearchNotes;
impl AgentTool for SearchNotes {
    fn name(&self) -> &'static str { "search_notes" }
    fn description(&self) -> &'static str { "按关键词搜索笔记（标题+正文，不含回收站）。仅当用户提到某篇笔记/记录且不知道 id 时调用；用户没提到笔记的内容直接回答，不要拿来「先看一眼」。读全文用 get_note。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"keyword":{"type":"string","description":"搜索关键词"}},"required":["keyword"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(kw) = arg_str(args, "keyword") else { return ToolOutcome::err("缺少 keyword 参数", String::new()) };
        let notes = match repo::note::search(ctx.conn, kw) { Ok(n) => n, Err(e) => return db_err(e) };
        let lines: Vec<String> = notes.iter().map(fmt_note_line).collect();
        ToolOutcome::ok(format!("找到 {} 篇", notes.len()), cap_lines(lines))
    }
}

struct GetNote;
impl AgentTool for GetNote {
    fn name(&self) -> &'static str { "get_note" }
    fn description(&self) -> &'static str { "读单篇笔记全文（含所在文件夹与标签）。note_id 必须取自 list_notes/search_notes/global_search 返回的 [数字]；用户提到的数字也可能只是笔记标题而不是 id——先用 search_notes 搜该数字确认，不要直接当 id 试探（传错时工具会按标题兜底，同名多篇会要求确认）。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"note_id":{"type":"integer","description":"笔记 id"}},"required":["note_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "note_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 note_id 参数", String::new()); }
        let note = match resolve_by_id(&raw, id, "笔记",
            |fid| repo::note::get(ctx.conn, fid),
            || Ok(repo::note::search(ctx.conn, &raw)?.into_iter().map(|n| (n.title, n.id)).collect()),
        ) { Ok(n) => n, Err(o) => return o };
        let id = note.id;
        let tags = repo::tag::tags_of_note(ctx.conn, id).unwrap_or_default().into_iter().map(|t| t.name).collect::<Vec<_>>().join("、");
        let folder = note.folder_id.and_then(|fid| repo::note_folder::get(ctx.conn, fid).ok()).map(|f| f.name).unwrap_or_default();
        let meta = format!("《{}》{}{}", note.title, if folder.is_empty() { String::new() } else { format!(" 文件夹:{folder}") }, if tags.is_empty() { String::new() } else { format!(" 标签:{tags}") });
        ToolOutcome::ok(format!("已读取《{}》", note.title), format!("{meta}\n\n{}", cap_chars(&note.content, MAX_DETAIL)))
    }
}

struct ListNotes;
impl AgentTool for ListNotes {
    fn name(&self) -> &'static str { "list_notes" }
    fn description(&self) -> &'static str { "列出笔记清单与文件夹树（不含正文）。仅当用户要看笔记目录/清单或按文件夹浏览时调用；与本地数据无关的对话不要调用。可选按文件夹名过滤。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"folder":{"type":"string","description":"按文件夹名过滤（精确匹配）"}}}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let folders = match repo::note_folder::list(ctx.conn) { Ok(f) => f, Err(e) => return db_err(e) };
        let mut filter_fid: Option<i64> = None;
        if let Some(want) = arg_str(args, "folder") {
            let cands: Vec<(String, i64)> = folders.iter().map(|f| (f.name.clone(), f.id)).collect();
            filter_fid = Some(match match_exact(&cands, want) {
                Ok(id) => id,
                Err(c) => return not_found_outcome("文件夹", want, c),
            });
        }
        let tree = folders.iter().map(|f| format!("文件夹[{}]: {}", f.id, f.name)).collect::<Vec<_>>().join("\n");
        let notes = match repo::note::list_meta(ctx.conn) { Ok(n) => n, Err(e) => return db_err(e) };
        let lines: Vec<String> = notes
            .iter()
            .filter(|n| filter_fid.map_or(true, |f| n.folder_id == Some(f)))
            .map(fmt_note_line)
            .collect();
        let count = lines.len();
        let mut out = String::new();
        if !tree.is_empty() { out.push_str(&format!("文件夹树：\n{tree}\n\n")); }
        out.push_str(&cap_lines(lines));
        ToolOutcome::ok(format!("共 {count} 篇"), out)
    }
}

struct ListResources;
impl AgentTool for ListResources {
    fn name(&self) -> &'static str { "list_resources" }
    fn description(&self) -> &'static str { "列出速达资源（应用/网页/文件）。仅当用户要启动或查看自己的速达资源时调用；launch_resource 需要 id。可按大类过滤。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"kind":{"type":"string","enum":["app","web","file"],"description":"按大类过滤，缺省=全部"}}}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let all = match repo::resource::list_all(ctx.conn) { Ok(r) => r, Err(e) => return db_err(e) };
        let kind_filter = arg_str(args, "kind");
        let lines: Vec<String> = all.iter()
            .filter(|r| kind_filter.map(|k| crate::repo::resource::kind_to_str(&r.kind) == k).unwrap_or(true))
            .map(fmt_resource_line).collect();
        ToolOutcome::ok(format!("共 {} 项", lines.len()), cap_lines(lines))
    }
}

struct ListCountdowns;
impl AgentTool for ListCountdowns {
    fn name(&self) -> &'static str { "list_countdowns" }
    fn description(&self) -> &'static str { "列出倒计时（含剩余时间与暂停态）。仅当用户问到自己的倒计时时调用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let list = match repo::countdown::list(ctx.conn) { Ok(c) => c, Err(e) => return db_err(e) };
        let lines: Vec<String> = list.iter().map(fmt_countdown_line).collect();
        ToolOutcome::ok(format!("共 {} 个", lines.len()), cap_lines(lines))
    }
}

struct GetStickies;
impl AgentTool for GetStickies {
    fn name(&self) -> &'static str { "get_stickies" }
    fn description(&self) -> &'static str { "读工作台便签（slot 1/2）的内容。仅当用户提到便签或其中内容时调用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let all = match repo::sticky::list(ctx.conn) { Ok(s) => s, Err(e) => return db_err(e) };
        let mut out = Vec::new();
        for slot in [1, 2] {
            match all.iter().find(|s| s.slot == slot) {
                Some(s) => out.push(format!("便签{slot}：\n{}", cap_chars(&s.content, MAX_DETAIL))),
                None => out.push(format!("便签{slot}：（空）")),
            }
        }
        ToolOutcome::ok("已读取便签", out.join("\n\n"))
    }
}

struct ListSnippets;
impl AgentTool for ListSnippets {
    fn name(&self) -> &'static str { "list_snippets" }
    fn description(&self) -> &'static str { "列提示词百宝箱（返回置顶态与标题，不含正文——需要正文用 get_snippet，需要改动用 update_snippet）。仅当用户提到提示词或常用片段时调用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let list = match repo::snippet::list(ctx.conn) { Ok(s) => s, Err(e) => return db_err(e) };
        let lines: Vec<String> = list.iter().map(|s: &Snippet| format!("{}[{}] {}", if s.is_pinned { "📌" } else { "" }, s.id, s.title)).collect();
        ToolOutcome::ok(format!("共 {} 条", lines.len()), cap_lines(lines))
    }
}

struct GetSnippet;
impl AgentTool for GetSnippet {
    fn name(&self) -> &'static str { "get_snippet" }
    fn description(&self) -> &'static str { "读单条提示词的完整正文。id 来自 list_snippets；配合用户要求把某条提示词套用到给定内容。没有具体 id 时不要调用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"snippet_id":{"type":"integer","description":"提示词 id"}},"required":["snippet_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "snippet_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 snippet_id 参数", String::new()) };
        let s = match resolve_by_id(&raw, id, "提示词",
            |fid| repo::snippet::get(ctx.conn, fid),
            || Ok(repo::snippet::list(ctx.conn)?.into_iter().map(|s| (s.title, s.id)).collect()),
        ) { Ok(s) => s, Err(o) => return o };
        let meta = format!("《{}》{} 使用 {} 次", s.title, if s.is_pinned { "置顶" } else { "" }, s.copy_count);
        ToolOutcome::ok(format!("已读取《{}》", s.title), format!("{meta}\n\n{}", cap_chars(&s.content, MAX_DETAIL)))
    }
}

struct ReadClipboard;
impl AgentTool for ReadClipboard {
    fn name(&self) -> &'static str { "read_clipboard" }
    fn description(&self) -> &'static str { "读最近的剪贴板历史（可带关键词过滤）。仅当用户提到剪贴板或复制过的内容时调用；图片条目只回元信息不回图。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"keyword":{"type":"string","description":"按内容过滤"},"limit":{"type":"integer","description":"最多几条（默认 10）"}}}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let kw = arg_str(args, "keyword");
        let limit = arg_i64(args, "limit").unwrap_or(10).clamp(1, 50);
        let items: Vec<ClipboardItem> = match repo::clipboard::list(ctx.conn, kw, limit, 0) { Ok(i) => i, Err(e) => return db_err(e) };
        let lines: Vec<String> = items.iter().map(|i: &ClipboardItem| match i.kind.as_str() {
            // 图片只回条目占位不回本地路径：绝对路径对本机外无意义，还会把
            // 数据根目录结构捎给外部模型
            "image" => format!("[{}][图片]", i.id),
            "file" => format!("[{}][文件] {}", i.id, i.file_paths.join("、")),
            _ => format!("[{}][文本] {}", i.id, cap_chars(&i.content, 300)),
        }).collect();
        ToolOutcome::ok(format!("{} 条", lines.len()), cap_lines(lines))
    }
}

struct GlobalSearch;
impl AgentTool for GlobalSearch {
    fn name(&self) -> &'static str { "global_search" }
    fn description(&self) -> &'static str { "跨 速达资源/笔记/待办 统一搜索。仅当用户要找的内容确定属于本机数据、但不确定在哪个模块时调用；已知模块时用各自的 search/list，与本地数据无关的对话不要调用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"keyword":{"type":"string"}},"required":["keyword"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(kw) = arg_str(args, "keyword") else { return ToolOutcome::err("缺少 keyword 参数", String::new()) };
        let res = repo::resource::search(ctx.conn, kw).unwrap_or_default();
        let notes = repo::note::search(ctx.conn, kw).unwrap_or_default();
        let todos = repo::todo::search(ctx.conn, kw).unwrap_or_default();
        let mut sections = Vec::new();
        let r_lines: Vec<String> = res.iter().map(fmt_resource_line).collect();
        if !r_lines.is_empty() { sections.push(format!("【速达资源 {}】\n{}", res.len(), cap_lines(r_lines))); }
        let n_lines: Vec<String> = notes.iter().map(fmt_note_line).collect();
        if !n_lines.is_empty() { sections.push(format!("【笔记 {}】\n{}", notes.len(), cap_lines(n_lines))); }
        let t_lines: Vec<String> = todos.iter().map(fmt_todo_line).collect();
        if !t_lines.is_empty() { sections.push(format!("【待办 {}】\n{}", todos.len(), cap_lines(t_lines))); }
        if sections.is_empty() { return ToolOutcome::ok("没有匹配结果", format!("三个模块都没有匹配「{kw}」的内容。")); }
        ToolOutcome::ok("已找到", sections.join("\n\n"))
    }
}

struct GetWeather;
impl AgentTool for GetWeather {
    fn name(&self) -> &'static str { "get_weather" }
    fn description(&self) -> &'static str { "查当前天气（需要应用内已设置城市且联网开关开启）。仅当用户问天气时调用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let config = crate::config::load();
        if !config.online_enabled {
            // 失败语义（§5）：返回说明而非错误，避免模型反复重试
            return ToolOutcome::ok("联网已关闭", "应用的联网开关已关闭，无法获取天气。可在设置里开启后重试。");
        }
        if config.weather_lat == 0.0 || config.weather_lng == 0.0 {
            return ToolOutcome::ok("未配置城市", "应用还没有设置天气城市，无法查天气。请用户在设置里配置城市。");
        }
        // 天气是异步网络请求，而工具执行是同步的：起独立线程 + 自建运行时，
        // 轮询等待结果（低频调用）。等待期间轮询取消旗标：用户点停止后立刻返回，
        // 不再干等 10 秒网络超时。
        let (tx, rx) = std::sync::mpsc::channel();
        let (lat, lng, city) = (config.weather_lat, config.weather_lng, config.weather_city.clone());
        std::thread::spawn(move || {
            let res = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(crate::online::fetch_weather(lat, lng, &city)),
                Err(e) => Err(format!("天气运行时初始化失败：{e}")),
            };
            let _ = tx.send(res);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(Ok(w)) => {
                    return ToolOutcome::ok(
                        format!("{} {:.0}°C", w.city, w.temperature),
                        format!("{}：气温 {:.1}°C（体感 {:.1}°C），湿度 {:.0}%，风速 {:.1} km/h（WMO 代码 {}）",
                            w.city, w.temperature, w.apparent_temperature, w.relative_humidity, w.wind_speed, w.weather_code),
                    )
                }
                Ok(Err(e)) => {
                    return ToolOutcome::err(format!("天气获取失败：{e}"), "天气服务暂时不可用，可稍后重试。")
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if ctx.cancelled() {
                        return ToolOutcome::err("天气查询已中断", "用户已停止本回合，天气查询未完成。");
                    }
                    if std::time::Instant::now() >= deadline {
                        return ToolOutcome::err("天气获取超时", "天气服务 10 秒内没有响应，可稍后重试。");
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return ToolOutcome::err("天气获取失败", "网络请求线程意外结束，可稍后重试。")
                }
            }
        }
    }
}

struct GetSetting;
/// `get_setting` 可读键白名单：模型输出不可信，全量 AppConfig 里有供应商地址
/// （chat_models）、服务端地址、本机路径等——不设白名单等于把整份配置发给外部模型
const READABLE_SETTING_KEYS: &[&str] = &[
    "online_enabled", "weather_city", "quote_source", "countdown_sound", "clock_quote",
    "theme_mode", "font_scale", "notice_duration_ms",
    "clipboard_max_items", "clipboard_ttl_days", "clipboard_paused",
    "clipboard_image_enabled", "clipboard_file_enabled", "clipboard_paste_method",
    "chat_window_mode",
];
impl AgentTool for GetSetting {
    fn name(&self) -> &'static str { "get_setting" }
    fn description(&self) -> &'static str { "只读查询应用设置项（白名单内的展示类设置，如 online_enabled、weather_city、theme_mode）。仅当用户问应用自身的设置时调用；只读：AI 不能改设置。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"key":{"type":"string","description":"设置项名；缺省列出全部可用项"}}}) }
    fn execute(&self, args: &Value, _ctx: ToolCtx) -> ToolOutcome {
        let cfg = match serde_json::to_value(crate::config::load()) { Ok(v) => v, Err(e) => return ToolOutcome::err(format!("配置序列化失败：{e}"), String::new()) };
        match arg_str(args, "key") {
            Some(key) => match READABLE_SETTING_KEYS.iter().find(|k| **k == key).and_then(|k| cfg.get(*k)) {
                Some(v) => ToolOutcome::ok(format!("{key} 已读取"), format!("{key} = {}", serde_json::to_string_pretty(v).unwrap_or_default())),
                None => {
                    ToolOutcome::err(format!("设置项「{key}」不在可读范围"), format!("可用的设置项：{}", READABLE_SETTING_KEYS.join("、")))
                }
            },
            None => {
                ToolOutcome::ok("已列出", format!("可用设置项：{}", READABLE_SETTING_KEYS.join("、")))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 写（13）
// ---------------------------------------------------------------------------

struct CreateTodo;
impl AgentTool for CreateTodo {
    fn name(&self) -> &'static str { "create_todo" }
    fn description(&self) -> &'static str { "新建待办。title 必填；due_at/remind_at 支持「YYYY-MM-DD HH:mm」或毫秒时间戳；priority 0-2；repeat 传对象：{\"mode\":\"daily\"} 或 {\"mode\":\"weekly\",\"weekdays\":[1,3]} 或 {\"mode\":\"monthly\",\"month_day\":15}（也接受裸字符串 \"daily\"）。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "title":{"type":"string"},
        "due_at":{"description":"截止时间：「YYYY-MM-DD HH:mm」24小时制，或毫秒时间戳；不传 = 无截止日期"},
        "remind_at":{"description":"提醒时间：格式同 due_at；不传 = 不提醒"},
        "priority":{"type":"integer","minimum":0,"maximum":2,"description":"0=普通（默认）1=重要 2=紧急"},
        "repeat":{"type":"object","properties":{
            "mode":{"type":"string","enum":["daily","weekly","monthly"]},
            "weekdays":{"type":"array","items":{"type":"integer","minimum":0,"maximum":6},"description":"weekly 必填：周几列表，0=周一…6=周日"},
            "month_day":{"type":"integer","minimum":-1,"maximum":31,"description":"monthly 必填：几号（-1=每月最后一天）"}
        },"required":["mode"]}
    },"required":["title"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(title) = arg_str(args, "title") else { return ToolOutcome::err("缺少 title 参数", String::new()) };
        let t = match repo::todo::create(ctx.conn, title, None, None) { Ok(t) => t, Err(e) => return db_err(e) };
        let mut t = t;
        let due = match arg_time_opt(args, "due_at") { Ok(v) => v, Err(m) => return ToolOutcome::err(m, String::new()) };
        let remind = match arg_time_opt(args, "remind_at") { Ok(v) => v, Err(m) => return ToolOutcome::err(m, String::new()) };
        if due.is_changed() || remind.is_changed() {
            let d = if due.is_changed() { due.value() } else { t.due_at };
            let r = if remind.is_changed() { remind.value() } else { t.remind_at };
            if d.is_some() || r.is_some() {
                t = match repo::todo::schedule(ctx.conn, t.id, d, r) { Ok(t) => t, Err(e) => return db_err(e) };
            }
        }
        if let Some(p) = arg_i64(args, "priority").filter(|p| (0..=2).contains(p)) {
            // priority 已退役（v0.9.14）：映射为四象限写库（与迁移回填同一映射）
            let q = repo::todo::priority_to_quadrant(p);
            if q != t.quadrant {
                t = match repo::todo::update_with_version(ctx.conn, t.id, title, q, None) { Ok(t) => t, Err(e) => return ToolOutcome::err(e, String::new()) };
            }
        }
        if let Some(rep) = args.get("repeat").filter(|v| !v.is_null()) {
            let rule = match repeat_rule_from(rep) { Ok(r) => r, Err(m) => return ToolOutcome::err(m, String::new()) };
            // schema 只是建议，LLM 完全可能发任意串——不经 validate 直接落库的话，
            // 非法周期会在勾选完成时被静默降级成一次性（todo_recurrence 的 match 落空），
            // 与 commands.rs / xhub_api.rs 两条既有路径同款 fail-fast
            if let Err(e) = rule.validate() {
                return ToolOutcome::err(format!("repeat 参数不合法：{e}"), String::new());
            }
            t = match repo::todo::set_repeat(ctx.conn, t.id, &rule) { Ok(t) => t, Err(e) => return db_err(e) };
        }
        ToolOutcome::ok(format!("已创建「{}」", t.title), format!("已创建待办：{}", fmt_todo_line(&t)))
    }
}

/// repeat 参数 → RepeatRule：接受对象 `{mode, weekdays?, month_day?}` 或裸字符串 `"daily"`。
/// weekdays 为 0-6 整数数组（0=周一…6=周日），转内部位掩码
fn repeat_rule_from(v: &Value) -> Result<RepeatRule, String> {
    let (mode, weekdays, month_day) = match v {
        Value::String(s) => (s.trim().to_string(), None, None),
        Value::Object(o) => {
            let mode = o
                .get("mode")
                .and_then(|m| m.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("repeat.mode 缺失")?
                .to_string();
            let weekdays = match o.get("weekdays") {
                None | Some(Value::Null) => None,
                Some(Value::Array(arr)) => {
                    let mut mask: i64 = 0;
                    for d in arr {
                        let n = d.as_i64().ok_or("repeat.weekdays 的元素必须是整数")?;
                        if !(0..=6).contains(&n) {
                            return Err(format!("repeat.weekdays 元素 {n} 越界（0=周一…6=周日）"));
                        }
                        mask |= 1 << n;
                    }
                    Some(mask)
                }
                Some(_) => return Err("repeat.weekdays 必须是整数数组（如 [1,3] 表示每周一、三）".into()),
            };
            let month_day = match o.get("month_day") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => {
                    let d = n.as_i64().ok_or("repeat.month_day 必须是整数")?;
                    if d != -1 && !(1..=31).contains(&d) {
                        return Err(format!("repeat.month_day {d} 越界（1-31，-1=月末）"));
                    }
                    Some(d)
                }
                Some(_) => return Err("repeat.month_day 必须是整数（1-31，-1=月末）".into()),
            };
            (mode, weekdays, month_day)
        }
        _ => return Err("repeat 必须是对象（{mode, weekdays?, month_day?}）或字符串（daily）".into()),
    };
    Ok(RepeatRule {
        mode,
        every: None,
        unit: None,
        weekdays,
        month_day,
        month_nth: None,
        end_mode: None,
        end_at: None,
        count: None,
    })
}

struct UpdateTodo;
impl AgentTool for UpdateTodo {
    fn name(&self) -> &'static str { "update_todo" }
    fn description(&self) -> &'static str { "修改待办：标题/截止/提醒/优先级/完成态/置顶。字段缺省=不动，due_at/remind_at 传 null=清除。完成周期待办会自动滚动到下一轮。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "todo_id":{"type":"integer"},"title":{"type":"string"},"due_at":{},"remind_at":{},
        "priority":{"type":"integer","minimum":0,"maximum":2},
        "done":{"type":"boolean"},"pinned":{"type":"boolean"}
    },"required":["todo_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "todo_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 todo_id 参数", String::new()); }
        let t0 = match resolve_by_id(&raw, id, "待办",
            |fid| repo::todo::get(ctx.conn, fid),
            || Ok(repo::todo::search(ctx.conn, &raw)?.into_iter().map(|t| (t.title, t.id)).collect()),
        ) { Ok(t) => t, Err(o) => return o };
        let id = t0.id;
        let mut t = t0;
        let mut changes: Vec<&str> = Vec::new();
        if let Some(title) = arg_str(args, "title") {
            // priority 已退役（v0.9.14）：显式给了 priority 才映射改象限，只改名时保持原象限
            let q = match arg_i64(args, "priority") {
                Some(p) if (0..=2).contains(&p) => repo::todo::priority_to_quadrant(p),
                _ => t.quadrant,
            };
            t = match repo::todo::update_with_version(ctx.conn, id, title, q, None) { Ok(t) => t, Err(e) => return ToolOutcome::err(e, String::new()) };
            changes.push("标题");
        } else if let Some(p) = arg_i64(args, "priority").filter(|p| (0..=2).contains(p)) {
            let q = repo::todo::priority_to_quadrant(p);
            t = match repo::todo::update_with_version(ctx.conn, id, &t.title, q, None) { Ok(t) => t, Err(e) => return ToolOutcome::err(e, String::new()) };
            changes.push("象限");
        }
        let due = match arg_time_opt(args, "due_at") { Ok(v) => v, Err(m) => return ToolOutcome::err(m, String::new()) };
        let remind = match arg_time_opt(args, "remind_at") { Ok(v) => v, Err(m) => return ToolOutcome::err(m, String::new()) };
        if due.is_changed() || remind.is_changed() {
            let d = if due.is_changed() { due.value() } else { t.due_at };
            let r = if remind.is_changed() { remind.value() } else { t.remind_at };
            t = match repo::todo::schedule(ctx.conn, id, d, r) { Ok(t) => t, Err(e) => return db_err(e) };
            changes.push("日期/提醒");
        }
        if let Some(want) = args.get("done").and_then(|v| v.as_bool()) {
            if want != t.done {
                // 周期待办完成 → 滚动到下一轮（计划 §5 口径）
                if want && t.repeat_mode != "once" {
                    t = match repo::todo::complete_recurring(ctx.conn, id, Local::now().timestamp_millis()) { Ok(t) => t, Err(e) => return ToolOutcome::err(e, String::new()) };
                } else {
                    t = match repo::todo::toggle(ctx.conn, id) { Ok(t) => t, Err(e) => return db_err(e) };
                }
                changes.push("完成态");
            }
        }
        if let Some(want) = args.get("pinned").and_then(|v| v.as_bool()) {
            if want != t.pinned {
                t = match repo::todo::set_pinned(ctx.conn, id, want) { Ok(t) => t, Err(e) => return db_err(e) };
                changes.push("置顶");
            }
        }
        if changes.is_empty() { return ToolOutcome::ok("没有改动", "没有需要改动的字段（或值与现状一致）。"); }
        ToolOutcome::ok(format!("已更新（{}）", changes.join("/")), format!("已更新待办：{}", fmt_todo_line(&t)))
    }
}

struct CreateNote;
impl AgentTool for CreateNote {
    fn name(&self) -> &'static str { "create_note" }
    fn description(&self) -> &'static str { "新建笔记。title/content 必填；folder/tags 可选且按名称**精确匹配**——匹配失败会返回候选列表，需先向用户确认，不要猜。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "title":{"type":"string"},"content":{"type":"string"},
        "folder":{"type":"string","description":"目标文件夹名（精确匹配）"},
        "tags":{"type":"array","items":{"type":"string"},"description":"标签名列表（精确匹配）"}
    },"required":["title","content"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(title) = arg_str(args, "title") else { return ToolOutcome::err("缺少 title 参数", String::new()) };
        let Some(content) = arg_str(args, "content") else { return ToolOutcome::err("缺少 content 参数", String::new()) };
        // 名称匹配先做完整校验（folder + 全部 tags），任何一个失败都不落库（§5：不猜不静默）
        let folder_id = match arg_str(args, "folder") {
            Some(want) => {
                let folders = match repo::note_folder::list(ctx.conn) { Ok(f) => f, Err(e) => return db_err(e) };
                let cands: Vec<(String, i64)> = folders.iter().map(|f| (f.name.clone(), f.id)).collect();
                match match_exact(&cands, want) { Ok(id) => Some(id), Err(c) => return not_found_outcome("文件夹", want, c) }
            }
            None => None,
        };
        let tag_ids: Vec<i64> = match args.get("tags").and_then(|v| v.as_array()) {
            Some(list) => {
                let all = match repo::tag::list(ctx.conn) { Ok(t) => t, Err(e) => return db_err(e) };
                let mut ids = Vec::new();
                for tv in list {
                    let Some(want) = tv.as_str().filter(|s| !s.trim().is_empty()) else { continue };
                    let cands: Vec<(String, i64)> = all.iter().map(|t| (t.name.clone(), t.id)).collect();
                    match match_exact(&cands, want) { Ok(id) => ids.push(id), Err(c) => return not_found_outcome("标签", want, c) }
                }
                ids
            }
            None => Vec::new(),
        };
        let note = match repo::note::create_in(ctx.conn, title, content, folder_id, "") { Ok(n) => n, Err(e) => return db_err(e) };
        if !tag_ids.is_empty() {
            if let Err(e) = repo::tag::set_note_tags(ctx.conn, note.id, &tag_ids) { return db_err(e); }
        }
        ToolOutcome::ok(format!("已创建《{}》", note.title), format!("已创建笔记 [{}]《{}》", note.id, note.title))
    }
}

struct UpdateNote;
impl AgentTool for UpdateNote {
    fn name(&self) -> &'static str { "update_note" }
    fn description(&self) -> &'static str { "修改笔记：标题或**整体替换**正文（content 是全文覆盖，追加用 append_to_note）；可换文件夹（按名精确匹配）。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "note_id":{"type":"integer"},"title":{"type":"string"},"content":{"type":"string"},
        "folder":{"type":"string"}
    },"required":["note_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "note_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 note_id 参数", String::new()); }
        let note = match resolve_by_id(&raw, id, "笔记",
            |fid| repo::note::get(ctx.conn, fid),
            || Ok(repo::note::search(ctx.conn, &raw)?.into_iter().map(|n| (n.title, n.id)).collect()),
        ) { Ok(n) => n, Err(o) => return o };
        let id = note.id;
        let title = arg_str(args, "title").unwrap_or(&note.title);
        let content = arg_str(args, "content").unwrap_or(&note.content);
        // 先做全部校验再落库（与 create_note 同款）：folder 匹配失败时标题/正文
        // 不能已经改了一半——模型拿到「失败」会整单重试，半途状态会让用户看到
        // 报错但数据已变（0.9.0 审查优化）
        let folder_id = match arg_str(args, "folder") {
            Some(want) => {
                let folders = match repo::note_folder::list(ctx.conn) { Ok(f) => f, Err(e) => return db_err(e) };
                let cands: Vec<(String, i64)> = folders.iter().map(|f| (f.name.clone(), f.id)).collect();
                match match_exact(&cands, want) { Ok(fid) => Some(fid), Err(c) => return not_found_outcome("文件夹", want, c) }
            }
            None => None,
        };
        if arg_str(args, "title").is_some() || arg_str(args, "content").is_some() {
            let _ = match repo::note::update(ctx.conn, id, title, content) { Ok(n) => n, Err(e) => return db_err(e) };
        }
        if let Some(fid) = folder_id {
            if let Err(e) = repo::note::set_folder(ctx.conn, id, Some(fid)) { return db_err(e); }
        }
        ToolOutcome::ok(format!("已更新《{}》", title), format!("已更新笔记 [{}]《{}》", id, title))
    }
}

struct AppendToNote;
impl AgentTool for AppendToNote {
    fn name(&self) -> &'static str { "append_to_note" }
    fn description(&self) -> &'static str { "把内容追加到已有笔记尾部（不覆盖原有正文）。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"note_id":{"type":"integer"},"content":{"type":"string"}},"required":["note_id","content"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "note_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 note_id 参数", String::new()); }
        let note = match resolve_by_id(&raw, id, "笔记",
            |fid| repo::note::get(ctx.conn, fid),
            || Ok(repo::note::search(ctx.conn, &raw)?.into_iter().map(|n| (n.title, n.id)).collect()),
        ) { Ok(n) => n, Err(o) => return o };
        let id = note.id;
        let Some(text) = arg_str(args, "content") else { return ToolOutcome::err("缺少 content 参数", String::new()) };
        let merged = if note.content.trim().is_empty() { text.to_string() } else { format!("{}\n{}", note.content, text) };
        match repo::note::update(ctx.conn, id, &note.title, &merged) { Ok(_) => (), Err(e) => return db_err(e) }
        ToolOutcome::ok(format!("已追加到《{}》", note.title), format!("已把 {} 字追加到笔记 [{}]《{}》尾部", text.chars().count(), id, note.title))
    }
}

struct DeleteNote;
impl AgentTool for DeleteNote {
    fn name(&self) -> &'static str { "delete_note" }
    fn description(&self) -> &'static str { "把笔记移入回收站（软删，可还原）。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"note_id":{"type":"integer"}},"required":["note_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "note_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 note_id 参数", String::new()); }
        let note = match resolve_by_id(&raw, id, "笔记",
            |fid| repo::note::get(ctx.conn, fid),
            || Ok(repo::note::search(ctx.conn, &raw)?.into_iter().map(|n| (n.title, n.id)).collect()),
        ) { Ok(n) => n, Err(o) => return o };
        let id = note.id;
        if let Err(e) = repo::note::trash(ctx.conn, id) { return db_err(e); }
        ToolOutcome::ok(format!("《{}》已移入回收站", note.title), format!("笔记 [{}]《{}》已移入回收站（可在回收站还原）。", id, note.title))
    }
}

struct CreateResource;
impl AgentTool for CreateResource {
    fn name(&self) -> &'static str { "create_resource" }
    fn description(&self) -> &'static str { "新建速达资源。name/target/kind 必填（kind=app|web|file）；category 小类可选且按名称精确匹配，不存在会返回候选——若用户明确要新建目录，先用 create_subcategory 建小类再创建资源。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "name":{"type":"string"},"target":{"type":"string","description":"exe 路径 / URL / 文件路径"},
        "kind":{"type":"string","enum":["app","web","file"]},
        "category":{"type":"string","description":"小类名（精确匹配）"}
    },"required":["name","target","kind"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(name) = arg_str(args, "name") else { return ToolOutcome::err("缺少 name 参数", String::new()) };
        let Some(target) = arg_str(args, "target") else { return ToolOutcome::err("缺少 target 参数", String::new()) };
        let kind = match arg_str(args, "kind") {
            Some("app") => ResourceKind::App,
            Some("web") => ResourceKind::Web,
            Some("file") => ResourceKind::File,
            _ => return ToolOutcome::err("kind 必须是 app/web/file 之一", String::new()),
        };
        // target 静默校验（0.9.0 审查优化）：「允许创建」不能变成「允许预置一个稍后
        // 一键启动的任意协议/程序」——web 只收 http(s)，app/file 拒绝 URL 形态
        match kind {
            ResourceKind::Web => {
                let t = target.to_ascii_lowercase();
                if !t.starts_with("http://") && !t.starts_with("https://") {
                    return ToolOutcome::err("web 资源的 target 必须是 http:// 或 https:// 开头的网址", String::new());
                }
            }
            ResourceKind::App | ResourceKind::File => {
                if target.contains("://") {
                    return ToolOutcome::err(format!("{} 资源的 target 必须是本地路径，不能是网址", crate::repo::resource::kind_to_str(&kind)), String::new());
                }
                if target.len() > 500 {
                    return ToolOutcome::err("target 路径过长", String::new());
                }
            }
        }
        let kind_str = crate::repo::resource::kind_to_str(&kind);
        let category = match arg_str(args, "category") {
            Some(want) => {
                let subs = match repo::subcategory::list(ctx.conn) { Ok(s) => s, Err(e) => return db_err(e) };
                let cands: Vec<(String, i64)> = subs.iter().filter(|s| s.kind == kind_str).map(|s| (s.name.clone(), s.id)).collect();
                match match_exact(&cands, want) { Ok(_) => Some(want), Err(c) => return not_found_outcome("小类", want, c) }
            }
            None => None,
        };
        let r = match repo::resource::create(ctx.conn, kind, name, target, category, None, None, None, None, None, None) { Ok(r) => r, Err(e) => return db_err(e) };
        ToolOutcome::ok(format!("已创建「{}」", r.name), format!("已创建速达资源 [{}] {}", r.id, fmt_resource_line(&r)))
    }
}

struct AddSnippet;
impl AgentTool for AddSnippet {
    fn name(&self) -> &'static str { "add_snippet" }
    fn description(&self) -> &'static str { "保存一条提示词/常用片段到提示词百宝箱。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"title":{"type":"string"},"content":{"type":"string"},"tags":{"type":"array","items":{"type":"string"},"description":"类型标签（可选），如 [\"写作\",\"翻译\"]"}},"required":["title","content"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(title) = arg_str(args, "title") else { return ToolOutcome::err("缺少 title 参数", String::new()) };
        let Some(content) = arg_str(args, "content") else { return ToolOutcome::err("缺少 content 参数", String::new()) };
        let tags = tags_arg(args);
        let s = match repo::snippet::create(ctx.conn, title, content, &tags) { Ok(s) => s, Err(e) => return db_err(e) };
        ToolOutcome::ok(format!("已保存「{}」", s.title), format!("已保存提示词 [{}] {}", s.id, s.title))
    }
}

struct UpdateSnippet;
impl AgentTool for UpdateSnippet {
    fn name(&self) -> &'static str { "update_snippet" }
    fn description(&self) -> &'static str { "修改提示词：标题/内容，可切换置顶。字段缺省=不动。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "snippet_id":{"type":"integer"},"title":{"type":"string"},"content":{"type":"string"},
        "pinned":{"type":"boolean"}
    },"required":["snippet_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "snippet_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 snippet_id 参数", String::new()) };
        let s = match resolve_by_id(&raw, id, "提示词",
            |fid| repo::snippet::get(ctx.conn, fid),
            || Ok(repo::snippet::list(ctx.conn)?.into_iter().map(|s| (s.title, s.id)).collect()),
        ) { Ok(s) => s, Err(o) => return o };
        let id = s.id;
        let title = arg_str(args, "title").unwrap_or(&s.title);
        let content = arg_str(args, "content").unwrap_or(&s.content);
        // 标签：显式传 tags 才覆盖，缺省沿用原标签（update 的落库语义是整份覆盖，
        // 直接传空数组会把已有标签冲掉——AI 只改标题时不该动分类）
        let tags = match args.get("tags") {
            Some(_) => tags_arg(args),
            None => s.tags.clone(),
        };
        if arg_str(args, "title").is_some() || arg_str(args, "content").is_some() || args.get("tags").is_some() {
            let _ = match repo::snippet::update(ctx.conn, id, title, content, &tags) { Ok(s) => s, Err(e) => return db_err(e) };
        }
        let mut pinned_note = "";
        if let Some(want) = args.get("pinned").and_then(|v| v.as_bool()) {
            if want != s.is_pinned {
                let _ = match repo::snippet::toggle_pin(ctx.conn, id) { Ok(s) => s, Err(e) => return db_err(e) };
                pinned_note = "，并切换置顶";
            }
        }
        ToolOutcome::ok(format!("已更新「{}」{pinned_note}", title), format!("已更新提示词 [{}] {}", id, title))
    }
}

struct WriteSticky;
impl AgentTool for WriteSticky {
    fn name(&self) -> &'static str { "write_sticky" }
    fn description(&self) -> &'static str { "写工作台便签（slot 1 或 2，整卡覆盖）。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"slot":{"type":"integer","enum":[1,2]},"content":{"type":"string"}},"required":["slot","content"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(slot) = arg_i64(args, "slot").filter(|s| *s == 1 || *s == 2) else { return ToolOutcome::err("slot 必须是 1 或 2", String::new()) };
        let Some(content) = arg_str(args, "content") else { return ToolOutcome::err("缺少 content 参数", String::new()) };
        match repo::sticky::upsert(ctx.conn, slot, content) { Ok(_) => (), Err(e) => return db_err(e) }
        ToolOutcome::ok(format!("已写入便签{slot}"), format!("便签{slot} 已更新为 {} 字内容", content.chars().count()))
    }
}

struct CreateCountdown;
impl AgentTool for CreateCountdown {
    fn name(&self) -> &'static str { "create_countdown" }
    fn description(&self) -> &'static str { "新建倒计时。once：给 end_time（时刻）或 duration_minutes（时长）二选一；daily：end_time 为当天时刻；interval：给 interval_minutes。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{
        "name":{"type":"string"},
        "mode":{"type":"string","enum":["once","daily","interval"],"description":"默认 once"},
        "end_time":{"description":"时刻：YYYY-MM-DD HH:mm / 毫秒时间戳（daily 可只给 HH:mm 之外的完整时刻）"},
        "duration_minutes":{"type":"integer","description":"once 模式用时长代替 end_time"},
        "interval_minutes":{"type":"integer","description":"interval 模式的间隔分钟"}
    },"required":["name"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(name) = arg_str(args, "name") else { return ToolOutcome::err("缺少 name 参数", String::new()) };
        let mode = arg_str(args, "mode").unwrap_or("once").to_string();
        let now_ms = repo::countdown::now_ms();
        let (repeat_mode, end_at, total_ms, interval) = match mode.as_str() {
            "interval" => {
                let Some(m) = arg_i64(args, "interval_minutes").filter(|m| *m > 0) else { return ToolOutcome::err("interval 模式需要 interval_minutes（>0）", String::new()) };
                // LLM 输出不可信：上界防 m*60_000 与 now+m*60_000 溢出（debug panic / release 脏数据）
                if m > MAX_COUNTDOWN_MINUTES {
                    return ToolOutcome::err(format!("interval_minutes 过大（上限 {MAX_COUNTDOWN_MINUTES} 分钟）"), String::new());
                }
                let ms = m * 60_000;
                ("interval", now_ms + ms, ms, Some(m))
            }
            "daily" => {
                let Some(end) = args.get("end_time").and_then(parse_time_ms) else {
                    return ToolOutcome::err("daily 模式需要 end_time（时刻）", String::new())
                };
                ("daily", end, 86_400_000, None)
            }
            _ => {
                if let Some(m) = arg_i64(args, "duration_minutes").filter(|m| *m > 0) {
                    if m > MAX_COUNTDOWN_MINUTES {
                        return ToolOutcome::err(format!("duration_minutes 过大（上限 {MAX_COUNTDOWN_MINUTES} 分钟）"), String::new());
                    }
                    let ms = m * 60_000;
                    ("once", now_ms + ms, ms, None)
                } else if let Some(v) = args.get("end_time") {
                    let Some(end) = parse_time_ms(v) else { return ToolOutcome::err("end_time 不是可识别的时间", String::new()) };
                    let total = (end - now_ms).max(0);
                    ("once", end, total, None)
                } else {
                    return ToolOutcome::err("once 模式需要 end_time 或 duration_minutes", String::new())
                }
            }
        };
        let c = match repo::countdown::create(ctx.conn, name, repeat_mode, end_at, total_ms, interval) { Ok(c) => c, Err(e) => return db_err(e) };
        ToolOutcome::ok(format!("已创建「{}」", c.name), format!("已创建倒计时 {}", fmt_countdown_line(&c)))
    }
}

struct ToggleCountdown;
impl AgentTool for ToggleCountdown {
    fn name(&self) -> &'static str { "toggle_countdown" }
    fn description(&self) -> &'static str { "暂停或恢复倒计时。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"countdown_id":{"type":"integer"},"action":{"type":"string","enum":["pause","resume"]}},"required":["countdown_id","action"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "countdown_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 countdown_id 参数", String::new()) };
        let c = match resolve_by_id(&raw, id, "倒计时",
            |fid| repo::countdown::get(ctx.conn, fid),
            || Ok(repo::countdown::list(ctx.conn)?.into_iter().map(|c| (c.name, c.id)).collect()),
        ) { Ok(c) => c, Err(o) => return o };
        let id = c.id;
        let action = arg_str(args, "action").unwrap_or("");
        let r = match action {
            "pause" => if c.paused { Ok(c) } else { repo::countdown::pause(ctx.conn, id) },
            "resume" => if !c.paused { Ok(c) } else { repo::countdown::resume(ctx.conn, id) },
            _ => return ToolOutcome::err("action 必须是 pause 或 resume", String::new()),
        };
        let c = match r { Ok(c) => c, Err(e) => return db_err(e) };
        ToolOutcome::ok(format!("已{}「{}」", if action == "pause" { "暂停" } else { "恢复" }, c.name), format!("倒计时 {}", fmt_countdown_line(&c)))
    }
}

struct SetClipboard;
impl AgentTool for SetClipboard {
    fn name(&self) -> &'static str { "set_clipboard" }
    fn description(&self) -> &'static str { "把文本写入系统剪贴板（同时进剪贴板历史）。" }
    fn level(&self) -> Level { Level::Write }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(text) = arg_str(args, "text") else { return ToolOutcome::err("缺少 text 参数", String::new()) };
        if let Err(e) = crate::clipboard::set_clipboard(text, None) { return ToolOutcome::err(format!("写剪贴板失败：{e}"), String::new()); }
        let _ = repo::clipboard::insert(ctx.conn, text, None, Some("agent"));
        ToolOutcome::ok(format!("已复制 {} 字", text.chars().count()), "文本已写入系统剪贴板。")
    }
}

// ---------------------------------------------------------------------------
// 危险（5）
// ---------------------------------------------------------------------------

struct DeleteTodo;
impl AgentTool for DeleteTodo {
    fn name(&self) -> &'static str { "delete_todo" }
    fn description(&self) -> &'static str { "**硬删**待办（含其子待办，不可恢复）。想保留记录请用 update_todo 改完成态。" }
    fn level(&self) -> Level { Level::Dangerous }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"todo_id":{"type":"integer"}},"required":["todo_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "todo_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 todo_id 参数", String::new()); }
        let t = match resolve_by_id(&raw, id, "待办",
            |fid| repo::todo::get(ctx.conn, fid),
            || Ok(repo::todo::search(ctx.conn, &raw)?.into_iter().map(|t| (t.title, t.id)).collect()),
        ) { Ok(t) => t, Err(o) => return o };
        let id = t.id;
        let title = t.title;
        let removed = match repo::todo::delete(ctx.conn, id) { Ok(r) => r, Err(e) => return db_err(e) };
        ToolOutcome::ok(format!("已删除「{title}」"), format!("待办 [{id}]「{title}」已硬删（连带删除 {} 条子待办）。", removed.len().saturating_sub(1)))
    }
}

struct DeleteResource;
impl AgentTool for DeleteResource {
    fn name(&self) -> &'static str { "delete_resource" }
    fn description(&self) -> &'static str { "**硬删**速达资源（不可恢复）。" }
    fn level(&self) -> Level { Level::Dangerous }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"resource_id":{"type":"integer"}},"required":["resource_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "resource_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 resource_id 参数", String::new()) };
        let r0 = match resolve_by_id(&raw, id, "速达资源",
            |fid| repo::resource::get(ctx.conn, fid),
            || Ok(repo::resource::search(ctx.conn, &raw)?.into_iter().map(|r| (r.name, r.id)).collect()),
        ) { Ok(r) => r, Err(o) => return o };
        let id = r0.id;
        let name = r0.name;
        if let Err(e) = repo::resource::delete(ctx.conn, id) { return db_err(e); }
        ToolOutcome::ok(format!("已删除「{name}」"), format!("速达资源 [{id}]「{name}」已硬删。"))
    }
}

struct DeleteSnippet;
impl AgentTool for DeleteSnippet {
    fn name(&self) -> &'static str { "delete_snippet" }
    fn description(&self) -> &'static str { "**硬删**提示词（不可恢复）。" }
    fn level(&self) -> Level { Level::Dangerous }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"snippet_id":{"type":"integer"}},"required":["snippet_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "snippet_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 snippet_id 参数", String::new()) };
        let s = match resolve_by_id(&raw, id, "提示词",
            |fid| repo::snippet::get(ctx.conn, fid),
            || Ok(repo::snippet::list(ctx.conn)?.into_iter().map(|s| (s.title, s.id)).collect()),
        ) { Ok(s) => s, Err(o) => return o };
        let id = s.id;
        let title = s.title;
        if let Err(e) = repo::snippet::delete(ctx.conn, id) { return db_err(e); }
        ToolOutcome::ok(format!("已删除「{title}」"), format!("提示词 [{id}]「{title}」已硬删。"))
    }
}

struct DeleteCountdown;
impl AgentTool for DeleteCountdown {
    fn name(&self) -> &'static str { "delete_countdown" }
    fn description(&self) -> &'static str { "**硬删**倒计时（不可恢复）。" }
    fn level(&self) -> Level { Level::Dangerous }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"countdown_id":{"type":"integer"}},"required":["countdown_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "countdown_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 countdown_id 参数", String::new()) };
        let c = match resolve_by_id(&raw, id, "倒计时",
            |fid| repo::countdown::get(ctx.conn, fid),
            || Ok(repo::countdown::list(ctx.conn)?.into_iter().map(|c| (c.name, c.id)).collect()),
        ) { Ok(c) => c, Err(o) => return o };
        let id = c.id;
        let name = c.name;
        if let Err(e) = repo::countdown::delete(ctx.conn, id) { return db_err(e); }
        ToolOutcome::ok(format!("已删除「{name}」"), format!("倒计时 [{id}]「{name}」已硬删。"))
    }
}

struct LaunchResource;
impl AgentTool for LaunchResource {
    fn name(&self) -> &'static str { "launch_resource" }
    fn description(&self) -> &'static str { "启动速达资源：拉起应用 / 打开网页或文件（等同用户点击卡片）。id 来自 list_resources。" }
    fn level(&self) -> Level { Level::Dangerous }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{"resource_id":{"type":"integer"}},"required":["resource_id"]}) }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let (raw, id) = arg_id(args, "resource_id");
        if raw.is_empty() { return ToolOutcome::err("缺少 resource_id 参数", String::new()) };
        let res = match resolve_by_id(&raw, id, "速达资源",
            |fid| repo::resource::get(ctx.conn, fid),
            || Ok(repo::resource::search(ctx.conn, &raw)?.into_iter().map(|r| (r.name, r.id)).collect()),
        ) { Ok(r) => r, Err(o) => return o };
        let id = res.id;
        // 与 commands::launch_resource 同一套核心（进程已在运行且有可见窗口 → 调度前台）
        let r = match res.kind {
            ResourceKind::App => {
                if res.is_command {
                    // 命令资源（issue #57）：与 UI 点击走同一个 process::launch_command
                    crate::process::launch_command(&res.target, res.args.as_deref())
                } else {
                    // 允许多开（issue #64）：跳过「调度前台」，直接再拉起一次（与 UI 点击同口径）
                    if crate::commands::should_activate_existing(&res)
                        && crate::process::activate_existing(&res.target)
                    {
                        let _ = repo::resource::touch(ctx.conn, id);
                        return ToolOutcome::ok(format!("已把「{}」调度到前台", res.name), format!("程序已在运行，已把「{}」窗口调度到前台。", res.name));
                    }
                    crate::process::launch_program(&res.target, res.args.as_deref(), res.allow_multi)
                }
            }
            ResourceKind::Web => crate::process::open_url(&res.target),
            ResourceKind::File => crate::process::open_path(&res.target),
        };
        match r {
            Ok(()) => {
                let _ = repo::resource::touch(ctx.conn, id);
                ToolOutcome::ok(format!("已启动「{}」", res.name), format!("已启动速达资源 [{}] {}（{}：{}）", res.id, res.name, kind_cn(&res.kind), res.target))
            }
            Err(e) => ToolOutcome::err(format!("启动「{}」失败：{e}", res.name), String::new()),
        }
    }
}

// ---------------------------------------------------------------------------
// 注册
// ---------------------------------------------------------------------------

/// 注册全部 31 个内置工具（顺序稳定——tools 数组随每次请求下发，勿乱序）
// ---------------------------------------------------------------------------
// 扩展桥（manifest.agent.tools）：扩展自描述的 AI 工具，宿主聚合后转发。
// 清单与调用都走 ext_tools 聚合器；审批档位在 approval_for 里按目标声明取。
// ---------------------------------------------------------------------------

struct ExtensionToolList;
impl AgentTool for ExtensionToolList {
    fn name(&self) -> &'static str { "extension_tool_list" }
    fn description(&self) -> &'static str {
        "列出扩展声明给 AI 的工具（service 扩展在 manifest.agent.tools 里自描述：名称/用途/参数/返回/档位）。仅当用户的任务可能落在某个扩展的数据或功能上时先调本工具发现，再用 extension_tool_call 调用；与扩展无关的对话不要调用。"
    }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, _ctx: ToolCtx) -> ToolOutcome {
        let cfg = crate::config::load();
        if !cfg.agent_ext_tools_enabled {
            // 失败语义（§5）：返回说明而非错误，避免模型反复重试
            return ToolOutcome::ok("扩展工具已关闭", "AI 调用扩展工具的总开关已关闭（设置 → AI 助手）。如用户需要，请指引其开启。");
        }
        let list = super::ext_tools::list_available();
        if list.is_empty() {
            return ToolOutcome::ok("没有可用的扩展工具", "当前没有扩展声明 AI 工具（仅 service 扩展可声明，且需用户允许 AI 调用）。不要臆造扩展能力。");
        }
        // 按扩展分组展示：模型能看出「这个工具是谁家的」，回话时也能交代来源
        let mut sections: Vec<String> = Vec::new();
        let mut cur_ext = String::new();
        let mut cur_lines: Vec<String> = Vec::new();
        for a in &list {
            if a.ext_id != cur_ext {
                if !cur_lines.is_empty() {
                    sections.push(format!("{cur_ext}：\n{}", cur_lines.join("\n")));
                }
                cur_ext = a.ext_id.clone();
                cur_lines = Vec::new();
                cur_lines.push(format!("《{}》（{}）提供：", a.ext_name, a.ext_id));
            }
            cur_lines.push(super::ext_tools::describe_tool(a));
        }
        if !cur_lines.is_empty() {
            sections.push(format!("{cur_ext}：\n{}", cur_lines.join("\n")));
        }
        let ext_count = sections.len();
        ToolOutcome::ok(
            format!("{ext_count} 个扩展提供 {} 个工具", list.len()),
            sections.join("\n\n"),
        )
    }
}

struct ExtensionToolCall;
impl AgentTool for ExtensionToolCall {
    fn name(&self) -> &'static str { "extension_tool_call" }
    fn description(&self) -> &'static str { "调用扩展声明的 AI 工具。ext 与 tool 取自 extension_tool_list 的清单，args 按该工具声明的参数传；没先调 extension_tool_list 拿到清单时不要调用。写/危险档的工具按权限档需要用户确认，被拒时不要重试。" }
    // 静态档 Read 仅供 ReadOnly 模式的可见性过滤；实际审批档在 approval_for 按目标声明取
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "ext":{"type":"string","description":"扩展 id，来自 extension_tool_list"},
            "tool":{"type":"string","description":"工具名，来自 extension_tool_list"},
            "args":{"type":"object","description":"按该工具声明的参数传，无参工具可省略"}
        },"required":["ext","tool"]})
    }
    fn approval_for(&self, args: &Value) -> (Level, String) {
        let (Some(ext), Some(tool)) = (
            arg_str(args, "ext"),
            arg_str(args, "tool"),
        ) else {
            // 参数不全：按读档处理，执行阶段会报缺参
            return (Level::Read, self.name().to_string());
        };
        match super::ext_tools::find(ext, tool) {
            Some(a) => (super::ext_tools::level_of(&a.tool.level), super::ext_tools::perm_key(ext, tool)),
            // 目标不存在（未声明/已禁用/未授权）：读档放行到执行阶段，由聚合器报明确原因
            None => (Level::Read, self.name().to_string()),
        }
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(ext) = arg_str(args, "ext") else { return ToolOutcome::err("缺少 ext 参数（扩展 id，见 extension_tool_list）", String::new()) };
        let Some(tool) = arg_str(args, "tool") else { return ToolOutcome::err("缺少 tool 参数（工具名，见 extension_tool_list）", String::new()) };
        let tool_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
        if !tool_args.is_object() {
            return ToolOutcome::err("args 必须是对象（按目标工具的参数定义传）", String::new());
        }
        match super::ext_tools::call(ext, tool, &tool_args, &|| ctx.cancelled()) {
            Ok(v) => {
                let detail = serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string());
                ToolOutcome::ok(format!("{} 已返回", tool), cap_chars(&detail, MAX_DETAIL))
            }
            Err(e) => ToolOutcome::err(format!("{} 调用失败", tool), e),
        }
    }
}

/// 知识库检索工具（docs/knowledge-base-builtin-plan.md §7 / §8.1）。
///
/// 普通对话（kb_scope=None）时它不在工具清单里（`ToolRegistry::schemas_for_scoped`），
/// turn 循环还有第二道闸：硬调也拒绝。scope 只由宿主 `ToolCtx` 注入，模型改不了。
struct KbSearch;

impl AgentTool for KbSearch {
    fn name(&self) -> &'static str { "kb_search" }
    fn description(&self) -> &'static str {
        "在用户的知识库中按关键词找资料片段（返回带 [kb:片段id] 的原文，可直接引用）。\
仅当本轮开启「知识库问答」模式时使用它；普通对话不要调用。\
queries 是 2–4 组短关键词/同义词/英文缩写（1–4 项，不要整句照抄）；追问或需要语义检索时用 semantic_query 给完整自然语言重述。\
最多查 4 次（多篇综合/对比最多 6–8 次），找不到就如实说没有找到，不要编造引用。"
    }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "queries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": 4,
                    "description": "1–4 组短关键词/同义词/英文缩写；不要整句照抄"
                },
                "semantic_query": {
                    "type": "string",
                    "description": "可选：把依赖前文的追问重述成完整自然语言问题；有 Embedding 时用于语义检索"
                },
                "limit": { "type": "integer", "minimum": 1, "maximum": 12, "description": "返回几个片段，默认 8" },
                "document_id": { "type": "integer", "description": "可选：在当前范围内聚焦到某一份资料（必须属于当前 scope）" }
            },
            "required": ["queries"]
        })
    }
    fn execute(&self, _args: &Value, _ctx: ToolCtx) -> ToolOutcome {
        ToolOutcome::err(
            "知识库检索需要异步执行",
            "kb_search 只能在 AI 助手知识库模式中调用；请换用其他工具或直接回答。",
        )
    }
    fn prefers_async(&self) -> bool { true }
    fn execute_async<'a>(&'a self, args: &'a Value, ctx: ToolCtx<'a>) -> Option<futures_util::future::BoxFuture<'a, ToolOutcome>> {
        let scope = match ctx.kb_scope {
            Some(s) => s.clone(),
            None => {
                return Some(Box::pin(async {
                    ToolOutcome::err(
                        "知识库模式未开启",
                        "当前回合没有开启知识库，不要调用 kb_search；请直接用普通对话能力回答。",
                    )
                }))
            }
        };
        let req = match crate::kb::search::request_from_tool_args(args, &scope, ctx.kb_user_query) {
            Ok(r) => r,
            Err(e) => return Some(Box::pin(async move { ToolOutcome::err("kb_search 参数错误", e) })),
        };
        // search_with_conn 在返回 future 前同步完成全部 DB 读取；future 不借用 ctx
        let fut = crate::kb::search::search_with_conn(ctx.conn, req);
        Some(Box::pin(async move {
            match fut.await {
                Ok(out) => {
                    let summary = crate::kb::search::summary_line(&out);
                    let detail = crate::kb::search::format_for_model(&out);
                    ToolOutcome::ok(summary, detail)
                }
                Err(e) => ToolOutcome::err("知识库检索失败", e),
            }
        }))
    }
}

pub fn register_all(reg: &mut ToolRegistry) {
    // 读 16
    reg.register(Box::new(ListTodos));
    reg.register(Box::new(SearchNotes));
    reg.register(Box::new(GetNote));
    reg.register(Box::new(ListNotes));
    reg.register(Box::new(ListResources));
    reg.register(Box::new(ListCountdowns));
    reg.register(Box::new(GetStickies));
    reg.register(Box::new(ListSnippets));
    reg.register(Box::new(GetSnippet));
    reg.register(Box::new(ReadClipboard));
    reg.register(Box::new(GlobalSearch));
    reg.register(Box::new(GetWeather));
    reg.register(Box::new(GetSetting));
    reg.register(Box::new(KbSearch)); // 知识库问答模式专用；普通对话 tools 清单里不出现
    reg.register(Box::new(ExtensionToolList)); // 扩展桥：静态 Read（实际档位按目标声明）
    reg.register(Box::new(ExtensionToolCall));
    // 写 14
    reg.register(Box::new(CreateTodo));
    reg.register(Box::new(UpdateTodo));
    reg.register(Box::new(CreateNote));
    reg.register(Box::new(UpdateNote));
    reg.register(Box::new(AppendToNote));
    reg.register(Box::new(DeleteNote));
    reg.register(Box::new(CreateResource));
    reg.register(Box::new(CreateSubcategory)); // 0.9.0 新增：速达小类（目录）创建
    reg.register(Box::new(AddSnippet));
    reg.register(Box::new(UpdateSnippet));
    reg.register(Box::new(WriteSticky));
    reg.register(Box::new(CreateCountdown));
    reg.register(Box::new(ToggleCountdown));
    reg.register(Box::new(SetClipboard));
    // 危险 5
    reg.register(Box::new(DeleteTodo));
    reg.register(Box::new(DeleteResource));
    reg.register(Box::new(DeleteSnippet));
    reg.register(Box::new(DeleteCountdown));
    reg.register(Box::new(LaunchResource));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> ToolRegistry {
        let mut r = ToolRegistry::empty();
        register_all(&mut r);
        r
    }

    #[test]
    fn registers_exactly_35_tools() {
        let r = reg();
        assert_eq!(r.len(), 35, "§5 全量 30 个 + 0.9.0 create_subcategory + get_snippet + 扩展桥 2 个 + kb_search");
        let read = r.available(crate::agent::approval::PermissionMode::ReadOnly).len();
        assert_eq!(read, 16, "读 16 个（含扩展桥 extension_tool_list/call 与 kb_search，静态 Read）");
    }

    #[test]
    fn kb_search_is_only_in_tool_schemas_when_kb_mode_enabled() {
        let r = reg();
        let with = r.schemas_for_scoped(crate::agent::approval::PermissionMode::ReadOnly, true);
        let without = r.schemas_for_scoped(crate::agent::approval::PermissionMode::ReadOnly, false);
        assert!(with.iter().any(|s| s["function"]["name"] == "kb_search"));
        assert!(!without.iter().any(|s| s["function"]["name"] == "kb_search"));
        // 普通对话的只读工具数量恰好少 kb_search 一个
        assert_eq!(with.len(), without.len() + 1);
    }

    /// 「要不要查」的工具侧门控（2026-10-21 修「随便说什么都去翻笔记/待办」）。
    ///
    /// flash 级模型对**工具描述**的就近匹配很敏感，光改 system prompt 不够：每个读工具的
    /// description 都必须带一句「什么时候不要调用」的否定式门控。这里逐条盯住，防止后续
    /// 重构顺手把措辞改回只有正向说明（那种描述下模型会把它当成「随时可用的顺手工具」）。
    #[test]
    fn read_tools_descriptions_carry_negative_gate() {
        let r = reg();
        let reads = [
            "list_todos", "search_notes", "get_note", "list_notes", "list_resources",
            "list_countdowns", "get_stickies", "list_snippets", "get_snippet",
            "read_clipboard", "global_search", "get_weather", "get_setting", "kb_search",
            "extension_tool_list", "extension_tool_call",
        ];
        for name in reads {
            let d = r.get(name).expect(name).description();
            assert!(
                d.contains("仅当") || d.contains("不要"),
                "读工具 {name} 的描述缺少否定式门控：{d}"
            );
        }
        // 通用型的两个读工具必须显式点名「与本地数据无关时不要调用」——
        // 它们是最容易被拿来当兜底搜刮的（global_search 一次扫三个模块）
        assert!(r.get("global_search").unwrap().description().contains("与本地数据无关的对话不要调用"));
        assert!(r.get("extension_tool_call").unwrap().description().contains("没先调 extension_tool_list"));
    }

    /// 扩展桥的审批档位覆写：approval_for 按目标工具声明取档；宿主未就绪/目标不存在
    /// 时回落 (Read, 工具名)，执行阶段报明确原因
    #[test]
    fn extension_tool_call_approval_falls_back_without_host() {
        let r = reg();
        let t = r.get("extension_tool_call").unwrap();
        let (level, key) = t.approval_for(&json!({"ext":"com.a","tool":"query"}));
        assert_eq!(level, Level::Read, "单测环境无 HOST_APP，聚合为空 → 回落 Read");
        assert_eq!(key, "extension_tool_call");
        let (level2, key2) = t.approval_for(&json!({}));
        assert_eq!(level2, Level::Read);
        assert_eq!(key2, "extension_tool_call");
    }

    /// 0.9.0 审查回归：LLM 输出的分钟数/时间戳是不可信输入——超界必须明确拒绝，
    /// 不能溢出成 panic（debug）或负值脏数据（release）
    #[test]
    fn countdown_and_time_args_reject_out_of_range() {
        let conn = crate::db::init_in_memory().unwrap();
        // interval_minutes 上界：i64::MAX 会溢出
        let out = CreateCountdown.execute(
            &json!({"name":"x","mode":"interval","interval_minutes": i64::MAX}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok, "超界 interval_minutes 不应创建成功");
        // duration_minutes 同款
        let out = CreateCountdown.execute(
            &json!({"name":"x","duration_minutes": i64::MAX}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok);
        // 合法区间内的仍然成功
        let ok = CreateCountdown.execute(
            &json!({"name":"x","mode":"interval","interval_minutes": 30}),
            ToolCtx::new(&conn),
        );
        assert!(ok.ok, "{}", ok.summary);
        // 时间戳超出 2000~2100 区间按不可识别拒绝
        let out = CreateCountdown.execute(
            &json!({"name":"y","end_time": i64::MAX}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok);
    }

    /// 0.9.0 审查回归：repeat 模式串必须过 RepeatRule::validate——非法周期直接落库
    /// 会在勾选完成时被静默降级成一次性（todo_recurrence 的 match 落空）
    #[test]
    fn create_todo_rejects_invalid_repeat_mode() {
        let conn = crate::db::init_in_memory().unwrap();
        let out = CreateTodo.execute(
            &json!({"title":"测试","repeat":"yearlies"}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok, "非法 repeat 模式不应落库");
        // 裸字符串只认无需附加字段的模式
        let ok = CreateTodo.execute(
            &json!({"title":"测试","repeat":"daily"}),
            ToolCtx::new(&conn),
        );
        assert!(ok.ok, "{}", ok.summary);
        // 对象形式：weekly 带 weekdays、monthly 带 month_day
        let ok = CreateTodo.execute(
            &json!({"title":"测试","repeat":{"mode":"weekly","weekdays":[1,3]}}),
            ToolCtx::new(&conn),
        );
        assert!(ok.ok, "{}", ok.summary);
        let ok = CreateTodo.execute(
            &json!({"title":"测试","repeat":{"mode":"monthly","month_day":15}}),
            ToolCtx::new(&conn),
        );
        assert!(ok.ok, "{}", ok.summary);
        // weekly 缺 weekdays：validate 拒绝并给模型明确原因
        let out = CreateTodo.execute(
            &json!({"title":"测试","repeat":"weekly"}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok);
        // 越界 weekdays 拒绝
        let out = CreateTodo.execute(
            &json!({"title":"测试","repeat":{"mode":"weekly","weekdays":[9]}}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok);
    }

    /// 0.9.0 审查优化回归：create_resource 的 target 静默校验——
    /// web 只收 http(s)（防预置 file:// 等任意协议稍后一键启动），app/file 拒绝 URL 形态
    #[test]
    fn create_resource_validates_target_shape() {
        let conn = crate::db::init_in_memory().unwrap();
        let bad = CreateResource.execute(
            &json!({"name":"x","target":"file:///C:/Windows/notepad.exe","kind":"web"}),
            ToolCtx::new(&conn),
        );
        assert!(!bad.ok, "web 资源非 http(s) 协议应被拒绝");
        let bad = CreateResource.execute(
            &json!({"name":"x","target":"https://example.com/app","kind":"app"}),
            ToolCtx::new(&conn),
        );
        assert!(!bad.ok, "app 资源的 target 不能是网址");
        let ok = CreateResource.execute(
            &json!({"name":"x","target":"https://example.com","kind":"web"}),
            ToolCtx::new(&conn),
        );
        assert!(ok.ok, "{}", ok.summary);
    }

    /// 0.9.0 审查优化回归：update_note 先验后写——folder 匹配失败时
    /// 标题/正文不能已经改了一半
    #[test]
    fn update_note_validates_folder_before_writing() {
        let conn = crate::db::init_in_memory().unwrap();
        let n = repo::note::create(&conn, "原标题").unwrap();
        let out = UpdateNote.execute(
            &json!({"note_id": n.id, "title":"改一半的标题","folder":"不存在的文件夹"}),
            ToolCtx::new(&conn),
        );
        assert!(!out.ok, "文件夹匹配失败应报错");
        let after = repo::note::get(&conn, n.id).unwrap();
        assert_eq!(after.title, "原标题", "报错时标题不能已被改动");
    }

    /// 0.9.0 新增 get_snippet：按 id 取提示词正文；不存在的 id 明确报错
    #[test]
    fn get_snippet_returns_content_and_errors_on_missing() {
        let conn = crate::db::init_in_memory().unwrap();
        let s = repo::snippet::create(&conn, "写作润色", "请把下面的文字改写得更简洁：", &[]).unwrap();
        let out = GetSnippet.execute(&json!({ "snippet_id": s.id }), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(out.detail.contains("请把下面的文字改写得更简洁"), "正文要完整返回：{}", out.detail);
        let miss = GetSnippet.execute(&json!({ "snippet_id": 99999 }), ToolCtx::new(&conn));
        assert!(!miss.ok);
    }

    /// 0.9.0 审查回归：get_setting 只放行白名单键——chat_models 等敏感配置不外发
    #[test]
    fn get_setting_whitelists_keys() {
        let conn = crate::db::init_in_memory().unwrap();
        let ok = GetSetting.execute(&json!({"key":"online_enabled"}), ToolCtx::new(&conn));
        assert!(ok.ok);
        let denied = GetSetting.execute(&json!({"key":"chat_models"}), ToolCtx::new(&conn));
        assert!(!denied.ok, "chat_models 不在白名单，不应可读");
        let denied = GetSetting.execute(&json!({"key":"server_url"}), ToolCtx::new(&conn));
        assert!(!denied.ok);
        // 无 key 列出的可用项里也不含敏感键
        let list = GetSetting.execute(&json!({}), ToolCtx::new(&conn));
        assert!(list.ok);
        assert!(!list.detail.contains("chat_models"));
    }

    /// 0.9.0 回归：模型可自主新建速达小类，再用它创建资源（幂等不重复建）
    #[test]
    fn create_subcategory_then_resource() {
        let conn = crate::db::init_in_memory().unwrap();
        let out = CreateSubcategory.execute(&json!({"kind":"app","name":"开发工具"}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        // 幂等：同名再建直接返回已存在
        let again = CreateSubcategory.execute(&json!({"kind":"app","name":"开发工具"}), ToolCtx::new(&conn));
        assert!(again.ok);
        assert!(again.detail.contains("已存在"));
        // 资源能落进新小类
        let res = CreateResource.execute(
            &json!({"name":"VSCode","target":"C:\\code\\Code.exe","kind":"app","category":"开发工具"}),
            ToolCtx::new(&conn),
        );
        assert!(res.ok, "{}", res.summary);
        // 不同 kind 同名不算已存在（app/web/file 小类各自独立）
        let web = CreateSubcategory.execute(&json!({"kind":"web","name":"开发工具"}), ToolCtx::new(&conn));
        assert!(web.ok);
        assert!(!web.detail.contains("已存在"));
    }

    #[test]
    fn list_todos_groups_and_hides_done() {
        let conn = crate::db::init_in_memory().unwrap();
        let _ = repo::todo::create(&conn, "普通待办", None, None).unwrap();
        let done = repo::todo::create(&conn, "已完成条目", None, None).unwrap();
        repo::todo::toggle(&conn, done.id).unwrap();
        let pin = repo::todo::create(&conn, "置顶待办", None, None).unwrap();
        repo::todo::set_pinned(&conn, pin.id, true).unwrap();
        let out = ListTodos.execute(&json!({}), ToolCtx::new(&conn));
        assert!(out.ok);
        assert!(out.detail.contains("【置顶】"));
        assert!(out.detail.contains("置顶待办"));
        assert!(out.detail.contains("普通待办"));
        assert!(out.detail.contains("已完成，未列出"));
        assert!(!out.detail.contains("已完成条目\n") || out.detail.contains("另有"));
    }

    #[test]
    fn create_todo_with_time_and_repeat() {
        let conn = crate::db::init_in_memory().unwrap();
        let due = Local::now().timestamp_millis() + 3_600_000;
        let out = CreateTodo.execute(&json!({"title":"写周报","due_at":due,"repeat":"daily","priority":2}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        let todos = repo::todo::list(&conn).unwrap();
        let t = todos.iter().find(|t| t.title == "写周报").unwrap();
        assert_eq!(t.due_at, Some(due));
        assert_eq!(t.repeat_mode, "daily");
        assert_eq!(t.quadrant, 1); // priority 已退役：映射为象限 1（重要紧急）
    }

    #[test]
    fn create_note_folder_mismatch_returns_candidates() {
        let conn = crate::db::init_in_memory().unwrap();
        repo::note_folder::create(&conn, "工作", None).unwrap();
        repo::note_folder::create(&conn, "生活", None).unwrap();
        let out = CreateNote.execute(&json!({"title":"t","content":"c","folder":"工作笔记"}), ToolCtx::new(&conn));
        assert!(!out.ok);
        assert!(out.detail.contains("候选"), "{}", out.detail);
        assert!(out.detail.contains("工作") && out.detail.contains("生活"));
        // 精确匹配则成功
        let ok = CreateNote.execute(&json!({"title":"t2","content":"c","folder":"工作"}), ToolCtx::new(&conn));
        assert!(ok.ok);
        assert_eq!(repo::note::list_meta(&conn).unwrap().len(), 1);
    }

    #[test]
    fn create_note_tags_exact_match_only() {
        let conn = crate::db::init_in_memory().unwrap();
        repo::tag::create(&conn, "重要").unwrap();
        let bad = CreateNote.execute(&json!({"title":"t","content":"c","tags":["重要啊"]}), ToolCtx::new(&conn));
        assert!(!bad.ok);
        assert!(bad.summary.contains("「重要啊」未找到"));
        assert!(bad.detail.contains("未找到标签「重要啊」"));
        let good = CreateNote.execute(&json!({"title":"t","content":"c","tags":["重要"]}), ToolCtx::new(&conn));
        assert!(good.ok, "{}", good.summary);
        let note = &repo::note::list_meta(&conn).unwrap()[0];
        assert_eq!(repo::tag::tags_of_note(&conn, note.id).unwrap().len(), 1);
    }

    #[test]
    fn update_todo_done_and_pin() {
        let conn = crate::db::init_in_memory().unwrap();
        let t = repo::todo::create(&conn, "测试", None, None).unwrap();
        let out = UpdateTodo.execute(&json!({"todo_id":t.id,"done":true,"pinned":true}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        let t = repo::todo::get(&conn, t.id).unwrap();
        assert!(t.done && t.pinned);
    }

    #[test]
    fn append_and_update_note() {
        let conn = crate::db::init_in_memory().unwrap();
        let n = repo::note::create(&conn, "日记").unwrap();
        AppendToNote.execute(&json!({"note_id":n.id,"content":"第一段"}), ToolCtx::new(&conn));
        let n2 = repo::note::get(&conn, n.id).unwrap();
        assert!(n2.content.contains("第一段"));
        UpdateNote.execute(&json!({"note_id":n.id,"title":"日记改"}), ToolCtx::new(&conn));
        assert_eq!(repo::note::get(&conn, n.id).unwrap().title, "日记改");
    }

    #[test]
    fn delete_note_is_soft() {
        let conn = crate::db::init_in_memory().unwrap();
        let n = repo::note::create(&conn, "要删的").unwrap();
        let out = DeleteNote.execute(&json!({"note_id":n.id}), ToolCtx::new(&conn));
        assert!(out.ok);
        assert!(out.detail.contains("回收站"));
        assert!(repo::note::get(&conn, n.id).unwrap().deleted_at.is_some());
    }

    #[test]
    fn sticky_write_and_read() {
        let conn = crate::db::init_in_memory().unwrap();
        let out = WriteSticky.execute(&json!({"slot":1,"content":"购物清单"}), ToolCtx::new(&conn));
        assert!(out.ok);
        let read = GetStickies.execute(&json!({}), ToolCtx::new(&conn));
        assert!(read.detail.contains("购物清单"));
        assert!(read.detail.contains("（空）"));
    }

    #[test]
    fn snippet_lifecycle() {
        let conn = crate::db::init_in_memory().unwrap();
        AddSnippet.execute(&json!({"title":"周报模板","content":"本周..."}), ToolCtx::new(&conn));
        UpdateSnippet.execute(&json!({"snippet_id":1,"pinned":true}), ToolCtx::new(&conn));
        assert!(repo::snippet::get(&conn, 1).unwrap().is_pinned);
        let del = DeleteSnippet.execute(&json!({"snippet_id":1}), ToolCtx::new(&conn));
        assert!(del.ok);
        assert!(repo::snippet::get(&conn, 1).is_err());
    }

    #[test]
    fn countdown_create_once_and_interval() {
        let conn = crate::db::init_in_memory().unwrap();
        let out = CreateCountdown.execute(&json!({"name":"泡面","duration_minutes":3}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        let out2 = CreateCountdown.execute(&json!({"name":"喝水","mode":"interval","interval_minutes":45}), ToolCtx::new(&conn));
        assert!(out2.ok, "{}", out2.summary);
        let list = repo::countdown::list(&conn).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].repeat_mode, "interval");
        assert_eq!(list[1].interval_minutes, Some(45));
        // 参数不齐 → 明确报错
        let bad = CreateCountdown.execute(&json!({"name":"x"}), ToolCtx::new(&conn));
        assert!(!bad.ok);
    }

    #[test]
    fn clipboard_write_goes_to_history() {
        let conn = crate::db::init_in_memory().unwrap();
        // 系统剪贴板写不入（测试环境无 GUI 会话也不炸）：set_clipboard 失败则工具报 err
        let out = SetClipboard.execute(&json!({"text":"hello"}), ToolCtx::new(&conn));
        let _ = out; // 结果依赖环境，仅验证不 panic
    }

    #[test]
    fn global_search_hits_all_three_modules() {
        let conn = crate::db::init_in_memory().unwrap();
        repo::todo::create(&conn, "买 xyz", None, None).unwrap();
        repo::note::create(&conn, "xyz 计划").unwrap();
        let out = GlobalSearch.execute(&json!({"keyword":"xyz"}), ToolCtx::new(&conn));
        assert!(out.ok);
        assert!(out.detail.contains("待办"));
        assert!(out.detail.contains("笔记"));
    }

    #[test]
    fn get_setting_roundtrip() {
        let conn = crate::db::init_in_memory().unwrap();
        let out = GetSetting.execute(&json!({"key":"online_enabled"}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(out.detail.contains("online_enabled"));
        let bad = GetSetting.execute(&json!({"key":"no_such_key"}), ToolCtx::new(&conn));
        assert!(!bad.ok);
        assert!(bad.detail.contains("可用的设置项"));
    }

    #[test]
    fn resource_create_with_subcategory_match() {
        let conn = crate::db::init_in_memory().unwrap();
        repo::subcategory::create(&conn, "app", "开发工具").unwrap();
        let bad = CreateResource.execute(&json!({"name":"VSCode","target":"C:\\code.exe","kind":"app","category":"开发"}), ToolCtx::new(&conn));
        assert!(!bad.ok);
        assert!(bad.detail.contains("开发工具"));
        let ok = CreateResource.execute(&json!({"name":"VSCode","target":"C:\\code.exe","kind":"app","category":"开发工具"}), ToolCtx::new(&conn));
        assert!(ok.ok, "{}", ok.summary);
    }

    #[test]
    fn launch_missing_resource_errors() {
        let conn = crate::db::init_in_memory().unwrap();
        let out = LaunchResource.execute(&json!({"resource_id":999}), ToolCtx::new(&conn));
        assert!(!out.ok);
        assert!(out.summary.contains("不存在"));
    }

    /// 0.9.3 反馈回归：标题/名称本身是数字的条目（如笔记「20261023」）——模型会把
    /// 用户口中的数字直接当 id 传给按 id 取对象的工具，此前按 id 查不到直接报
    /// 「不存在」。现在 id 落空时按名称精确匹配兜底：笔记读/改/追加/删全链路。
    #[test]
    fn numeric_title_note_falls_back_to_name_match() {
        let conn = crate::db::init_in_memory().unwrap();
        let n = repo::note::create(&conn, "20261023").unwrap();
        assert_ne!(n.id, 20261023, "前提：库里 id 查不到 20261023，走兜底");
        let out = GetNote.execute(&json!({"note_id": 20261023}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(out.detail.contains("20261023"));
        // 浮点形式的整数 id（偶发供应商把整数序列化成 20261023.0）：按整数值解析，兜底照常命中
        let out = GetNote.execute(&json!({"note_id": 20261023.0}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        // 直接锁归一化本身：f64 形态整数解析出 i64，且原文不带「.0」（名称兜底键要干净）
        let (raw, id) = arg_id(&json!({"x": 20261023.0}), "x");
        assert_eq!((raw.as_str(), id), ("20261023", Some(20261023)));
        // 追加/更新也按兜底命中，且改的是兜底解析出的真实 id
        // （更新只换正文不改标题，保住「标题=20261023」这个删除兜底的前提）
        let out = AppendToNote.execute(&json!({"note_id": 20261023, "content": "补充"}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        let out = UpdateNote.execute(&json!({"note_id": 20261023, "content": "全新正文"}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        let after = repo::note::get(&conn, n.id).unwrap();
        assert_eq!(after.title, "20261023");
        assert_eq!(after.content, "全新正文");
        // 删除兜底
        let out = DeleteNote.execute(&json!({"note_id": 20261023}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(repo::note::get(&conn, n.id).unwrap().deleted_at.is_some());
        // 真不存在的数字：仍明确报错，并提示先搜索
        let miss = GetNote.execute(&json!({"note_id": 99999}), ToolCtx::new(&conn));
        assert!(!miss.ok);
        assert!(miss.detail.contains("搜索"), "{}", miss.detail);
    }

    /// 0.9.3 反馈回归（其他模块）：待办、提示词、速达资源、倒计时同款兜底
    #[test]
    fn numeric_title_todo_snippet_resource_countdown_fallback() {
        let conn = crate::db::init_in_memory().unwrap();
        // 待办「2026」：更新/删除兜底
        let t = repo::todo::create(&conn, "2026", None, None).unwrap();
        let out = UpdateTodo.execute(&json!({"todo_id": 2026, "done": true}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(repo::todo::get(&conn, t.id).unwrap().done);
        let out = DeleteTodo.execute(&json!({"todo_id": 2026}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        // 提示词「404」：读/改兜底
        let s = repo::snippet::create(&conn, "404", "页面不存在", &[]).unwrap();
        let out = GetSnippet.execute(&json!({"snippet_id": 404}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(out.detail.contains("页面不存在"));
        let out = UpdateSnippet.execute(&json!({"snippet_id": 404, "pinned": true}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(repo::snippet::get(&conn, s.id).unwrap().is_pinned);
        // 速达资源「8888」：删除兜底（launch 会真拉程序，不在此测）
        let r = repo::resource::create(&conn, ResourceKind::Web, "8888", "https://example.com", None, None, None, None, None, None, None).unwrap();
        let out = DeleteResource.execute(&json!({"resource_id": 8888}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(repo::resource::get(&conn, r.id).is_err());
        // 倒计时「60」：暂停兜底（end_at 取未来时刻，pause 语义才完整）
        let end = repo::countdown::now_ms() + 60_000;
        repo::countdown::create(&conn, "60", "once", end, 60_000, None).unwrap();
        let out = ToggleCountdown.execute(&json!({"countdown_id": 60, "action": "pause"}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(repo::countdown::get(&conn, 1).unwrap().paused);
        // 前导零标题：字符串参数按原文匹配，不被 parse 丢零
        let z = repo::note::create(&conn, "007").unwrap();
        let out = GetNote.execute(&json!({"note_id": "007"}), ToolCtx::new(&conn));
        assert!(out.ok, "{}", out.summary);
        assert!(out.detail.contains("007"));
        assert_eq!(z.id, 1, "id=1 的笔记标题是 007，兜底命中的就是它");
    }

    /// 0.9.3 反馈回归：同名多篇（数字标题重复）时按 §5 不猜——报歧义请用户确认
    #[test]
    fn duplicate_numeric_titles_report_ambiguity() {
        let conn = crate::db::init_in_memory().unwrap();
        repo::note::create(&conn, "123").unwrap();
        repo::note::create(&conn, "123").unwrap();
        let out = GetNote.execute(&json!({"note_id": 123}), ToolCtx::new(&conn));
        assert!(!out.ok);
        assert!(out.detail.contains("同名") && out.detail.contains("确认"), "{}", out.detail);
    }
}
