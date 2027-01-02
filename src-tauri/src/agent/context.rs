use crate::models::ChatMessage;

/// 单次从库里读取的行数上限（0.9.0 审查优化：此前全量加载整个会话再分组，
/// 长会话（数千行）每次发消息都全表读出；追加式历史（ADR 0018）下它只是防炸闸，
/// 超过上限的会话靠压缩控制体积，更早的行不进上下文）。
/// 2027-01-02：500 → 2000——多工具会话很容易先于字符阈值（80k）触发 500 行截断，
/// 截断会让头部每轮滑动、整段历史前缀失效（提示词缓存 miss）；调大让压缩先发生
/// （压缩后只剩摘要 + 最近 keep 轮，行数骤降），避免滑动截断破坏缓存。
pub const CONTEXT_ROW_LIMIT: i64 = 2000;

/// 组装发送给模型的上下文：去掉已被摘要覆盖的消息（id ≤ 边界）→ 全部历史**追加式**进上下文
/// → 已有压缩摘要置顶注入（计划 §4③）。纯函数版（测试 / 压缩后复用）；
/// 生产入口是 `commands::build_agent_history`（读库 + 按需压缩后调这里）。
///
/// - **追加式，不改写历史（ADR 0018 缓存优化）**：此前「8 turn 滑动窗口 + 更早 turn 剪掉工具过程」
///   每回合都改写历史——上一回合还是「最近 turn」保留工具过程、下一回合就被剪掉，最近一轮
///   （通常最大、含工具结果）从那里起永远 miss；超 8 轮还要再丢最老一轮。现在全部 turn 原样进
///   上下文，体积交给 `compact` 按阈值摘要（DSH：rewriting an earlier result ends the provider's
///   prompt-cache reuse from that result onward）。
/// - **tool 结果回填前过 cap**：库里存的是全文（界面可展开看完整内容），只有发给模型的副本过
///   `cap_for_model`（老数据本就是截断版，不超上限原样不动）；user / assistant 正文从不截。
/// - **长会话压缩（§4③）**：`chat_sessions.compacted_summary` 非空时作为一条 user 消息置顶注入
///   （带 `compact::SUMMARY_PREFIX` 前缀），id ≤ `compacted_before_msg_id` 的消息不再进上下文
///   （库里完整保留，界面照常显示）。
/// - **头部残组丢弃**：500 行上限截在回合中间时，头部那组不带 user 起始（从 assistant/tool 行
///   开始）——孤儿 tool 消息发出去会被上游 400，整组丢弃。
pub fn build_context_with_summary(
    all: Vec<ChatMessage>,
    compacted_before_msg_id: i64,
    summary: &str,
) -> Vec<ChatMessage> {
    let all = drop_compacted(all, compacted_before_msg_id);
    let mut out = build_context_from(all);
    if !summary.trim().is_empty() {
        out.insert(0, summary_message(summary));
    }
    out
}

/// 工作区记忆笔记作为一条 user 消息（带 `compact::WORKSPACE_MEMORY_PREFIX` 前缀；跨会话共享）
pub fn workspace_memory_message(content: &str) -> ChatMessage {
    ChatMessage {
        id: 0,
        session_id: 0,
        turn_id: None,
        role: "user".into(),
        content: format!("{}\n{}", super::compact::WORKSPACE_MEMORY_PREFIX, content.trim()),
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        tool_status: None,
        hidden: false,
        attachments: String::new(),
        meta: None,
        reasoning: None,
        created_at: String::new(),
    }
}

/// 同 `build_context_with_summary`，并追加一条工作区记忆。工作区记忆每轮可能被后台重写
/// （内容变化），所以放在历史之后、当前用户消息之前：它一变只影响当前用户消息及之后
/// （本来就要新算），旧历史前缀保持命中（提示词缓存优化；动态事实不进 head）。
/// 工作区记忆为空 / 全空白时不放
pub fn build_context_with_memories(
    all: Vec<ChatMessage>,
    compacted_before_msg_id: i64,
    session_summary: &str,
    workspace_memory: Option<&str>,
) -> Vec<ChatMessage> {
    let mut out = build_context_with_summary(all, compacted_before_msg_id, session_summary);
    if let Some(ws) = workspace_memory.filter(|s| !s.trim().is_empty()) {
        // 放在最后一条 user 消息（当前轮的提问）之前
        let idx = out.iter().rposition(|m| m.role == "user").unwrap_or(out.len());
        out.insert(idx, workspace_memory_message(ws));
    }
    out
}

/// 去掉已被压缩摘要覆盖的消息：边界 ≤ 0 = 未压缩，原样返回
pub fn drop_compacted(mut all: Vec<ChatMessage>, before_msg_id: i64) -> Vec<ChatMessage> {
    if before_msg_id <= 0 {
        return all;
    }
    all.retain(|m| m.id > before_msg_id);
    all
}

/// 摘要消息：user 角色 + 固定前缀（只在请求载荷里，不落库；模型据此知道这是回忆而非新指令）
pub fn summary_message(summary: &str) -> ChatMessage {
    ChatMessage {
        id: 0,
        session_id: 0,
        turn_id: None,
        role: "user".into(),
        content: format!("{}\n{}", super::compact::SUMMARY_PREFIX, summary.trim()),
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        tool_status: None,
        hidden: false,
        attachments: String::new(),
        meta: None,
        reasoning: None,
        created_at: String::new(),
    }
}

/// 按 turn 分组（保序）：有 turn_id 用 turn_id；NULL 时 user 开新组、其余跟随当前组。
/// 长会话压缩的决策（compact.rs）用同一份分组，保证「只压完整 turn」口径一致
pub fn group_turns(all: Vec<ChatMessage>) -> Vec<Vec<ChatMessage>> {
    let mut groups: Vec<Vec<ChatMessage>> = Vec::new();
    let mut current_key = String::new();
    for m in all {
        let key = match m.turn_id.as_deref() {
            Some(t) => t.to_string(),
            None => {
                if m.role == "user" || groups.is_empty() {
                    format!("__orphan_{}", m.id)
                } else {
                    current_key.clone()
                }
            }
        };
        match groups.last_mut() {
            Some(g) if current_key == key => g.push(m),
            _ => {
                current_key = key;
                groups.push(vec![m]);
            }
        }
    }
    groups
}

/// 纯函数版：丢头部残组 → 全部 turn 追加式输出 → tool 结果过 cap（见 `build_context_with_summary` 文档）
pub fn build_context_from(all: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut groups = group_turns(all);

    // 行数上限截在回合中间时，头部那组不带 user 起始（从 assistant/tool 行开始）——
    // 残组整组丢弃：它的孤儿 tool 消息发出去会被上游 400（完整回合必以 user 开头）
    if groups.first().is_some_and(|g| g.first().is_some_and(|m| m.role != "user")) {
        groups.remove(0);
    }

    // 追加式：全部 turn 按原顺序进上下文，不改写任何消息；只有 tool 结果（库里是全文）回填前过 cap
    groups
        .into_iter()
        .flatten()
        .map(|mut m| {
            if m.role == "tool" {
                // 与当轮发送给模型的截断口径一致（kb_search 用更大的专属上限）：历史重放若口径不同，
                // 该工具结果之后的前缀缓存会全部失效（提示词缓存优化）
                m.content = super::tools::cap_for_tool(m.tool_name.as_deref().unwrap_or(""), &m.content);
            }
            m
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i64, turn: Option<&str>, role: &str, content: &str, tool_calls: Option<&str>) -> ChatMessage {
        ChatMessage {
            id,
            session_id: 1,
            turn_id: turn.map(|s| s.to_string()),
            role: role.into(),
            content: content.into(),
            tool_calls: tool_calls.map(|s| s.to_string()),
            tool_call_id: None,
            tool_name: None,
            tool_status: None,
            hidden: false,
            attachments: String::new(),
            meta: None,
            reasoning: None,
            created_at: String::new(),
        }
    }

    #[test]
    fn keeps_whole_turns_only() {
        // 3 个 turn 未超窗口（8）：原样全留；截断行为由 window_never_splits_a_turn 覆盖
        let all = vec![
            msg(1, Some("t1"), "user", "问一", None),
            msg(2, Some("t1"), "assistant", "答一", None),
            msg(3, Some("t2"), "user", "问二", None),
            msg(4, Some("t2"), "assistant", "答二", None),
            msg(5, Some("t3"), "user", "问三", None),
            msg(6, Some("t3"), "assistant", "答三", None),
        ];
        let ctx = build_context_from(all);
        let ids: Vec<i64> = ctx.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6]);
    }

    /// ADR 0018 缓存优化：历史**追加式**——更早 turn 的工具过程不再被剪（改写即缓存失效），
    /// tool 消息与携带 tool_calls 的 assistant 始终成对保留
    #[test]
    fn keeps_tool_pairs_in_all_turns() {
        let all = vec![
            msg(1, Some("t1"), "user", "我的待办", None),
            msg(2, Some("t1"), "assistant", "", Some(r#"[{"id":"c1"}]"#)),
            msg(3, Some("t1"), "tool", "[...]", None),
            msg(4, Some("t1"), "assistant", "你有 3 条待办", None),
            msg(5, Some("t2"), "user", "再查一次", None),
            msg(6, Some("t2"), "assistant", "", Some(r#"[{"id":"c2"}]"#)),
            msg(7, Some("t2"), "tool", "[...]", None),
            msg(8, Some("t2"), "assistant", "还是 3 条", None),
        ];
        let ctx = build_context_from(all);
        let rendered: Vec<String> = ctx
            .iter()
            .map(|m| format!("{}:{}", m.role, m.content))
            .collect();
        // 两个 turn 的工具过程都原样保留（追加式，不改写历史）
        assert_eq!(
            rendered,
            vec![
                "user:我的待办".to_string(),
                "assistant:".to_string(),
                "tool:[...]".to_string(),
                "assistant:你有 3 条待办".to_string(),
                "user:再查一次".to_string(),
                "assistant:".to_string(),
                "tool:[...]".to_string(),
                "assistant:还是 3 条".to_string(),
            ]
        );
    }

    #[test]
    fn orphan_null_turn_messages_group_correctly() {
        // 老数据（turn_id NULL）：user 开新组、assistant 跟随；截断/剪枝同样整组生效
        let all = vec![
            msg(1, None, "user", "老问题", None),
            msg(2, None, "assistant", "老回答", None),
            msg(3, Some("t_new"), "user", "新问题", None),
            msg(4, Some("t_new"), "assistant", "新回答", None),
        ];
        let ctx = build_context_from(all);
        assert_eq!(ctx.len(), 4);
        // NULL 组整体保留（未超窗口），且不被并入 t_new
        assert_eq!(ctx[0].content, "老问题");
        assert_eq!(ctx[3].turn_id.as_deref(), Some("t_new"));
    }

    /// ADR 0018 缓存优化：不再有 8 turn 滑动窗口——超长会话全部 turn 都进上下文，体积交给压缩
    #[test]
    fn appends_all_turns_without_window() {
        let mut all = Vec::new();
        for t in 0..12 {
            let turn = format!("t{t}");
            all.push(msg((t * 4) as i64 + 1, Some(&turn), "user", "问", None));
            all.push(msg((t * 4) as i64 + 2, Some(&turn), "assistant", "", Some("[{}]")));
            all.push(msg((t * 4) as i64 + 3, Some(&turn), "tool", "结果", None));
            all.push(msg((t * 4) as i64 + 4, Some(&turn), "assistant", "答", None));
        }
        let ctx = build_context_from(all);
        // 12 个 turn × 4 条全留，首组就是最早的 t0
        assert_eq!(ctx.len(), 48);
        assert_eq!(ctx.first().unwrap().turn_id.as_deref(), Some("t0"));
    }

    /// 0.9.0 审查回归（LIMIT 截断防护）：行数上限截在回合中间时，头部残组（无 user
    /// 起始、从 assistant/tool 行开始）整组丢弃——孤儿 tool 消息发出去会被上游 400
    #[test]
    fn leading_partial_turn_group_is_dropped() {
        let all = vec![
            // 残组：t0 的 user 行被 LIMIT 截掉了，剩 tool 结果行开头
            msg(2, Some("t0"), "assistant", "", Some(r#"[{"id":"c1"}]"#)),
            msg(3, Some("t0"), "tool", "[...]", None),
            msg(4, Some("t0"), "assistant", "答", None),
            // 完整组
            msg(5, Some("t1"), "user", "问", None),
            msg(6, Some("t1"), "assistant", "答", None),
        ];
        let ctx = build_context_from(all);
        let ids: Vec<i64> = ctx.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![5, 6], "残缺的 t0 组应整组丢弃");
        // 头部就是完整组（user 开头）时不受影响
        let all2 = vec![msg(1, Some("t0"), "user", "问", None), msg(2, Some("t1"), "user", "问", None)];
        assert_eq!(build_context_from(all2).len(), 2);
    }

    /// 2026-12-30：落库改为全文后，最近 turn 的超长 tool 结果回填模型前必须过 cap，
    /// 否则一篇几十万字的载荷会全文进上下文；阈值以内（界面/库里的全文）原样放行，
    /// user / assistant 正文从不截（AI 回复与用户消息没有截断一说）
    #[test]
    fn last_turn_tool_results_are_capped_for_model() {
        let max = super::super::tools::MODEL_RESULT_MAX_CHARS;
        let long = "字".repeat(max + 5_000);
        let all = vec![
            msg(1, Some("t1"), "user", "读笔记", None),
            msg(2, Some("t1"), "assistant", "", Some(r#"[{"id":"c1"}]"#)),
            msg(3, Some("t1"), "tool", &long, None),
            msg(4, Some("t1"), "assistant", "读完了", None),
        ];
        let ctx = build_context_from(all);
        let tool = ctx.iter().find(|m| m.role == "tool").unwrap();
        let n = tool.content.chars().count();
        assert!(n > max && n < max + 100, "截断后长度 {n}");
        assert!(tool.content.contains("已截断"));
        assert_eq!(ctx.iter().find(|m| m.id == 4).unwrap().content, "读完了");
        // 阈值以内的全文（库里就是全文）原样进上下文
        let within = "字".repeat(max);
        let all2 = vec![
            msg(1, Some("t1"), "user", "读笔记", None),
            msg(2, Some("t1"), "tool", &within, None),
        ];
        assert_eq!(build_context_from(all2)[1].content.chars().count(), max);
    }

    /// 2026-12-30 长会话压缩：摘要置顶注入（user 角色 + 前缀），id ≤ 边界的已摘要消息不再进窗口；
    /// 未压缩（边界 0 / 空摘要）时既不丢消息也不注入
    #[test]
    fn summary_prepended_and_compacted_messages_dropped() {
        let all = vec![
            msg(1, Some("t1"), "user", "旧问题一", None),
            msg(2, Some("t1"), "assistant", "旧答一", None),
            msg(3, Some("t2"), "user", "旧问题二", None),
            msg(4, Some("t2"), "assistant", "旧答二", None),
            msg(5, Some("t3"), "user", "新问题", None),
        ];
        // 边界 4：t1/t2 已摘要，只剩 t3；摘要带前缀置顶
        let ctx = build_context_with_summary(all.clone(), 4, "更早的要点");
        assert_eq!(ctx.len(), 2);
        assert_eq!(ctx[0].role, "user");
        assert!(ctx[0].content.starts_with(super::super::compact::SUMMARY_PREFIX));
        assert!(ctx[0].content.ends_with("更早的要点"));
        assert_eq!(ctx[1].content, "新问题");
        // 未压缩：原样、不注入
        let plain = build_context_with_summary(all, 0, "");
        assert_eq!(plain.len(), 5);
        assert!(!plain.iter().any(|m| m.content.contains("摘要")));
    }

    /// 缓存优化：工作区记忆每轮可能被后台重写，必须放在旧历史之后、当前用户消息之前——
    /// 否则它一变就让整段历史前缀失效（缓存率骤降）
    #[test]
    fn workspace_memory_goes_before_current_user_message_not_head() {
        let all = vec![
            msg(1, Some("t1"), "user", "旧问题", None),
            msg(2, Some("t1"), "assistant", "旧回答", None),
            msg(3, Some("t2"), "user", "当前问题", None),
        ];
        let ctx = build_context_with_memories(all, 0, "", Some("工作区记忆内容"));
        assert_eq!(ctx.len(), 4);
        assert_eq!(ctx[0].content, "旧问题");
        assert_eq!(ctx[1].content, "旧回答");
        assert!(ctx[2].content.contains("工作区记忆内容"));
        assert_eq!(ctx[3].content, "当前问题");
        // 摘要 + 记忆：摘要置顶，记忆仍在当前 user 前
        let ctx2 = build_context_with_memories(
            vec![msg(3, Some("t2"), "user", "当前问题", None)],
            0,
            "摘要",
            Some("工作区记忆内容"),
        );
        assert!(ctx2[0].content.contains("摘要"));
        assert!(ctx2[1].content.contains("工作区记忆内容"));
        assert_eq!(ctx2[2].content, "当前问题");
    }

    /// 缓存一致性：历史重放与当轮发送的 tool 结果截断必须逐字节一致（含 kb_search 的更大上限）
    #[test]
    fn tool_result_history_cap_matches_turn_cap() {
        let max = super::super::tools::MODEL_RESULT_MAX_CHARS;
        let kb_max = crate::kb::search::KB_MODEL_RESULT_MAX_CHARS;
        let long = "字".repeat(max + 5_000);
        let mut m = msg(3, Some("t1"), "tool", &long, None);
        m.tool_name = Some("kb_search".into());
        let ctx = build_context_from(vec![msg(1, Some("t1"), "user", "问", None), m]);
        let tool = ctx.iter().find(|x| x.role == "tool").unwrap();
        assert_eq!(tool.content, super::super::tools::cap_for_tool("kb_search", &long));
        assert!(tool.content.chars().count() < kb_max + 100);
        // 普通工具：与 cap_for_model 一致
        let plain = build_context_from(vec![
            msg(1, Some("t1"), "user", "问", None),
            msg(3, Some("t1"), "tool", &long, None),
        ]);
        let tool2 = plain.iter().find(|x| x.role == "tool").unwrap();
        assert_eq!(tool2.content, super::super::tools::cap_for_model(&long));
    }
}
