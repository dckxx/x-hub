//! 工具注册表（计划 §5，#t44 增量 2）：trait + 过滤 + schema 组装。
//!
//! 30 个内置工具在 #t45 落地——本模块只定契约：
//! - `AgentTool`：同步 `execute`（本机 DB/文件操作都是同步的，没必要引入 async trait），
//!   结果统一 `ToolOutcome`（summary 给 UI 卡片，detail 原文回给模型）。
//! - `ToolRegistry::schemas_for(mode)`：按权限档过滤后组装 OpenAI tools 数组。
//!   ReadOnly 只下发读工具（写/危险**根本不进列表**，模型无从调用——§5 第一道防线；
//!   循环里 `decide()` 的 Denied 是第二道兜底）。

use futures_util::future::BoxFuture;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::Value;

use super::approval::{Level, PermissionMode};
use crate::kb::KbScope;

/// 工作区文件改动类型（产物卡片的图标与文案据此选）
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileChangeKind {
    Created,
    Modified,
    Deleted,
    Moved,
}

/// 一次文件改动的结构化记录（ADR 0018 回合产物）：写删工具执行成功时附在 `ToolOutcome` 上，
/// 回合内按文件聚合（`TurnArtifacts::record_file_change`）后随 TurnDone 推给界面渲染
/// 「已编辑 N 个文件 +a -b」产物卡片；同时随 tool 消息落库（`chat_messages.meta`），
/// 重开会话时按 turn 还原。行数是行级 diff 口径（`diff_line_counts`），不是 git numstat。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    /// 相对工作区根的展示路径（与工具 summary 口径一致）
    pub path: String,
    /// 绝对路径（界面点击打开用；聚合时按它判同一文件）
    pub abs: String,
    pub kind: FileChangeKind,
    /// 新增 / 删除的行数（moved / 删目录为 0）
    pub added: usize,
    pub removed: usize,
    /// moved 的原路径（相对根）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// moved 的原绝对路径：聚合判重的第二把钥匙——先按 `abs` 找，找不到再按它找，
    /// 「先 edit 再 rename」才不会把同一个文件拆成两条产物
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_abs: Option<String>,
}

/// 行级 diff 代价上限（两侧行数之积）：超过则不算 LCS，退化为「全删全加」的保守上界
///（4000 × 4000 的 DP 在 Rust 里约几十毫秒，再大就不值得让一次写文件等它）
pub const DIFF_MAX_CELLS: usize = 16_000_000;

/// 行级 diff 的增删行数（产物卡片 +N -M）：LCS 长度 L → added = new − L，removed = old − L。
/// 只要 L 的值、不要具体哪些行，滚动数组即可。空串按 0 行计（`lines()` 口径）。
pub fn diff_line_counts(old: &str, new: &str) -> (usize, usize) {
    // 行尾 \r 归一：磁盘读出的 CRLF 与模型给的 LF 比，不归一会把整篇算成「改了」
    let o = lines_crlf(old);
    let n = lines_crlf(new);
    if o.is_empty() {
        return (n.len(), 0);
    }
    if n.is_empty() {
        return (0, o.len());
    }
    if o == n {
        return (0, 0);
    }
    if o.len().saturating_mul(n.len()) > DIFF_MAX_CELLS {
        return (n.len(), o.len());
    }
    let l = lcs_len(&o, &n);
    (n.len() - l, o.len() - l)
}

/// 按行切分并剥掉行尾 `\r`（diff 比较口径）
fn lines_crlf(s: &str) -> Vec<&str> {
    s.lines().map(|l| l.trim_end_matches('\r')).collect()
}

/// 两个行序列的最长公共子序列长度（滚动数组，内存 O(min(n, m))）
fn lcs_len(a: &[&str], b: &[&str]) -> usize {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    // dp[j] = 上一行在列 j 的 LCS 长度；j 从 1 起，dp[0] 恒 0
    let mut dp = vec![0usize; short.len() + 1];
    for &x in long {
        let mut diag = 0; // dp[i-1][j-1]
        for (j, &y) in short.iter().enumerate() {
            let up = dp[j + 1];
            if x == y {
                dp[j + 1] = diag + 1;
            } else if dp[j] > up {
                dp[j + 1] = dp[j];
            }
            diag = up;
        }
    }
    dp[short.len()]
}

/// 一次工具执行的结果：`ok` 决定 tool 消息状态（ok/error）；`summary` 一句话给 UI；
/// `detail` 完整结果给模型（读类工具的正文明细都放这里）；`file_change` 是写删工具
/// 成功时附带的工作区文件改动（回合聚合为产物卡片，见 `FileChange`）。
#[allow(dead_code)] // ok() 由 #t45 的工具实现使用
pub struct ToolOutcome {
    pub ok: bool,
    pub summary: String,
    pub detail: String,
    pub file_change: Option<FileChange>,
}

impl ToolOutcome {
    #[allow(dead_code)] // #t45 的工具实现使用
    pub fn ok(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        ToolOutcome { ok: true, summary: summary.into(), detail: detail.into(), file_change: None }
    }

    pub fn err(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        ToolOutcome { ok: false, summary: summary.into(), detail: detail.into(), file_change: None }
    }

    /// 附上工作区文件改动（写删工具成功路径用）
    pub fn with_file_change(mut self, fc: FileChange) -> Self {
        self.file_change = Some(fc);
        self
    }
}

/// 工具执行上下文：执行时才借用连接（注册表是全局单例，连接随调用传入）。
/// #t45 若需要更多环境（数据目录、AppConfig 只读快照），在此扩字段。
pub struct ToolCtx<'a> {
    #[allow(dead_code)] // #t45 的工具实现读取；本增量只有测试假工具
    pub conn: &'a Connection,
    /// 回合取消判定。长等待类工具（网络请求）应在等待循环里轮询它，
    /// 让用户点「停止」后不必等请求超时。
    cancel: Option<&'a dyn Fn() -> bool>,
    /// 本轮知识库范围：由 send_agent_message 的 `kb.scope` 注入（普通对话为 None）。
    /// `kb_search` 只能用这个 scope 过滤，模型传不了 scope。
    pub kb_scope: Option<&'a KbScope>,
    /// 本轮用户原文（`semantic_query` 缺省时的向量检索查询）。
    pub kb_user_query: Option<&'a str>,
    /// 会话所属工作区根（ADR 0018）：文件 / bash 工具的唯一作用域；None = 无工作区，工具应报错
    pub workspace_root: Option<&'a Path>,
    /// 无 git 工作区的文件级快照目录：写删工具在改动前把目标复制进去（保留相对路径）；有 git 时为 None
    pub snapshot_dir: Option<&'a Path>,
    /// 内存态任务清单（ADR 0018）：task_* 工具读写；None = 无（测试 / 非循环调用）
    pub tasks: Option<&'a Arc<Mutex<Vec<crate::chat::TaskItem>>>>,
    /// 当前会话 id（search_history 用它限定检索范围）；None = 无会话上下文（测试 / 非循环调用）
    pub session_id: Option<i64>,
}

impl<'a> ToolCtx<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        ToolCtx {
            conn,
            cancel: None,
            kb_scope: None,
            kb_user_query: None,
            workspace_root: None,
            snapshot_dir: None,
            tasks: None,
            session_id: None,
        }
    }

    pub fn with_kb(mut self, scope: Option<&'a KbScope>, user_query: Option<&'a str>) -> Self {
        self.kb_scope = scope;
        self.kb_user_query = user_query;
        self
    }

    /// 注入回合取消判定（生产路径由 turn 循环传入）。
    pub fn with_cancel(mut self, cancel: &'a dyn Fn() -> bool) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|f| f())
    }

    /// 注入工作区（ADR 0018）：文件 / bash 工具的作用域 + 无 git 时的快照目录
    pub fn with_workspace(mut self, root: &'a Path, snapshot_dir: Option<&'a Path>) -> Self {
        self.workspace_root = Some(root);
        self.snapshot_dir = snapshot_dir;
        self
    }

    /// 注入内存态任务清单（ADR 0018）
    pub fn with_tasks(mut self, tasks: &'a Arc<Mutex<Vec<crate::chat::TaskItem>>>) -> Self {
        self.tasks = Some(tasks);
        self
    }

    /// 注入当前会话（历史检索工具的作用域）
    pub fn with_session(mut self, session_id: i64) -> Self {
        self.session_id = Some(session_id);
        self
    }
}

/// 内置工具的统一契约（#t45 逐个实现并注册）
pub trait AgentTool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn level(&self) -> Level;
    /// 参数 JSON Schema（object），随请求下发给模型
    fn parameters(&self) -> Value;
    /// 审批档位与会话级授权键（turn 循环在 decide 前调用）。
    /// 默认 = 静态档位 + 工具名；extension_tool_call 覆写为「目标扩展工具的声明档 +
    /// 带 ext/tool 的键」，让 Ask 档「本会话内允许」按目标细粒度生效
    fn approval_for(&self, _args: &Value) -> (Level, String) {
        (self.level(), self.name().to_string())
    }
    /// 需要会话有工作区才下发（ADR 0018：文件 / bash 工具）。无工作区的会话根本看不到这些 schema——
    /// 省 token、防模型空调；会话创建时按有无工作区定一次，会话内 tools 数组稳定（前缀缓存）
    fn needs_workspace(&self) -> bool {
        false
    }
    /// 执行：参数已由循环做 JSON 解析；实现内部自行做字段校验，
    /// 失败返回 `ToolOutcome::err`（作为工具结果回给模型自行纠错，不终止会话）。
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome;

    /// 是否必须走异步执行（如需要网络请求的 kb_search）。为 true 时循环一定调用
    /// `execute_async`，不会在失败后再回退同步 `execute`（避免重复执行/移动 ctx）。
    fn prefers_async(&self) -> bool {
        false
    }

    /// 可选异步执行（网络类工具，如 kb_search 的 Embedding / Rerank）。
    /// 默认 None → 循环回落到同步 `execute`。实现时必须在返回 future 前完成 DB 读写，
    /// 不要把 `ToolCtx` 的 `&Connection` 带进 future（它不是 Sync，会让整轮 future 不 Send）。
    fn execute_async<'a>(&'a self, _args: &'a Value, _ctx: ToolCtx<'a>) -> Option<BoxFuture<'a, ToolOutcome>> {
        None
    }
}

/// 全局工具注册表（lib 启动时注册一次；查询多、注册少，无需读写锁）
pub struct ToolRegistry {
    tools: Vec<Box<dyn AgentTool>>,
}

impl ToolRegistry {
    pub fn empty() -> Self {
        ToolRegistry { tools: Vec::new() }
    }

    #[allow(dead_code)] // #t45 注册内置工具时使用
    pub fn register(&mut self, tool: Box<dyn AgentTool>) {
        // 同名注册是编程错误：直接 panic 暴露（内置表在启动时注册，不该发生）
        assert!(
            self.tools.iter().all(|t| t.name() != tool.name()),
            "重复注册工具: {}",
            tool.name()
        );
        self.tools.push(tool);
    }

    pub fn get(&self, name: &str) -> Option<&dyn AgentTool> {
        self.tools.iter().find(|t| t.name() == name).map(|t| t.as_ref())
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// 按权限档可用的工具（ReadOnly 档只暴露读工具）
    pub fn available(&self, mode: PermissionMode) -> Vec<&dyn AgentTool> {
        self.tools
            .iter()
            .map(|t| t.as_ref())
            .filter(|t| match mode {
                PermissionMode::ReadOnly => t.level() == Level::Read,
                PermissionMode::Ask | PermissionMode::Full => true,
            })
            .collect()
    }

    /// 按权限档可用的工具（ReadOnly 档只暴露读工具）。
    /// `kb_enabled`（知识库开关）决定 `kb_search` 是否下发：关 = 直接不在清单里，
    /// 不止靠提示词让模型自觉别调。
    pub fn available_scoped(&self, mode: PermissionMode, kb_enabled: bool) -> Vec<&dyn AgentTool> {
        self.available(mode)
            .into_iter()
            .filter(|t| kb_enabled || t.name() != "kb_search")
            .collect()
    }

    pub fn schemas_for_scoped(&self, mode: PermissionMode, kb_enabled: bool) -> Vec<Value> {
        self.available_scoped(mode, kb_enabled)
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name(),
                        "description": t.description(),
                        "parameters": t.parameters(),
                    }
                })
            })
            .collect()
    }

    /// 组装 OpenAI tools 数组（空列表时调用方应不下发 tools 字段，省 token）。
    /// 生产走 `schemas_for_in`（按有无工作区过滤）；本函数是「无工作区」的便捷形态，测试与外部复用
    #[allow(dead_code)]
    pub fn schemas_for(&self, mode: PermissionMode) -> Vec<Value> {
        self.schemas_for_in(mode, false)
    }

    /// 同 `schemas_for`，但按「会话是否有工作区」决定是否下发工作区工具（ADR 0018）；
    /// 顺序 = 注册顺序（固定），新工具只追加在末尾。普通对话（非知识库）用。
    pub fn schemas_for_in(&self, mode: PermissionMode, has_workspace: bool) -> Vec<Value> {
        self.schemas_for_turn(mode, has_workspace, false)
    }

    /// 回合实际下发的工具清单：按权限档 + 有无工作区 + 知识库开关三重过滤。
    /// `kb_enabled=false` 时 `kb_search` 不在清单里（第一道闸）；`run_tool` 里的第二道闸兜底。
    /// `kb_enabled=true`（知识库问答模式）时只下发 `kb_search`：不暴露文件 / 笔记 / 待办等工具，
    /// 避免模型去翻工作区或本机数据，答案只基于知识库资料。
    pub fn schemas_for_turn(&self, mode: PermissionMode, has_workspace: bool, kb_enabled: bool) -> Vec<Value> {
        let tools: Vec<&dyn AgentTool> = if kb_enabled {
            self.tools.iter().map(|t| t.as_ref()).filter(|t| t.name() == "kb_search").collect()
        } else {
            self.available_scoped(mode, false)
                .into_iter()
                .filter(|t| has_workspace || !t.needs_workspace())
                .collect()
        };
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name(),
                        "description": t.description(),
                        "parameters": t.parameters(),
                    }
                })
            })
            .collect()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::empty()
    }
}

static REGISTRY: std::sync::OnceLock<ToolRegistry> = std::sync::OnceLock::new();

/// 全局注册表（只读）：启动时注册全部 30 个内置工具（计划 §5 全量表，#t45）。
/// 顺序在 `builtin::register_all` 里固定——tools 数组随每次请求下发，勿乱序。
pub fn global() -> &'static ToolRegistry {
    REGISTRY.get_or_init(|| {
        let mut reg = ToolRegistry::empty();
        super::builtin::register_all(&mut reg);
        // 工作区工具追加在内置工具之后（ADR 0018）：注册顺序即下发顺序，会话内稳定
        super::fs_tools::register_all(&mut reg);
        super::bash_tools::register_all(&mut reg);
        super::task_tools::register_all(&mut reg);
        // 历史检索（2027-01-01）：只读、不依赖工作区，永远在末尾
        super::history_tools::register_all(&mut reg);
        reg
    })
}

/// 回填模型的正文上限（字符数）。2026-12-30 自 2000 提至 50,000：工具对象是笔记/便签/提示词/
/// 扩展 JSON 而非几万行代码，50k 字符基本等于全文，模型不再「只读了前 2000 字」。
/// 界面与落库一律全文（turn.rs::push_tool_result），只有发给模型的消息过这道闸；
/// 上下文体积由 compact.rs 的自动压缩兜底（业界同款：阈值够大 + 压缩，不做翻页）。
pub const MODEL_RESULT_MAX_CHARS: usize = 50_000;

/// 回填模型的正文硬截断（§5 结果长度控制：正文类最多 `MODEL_RESULT_MAX_CHARS` 字；列表条数由各工具自限 20 条）
pub fn cap_for_model(s: &str) -> String {
    let count = s.chars().count();
    if count <= MODEL_RESULT_MAX_CHARS {
        s.to_string()
    } else {
        let head: String = s.chars().take(MODEL_RESULT_MAX_CHARS).collect();
        // 提示固定不含总字数：历史重放时 SQL 层只保留「上限 + 余量」字符，固定文案才能与当轮发送
        // 逐字节一致（否则提示里的总字数不同 → 该工具结果之后的前缀缓存全部 miss）
        format!("{head}…（已截断，全文见界面）")
    }
}

/// 按工具决定回填模型的长度上限：kb_search 要完整返回 top-k 的 500–800 字片段
/// （约 6–12k 字，不能沿用普通正文 2000 字截断，否则等于只给模型看开头两段）。
pub fn cap_for_tool(tool_name: &str, s: &str) -> String {
    if tool_name != "kb_search" {
        return cap_for_model(s);
    }
    let max = crate::kb::search::KB_MODEL_RESULT_MAX_CHARS;
    let count = s.chars().count();
    if count <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        // 提示固定不含总字数（理由同 cap_for_model：历史重放与当轮发送逐字节一致，保前缀缓存）
        format!("{head}…（知识库结果已截断；可缩小 limit 或换更精确的关键词）")
    }
}

/// 工具 → 数据域映射：执行成功的写类工具记录所属域，回合结束由调用方广播
/// 对应刷新事件（0.9.0 修复：agent 改数据后界面无感知）。只列**会改数据**的工具；
/// 纯读工具与 set_clipboard/launch_resource（无持久数据变化）返回 None。
pub fn domain_of(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "create_todo" | "update_todo" | "delete_todo" => Some("todos"),
        "create_note" | "update_note" | "append_to_note" | "delete_note" => Some("notes"),
        "add_snippet" | "update_snippet" | "delete_snippet" => Some("snippets"),
        "write_sticky" => Some("stickies"),
        "create_countdown" | "toggle_countdown" | "delete_countdown" => Some("countdowns"),
        // 0.9.0 修复：速达资源/小类此前不广播刷新——AI 建的资源界面看不到（重启才出现）
        "create_resource" | "delete_resource" | "create_subcategory" => Some("resources"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct FakeRead;
    struct FakeWrite;

    impl AgentTool for FakeRead {
        fn name(&self) -> &'static str {
            "fake_read"
        }
        fn description(&self) -> &'static str {
            "读工具"
        }
        fn level(&self) -> Level {
            Level::Read
        }
        fn parameters(&self) -> Value {
            json!({"type":"object","properties":{}})
        }
        fn execute(&self, _args: &Value, _ctx: ToolCtx) -> ToolOutcome {
            ToolOutcome::ok("ok", "done")
        }
    }

    impl AgentTool for FakeWrite {
        fn name(&self) -> &'static str {
            "fake_write"
        }
        fn description(&self) -> &'static str {
            "写工具"
        }
        fn level(&self) -> Level {
            Level::Write
        }
        fn parameters(&self) -> Value {
            json!({"type":"object","properties":{}})
        }
        fn execute(&self, _args: &Value, _ctx: ToolCtx) -> ToolOutcome {
            ToolOutcome::ok("ok", "done")
        }
    }

    struct FakeKbSearch;

    impl AgentTool for FakeKbSearch {
        fn name(&self) -> &'static str {
            "kb_search"
        }
        fn description(&self) -> &'static str {
            "知识库检索"
        }
        fn level(&self) -> Level {
            Level::Read
        }
        fn parameters(&self) -> Value {
            json!({"type":"object","properties":{}})
        }
        fn execute(&self, _args: &Value, _ctx: ToolCtx) -> ToolOutcome {
            ToolOutcome::ok("ok", "done")
        }
    }

    #[test]
    fn kb_mode_schema_only_exposes_kb_search() {
        let mut reg = ToolRegistry::empty();
        reg.register(Box::new(FakeRead));
        reg.register(Box::new(FakeKbSearch));
        let names = |v: Vec<Value>| -> Vec<String> {
            v.iter().map(|s| s["function"]["name"].as_str().unwrap_or("").to_string()).collect()
        };
        // 知识库模式：无论权限档 / 有无工作区，只下发 kb_search
        assert_eq!(
            names(reg.schemas_for_turn(PermissionMode::ReadOnly, true, true)),
            vec!["kb_search".to_string()]
        );
        assert_eq!(
            names(reg.schemas_for_turn(PermissionMode::ReadOnly, false, true)),
            vec!["kb_search".to_string()]
        );
        // 普通对话：不含 kb_search，普通读工具照常
        let normal = names(reg.schemas_for_turn(PermissionMode::ReadOnly, true, false));
        assert!(normal.contains(&"fake_read".to_string()));
        assert!(!normal.contains(&"kb_search".to_string()));
    }

    #[test]
    fn kb_search_result_uses_larger_cap_so_top_chunks_are_not_cut_to_2000_chars() {
        let long = "知识片段。".repeat(2000); // 10,000 字：低于普通上限（50,000），应原样返回
        let kb = super::cap_for_tool("kb_search", &long);
        assert_eq!(kb, long, "kb_search 的 top-k 全文不能被截断");
        let note = super::cap_for_tool("get_note", &long);
        assert_eq!(note, long, "普通工具在上限内原样全量回填");
        // 超过普通上限才截断（MODEL_RESULT_MAX_CHARS 自 2026-12-30 提到 50,000）
        let over = "知识片段。".repeat(super::MODEL_RESULT_MAX_CHARS / 5 + 1000);
        let note_over = super::cap_for_tool("get_note", &over);
        assert!(note_over.contains("已截断") && note_over.chars().count() < super::MODEL_RESULT_MAX_CHARS + 100);
        let huge = "长".repeat(crate::kb::search::KB_MODEL_RESULT_MAX_CHARS + 500);
        let capped = super::cap_for_tool("kb_search", &huge);
        assert!(capped.chars().count() < crate::kb::search::KB_MODEL_RESULT_MAX_CHARS + 100);
        assert!(capped.contains("知识库结果已截断"));
    }

    #[test]
    fn cap_for_model_truncates_long_text() {
        // 阈值以内（一篇几万字的长笔记）原样全量回填，不再被裁
        let within = "字".repeat(MODEL_RESULT_MAX_CHARS);
        assert_eq!(super::cap_for_model(&within).chars().count(), MODEL_RESULT_MAX_CHARS);
        // 超过阈值才截，并告知总量（全文在界面与库里）
        let long = "字".repeat(MODEL_RESULT_MAX_CHARS + 10_000);
        let capped = super::cap_for_model(&long);
        let n = capped.chars().count();
        assert!(n > MODEL_RESULT_MAX_CHARS && n < MODEL_RESULT_MAX_CHARS + 100, "截断后长度 {n}");
        assert!(capped.contains("已截断"));
        assert_eq!(super::cap_for_model("短文本"), "短文本");
    }
    #[test]
    fn readonly_only_exposes_read_tools() {
        let mut reg = ToolRegistry::empty();
        reg.register(Box::new(FakeRead));
        reg.register(Box::new(FakeWrite));
        assert_eq!(reg.available(PermissionMode::ReadOnly).len(), 1);
        assert_eq!(reg.available(PermissionMode::Ask).len(), 2);

        let schemas = reg.schemas_for(PermissionMode::ReadOnly);
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0]["type"], "function");
        assert_eq!(schemas[0]["function"]["name"], "fake_read");
        assert!(schemas[0]["function"]["parameters"].is_object());
        // Ask/Full 档两把都在列表里
        assert_eq!(reg.schemas_for(PermissionMode::Full).len(), 2);
    }

    #[test]
    fn get_by_name_and_duplicate_register_panics() {
        let mut reg = ToolRegistry::empty();
        reg.register(Box::new(FakeRead));
        assert!(reg.get("fake_read").is_some());
        assert!(reg.get("nope").is_none());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reg.register(Box::new(FakeRead));
        }));
        assert!(result.is_err(), "重复注册应 panic");
    }

    #[test]
    fn outcome_helpers() {
        let o = ToolOutcome::ok("查到 3 条", "明细");
        assert!(o.ok && o.summary == "查到 3 条" && o.detail == "明细");
        let e = ToolOutcome::err("失败", "原因");
        assert!(!e.ok);
        assert!(o.file_change.is_none() && e.file_change.is_none());
    }

    #[test]
    fn diff_line_counts_is_lcs_based() {
        // 完全相同 → 0/0
        assert_eq!(diff_line_counts("a\nb\nc", "a\nb\nc"), (0, 0));
        // 新建（旧为空）→ 全部是新增
        assert_eq!(diff_line_counts("", "a\nb"), (2, 0));
        // 清空 → 全部是删除
        assert_eq!(diff_line_counts("a\nb", ""), (0, 2));
        // 中间插一行：1 增 0 删
        assert_eq!(diff_line_counts("a\nc", "a\nb\nc"), (1, 0));
        // 改一行：1 增 1 删（LCS = a, c）
        assert_eq!(diff_line_counts("a\nb\nc", "a\nB\nc"), (1, 1));
        // 两边各加不同行
        assert_eq!(diff_line_counts("x\na", "a\ny"), (1, 1));
        // 末尾换行不产生空行（lines() 口径）
        assert_eq!(diff_line_counts("a\nb\n", "a\nb"), (0, 0));
        // CRLF 与 LF 同一行：不算改动；仅改一行的 CRLF 文件覆写为 LF 也只显示真实改动
        assert_eq!(diff_line_counts("a\r\nb\r\nc\r\n", "a\nb\nc\n"), (0, 0));
        assert_eq!(diff_line_counts("a\r\nb\r\nc\r\n", "a\nB\nc\n"), (1, 1));
        // 超过代价上限退化为保守上界：全删全加
        let big_old = "old\n".repeat(5000);
        let big_new = "new\n".repeat(4000);
        assert_eq!(diff_line_counts(&big_old, &big_new), (4000, 5000));
    }

    #[test]
    fn file_change_serializes_camel_case() {
        let fc = FileChange {
            path: "src/a.rs".into(),
            abs: "C:\\w\\src\\a.rs".into(),
            kind: FileChangeKind::Moved,
            added: 0,
            removed: 0,
            from: Some("src/b.rs".into()),
            from_abs: Some(r"C:\w\src\b.rs".into()),
        };
        let v = serde_json::to_value(&fc).unwrap();
        assert_eq!(v["kind"], "moved");
        assert_eq!(v["from"], "src/b.rs");
        assert_eq!(v["fromAbs"], r"C:\w\src\b.rs");
        // 无 from 时不输出该键（落库 meta 更紧凑）
        let fc2 = FileChange { kind: FileChangeKind::Created, from: None, ..fc.clone() };
        let v2 = serde_json::to_value(&fc2).unwrap();
        assert!(v2.get("from").is_none());
        let fc3 = FileChange { from_abs: None, ..fc.clone() };
        assert!(serde_json::to_value(&fc3).unwrap().get("fromAbs").is_none());
        // 可反序列化（落库 meta 回读）
        let back: FileChange = serde_json::from_value(v).unwrap();
        assert_eq!(back, fc);
    }
}
