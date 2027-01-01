//! 长会话自动压缩（计划 §4③，M5 提前至 2026-12-30 实施；ADR 0018 改为前缀重放）。
//!
//! 触发按**体积**而非条数：发消息前估算模型上下文字符数，超过 `agent_compact_threshold_chars`
//! 就把「最近 `agent_compact_keep_turns` 轮之外」的完整 turn 交给当前模型生成结构化摘要
//! （Claude Code auto-compact / Codex 同款：一次小模型调用换回大片上下文）。摘要注入上下文
//! 头部供模型「回忆」；历史消息完整保留在库里，界面照常显示并以分隔卡片标出记忆边界。
//!
//! 铁律：
//! - **只压完整 turn**，本轮 user 消息所在的 turn 永远不进摘要（与 context.rs 的窗口口径一致）
//! - **摘要请求重放原始前缀**（DSH 核心技巧）：messages = system head + 上次请求同款 tools +
//!   被压缩区域的原始消息 + 末尾一条摘要指令——前缀与上次路由请求 byte 级一致，provider 的
//!   KV cache 直接复用，只有末尾指令和摘要输出是新 token
//! - **模型调用失败退化为纯文本要点**（用户问题清单 + 最终回复首行），绝不因压缩失败卡住对话
//! - **用户点停止能掐断摘要调用**：复用回合的中断旗标
//! - 重放时 tool 结果先过 `cap_for_model`，几十万字的载荷不能把摘要请求自己撑爆

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::chat::ChatUsage;
use crate::models::{ChatMessage, ChatModelConfig};
use serde_json::Value;

/// 会话记忆笔记注入上下文时的前缀（模型据此知道这是回忆而非用户新指令；笔记由 AI 在压缩时维护、用户可编辑，
/// 注入的是笔记当前内容）
pub const SUMMARY_PREFIX: &str =
    "[本会话的记忆笔记]（由你在压缩时维护、用户可能编辑过；更早的原文已不在上下文里，需要笔记未包含的细节时用 search_history 工具检索：先按关键词搜，再按 turn_id 读回整轮）";

/// 记忆笔记指令：作为**最后一条 user 消息**跟在被压缩区域的原始消息之后（前面全是可缓存前缀）。
/// 产出直接写进速记「AI 记忆」里的会话笔记（用户可读可改），所以口径是「给人看的工作纪要」而非摘要
const SUMMARY_INSTRUCTION: &str = "以上是截至现在的对话历史。请把它整理成一份「记忆笔记」，作为后续对话的记忆。要求：\n\
 1. 用简体中文、Markdown，不超过 1500 字；\n\
 2. 分四段：「用户目标」「关键决策与用户偏好」「已改动的东西」「未完成/待跟进事项」；\
「已改动的东西」逐条列出创建/修改/删除过的文件、待办、笔记、提示词等的**具体名称与关键内容**（改了什么、改成什么样）；\n\
 3. 这份笔记用户会直接阅读和修改，写成给人看的工作纪要，省略寒暄与过程细节；\
不要编造对话中没有的内容，某段没有就写「无」；\n\
 4. 直接输出笔记正文，不要任何前言。";

/// 工作区记忆笔记注入上下文时的前缀（跨会话共享的项目级事实；比会话记忆更稳定，放上下文最前）
pub const WORKSPACE_MEMORY_PREFIX: &str = "[当前工作区的记忆笔记]（跨会话共享，由你在回合结束时维护、用户可能编辑过）";

/// 工作区记忆更新指令（回合结束后台调用，不进 agent 循环）
const WORKSPACE_MEMORY_INSTRUCTION: &str = "你在维护一个工作区的「长期记忆笔记」，供之后在这个工作区里的所有对话共享。\
下面给出当前笔记（可能为空）与刚刚结束的一个回合的报告，请输出更新后的笔记：\n\
 1. 简体中文、Markdown，不超过 800 字；\n\
 2. 只记「跨会话仍然有用」的项目级事实：技术栈与目录约定、架构/设计决策及其原因、关键文件在哪、\
长期待办与已知问题、用户明确表达过的偏好；不要记一次性的过程细节、寒暄、临时排查；\n\
 3. 保留仍然有效的内容，删除本回合推翻或已完成的，新增本回合确立的事实；\n\
 4. 不要编造报告和旧笔记里都没有的内容。直接输出笔记正文，不要前言。";

/// 回合报告（工作区记忆更新的输入之一）：最终回复 + 改动过的文件 + 执行过的工具。纯函数，便于单测
pub fn build_turn_report(final_reply: &str, file_changes: &[super::tools::FileChange], tool_names: &[String]) -> String {
    let mut out = String::new();
    out.push_str("本回合 AI 的最终回复：\n");
    let reply = final_reply.trim();
    let reply_text = if reply.is_empty() { "（无）".to_string() } else { truncate_chars(reply, 2000) };
    out.push_str(&reply_text);
    out.push_str("\n\n本回合改动的文件：\n");
    if file_changes.is_empty() {
        out.push_str("（无）\n");
    } else {
        for fc in file_changes {
            let verb = match fc.kind {
                super::tools::FileChangeKind::Created => "新建",
                super::tools::FileChangeKind::Modified => "修改",
                super::tools::FileChangeKind::Deleted => "删除",
                super::tools::FileChangeKind::Moved => "移动",
            };
            out.push_str(&format!("- {verb} {}（+{} −{}）\n", fc.path, fc.added, fc.removed));
        }
    }
    out.push_str("\n本回合执行过的工具：");
    let mut uniq: Vec<&str> = Vec::new();
    for n in tool_names {
        if !uniq.iter().any(|u| *u == n.as_str()) {
            uniq.push(n.as_str());
        }
    }
    out.push_str(&if uniq.is_empty() { "（无）".to_string() } else { uniq.join("、") });
    out
}

/// 工作区记忆更新请求：`[system: 记忆维护指令] + [user: 旧笔记 + 回合报告]`
pub fn build_workspace_memory_messages(ws_name: &str, previous: Option<&str>, turn_report: &str) -> Vec<ChatMessage> {
    let mut user = format!("工作区「{ws_name}」。\n\n<当前笔记>\n");
    user.push_str(previous.filter(|s| !s.trim().is_empty()).map(str::trim).unwrap_or("（尚无）"));
    user.push_str("\n</当前笔记>\n\n<回合报告>\n");
    user.push_str(turn_report.trim());
    user.push_str("\n</回合报告>");
    vec![wire("system", WORKSPACE_MEMORY_INSTRUCTION.to_string()), wire("user", user)]
}

/// 回合结束后台更新工作区记忆笔记（有文件改动 / bash 的回合才调）。返回新笔记正文 + usage
pub async fn update_workspace_memory(
    model: &ChatModelConfig,
    ws_name: &str,
    previous: Option<&str>,
    turn_report: &str,
    turn_id: &str,
) -> Result<(String, ChatUsage), String> {
    let msgs = build_workspace_memory_messages(ws_name, previous, turn_report);
    let mut out = String::new();
    let res = crate::chat::stream_chat_ex_with_cancel(
        model,
        &msgs,
        None,
        Some(turn_id),
        None,
        &mut out,
        &mut |_delta: String| Ok(()),
        None::<crate::chat::NoCallback>,
    )
    .await?;
    let text = out.trim().to_string();
    if text.is_empty() {
        return Err("模型返回空的工作区记忆".into());
    }
    Ok((text, res.usage))
}

/// 估算上下文体积（字符）：正文 + tool_calls 定义都计入（与 token 正相关，中文约 1 字≈1 token）
pub fn estimate_chars(msgs: &[ChatMessage]) -> usize {
    msgs.iter()
        .map(|m| m.content.chars().count() + m.tool_calls.as_deref().map_or(0, |s| s.chars().count()))
        .sum()
}

/// 是否触发压缩：阈值开启（>0）且体积超阈值，且保留轮之外还有可压缩的完整 turn
pub fn should_compact(chars: usize, threshold_chars: u32, compressible_turns: usize) -> bool {
    threshold_chars > 0 && chars > threshold_chars as usize && compressible_turns > 0
}

/// 保留轮数归一：配置为 0 时退回 1（至少保留本轮所在的 turn），避免把当前 user 消息摘要掉
pub fn keep_turns(cfg_keep: u32) -> usize {
    (cfg_keep as usize).max(1)
}

/// 压缩决策：给定按 turn 分好组的消息，切成（要摘要的消息, 压缩后保留的消息）。
/// `keep` 为保留的最近完整 turn 数（含本轮 user 所在的最后一组）；不足可压缩时返回 None
pub fn split_turns(groups: &[Vec<ChatMessage>], keep: usize) -> Option<(Vec<ChatMessage>, Vec<ChatMessage>)> {
    if groups.len() <= keep {
        return None;
    }
    let cut = groups.len() - keep;
    let to_summarize = groups[..cut].iter().flatten().cloned().collect();
    let kept = groups[cut..].iter().flatten().cloned().collect();
    Some((to_summarize, kept))
}

/// 摘要请求的 messages：`[system] + 被压缩区域的原始消息（tool 结果过 cap）+ [末尾一条指令]`。
/// 前缀（system + 历史）与上次路由请求一致，provider 的 KV cache 复用到指令之前；
/// 有旧摘要时附在指令里做滚动合并
pub fn build_summary_messages(
    system_prompt: &str,
    history: &[ChatMessage],
    previous: Option<&str>,
) -> Vec<ChatMessage> {
    let mut msgs: Vec<ChatMessage> = Vec::with_capacity(history.len() + 2);
    msgs.push(wire("system", system_prompt.to_string()));
    msgs.extend(history.iter().cloned().map(|mut m| {
        if m.role == "tool" {
            m.content = super::tools::cap_for_model(&m.content);
        }
        m
    }));
    let mut instruction = String::from(SUMMARY_INSTRUCTION);
    if let Some(p) = previous.filter(|s| !s.trim().is_empty()) {
        instruction.push_str(
            "\n\n更早一次压缩产生的记忆笔记如下（用户可能编辑过，以它为准），请把它与上面的对话合并为一份新的笔记\
（新对话优先，旧信息只保留仍然有用的）：\n<旧笔记>\n",
        );
        instruction.push_str(p.trim());
        instruction.push_str("\n</旧笔记>");
    }
    msgs.push(wire("user", instruction));
    msgs
}

/// 模型不可用/调用失败时的兜底摘要：有旧摘要保留在前，再列用户问题与各 turn 最终回复首行
pub fn fallback_summary(msgs: &[ChatMessage], previous: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(p) = previous.filter(|s| !s.trim().is_empty()) {
        out.push_str(p.trim());
        out.push_str("\n\n");
    }
    out.push_str("（模型摘要不可用，以下为自动提取的要点）\n");
    for m in msgs {
        if m.role == "user" {
            let line = m.content.trim();
            if !line.is_empty() && !m.hidden {
                out.push_str(&format!("- 用户：{}\n", truncate_chars(line, 120)));
            }
        } else if m.role == "assistant" && m.tool_calls.is_none() {
            let line = m.content.trim();
            if !line.is_empty() {
                out.push_str(&format!("- AI：{}\n", truncate_chars(line, 160)));
            }
        }
    }
    out.trim().to_string()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}…")
    }
}

fn wire(role: &str, content: String) -> ChatMessage {
    ChatMessage {
        id: 0,
        session_id: 0,
        turn_id: None,
        role: role.into(),
        content,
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

/// 调模型生成摘要（无 agent 循环；`tools` 传上次请求同款的 schemas 以复用缓存；增量不转发）。
/// 返回摘要正文 + 本次 usage（调用方计入会话用量）；模型空回复按失败处理交给上层兜底。
/// 取消时随 `stream_chat_ex_with_cancel` 返回 Err("已中断")
#[allow(clippy::too_many_arguments)]
pub async fn summarize(
    model: &ChatModelConfig,
    system_prompt: &str,
    history: &[ChatMessage],
    tools: Option<&[Value]>,
    previous: Option<&str>,
    turn_id: &str,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<(String, ChatUsage), String> {
    let msgs = build_summary_messages(system_prompt, history, previous);
    let mut out = String::new();
    let res = crate::chat::stream_chat_ex_with_cancel(
        model,
        &msgs,
        tools,
        Some(turn_id),
        cancel,
        &mut out,
        &mut |_delta: String| Ok(()),
        None::<crate::chat::NoCallback>,
    )
    .await?;
    let text = out.trim().to_string();
    if text.is_empty() {
        return Err("模型返回空摘要".into());
    }
    Ok((text, res.usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i64, turn: &str, role: &str, content: &str, tool_calls: Option<&str>) -> ChatMessage {
        ChatMessage {
            id,
            session_id: 1,
            turn_id: Some(turn.into()),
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
    fn turn_report_and_workspace_memory_messages() {
        // 回合报告：最终回复（截 2000 字）+ 文件改动逐条（动词 + 路径 + 增删）+ 工具名
        use super::super::tools::{FileChange, FileChangeKind};
        let fcs = vec![
            FileChange { path: "src/a.rs".into(), abs: "C:\\w\\src\\a.rs".into(), kind: FileChangeKind::Modified, added: 12, removed: 3, from: None, from_abs: None },
            FileChange { path: "docs/b.md".into(), abs: "C:\\w\\docs\\b.md".into(), kind: FileChangeKind::Created, added: 40, removed: 0, from: None, from_abs: None },
        ];
        let r = build_turn_report("修好了\n\n下一步……", &fcs, &["read_file".to_string(), "bash".to_string()]);
        assert!(r.contains("修好了") && r.contains("- 修改 src/a.rs（+12 −3）") && r.contains("- 新建 docs/b.md（+40 −0）"));
        assert!(r.contains("read_file、bash"));
        let empty = build_turn_report("", &[], &[]);
        assert!(empty.contains("（无）") && !empty.contains("read_file"));
        // 工作区记忆请求：system 指令 + user（旧笔记 + 报告）；无旧笔记时标「尚无」
        let msgs = build_workspace_memory_messages("项目", Some("旧事实"), &r);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert!(msgs[1].content.contains("<当前笔记>\n旧事实\n</当前笔记>"));
        assert!(msgs[1].content.contains("<回合报告>\n本回合 AI 的最终回复"));
        assert!(build_workspace_memory_messages("项目", Some("  "), "r")[1].content.contains("（尚无）"));
    }

    #[test]
    fn estimate_counts_content_and_tool_calls() {
        let msgs = vec![
            msg(1, "t1", "user", "四个字啊", None),
            msg(2, "t1", "assistant", "", Some(r#"[{"id":"c1"}]"#)), // 13 字符
        ];
        assert_eq!(estimate_chars(&msgs), 4 + 13);
        assert_eq!(estimate_chars(&[]), 0);
    }

    #[test]
    fn should_compact_needs_threshold_volume_and_turns() {
        assert!(should_compact(101, 100, 1));
        assert!(!should_compact(100, 100, 1), "未超阈值");
        assert!(!should_compact(101, 0, 1), "阈值 0 = 关闭");
        assert!(!should_compact(101, 100, 0), "保留轮之外没有可压缩的 turn");
    }

    #[test]
    fn keep_turns_floors_at_one() {
        assert_eq!(keep_turns(0), 1);
        assert_eq!(keep_turns(3), 3);
    }

    #[test]
    fn split_keeps_last_turns_intact() {
        let groups = vec![
            vec![msg(1, "t1", "user", "问一", None), msg(2, "t1", "assistant", "答一", None)],
            vec![msg(3, "t2", "user", "问二", None), msg(4, "t2", "assistant", "答二", None)],
            vec![msg(5, "t3", "user", "本轮", None)],
        ];
        // 保留最近 1 轮（本轮所在的 t3）：t1/t2 整组进摘要，组不拆
        let (to_summarize, kept) = split_turns(&groups, 1).unwrap();
        assert_eq!(to_summarize.iter().map(|m| m.id).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        assert_eq!(kept.iter().map(|m| m.id).collect::<Vec<_>>(), vec![5]);
        // 全部都在保留轮内：无可压缩
        assert!(split_turns(&groups, 3).is_none());
        assert!(split_turns(&groups, 5).is_none());
    }

    /// ADR 0018：摘要请求 = system + 原始历史 + 末尾指令，前缀与上次路由请求一致（KV cache 复用）；
    /// 被压缩区域里的超长 tool 结果过 cap，不能把摘要请求自己撑爆
    #[test]
    fn summary_messages_replay_prefix_with_trailing_instruction() {
        let max = super::super::tools::MODEL_RESULT_MAX_CHARS;
        let long = "字".repeat(max + 1_000);
        let history = vec![
            msg(1, "t1", "user", "问", None),
            msg(2, "t1", "assistant", "", Some(r#"[{"id":"c1"}]"#)),
            msg(3, "t1", "tool", &long, None),
            msg(4, "t1", "assistant", "答", None),
        ];
        let msgs = build_summary_messages("SYS", &history, None);
        assert_eq!(msgs.len(), 6);
        assert_eq!((msgs[0].role.as_str(), msgs[0].content.as_str()), ("system", "SYS"));
        // 历史原样重放（含 tool_calls），顺序不变
        assert_eq!(msgs[1].id, 1);
        assert_eq!(msgs[2].tool_calls.as_deref(), Some(r#"[{"id":"c1"}]"#));
        assert!(msgs[3].content.contains("已截断"), "超长 tool 结果在摘要请求里也要过 cap");
        assert_eq!(msgs[4].content, "答");
        // 最后一条是 user 指令
        assert_eq!(msgs[5].role, "user");
        assert!(msgs[5].content.starts_with("以上是截至现在的对话历史"));
        assert!(!msgs[5].content.contains("<旧笔记>"));
        // 滚动记忆：旧笔记附在指令里
        let with_prev = build_summary_messages("SYS", &history, Some("旧要点"));
        assert!(with_prev[5].content.contains("<旧笔记>\n旧要点\n</旧笔记>"));
    }

    #[test]
    fn fallback_lists_user_and_final_replies_but_skips_hidden() {
        let msgs = vec![
            msg(1, "t1", "user", "建三条待办", None),
            msg(2, "t1", "assistant", "", Some(r#"[{"id":"c1"}]"#)),
            msg(3, "t1", "tool", "[...]", None),
            msg(4, "t1", "assistant", "已建好", None),
            ChatMessage { hidden: true, ..msg(5, "t1", "user", "<system-reminder>时间</system-reminder>", None) },
        ];
        let s = fallback_summary(&msgs, Some("旧摘要"));
        assert!(s.starts_with("旧摘要"));
        assert!(s.contains("- 用户：建三条待办"));
        assert!(s.contains("- AI：已建好"));
        assert!(!s.contains("工具"), "兜底摘要只取问答主线，不带工具过程");
        assert!(!s.contains("system-reminder"), "隐藏的时间消息不进兜底摘要");
        // 过长的行截断加省略号
        let long = "长".repeat(200);
        assert!(fallback_summary(&[msg(1, "t1", "user", &long, None)], None).contains('…'));
    }
}
