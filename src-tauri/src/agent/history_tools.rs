//! 历史检索工具（2027-01-01）：长会话压缩后更早的消息不再进上下文，但库里完整保留——
//! `search_history` 让模型按关键词找回原文片段，再按 turn_id 读回整轮。
//!
//! 口径：
//! - Read 级（只读、无审批）、不依赖工作区、始终下发（注册在数组末尾，会话内 tools 稳定）。
//! - 检索范围 = 当前会话全部非隐藏消息（含上下文里已有的——模型按时间 / turn_id 自行判断）；
//!   LIKE 通配按字面匹配（repo 层转义）。
//! - 两种用法互斥：`query` 关键词搜索（按空白拆成多个词，每个词单独匹配；全部命中的排前、再按命中词数、
//!   再按时间倒序；全命中为空时退化为任一命中；命中片段 = 首个命中词处前后各 ~150 字）；
//!   `turn_id` 读回整轮（用户原话 / AI 回复 / 工具结果，tool 结果过 `cap_for_model`）。
//! - 不落任何数据、不广播刷新事件（`domain_of` 返回 None）。

use serde_json::{json, Value};

use super::approval::Level;
use super::tools::{AgentTool, ToolCtx, ToolOutcome};
use crate::models::ChatMessage;

/// 关键词搜索默认 / 最大返回条数
const DEFAULT_LIMIT: i64 = 10;
const MAX_LIMIT: i64 = 30;
/// 命中片段前后各取多少字符
const SNIPPET_RADIUS: usize = 150;

struct SearchHistory;

impl AgentTool for SearchHistory {
    fn name(&self) -> &'static str {
        "search_history"
    }
    fn description(&self) -> &'static str {
        "检索本会话更早的对话原文（上下文被压缩成摘要后，细节仍能从这里找回）。两种用法二选一：传 query 按关键词搜索，返回命中消息的片段、所属回合 turn_id 与时间；传 turn_id 读回该回合的全部消息（用户原话、AI 回复、工具结果）。当你需要摘要里没有的细节——某次具体改了什么、用户当时怎么说的——先用它搜，再按 turn_id 读整轮。"
    }
    fn level(&self) -> Level {
        Level::Read
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "query":{"type":"string","description":"关键词（按字面匹配正文、工具名与工具调用参数；大小写不敏感）。多个词用空格分开：全部命中的排前面，没有任何一条全命中时退化为命中其中一部分的"},
            "turn_id":{"type":"string","description":"读回这一回合的全部消息（与 query 二选一）"},
            "limit":{"type":"integer","description":"query 模式最多返回条数（默认 10，最多 30）"}
        }})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(session_id) = ctx.session_id else {
            return ToolOutcome::err("没有会话上下文", "search_history 只在对话回合内可用");
        };
        let turn_id = args.get("turn_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
        let query = args.get("query").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
        match (turn_id, query) {
            (Some(tid), _) => read_turn(&ctx, session_id, tid),
            (None, Some(q)) => {
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_i64())
                    .map(|n| n.clamp(1, MAX_LIMIT))
                    .unwrap_or(DEFAULT_LIMIT);
                search(&ctx, session_id, q, limit)
            }
            (None, None) => ToolOutcome::err("缺少参数", "传 query（关键词搜索）或 turn_id（读回整轮），二选一"),
        }
    }
}

/// 关键词搜索：按空白拆词；先查「全部词命中」，为空再查「任一命中」；按命中词数降序、再按时间倒序
fn search(ctx: &ToolCtx, session_id: i64, query: &str, limit: i64) -> ToolOutcome {
    let words: Vec<String> = query.split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return ToolOutcome::err("关键词为空", "query 不能只有空白");
    }
    // 候选放宽到 3 倍，给「命中词数排序」留余量；真正的截断在评分之后
    let cap = limit.saturating_mul(3);
    let db = &ctx.conn;
    let mut msgs = match crate::repo::chat::search_messages_in(db, session_id, &words, true, cap) {
        Ok(m) => m,
        Err(e) => return ToolOutcome::err("检索失败", format!("查询会话消息失败：{e}")),
    };
    let partial_ok = msgs.is_empty() && words.len() > 1;
    if partial_ok {
        msgs = match crate::repo::chat::search_messages_in(db, session_id, &words, false, cap) {
            Ok(m) => m,
            Err(e) => return ToolOutcome::err("检索失败", format!("查询会话消息失败：{e}")),
        };
    }
    // 评分：命中词数（在正文 / tool_calls / 工具名里数），多者在前；同分按时间倒序
    let lowers: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let mut scored: Vec<(usize, &ChatMessage)> = msgs
        .iter()
        .map(|m| {
            let hay = format!(
                "{}\n{}\n{}",
                m.content,
                m.tool_calls.as_deref().unwrap_or(""),
                m.tool_name.as_deref().unwrap_or("")
            )
            .to_lowercase();
            (lowers.iter().filter(|w| hay.contains(w.as_str())).count(), m)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.id.cmp(&a.1.id)));
    let total = scored.len();
    scored.truncate(limit as usize);
    render_results(query, &lowers, &scored, total, partial_ok)
}

fn render_results(
    query: &str,
    lowers: &[String],
    results: &[(usize, &ChatMessage)],
    total: usize,
    partial_ok: bool,
) -> ToolOutcome {
    if results.is_empty() {
        return ToolOutcome::ok(
            format!("没有找到含「{query}」的消息"),
            format!("本会话的非隐藏消息里没有任何一条包含「{}」中的任何一个词（正文、工具名、工具调用参数都查过）。可以换个更短 / 更可能出现的词再搜。", lowers.join("」「")),
        );
    }
    let n = lowers.len();
    let mut out = format!(
        "找到 {total} 条相关消息（关键词：{}；{}）{}\n",
        lowers.join("、"),
        if partial_ok { "没有任何一条同时命中全部词，以下为命中其中一部分的" } else { "同时命中全部词的在前，其次按命中词数、再按时间倒序" },
        if total > results.len() { format!("，只显示前 {} 条，可加 limit 或缩小关键词", results.len()) } else { String::new() }
    );
    for (i, (hits, m)) in results.iter().enumerate() {
        let role = match m.role.as_str() {
            "user" => "用户".to_string(),
            "assistant" => "AI".to_string(),
            "tool" => format!("工具 {}", m.tool_name.as_deref().unwrap_or("tool")),
            other => other.to_string(),
        };
        // 片段围绕首个在正文里命中的词；正文没命中（命中在工具字段）就给开头
        let content_lower = m.content.to_lowercase();
        let anchor = lowers.iter().find(|w| content_lower.contains(w.as_str())).unwrap_or(&lowers[0]);
        out.push_str(&format!(
            "{}. [{} | {} | {} | 命中 {hits}/{n}] {}\n",
            i + 1,
            m.turn_id.as_deref().unwrap_or("?"),
            role,
            &m.created_at.chars().take(16).collect::<String>(),
            snippet(m, anchor)
        ));
    }
    out.push_str("要读回某一轮的完整内容（用户原话、AI 回复、工具结果），传 turn_id。");
    ToolOutcome::ok(format!("找到 {total} 条相关消息"), out)
}

/// 命中片段：query 首次出现处前后各 SNIPPET_RADIUS 字符；命中在 tool_calls / tool_name 时给正文开头。
/// 定位与切片都在小写副本内部做（`to_lowercase` 可能改变个别字符的长度，与原文按索引对不上；
/// 片段只给模型看，小写化无妨）
fn snippet(m: &ChatMessage, lower_query: &str) -> String {
    let content = m.content.trim().to_lowercase();
    let chars: Vec<char> = content.chars().collect();
    let qn = lower_query.chars().count();
    let hit = (0..chars.len().saturating_sub(qn.saturating_sub(1)))
        .find(|&i| chars[i..i + qn].iter().collect::<String>() == lower_query);
    let start = hit.map_or(0, |h| h.saturating_sub(SNIPPET_RADIUS));
    let end = (start + SNIPPET_RADIUS * 2).min(chars.len());
    let mut s: String = chars[start..end].iter().collect();
    if start > 0 {
        s.insert(0, '…');
    }
    if end < chars.len() {
        s.push('…');
    }
    if s.is_empty() {
        s.push_str("（无正文）");
    }
    // 片段里的换行压成空格，一行一条好读
    s.replace(['\n', '\r'], " ")
}

/// 读回整轮的单条消息 / 整轮输出上限：避免长回合被模型侧 50k 截断后后半段直接消失
const READ_TURN_MAX_MSG_CHARS: usize = 4_000;
const READ_TURN_MAX_TOTAL_CHARS: usize = 50_000;

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}…（本段已截断，原文共 {} 字）", s.chars().count())
    }
}

/// 读回整轮：按发生顺序列出用户原话 / AI 回复 / 工具结果。
/// 每消息与整轮都有上限，被截断处明确标注并提示改用更具体的关键词检索
fn read_turn(ctx: &ToolCtx, session_id: i64, turn_id: &str) -> ToolOutcome {
    let msgs = match crate::repo::chat::list_turn_messages(&ctx.conn, session_id, turn_id) {
        Ok(m) => m,
        Err(e) => return ToolOutcome::err("读取失败", format!("查询回合消息失败：{e}")),
    };
    if msgs.is_empty() {
        return ToolOutcome::err("回合不存在", format!("本会话里没有 turn_id 为 {turn_id} 的消息（请用 query 搜索拿到准确的 turn_id）"));
    }
    let first = &msgs[0];
    let mut out = format!(
        "回合 {}（{}，共 {} 条消息）：\n",
        turn_id,
        first.created_at.chars().take(16).collect::<String>(),
        msgs.len()
    );
    let mut truncated = false;
    for m in &msgs {
        let body = match m.role.as_str() {
            "user" => format!("[用户] {}\n", clip_chars(m.content.trim(), READ_TURN_MAX_MSG_CHARS)),
            "assistant" => {
                if let Some(calls) = m.tool_calls.as_deref() {
                    let names: Vec<String> = serde_json::from_str::<Vec<Value>>(calls)
                        .map(|v| v.iter().filter_map(|c| c.get("name").and_then(|n| n.as_str()).map(String::from)).collect())
                        .unwrap_or_default();
                    format!(
                        "[AI] {}（发起工具调用：{}）\n",
                        clip_chars(m.content.trim(), READ_TURN_MAX_MSG_CHARS),
                        if names.is_empty() { "无".to_string() } else { names.join("、") }
                    )
                } else {
                    format!("[AI] {}\n", clip_chars(m.content.trim(), READ_TURN_MAX_MSG_CHARS))
                }
            }
            "tool" => format!(
                "[工具 {} · {}] {}\n",
                m.tool_name.as_deref().unwrap_or("tool"),
                m.tool_status.as_deref().unwrap_or("?"),
                clip_chars(m.content.trim(), READ_TURN_MAX_MSG_CHARS)
            ),
            other => format!("[{other}] {}\n", clip_chars(m.content.trim(), READ_TURN_MAX_MSG_CHARS)),
        };
        if out.chars().count() + body.chars().count() > READ_TURN_MAX_TOTAL_CHARS {
            truncated = true;
            out.push_str(&format!(
                "…（本回合较长，输出已达 {READ_TURN_MAX_TOTAL_CHARS} 字符上限，后面的消息未展开；请用更具体的关键词检索，缩小检索范围）\n"
            ));
            break;
        }
        out.push_str(&body);
    }
    ToolOutcome::ok(
        format!(
            "已读回回合 {}（{} 条消息{}）",
            turn_id,
            msgs.len(),
            if truncated { "，输出已截断" } else { "" }
        ),
        out,
    )
}

/// 注册历史检索工具（顺序固定：tools 数组按注册顺序下发，新工具只追加）
pub fn register_all(reg: &mut super::tools::ToolRegistry) {
    reg.register(Box::new(SearchHistory));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;
    use crate::repo::chat;

    fn setup() -> (rusqlite::Connection, i64) {
        let conn = init_in_memory().unwrap();
        let s = chat::create_session(&conn, "测试", "DeepSeek").unwrap();
        (conn, s.id)
    }

    fn run(conn: &rusqlite::Connection, sid: i64, args: Value) -> ToolOutcome {
        SearchHistory.execute(&args, ToolCtx::new(conn).with_session(sid))
    }

    #[test]
    fn search_fragments_and_reads_turn() {
        let (conn, sid) = setup();
        let u1 = chat::add_message(&conn, sid, "user", "把登录页的 bug 修一下，顺便改 AGENTS.md").unwrap();
        chat::add_message_ex(&conn, sid, u1.turn_id.as_deref(), "assistant", "我先看看", Some(r#"[{"id":"c1","name":"read_file","arguments":"{\"path\":\"login.rs\"}"}]"#), None, None, None).unwrap();
        chat::add_message_ex(&conn, sid, u1.turn_id.as_deref(), "tool", "第 12 行有空指针", None, Some("c1"), Some("read_file"), Some("ok")).unwrap();
        chat::add_message(&conn, sid, "assistant", "修好了").unwrap();
        chat::add_message(&conn, sid, "user", "再来一个：100%_完成").unwrap();
        chat::add_hidden_message(&conn, sid, "t_hidden", "user", "<system-reminder>时间 19:00 登录页</system-reminder>").unwrap();
        chat::add_message(&conn, sid, "assistant", "好的").unwrap();
        chat::add_message(&conn, sid, "assistant", "登录页的空指针修好了").unwrap();

        // 单词：命中正文的消息；隐藏消息不出现；同分按时间倒序（最近的那条在前）
        let r = run(&conn, sid, json!({"query": "登录"}));
        assert!(r.ok, "{}", r.detail);
        assert!(r.detail.contains("| 用户 |") && r.detail.contains("命中 1/1"), "{}", r.detail);
        assert!(!r.detail.contains("system-reminder"), "隐藏消息不得进检索结果");
        let login_pos = r.detail.find("把登录页").unwrap();
        let both_pos = r.detail.find("登录页的空指针").unwrap();
        assert!(both_pos < login_pos, "同分按时间倒序：{}", r.detail);
        assert!(r.detail.contains(&format!("[{} |", u1.turn_id.as_deref().unwrap())));
        assert!(!r.detail.contains("第 12 行"), "不含关键词的工具结果不该出现：{}", r.detail);
        // 单词命中工具结果
        let rt = run(&conn, sid, json!({"query": "空指针"}));
        assert!(rt.ok && rt.detail.contains("| 工具 read_file |") && rt.detail.contains("第 12 行"), "{}", rt.detail);
        // 多词：全部命中的在前（AND 查询直接命中），标注 2/2，排在只命中一个词的前面
        let rm = run(&conn, sid, json!({"query": "登录页 空指针"}));
        assert!(rm.ok, "{}", rm.detail);
        assert!(rm.detail.contains("关键词：登录页、空指针") && !rm.detail.contains("没有任何一条同时命中全部词"), "{}", rm.detail);
        let first_entry = rm.detail.splitn(3, '\n').nth(1).unwrap_or("");
        assert!(first_entry.contains("命中 2/2") && first_entry.contains("登录页的空指针修好了"), "全命中的应排第一：{first_entry}");
        assert!(!rm.detail.contains("把登录页的 bug"), "AND 阶段只返回全命中的：{}", rm.detail);
        // 多词但没有任何一条全命中：退化为任一命中，并明确告知
        let rp = run(&conn, sid, json!({"query": "登录页 不存在的词"}));
        assert!(rp.ok && rp.detail.contains("没有任何一条同时命中全部词") && rp.detail.contains("命中 1/2"), "{}", rp.detail);
        let rn = run(&conn, sid, json!({"query": "不存在的词 另一个也没有"}));
        assert!(rn.ok && rn.summary.contains("没有找到"), "{} | {}", rn.summary, rn.detail);
        // 大小写不敏感（ASCII）；片段以小写呈现（只给模型看）
        let r2 = run(&conn, sid, json!({"query": "agents.md"}));
        assert!(r2.ok && r2.detail.contains("agents.md"), "{}", r2.detail);
        // LIKE 通配按字面：`_` 不会当成任意单字符
        let r3 = run(&conn, sid, json!({"query": "100%_完成"}));
        assert!(r3.ok && r3.detail.contains("100%_完成"), "{}", r3.detail);
        let r4 = run(&conn, sid, json!({"query": "100X_完成"}));
        assert!(r4.ok && r4.summary.contains("没有找到"), "{} | {}", r4.summary, r4.detail);
        // 工具调用参数也能命中（正文没命中 → 片段给正文开头）
        let r5 = run(&conn, sid, json!({"query": "login.rs"}));
        assert!(r5.ok && r5.detail.contains("| AI |") && r5.detail.contains("我先看看"), "{}", r5.detail);
        // limit 生效
        let rl = run(&conn, sid, json!({"query": "登录", "limit": 1}));
        assert!(rl.ok && rl.detail.contains("只显示前 1 条"), "{}", rl.detail);
        // 读回整轮：顺序 + 角色 + 工具名 + 结果
        let rd = run(&conn, sid, json!({"turn_id": u1.turn_id}));
        assert!(rd.ok, "{}", rd.detail);
        let a = rd.detail.find("[用户] 把登录页").unwrap();
        let b = rd.detail.find("[AI] 我先看看（发起工具调用：read_file）").unwrap();
        let c = rd.detail.find("[工具 read_file · ok] 第 12 行有空指针").unwrap();
        assert!(a < b && b < c, "{}", rd.detail);
        assert!(rd.detail.contains("修好了"));
        // 不存在的回合 / 缺参数 / 没有会话上下文
        let none = run(&conn, sid, json!({"turn_id": "turn_nope"}));
        assert!(!none.ok && none.summary.contains("不存在"));
        let missing = run(&conn, sid, json!({}));
        assert!(!missing.ok && missing.summary.contains("缺少参数"));
        let no_ctx = SearchHistory.execute(&json!({"query": "x"}), ToolCtx::new(&conn));
        assert!(!no_ctx.ok && no_ctx.summary.contains("没有会话"));
        // 其它会话的消息搜不到
        let other = chat::create_session(&conn, "别的", "DeepSeek").unwrap();
        chat::add_message(&conn, other.id, "user", "登录页在另一个会话").unwrap();
        let scoped = run(&conn, other.id, json!({"query": "登录"}));
        assert!(scoped.ok && !scoped.detail.contains("把登录页的 bug"), "检索必须限定在本会话：{}", scoped.detail);
    }

    #[test]
    fn snippet_keeps_hit_in_window() {
        let m = ChatMessage {
            id: 1,
            session_id: 1,
            turn_id: None,
            role: "user".into(),
            content: format!("{}关键句{}", "前".repeat(400), "后".repeat(400)),
            tool_calls: None,
            tool_call_id: None,
            tool_name: None,
            tool_status: None,
            hidden: false,
            attachments: String::new(),
            meta: None,
            reasoning: None,
            created_at: String::new(),
        };
        let s = snippet(&m, "关键句");
        assert!(s.starts_with('…') && s.ends_with('…') && s.contains("关键句"), "{s}");
        assert!(s.chars().count() < 400, "片段应截取命中处附近，而不是全文：{} 字", s.chars().count());
        // 命中靠近开头：不加前导省略号
        let m2 = ChatMessage { content: "关键句在开头".into(), ..m.clone() };
        let s1 = snippet(&m2, "关键句");
        assert!(s1.starts_with("关键句") && !s1.starts_with('…'), "{s1}");
        // 命中在 tool 字段时给正文开头
        let s2 = snippet(&m, "不存在");
        assert!(!s2.starts_with('…') && s2.ends_with('…'));
    }
}
