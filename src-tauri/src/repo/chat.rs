use crate::models::{ChatMessage, ChatSession};
use crate::repo::now;
use rusqlite::{params, Connection, OptionalExtension, Result};

const SESSION_COLS: &str =
    "id, title, model_name, created_at, updated_at, tokens_input, tokens_output, tokens_cache_read, tokens_reasoning, elapsed_ms, kb_scope, compacted_summary, compacted_before_msg_id, workspace_id, memory_note_id, kind, thinking_mode, last_input_tokens, last_tool_context_tokens";

const MESSAGE_COLS: &str =
    "id, session_id, turn_id, role, content, tool_calls, tool_call_id, tool_name, tool_status, hidden, attachments, meta, reasoning, created_at";

pub fn list_sessions(conn: &Connection) -> Result<Vec<ChatSession>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {SESSION_COLS} FROM chat_sessions ORDER BY updated_at DESC"
    ))?;
    let rows = stmt.query_map([], row_to_session)?;
    rows.collect()
}

pub fn get_session(conn: &Connection, id: i64) -> Result<ChatSession> {
    let mut s = conn.query_row(
        &format!("SELECT {SESSION_COLS} FROM chat_sessions WHERE id = ?1"),
        params![id],
        row_to_session,
    )?;
    // 记忆笔记是权威（用户可能编辑过）：有内容就覆盖 compacted_summary，注入与界面都用笔记当前版本；
    // 笔记被删 / 清空时保留列里的降级副本（压缩已覆盖的历史不会再进上下文，必须有东西兜底）
    if let Some(content) = super::note::memory_note_content(conn, s.memory_note_id)? {
        s.compacted_summary = content;
    }
    Ok(s)
}

// 新建会话（归默认工作区的便捷形态，测试与非工作区调用方用；生产按会话所属工作区走 create_session_in）
#[allow(dead_code)]
pub fn create_session(conn: &Connection, title: &str, model_name: &str) -> Result<ChatSession> {
    let ws = super::workspace::get_default(conn)?;
    create_session_in(conn, ws.id, "chat", title, model_name)
}

/// 在指定工作区下新建会话（ADR 0018：会话创建时固定归属）；`create_session` 是「归默认工作区」的便捷封装
pub fn create_session_in(
    conn: &Connection,
    workspace_id: i64,
    kind: &str,
    title: &str,
    model_name: &str,
) -> Result<ChatSession> {
    let ts = now();
    conn.execute(
        "INSERT INTO chat_sessions (title, model_name, workspace_id, kind, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![title, model_name, workspace_id, kind, ts],
    )?;
    get_session(conn, conn.last_insert_rowid())
}

pub fn touch_session(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET updated_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    Ok(())
}

pub fn rename_session(conn: &Connection, id: i64, title: &str) -> Result<ChatSession> {
    conn.execute(
        "UPDATE chat_sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
        params![title, now(), id],
    )?;
    get_session(conn, id)
}

pub fn set_session_model(conn: &Connection, id: i64, model_name: &str) -> Result<ChatSession> {
    conn.execute(
        "UPDATE chat_sessions SET model_name = ?1, updated_at = ?2 WHERE id = ?3",
        params![model_name, now(), id],
    )?;
    get_session(conn, id)
}

/// 设置会话级知识库范围（NULL = 关闭）。不改 updated_at：切开关不应把会话顶到列表最前。
pub fn set_session_kb_scope(conn: &Connection, id: i64, scope: Option<&str>) -> Result<ChatSession> {
    conn.execute(
        "UPDATE chat_sessions SET kb_scope = ?1 WHERE id = ?2",
        params![scope, id],
    )?;
    get_session(conn, id)
}

/// 会话级推理等级（'' = 跟随模型配置）。不改 updated_at：切等级不应把会话顶到列表最前。
pub fn set_session_thinking_mode(conn: &Connection, id: i64, mode: &str) -> Result<ChatSession> {
    conn.execute(
        "UPDATE chat_sessions SET thinking_mode = ?1 WHERE id = ?2",
        params![mode, id],
    )?;
    get_session(conn, id)
}

/// 记录最近一次模型调用的输入 token 数（含缓存；上下文比例用）。不改 updated_at（仅展示统计）。
pub fn set_session_last_input_tokens(conn: &Connection, id: i64, tokens: i64) -> Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET last_input_tokens = ?1 WHERE id = ?2",
        params![tokens, id],
    )?;
    Ok(())
}

/// 记录最近一次请求中工具占用的上下文（估算 tokens：工具定义 + 历史工具调用与结果）。
pub fn set_session_last_tool_context_tokens(conn: &Connection, id: i64, tokens: i64) -> Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET last_tool_context_tokens = ?1 WHERE id = ?2",
        params![tokens, id],
    )?;
    Ok(())
}

pub fn delete_session(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM chat_sessions WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn list_messages(conn: &Connection, session_id: i64) -> Result<Vec<ChatMessage>> {
    // 界面不显示隐藏消息（时间 reminder 只给模型）；上下文组装走 list_recent_messages 不受此过滤
    let mut stmt = conn.prepare(&format!(
        "SELECT {MESSAGE_COLS} FROM chat_messages
         WHERE session_id = ?1 AND hidden = 0 ORDER BY id ASC",
    ))?;
    let rows = stmt.query_map(params![session_id], row_to_message)?;
    rows.collect()
}

/// 最近 N 条消息（按 id 正序返回，用于发送请求时的上下文窗口；含隐藏消息）。
/// 长对话只取最近一段作为模型上下文，避免全量历史带来的内存尖峰与请求体膨胀。
pub fn list_recent_messages(conn: &Connection, session_id: i64, limit: i64) -> Result<Vec<ChatMessage>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {MESSAGE_COLS} FROM chat_messages
         WHERE session_id = ?1
         ORDER BY id DESC LIMIT ?2",
    ))?;
    let rows = stmt.query_map(params![session_id, limit], row_to_message)?;
    let mut msgs: Vec<ChatMessage> = rows.collect::<Result<_, _>>()?;
    msgs.reverse();
    Ok(msgs)
}

/// 上下文组装用：最近 N 条消息，其中 tool 结果在 SQL 层先截到 `tool_max_chars` 字符。
/// 全文仍留在库里给界面「查看全文」；避免一次加载 500 条 × 500k 字符造成内存尖峰。
pub fn list_recent_messages_for_context(
    conn: &Connection,
    session_id: i64,
    limit: i64,
    tool_max_chars: usize,
) -> Result<Vec<ChatMessage>> {
    let cols = "id, session_id, turn_id, role, \
        CASE WHEN role = 'tool' THEN substr(content, 1, ?3) ELSE content END AS content, \
        tool_calls, tool_call_id, tool_name, tool_status, hidden, attachments, meta, reasoning, created_at";
    let mut stmt = conn.prepare(&format!(
        "SELECT {cols} FROM chat_messages
         WHERE session_id = ?1
         ORDER BY id DESC LIMIT ?2",
    ))?;
    let rows = stmt.query_map(params![session_id, limit, tool_max_chars as i64], row_to_message)?;
    let mut msgs: Vec<ChatMessage> = rows.collect::<Result<_, _>>()?;
    msgs.reverse();
    Ok(msgs)
}

/// 本会话最近一个非空 turn_id（assistant 归组用；一个 turn = 一次用户输入及其全部回复）
fn last_turn_id(conn: &Connection, session_id: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT turn_id FROM chat_messages
          WHERE session_id = ?1 AND turn_id IS NOT NULL
          ORDER BY id DESC LIMIT 1",
        params![session_id],
        |row| row.get(0),
    )
    .optional()
}

pub fn add_message(
    conn: &Connection,
    session_id: i64,
    role: &str,
    content: &str,
) -> Result<ChatMessage> {
    // turn 归属：user 开新 turn；assistant 归入本会话最近一个 turn（当前流程 user→assistant 成对；
    // agent 循环落 tool / 多段 assistant 时显式传 turn_id 走 add_message_ex）
    let turn_id = if role == "user" {
        Some(format!("turn_{}", chrono::Utc::now().timestamp_micros()))
    } else {
        last_turn_id(conn, session_id)?
    };
    add_message_ex(conn, session_id, turn_id.as_deref(), role, content, None, None, None, None)
}

/// 一条待插入消息的全部列：agent 循环按 `PendingMessage` 逐字段填（`insert_message`）；
/// 下面的 `add_message_ex` / `add_message_full` 是它的便捷子集
#[derive(Debug, Default)]
pub struct NewMessage<'a> {
    pub session_id: i64,
    /// 显式传入——一次用户输入产生的全部消息共用同一个 turn
    pub turn_id: Option<&'a str>,
    pub role: &'a str,
    pub content: &'a str,
    pub tool_calls: Option<&'a str>,
    pub tool_call_id: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub tool_status: Option<&'a str>,
    /// tool 消息的 FileChange JSON
    pub meta: Option<&'a str>,
    /// assistant 消息的思维链（推理模型；None = 无）
    pub reasoning: Option<&'a str>,
}

/// 唯一插入入口（全部列）
pub fn insert_message(conn: &Connection, m: &NewMessage) -> Result<ChatMessage> {
    conn.execute(
        "INSERT INTO chat_messages
           (session_id, turn_id, role, content, tool_calls, tool_call_id, tool_name, tool_status, meta, reasoning, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            m.session_id,
            m.turn_id,
            m.role,
            m.content,
            m.tool_calls,
            m.tool_call_id,
            m.tool_name,
            m.tool_status,
            m.meta,
            m.reasoning,
            now()
        ],
    )?;
    let id = conn.last_insert_rowid();
    get_message(conn, id)
}

/// 扩展插入：agent 循环（#t44）落 tool 消息 / 带 tool_calls 的 assistant 消息用（meta / reasoning 为空）
#[allow(clippy::too_many_arguments)]
pub fn add_message_ex(
    conn: &Connection,
    session_id: i64,
    turn_id: Option<&str>,
    role: &str,
    content: &str,
    tool_calls: Option<&str>,
    tool_call_id: Option<&str>,
    tool_name: Option<&str>,
    tool_status: Option<&str>,
) -> Result<ChatMessage> {
    add_message_full(conn, session_id, turn_id, role, content, tool_calls, tool_call_id, tool_name, tool_status, None)
}

/// 含 `meta` 的插入（带文件改动记录的 tool 消息）；完整列请直接走 `insert_message`
#[allow(clippy::too_many_arguments)]
pub fn add_message_full(
    conn: &Connection,
    session_id: i64,
    turn_id: Option<&str>,
    role: &str,
    content: &str,
    tool_calls: Option<&str>,
    tool_call_id: Option<&str>,
    tool_name: Option<&str>,
    tool_status: Option<&str>,
    meta: Option<&str>,
) -> Result<ChatMessage> {
    insert_message(
        conn,
        &NewMessage {
            session_id,
            turn_id,
            role,
            content,
            tool_calls,
            tool_call_id,
            tool_name,
            tool_status,
            meta,
            reasoning: None,
        },
    )
}

/// 隐藏消息（ADR 0018 缓存优化）：进模型上下文但界面不显示。每回合在用户消息前落一条时间
/// `<system-reminder>`——时间从 system prompt 挪到这里，前缀才能 byte 级稳定（DSH 同款）
pub fn add_hidden_message(
    conn: &Connection,
    session_id: i64,
    turn_id: &str,
    role: &str,
    content: &str,
) -> Result<ChatMessage> {
    conn.execute(
        "INSERT INTO chat_messages
           (session_id, turn_id, role, content, hidden, created_at)
         VALUES (?1, ?2, ?3, ?4, 1, ?5)",
        params![session_id, turn_id, role, content, now()],
    )?;
    get_message(conn, conn.last_insert_rowid())
}

pub fn get_message(conn: &Connection, id: i64) -> Result<ChatMessage> {
    conn.query_row(
        &format!("SELECT {MESSAGE_COLS} FROM chat_messages WHERE id = ?1"),
        params![id],
        row_to_message,
    )
}

/// LIKE 通配转义（配 `ESCAPE '\'`）：用户 / 模型给的关键词里 `%`、`_`、`\` 按字面匹配
fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// 会话内多词检索（`search_history` 工具）：`words` 每个词单独匹配正文 / tool_calls / 工具名
///（LIKE 通配按字面转义）；`require_all = true` 要求同一条消息命中全部词（AND），否则任一命中即可（OR）。
/// 不含隐藏消息，按 id 倒序（最近的在前），最多 `limit` 条
pub fn search_messages_in(
    conn: &Connection,
    session_id: i64,
    words: &[String],
    require_all: bool,
    limit: i64,
) -> Result<Vec<ChatMessage>> {
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let joiner = if require_all { " AND " } else { " OR " };
    let clause = words
        .iter()
        .map(|_| "(content LIKE ? ESCAPE '\\' OR tool_calls LIKE ? ESCAPE '\\' OR tool_name LIKE ? ESCAPE '\\')")
        .collect::<Vec<_>>()
        .join(joiner);
    let params: Vec<rusqlite::types::Value> = words
        .iter()
        .flat_map(|w| {
            let pat = format!("%{}%", escape_like(w));
            // 同一词在三个列各出现一次：按位置绑定
            [pat.clone(), pat.clone(), pat].into_iter().map(rusqlite::types::Value::from).collect::<Vec<_>>()
        })
        .collect();
    let mut stmt = conn.prepare(&format!(
        "SELECT {MESSAGE_COLS} FROM chat_messages
         WHERE session_id = ? AND hidden = 0 AND ({clause})
         ORDER BY id DESC LIMIT ?"
    ))?;
    let mut params_full = vec![rusqlite::types::Value::from(session_id)];
    params_full.extend(params);
    params_full.push(rusqlite::types::Value::from(limit));
    let rows = stmt.query_map(rusqlite::params_from_iter(params_full), row_to_message)?;
    rows.collect()
}

/// 读回一个回合的全部消息（`search_history` 的 turn_id 用法）：不含隐藏消息，按发生顺序
pub fn list_turn_messages(conn: &Connection, session_id: i64, turn_id: &str) -> Result<Vec<ChatMessage>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {MESSAGE_COLS} FROM chat_messages
         WHERE session_id = ?1 AND turn_id = ?2 AND hidden = 0 ORDER BY id ASC",
    ))?;
    let rows = stmt.query_map(params![session_id, turn_id], row_to_message)?;
    rows.collect()
}

/// 给已落库的消息挂附件（ADR 0018）：JSON 数组文本整体覆盖
pub fn attach_to_message(conn: &Connection, id: i64, attachments_json: &str) -> Result<()> {
    conn.execute(
        "UPDATE chat_messages SET attachments = ?1 WHERE id = ?2",
        params![attachments_json, id],
    )?;
    Ok(())
}

/// 写入长会话压缩结果（2026-12-30）：摘要整体覆盖（滚动摘要已在上层合并），边界为本次
/// 被摘要覆盖的最后一条消息 id——上下文组装只取 id 更大的消息。不 touch updated_at：
/// 压缩不是用户活动，不该把会话顶到列表最前
#[allow(dead_code)] // 测试与不经笔记的旧路径用；生产走 set_compaction_with_note
pub fn set_compaction(conn: &Connection, id: i64, summary: &str, before_msg_id: i64) -> Result<()> {
    set_compaction_with_note(conn, id, summary, before_msg_id, 0)
}

/// 同 `set_compaction`，并记录记忆笔记 id（0 = 不改）
pub fn set_compaction_with_note(conn: &Connection, id: i64, summary: &str, before_msg_id: i64, memory_note_id: i64) -> Result<()> {
    // 并发保护：同一会话的两个回合可能各自基于旧快照压缩——边界只允许单调前进，
    // 后写的旧摘要不能把边界回退、也不能覆盖更新的摘要（只在 ?2 >= 当前边界时更新）
    conn.execute(
        "UPDATE chat_sessions SET
            compacted_summary = CASE WHEN ?2 >= compacted_before_msg_id THEN ?1 ELSE compacted_summary END,
            compacted_before_msg_id = MAX(compacted_before_msg_id, ?2),
            memory_note_id = CASE WHEN ?4 > 0 AND ?2 >= compacted_before_msg_id THEN ?4 ELSE memory_note_id END
         WHERE id = ?3",
        params![summary, before_msg_id, id, memory_note_id],
    )?;
    Ok(())
}

/// 累加一轮回复的 token 用量与生成耗时至会话（input 为本次请求输入，output 为本次生成输出）
pub fn add_session_usage(
    conn: &Connection,
    id: i64,
    input: i64,
    output: i64,
    cache_read: i64,
    reasoning: i64,
    elapsed_ms: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE chat_sessions
         SET tokens_input = tokens_input + ?2,
             tokens_output = tokens_output + ?3,
             tokens_cache_read = tokens_cache_read + ?4,
             tokens_reasoning = tokens_reasoning + ?5,
             elapsed_ms = elapsed_ms + ?6
         WHERE id = ?1",
        params![id, input, output, cache_read, reasoning, elapsed_ms],
    )?;
    Ok(())
}

/// 删除会话内从某条消息起的全部消息（用于中断后清理半截回复）
pub fn delete_messages_from(conn: &Connection, session_id: i64, after_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM chat_messages WHERE session_id = ?1 AND id > ?2",
        params![session_id, after_id],
    )?;
    Ok(())
}

fn row_to_session(row: &rusqlite::Row) -> Result<ChatSession> {
    Ok(ChatSession {
        id: row.get(0)?,
        title: row.get(1)?,
        model_name: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        tokens_input: row.get(5)?,
        tokens_output: row.get(6)?,
        tokens_cache_read: row.get(7)?,
        tokens_reasoning: row.get(8)?,
        elapsed_ms: row.get(9)?,
        kb_scope: row.get(10)?,
        compacted_summary: row.get(11)?,
        compacted_before_msg_id: row.get(12)?,
        workspace_id: row.get(13)?,
        memory_note_id: row.get(14)?,
        kind: row.get(15)?,
        thinking_mode: row.get(16)?,
        last_input_tokens: row.get(17)?,
        last_tool_context_tokens: row.get(18)?,
    })
}

fn row_to_message(row: &rusqlite::Row) -> Result<ChatMessage> {
    Ok(ChatMessage {
        id: row.get(0)?,
        session_id: row.get(1)?,
        turn_id: row.get(2)?,
        role: row.get(3)?,
        content: row.get(4)?,
        tool_calls: row.get(5)?,
        tool_call_id: row.get(6)?,
        tool_name: row.get(7)?,
        tool_status: row.get(8)?,
        hidden: row.get::<_, i64>(9)? != 0,
        attachments: row.get(10)?,
        meta: row.get(11)?,
        reasoning: row.get(12)?,
        created_at: row.get(13)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;

    fn setup() -> Connection {
        init_in_memory().unwrap()
    }

    #[test]
    fn session_crud() {
        let conn = setup();
        let s = create_session(&conn, "新对话", "DeepSeek").unwrap();
        assert_eq!(s.title, "新对话");
        assert_eq!(s.model_name, "DeepSeek");
        assert_eq!(s.kind, "chat");

        let renamed = rename_session(&conn, s.id, "面板布局").unwrap();
        assert_eq!(renamed.title, "面板布局");

        let sessions = list_sessions(&conn).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "面板布局");

        delete_session(&conn, s.id).unwrap();
        assert!(list_sessions(&conn).unwrap().is_empty());
    }

    #[test]
    fn kb_session_kind_roundtrip() {
        // 知识库问答专用会话（kind='kb'）：与普通工作区会话区分；读写往返保持
        let conn = setup();
        let ws = super::super::workspace::get_default(&conn).unwrap();
        let s = create_session_in(&conn, ws.id, "kb", "知识库问答", "DeepSeek").unwrap();
        assert_eq!(s.kind, "kb");
        assert_eq!(get_session(&conn, s.id).unwrap().kind, "kb");
        assert_eq!(list_sessions(&conn).unwrap()[0].kind, "kb");
    }

    #[test]
    fn session_thinking_mode_roundtrip() {
        // 会话级推理等级：'' = 跟随模型配置；off / low / medium / high = 覆盖模型思考模式
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        assert_eq!(s.thinking_mode, "");
        let upd = set_session_thinking_mode(&conn, s.id, "high").unwrap();
        assert_eq!(upd.thinking_mode, "high");
        assert_eq!(get_session(&conn, s.id).unwrap().thinking_mode, "high");
        let upd = set_session_thinking_mode(&conn, s.id, "").unwrap();
        assert_eq!(upd.thinking_mode, "");
    }

    #[test]
    fn session_last_input_tokens_roundtrip() {
        // 最近一次模型调用的输入 token 数（含缓存）：上下文比例 = 它 / 模型窗口
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        assert_eq!(s.last_input_tokens, 0);
        set_session_last_input_tokens(&conn, s.id, 12345).unwrap();
        assert_eq!(get_session(&conn, s.id).unwrap().last_input_tokens, 12345);
    }

    #[test]
    fn session_last_tool_context_tokens_roundtrip() {
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        assert_eq!(s.last_tool_context_tokens, 0);
        set_session_last_tool_context_tokens(&conn, s.id, 4321).unwrap();
        assert_eq!(get_session(&conn, s.id).unwrap().last_tool_context_tokens, 4321);
    }

    #[test]
    fn compaction_roundtrip() {
        // 默认未压缩（空摘要 / 边界 0）；写入后 get_session / list_sessions 都能读到
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        assert_eq!(s.compacted_summary, "");
        assert_eq!(s.compacted_before_msg_id, 0);
        let m1 = add_message(&conn, s.id, "user", "a").unwrap();
        set_compaction(&conn, s.id, "更早对话摘要", m1.id).unwrap();
        let got = get_session(&conn, s.id).unwrap();
        assert_eq!(got.compacted_summary, "更早对话摘要");
        assert_eq!(got.compacted_before_msg_id, m1.id);
        assert_eq!(list_sessions(&conn).unwrap()[0].compacted_summary, "更早对话摘要");
    }

    #[test]
    fn memory_note_overrides_summary_and_degrades_when_missing() {
        // 记忆笔记（2027-01-01）：get_session 用笔记当前内容覆盖 compacted_summary——用户改了笔记，注入的就是改后的
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let m1 = add_message(&conn, s.id, "user", "a").unwrap();
        let note_id = super::super::note::upsert_memory_note(&conn, 0, "测试", "## 用户目标\n原始记忆").unwrap();
        set_compaction_with_note(&conn, s.id, "原始记忆", m1.id, note_id).unwrap();
        let got = get_session(&conn, s.id).unwrap();
        assert_eq!(got.memory_note_id, note_id);
        assert_eq!(got.compacted_summary, "## 用户目标\n原始记忆");
        // 用户编辑笔记 → 注入内容随之变化
        super::super::note::update(&conn, note_id, "测试", "用户改过的记忆").unwrap();
        assert_eq!(get_session(&conn, s.id).unwrap().compacted_summary, "用户改过的记忆");
        // 笔记进了回收站 → 降级到列里的副本
        super::super::note::trash(&conn, note_id).unwrap();
        assert_eq!(get_session(&conn, s.id).unwrap().compacted_summary, "原始记忆");
        super::super::note::restore(&conn, note_id).unwrap();
        // 笔记清空 → 同样降级
        super::super::note::update(&conn, note_id, "测试", "  ").unwrap();
        assert_eq!(get_session(&conn, s.id).unwrap().compacted_summary, "原始记忆");
        // memory_note_id = 0 时不查笔记，照常返回副本
        set_compaction(&conn, s.id, "只有副本", m1.id).unwrap();
        assert_eq!(get_session(&conn, s.id).unwrap().compacted_summary, "只有副本");
    }

    #[test]
    fn hidden_messages_feed_context_but_not_ui() {
        // 隐藏的时间 reminder：list_messages（界面）不返回，list_recent_messages（上下文）返回
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let u = add_message(&conn, s.id, "user", "问").unwrap();
        add_hidden_message(&conn, s.id, u.turn_id.as_deref().unwrap(), "user", "<system-reminder>t</system-reminder>").unwrap();
        assert_eq!(list_messages(&conn, s.id).unwrap().len(), 1);
        let ctx = list_recent_messages(&conn, s.id, 100).unwrap();
        assert_eq!(ctx.len(), 2);
        assert!(ctx[1].hidden);
        assert!(!ctx[0].hidden);
    }

    #[test]
    fn message_flow_with_cascade() {
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let u = add_message(&conn, s.id, "user", "你好").unwrap();
        let a = add_message(&conn, s.id, "assistant", "你好！").unwrap();
        let msgs = list_messages(&conn, s.id).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[1].content, "你好！");

        // 删除会话应级联删除消息
        delete_session(&conn, s.id).unwrap();
        assert!(list_messages(&conn, s.id).unwrap().is_empty());

        // 独立使用 a/u 的 id 无冲突
        assert_eq!(u.id, a.id - 1);
    }

    #[test]
    fn delete_messages_from_truncates() {
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        add_message(&conn, s.id, "user", "a").unwrap();
        let b = add_message(&conn, s.id, "assistant", "半截回复").unwrap();
        delete_messages_from(&conn, s.id, b.id - 1).unwrap();
        let msgs = list_messages(&conn, s.id).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
    }

    #[test]
    fn messages_group_into_turns() {
        // user 开新 turn，assistant 归入最近一个 turn；新一轮 user 再开新 turn
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let u1 = add_message(&conn, s.id, "user", "问题一").unwrap();
        let a1 = add_message(&conn, s.id, "assistant", "回答一").unwrap();
        let u2 = add_message(&conn, s.id, "user", "问题二").unwrap();
        let a2 = add_message(&conn, s.id, "assistant", "回答二").unwrap();

        assert!(u1.turn_id.as_deref().unwrap_or("").starts_with("turn_"));
        assert_eq!(a1.turn_id, u1.turn_id);
        assert_ne!(u2.turn_id, u1.turn_id);
        assert_eq!(a2.turn_id, u2.turn_id);
    }

    #[test]
    fn tool_message_roundtrip() {
        // add_message_ex：带 tool_calls 的 assistant + 对应 tool 结果行，回读字段齐全
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let u = add_message(&conn, s.id, "user", "我的待办有什么").unwrap();
        let calls = r#"[{"id":"call_1","name":"list_todos","arguments":"{}"}]"#;
        let a = add_message_ex(
            &conn,
            s.id,
            u.turn_id.as_deref(),
            "assistant",
            "",
            Some(calls),
            None,
            None,
            None,
        )
        .unwrap();
        let t = add_message_ex(
            &conn,
            s.id,
            u.turn_id.as_deref(),
            "tool",
            "[]",
            None,
            Some("call_1"),
            Some("list_todos"),
            Some("ok"),
        )
        .unwrap();

        assert_eq!(a.tool_calls.as_deref(), Some(calls));
        assert_eq!(a.turn_id, u.turn_id);
        assert_eq!(t.role, "tool");
        assert_eq!(t.tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(t.tool_name.as_deref(), Some("list_todos"));
        assert_eq!(t.tool_status.as_deref(), Some("ok"));

        let msgs = list_messages(&conn, s.id).unwrap();
        assert_eq!(msgs.len(), 3);
        assert!(msgs.iter().all(|m| m.turn_id == u.turn_id));
        assert!(msgs.iter().all(|m| m.meta.is_none()), "add_message_ex 不写 meta");
    }

    #[test]
    fn tool_message_meta_roundtrip() {
        // 文件改动记录随 tool 消息落库并回读：重开会话按 turn 还原产物卡片的依据
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let u = add_message(&conn, s.id, "user", "改一下").unwrap();
        let meta = r#"{"path":"src/a.rs","abs":"C:\\w\\src\\a.rs","kind":"modified","added":2,"removed":1}"#;
        let t = add_message_full(
            &conn,
            s.id,
            u.turn_id.as_deref(),
            "tool",
            "已修改 src/a.rs",
            None,
            Some("call_1"),
            Some("edit_file"),
            Some("ok"),
            Some(meta),
        )
        .unwrap();
        assert_eq!(t.meta.as_deref(), Some(meta));
        let back = list_messages(&conn, s.id).unwrap();
        let tool_row = back.iter().find(|m| m.role == "tool").unwrap();
        assert_eq!(tool_row.meta.as_deref(), Some(meta));
        let fc: crate::agent::tools::FileChange = serde_json::from_str(tool_row.meta.as_deref().unwrap()).unwrap();
        assert_eq!((fc.path.as_str(), fc.added, fc.removed), ("src/a.rs", 2, 1));
    }

    #[test]
    fn reasoning_roundtrip_with_insert_message() {
        // 思维链随 assistant 消息落库并回读（界面「思考过程」回看的依据）；不带时为 NULL
        let conn = setup();
        let s = create_session(&conn, "测试", "DeepSeek").unwrap();
        let u = add_message(&conn, s.id, "user", "想一想").unwrap();
        let a = insert_message(
            &conn,
            &NewMessage {
                session_id: s.id,
                turn_id: u.turn_id.as_deref(),
                role: "assistant",
                content: "答案",
                reasoning: Some("先分析……再推理……"),
                ..NewMessage::default()
            },
        )
        .unwrap();
        assert_eq!(a.reasoning.as_deref(), Some("先分析……再推理……"));
        let b = insert_message(
            &conn,
            &NewMessage { session_id: s.id, turn_id: u.turn_id.as_deref(), role: "assistant", content: "普通", ..NewMessage::default() },
        )
        .unwrap();
        assert_eq!(b.reasoning, None);
        let back = list_messages(&conn, s.id).unwrap();
        assert_eq!(back.iter().filter(|m| m.role == "assistant").find(|m| m.content == "答案").unwrap().reasoning.as_deref(), Some("先分析……再推理……"));
    }
}
