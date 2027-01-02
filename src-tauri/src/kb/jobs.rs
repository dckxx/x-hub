//! 知识库后台 worker：解析入库 → Contextual 前缀 → 向量化。
//!
//! 单路串行后台任务（由命令 `kick` 唤醒），每次只领一个文档的一个阶段，避免把
//! 同步命令阻塞在 IO/网络里。进度与状态都写回 `kb_documents`，每步广播 `kb-changed`。
//! 重启时 `recover_incomplete` 把 parsing/indexing 复位为 queued，pending 的向量/前缀
//! 任务自然继续。

use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::OptionalExtension;
use tauri::{Emitter, Manager};

use super::parse::{self, ParsedContent};
use super::{chunk, repo};
use crate::commands::DbState;
use crate::config::AppConfig;
use crate::models::ChatMessage;

static RUNNING: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);

/// 启动时恢复未完成的入库任务并唤醒 worker。
pub fn start(app: tauri::AppHandle) {
    {
        let state = app.state::<DbState>();
        match state.0.lock() {
            Ok(conn) => match repo::recover_incomplete(&conn) {
                Ok(n) if n > 0 => log::info!("[知识库] 启动恢复 {n} 份未完成索引的资料"),
                _ => {}
            },
            Err(e) => log::warn!("[知识库] 启动恢复失败: {e}"),
        };
    }
    kick(app);
}

/// 唤醒 worker（幂等；正在跑时置 PENDING，由当前循环再扫一轮）。
pub fn kick(app: tauri::AppHandle) {
    PENDING.store(true, Ordering::SeqCst);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        loop {
            PENDING.store(false, Ordering::SeqCst);
            let more = match step_once(&app).await {
                Ok(more) => more,
                Err(e) => {
                    log::warn!("[知识库] worker 扫描失败: {e}");
                    false
                }
            };
            if !more && !PENDING.load(Ordering::SeqCst) {
                break;
            }
            tokio::task::yield_now().await;
        }
        RUNNING.store(false, Ordering::SeqCst);
        // 收尾竞态：退出前若又有新任务被 enqueue，重新起一轮
        if PENDING.load(Ordering::SeqCst) {
            kick(app);
        }
    });
}

/// 让所有主窗/浮窗刷新知识库界面。
pub fn notify(app: &tauri::AppHandle) {
    let _ = app.emit("kb-changed", ());
}

fn cfg() -> AppConfig {
    crate::config::load()
}

/// 扫一轮：有任务就执行一个，返回是否可能还有后续。
async fn step_once(app: &tauri::AppHandle) -> Result<bool, String> {
    let (ingest, context, vector) = {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        (
            repo::next_ingest_job(&conn).map_err(|e| e.to_string())?,
            repo::next_context_job(&conn).map_err(|e| e.to_string())?,
            repo::next_vector_job(&conn).map_err(|e| e.to_string())?,
        )
    };
    if let Some(id) = ingest {
        process_ingest(app, id).await?;
        return Ok(true);
    }
    if let Some(id) = context {
        process_context(app, id).await?;
        return Ok(true);
    }
    if let Some(id) = vector {
        process_vector(app, id).await?;
        return Ok(true);
    }
    Ok(false)
}

enum IngestResult {
    Parsed {
        title: String,
        page_count: Option<i64>,
        drafts: Vec<chunk::ChunkDraft>,
    },
    NeedsOcr {
        page_count: i64,
    },
}

async fn process_ingest(app: &tauri::AppHandle, doc_id: i64) -> Result<(), String> {
    let (doc, cfg) = {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let Some(doc) = repo::get_document(&conn, doc_id).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        repo::set_progress(&conn, doc_id, "parsing", 8).map_err(|e| e.to_string())?;
        (doc, cfg())
    };
    notify(app);

    let path = crate::paths::data_root().join(&doc.file_path);
    if !path.exists() {
        finish_failed(app, doc_id, "原文件不存在，无法解析（请删除后重新导入）");
        return Ok(());
    }
    let fallback_title = doc.title.clone();
    let ext = doc.ext.clone();
    let parent_child = cfg.knowledge_parent_child_enabled;

    {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        repo::set_progress(&conn, doc_id, "indexing", 35).map_err(|e| e.to_string())?;
    }
    notify(app);

    let parsed = tokio::task::spawn_blocking(move || -> Result<IngestResult, String> {
        match parse::parse_file(&path, &ext, &fallback_title) {
            Ok(ParsedContent::NeedsOcr { page_count }) => Ok(IngestResult::NeedsOcr { page_count }),
            Ok(ParsedContent::Parsed(doc)) => {
                let drafts = chunk::chunk_document(&doc, parent_child);
                Ok(IngestResult::Parsed {
                    title: doc.title.clone(),
                    page_count: doc.page_count,
                    drafts,
                })
            }
            Err(e) => Err(e),
        }
    })
    .await
    .map_err(|e| format!("解析任务异常退出：{e}"))?;

    match parsed {
        Err(e) => {
            finish_failed(app, doc_id, &e);
        }
        Ok(IngestResult::NeedsOcr { page_count }) => {
            let state = app.state::<DbState>();
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            if repo::get_document(&conn, doc_id).map_err(|e| e.to_string())?.is_some() {
                repo::mark_needs_ocr(&conn, doc_id, page_count).map_err(|e| e.to_string())?;
                // 没有可检索片段：向量/上下文保持 none，不进入后续队列
                conn.execute(
                    "UPDATE kb_documents SET vector_state='none', context_state='none' WHERE id=?1",
                    rusqlite::params![doc_id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(IngestResult::Parsed { title, page_count, drafts }) => {
            if drafts.is_empty() {
                finish_failed(app, doc_id, "没有提取到可索引的文字内容");
            } else {
                let state = app.state::<DbState>();
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                let Some(cur) = repo::get_document(&conn, doc_id).map_err(|e| e.to_string())? else {
                    return Ok(());
                };
                repo::replace_chunks(&conn, doc_id, &cur.title, &drafts).map_err(|e| e.to_string())?;
                let mode = if cfg.knowledge_parent_child_enabled { "parent_child" } else { "single" };
                repo::set_index_mode(&conn, doc_id, mode).map_err(|e| e.to_string())?;
                repo::mark_ready(
                    &conn,
                    doc_id,
                    page_count,
                    crate::embedding::is_ready(&cfg),
                    cfg.knowledge_context_enabled,
                )
                .map_err(|e| e.to_string())?;
                log::info!(
                    "[知识库] 入库完成: id={} title={} chunks={} title_from_parser={}",
                    doc_id,
                    cur.title,
                    drafts.iter().filter(|c| !c.is_parent).count(),
                    title
                );
            }
        }
    }
    notify(app);
    Ok(())
}

fn finish_failed(app: &tauri::AppHandle, doc_id: i64, error: &str) {
    let state = app.state::<DbState>();
    if let Ok(conn) = state.0.lock() {
        if let Err(e) = repo::mark_failed(&conn, doc_id, error) {
            log::warn!("[知识库] 标记失败状态出错: {e}");
        }
    }
    notify(app);
}

/// 用 `knowledge_context_model`（空 = 默认聊天模型）选一个可用聊天模型。
fn pick_context_model(cfg: &AppConfig) -> Result<crate::models::ChatModelConfig, String> {
    // 只从聊天模型里选（向量 / 重排模型不能用来生成上下文前缀）
    let is_chat = |m: &crate::models::ChatModelConfig| {
        let t = m.model_type.trim();
        t.is_empty() || t == "chat"
    };
    let pick = |key: &str| {
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        cfg.chat_models
            .iter()
            .filter(|m| is_chat(m))
            .find(|m| m.id == key || m.name == key)
            .cloned()
    };
    let name = cfg.knowledge_context_model.trim();
    if name.is_empty() {
        // 跟随当前对话选中的模型（chat_selected_model）——与设置页文案一致；
        // 不再优先 is_default：默认模型可能不可用（如未实名 / 额度不足），会让所有上下文前缀生成失败。
        pick(cfg.chat_selected_model.trim())
            .or_else(|| cfg.chat_models.iter().filter(|m| is_chat(m)).find(|m| m.is_default).cloned())
            .or_else(|| cfg.chat_models.iter().filter(|m| is_chat(m)).next().cloned())
            .ok_or_else(|| "还没有配置对话模型（设置 → AI 助手 → 供应商），无法生成上下文前缀".to_string())
    } else {
        pick(name)
            .or_else(|| cfg.chat_models.iter().filter(|m| is_chat(m)).find(|m| m.is_default).cloned())
            .or_else(|| cfg.chat_models.iter().filter(|m| is_chat(m)).next().cloned())
            .ok_or_else(|| "还没有配置对话模型，无法生成上下文前缀".to_string())
    }
}

fn context_messages(title: &str, heading: &str, text: &str, prev: &str, next: &str) -> Vec<ChatMessage> {
    let msg = |role: &str, content: String| ChatMessage {
        id: 0,
        session_id: 0,
        turn_id: None,
        role: role.to_string(),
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
    };
    let system = "你是知识库检索助手。请为给定资料片段写一段 50–100 字的上下文说明，供检索使用。\
只输出这段说明本身：点明它来自哪篇资料、哪一章节，以及它在讲什么（必要时概括前文/后文的关联）。\
不要复述全文，不要使用 Markdown、列表或引号，不要编造资料中没有的信息。"
        .to_string();
    let mut user = format!("资料标题：《{title}》\n");
    if !heading.trim().is_empty() {
        user.push_str(&format!("章节路径：{}\n", heading.trim()));
    }
    if !prev.trim().is_empty() {
        user.push_str(&format!("前文摘录：{}\n", prev.chars().rev().take(300).collect::<String>().chars().rev().collect::<String>()));
    }
    if !next.trim().is_empty() {
        user.push_str(&format!("后文摘录：{}\n", next.chars().take(300).collect::<String>()));
    }
    user.push_str("片段原文：\n");
    user.push_str(text);
    vec![msg("system", system), msg("user", user)]
}

fn strip_prefix_text(s: &str) -> String {
    // 去掉模型爱加的包裹引号；归一换行与多余空白成单行
    let s = s
        .trim()
        .replace('\n', " ")
        .replace(['"', '“', '”', '\''], "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn generate_one_prefix(
    model: &crate::models::ChatModelConfig,
    title: &str,
    heading: &str,
    text: &str,
    prev: &str,
    next: &str,
) -> Result<String, String> {
    let messages = context_messages(title, heading, text, prev, next);
    let mut out = String::new();
    crate::chat::stream_chat(model, &messages, &mut out, |_| Ok(())).await?;
    let p = strip_prefix_text(&out);
    if p.is_empty() {
        return Err("模型返回了空的上下文前缀".into());
    }
    Ok(p.chars().take(400).collect())
}

async fn process_context(app: &tauri::AppHandle, doc_id: i64) -> Result<(), String> {
    let (doc, cfg) = {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let Some(doc) = repo::get_document(&conn, doc_id).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        (doc, cfg())
    };
    if !cfg.knowledge_context_enabled {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        repo::set_context_state(&conn, doc_id, "stale", "").map_err(|e| e.to_string())?;
        notify(app);
        return Ok(());
    }
    let model = match pick_context_model(&cfg) {
        Ok(m) => m,
        Err(e) => {
            let state = app.state::<DbState>();
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            repo::set_context_state(&conn, doc_id, "failed", &e).map_err(|e| e.to_string())?;
            notify(app);
            return Ok(());
        }
    };
    // 记录开始生成时的模型身份：生成期间换模型 / 关闭开关则中止，不能按旧模型写 ready
    let start_model = (model.id.clone(), model.base_url.clone(), model.model.clone());
    let (chunks, title) = {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let chunks = repo::list_searchable_chunks(&conn, doc_id).map_err(|e| e.to_string())?;
        (chunks, doc.title.clone())
    };

    let mut first_error: Option<String> = None;
    // 每批最多生成 4 块就让出 worker：大文档的上下文任务不再一次性占住唯一 worker，
    // 剩余块仍为 pending，按 updated_at 轮转继续（见 repo::next_context_job）
    let mut done = 0usize;
    let total = chunks.len();
    for (i, c) in chunks.iter().enumerate() {
        // 每块处理前以库里的当前状态为准：块被删除 / 重索引（id 已换）就放弃本轮；
        // 已有前缀（上一轮生成过 / 并发任务写过）就跳过——不能用开头的快照判断
        {
            let state = app.state::<DbState>();
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            let cur: Option<String> = conn
                .query_row(
                    "SELECT context_prefix FROM kb_chunks WHERE id = ?1",
                    rusqlite::params![c.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            match cur {
                None => return Ok(()),
                Some(p) if !p.trim().is_empty() => continue,
                Some(_) => {}
            }
        }
        // 生成期间配置变化（关闭上下文开关 / 换模型）：中止并把状态留给下次，不按旧模型写 ready
        {
            let cfg_now = crate::config::load();
            let same_model = cfg_now.knowledge_context_enabled
                && pick_context_model(&cfg_now)
                    .map(|m| (m.id, m.base_url, m.model) == start_model)
                    .unwrap_or(false);
            if !same_model {
                let state = app.state::<DbState>();
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                if repo::get_document(&conn, doc_id).map_err(|e| e.to_string())?.is_some() {
                    repo::set_context_state(&conn, doc_id, "stale", "").map_err(|e| e.to_string())?;
                }
                drop(conn);
                notify(app);
                return Ok(());
            }
        }
        let prev = if i > 0 { chunks[i - 1].text.as_str() } else { "" };
        let next = if i + 1 < total { chunks[i + 1].text.as_str() } else { "" };
        match generate_one_prefix(&model, &title, &c.heading, &c.text, prev, next).await {
            Ok(prefix) => {
                let state = app.state::<DbState>();
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                // 若用户中途重新索引/删除：当前 chunk 已不存在则放弃，避免把前缀写错行
                let exists: i64 = conn
                    .query_row("SELECT COUNT(*) FROM kb_chunks WHERE id = ?1", rusqlite::params![c.id], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                if exists == 0 {
                    return Ok(());
                }
                repo::update_context_prefix(&conn, c.id, &prefix).map_err(|e| e.to_string())?;
                done += 1;
                if done >= 4 {
                    break;
                }
            }
            Err(e) => {
                first_error = Some(e);
                break;
            }
        }
    }

    {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        if repo::get_document(&conn, doc_id).map_err(|e| e.to_string())?.is_none() {
            return Ok(());
        }
        // 前缀进 FTS；展示/引用只用原文
        repo::refresh_fts_for_doc(&conn, doc_id, &title).map_err(|e| e.to_string())?;
        // 检索文本变了 → 旧向量不能继续用；有 Embedding 配置就排 pending 等 worker 重算
        repo::clear_vectors_for_doc(&conn, doc_id).map_err(|e| e.to_string())?;
        let vstate = if crate::embedding::is_ready(&cfg) { "pending" } else { "none" };
        repo::set_vector_state(&conn, doc_id, vstate, "").map_err(|e| e.to_string())?;
        // 收尾时统计仍缺前缀的可检索块：生成期间有块被清空 / 新加（如用户又点了生成）时
        // 保持 pending 让 worker 继续补齐，不能标 ready 假装完成
        let missing_prefix: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0 AND TRIM(context_prefix) = ''",
                rusqlite::params![doc_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        match &first_error {
            Some(e) => repo::set_context_state(&conn, doc_id, "failed", e).map_err(|e| e.to_string())?,
            None if missing_prefix > 0 => {
                repo::set_context_state(&conn, doc_id, "pending", "").map_err(|e| e.to_string())?;
            }
            None => repo::set_context_state(&conn, doc_id, "ready", "").map_err(|e| e.to_string())?,
        }
    }
    notify(app);
    Ok(())
}

async fn process_vector(app: &tauri::AppHandle, doc_id: i64) -> Result<(), String> {
    let (cfg, chunks) = {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        if repo::get_document(&conn, doc_id).map_err(|e| e.to_string())?.is_none() {
            return Ok(());
        }
        (cfg(), repo::list_searchable_chunks(&conn, doc_id).map_err(|e| e.to_string())?)
    };
    let Some(model_key) = crate::embedding::current_model_key(&cfg) else {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        repo::set_vector_state(&conn, doc_id, "none", "").map_err(|e| e.to_string())?;
        notify(app);
        return Ok(());
    };
    let dim = cfg.embedding_dim.map(|d| d as i64).unwrap_or(0);
    if chunks.is_empty() {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        repo::set_vector_state(&conn, doc_id, "none", "").map_err(|e| e.to_string())?;
        notify(app);
        return Ok(());
    }
    let mut all: Vec<(i64, Vec<f32>)> = Vec::with_capacity(chunks.len());
    let mut error: Option<String> = None;
    for batch in chunks.chunks(16) {
        // 每批请求前确认：文档还在且 ready、分块未换、Embedding 模型没变——
        // 否则立刻停止（不再为已删除 / 已重索引 / 已换模型的文档继续请求付费接口）
        {
            let state = app.state::<DbState>();
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            let still_ready = repo::get_document(&conn, doc_id)
                .map_err(|e| e.to_string())?
                .is_some_and(|d| d.status == "ready");
            let now_chunks = repo::list_searchable_chunks(&conn, doc_id).map_err(|e| e.to_string())?;
            let same_chunks = now_chunks.len() == chunks.len()
                && now_chunks.iter().zip(chunks.iter()).all(|(a, b)| a.id == b.id);
            drop(conn);
            if !still_ready || !same_chunks {
                notify(app);
                return Ok(());
            }
        }
        if crate::embedding::current_model_key(&crate::config::load()).as_deref() != Some(model_key.as_str()) {
            log::info!("[知识库] 向量化期间 Embedding 配置已变化，中止本轮 id={doc_id}");
            notify(app);
            return Ok(());
        }
        let texts: Vec<String> = batch
            .iter()
            .map(|c| super::retrieval_text(&c.context_prefix, &c.heading, &c.text))
            .collect();
        match crate::embedding::embed_for_config(&cfg, &texts).await {
            Ok(vecs) => {
                if vecs.len() != batch.len() {
                    error = Some(format!("Embedding 返回条数不符：期望 {}，实际 {}", batch.len(), vecs.len()));
                    break;
                }
                for (c, v) in batch.iter().zip(vecs.into_iter()) {
                    if v.len() != dim as usize {
                        error = Some(format!("Embedding 维度不符：期望 {dim}，实际 {}", v.len()));
                        break;
                    }
                    all.push((c.id, v));
                }
                if error.is_some() {
                    break;
                }
            }
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }

    let state = app.state::<DbState>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let Some(cur) = repo::get_document(&conn, doc_id).map_err(|e| e.to_string())? else {
        return Ok(());
    };
    // 等待网络期间设置可能被改/清空：旧 model_key 的向量不能再写入（否则 UI 显示 ready 却不用）
    let cfg_now = crate::config::load();
    if crate::embedding::current_model_key(&cfg_now).as_deref() != Some(model_key.as_str()) {
        log::info!("[知识库] 向量化期间 Embedding 配置已变化，丢弃本轮结果 id={doc_id}");
        notify(app);
        return Ok(());
    }
    if let Some(err) = error {
        if cur.status == "ready" {
            repo::set_vector_state(&conn, doc_id, "failed", &err).map_err(|e| e.to_string())?;
        }
        drop(conn);
        notify(app);
        return Ok(());
    }
    // 并发防护：等待网络期间若被重新索引/删除，chunk id 已变化 → 丢弃本次结果重来
    let now_chunks = repo::list_searchable_chunks(&conn, doc_id).map_err(|e| e.to_string())?;
    let ids_now: Vec<i64> = now_chunks.iter().map(|c| c.id).collect();
    let ids_old: Vec<i64> = chunks.iter().map(|c| c.id).collect();
    if cur.status != "ready" || ids_now != ids_old {
        notify(app);
        return Ok(());
    }
    if let Err(e) = repo::replace_doc_vectors(&conn, doc_id, &model_key, dim, &all) {
        repo::set_vector_state(&conn, doc_id, "failed", &e.to_string()).map_err(|e| e.to_string())?;
    } else {
        repo::set_vector_state(&conn, doc_id, "ready", "").map_err(|e| e.to_string())?;
        log::info!("[知识库] 向量化完成: id={} chunks={}", doc_id, all.len());
    }
    drop(conn);
    notify(app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn context_prompt_contains_title_heading_and_neighbor_text() {
        let ms = context_messages("定价策略", "2.4 定价结论", "当前月付续费率为 23%。", "上一段内容", "下一段内容");
        assert_eq!(ms.len(), 2);
        assert!(ms[0].content.contains("50–100"));
        let u = &ms[1].content;
        assert!(u.contains("定价策略"));
        assert!(u.contains("2.4 定价结论"));
        assert!(u.contains("上一段内容"));
        assert!(u.contains("下一段内容"));
        assert!(u.contains("当前月付续费率为 23%。"));
    }

    #[test]
    fn prefix_text_is_trimmed_to_one_line() {
        assert_eq!(strip_prefix_text("  “来自《定价》第二章，讲年付。”\n"), "来自《定价》第二章，讲年付。");
        assert_eq!(strip_prefix_text("\"abc\"\n x"), "abc x");
    }

    #[test]
    fn context_model_falls_back_to_default_when_empty_or_missing() {
        let mut c = AppConfig::default();
        c.chat_models = vec![crate::models::ChatModelConfig {
            id: "a".into(), name: "A".into(), base_url: "https://a.invalid/v1".into(),
            model: "a-model".into(), api_key: String::new(), is_default: true, has_api_key: false,
            provider_name: "A".into(), supports_vision: false,
            thinking_mode: String::new(), extra_body: String::new(), context_window_tokens: 0,
            model_type: "chat".into(),
        }];
        assert_eq!(pick_context_model(&c).unwrap().id, "a");
        c.knowledge_context_model = "nope".into();
        assert_eq!(pick_context_model(&c).unwrap().id, "a");
    }

    #[test]
    fn context_model_follows_selected_chat_model_before_default() {
        // 「跟随当前对话模型」：chat_selected_model 优先于 is_default（默认模型可能不可用）
        let mut c = AppConfig::default();
        c.chat_models = vec![
            crate::models::ChatModelConfig {
                id: "default-bad".into(), name: "bad".into(), base_url: "https://a.invalid/v1".into(),
                model: "bad".into(), api_key: String::new(), is_default: true, has_api_key: true,
                provider_name: "A".into(), supports_vision: false,
                thinking_mode: String::new(), extra_body: String::new(), context_window_tokens: 0,
                model_type: "chat".into(),
            },
            crate::models::ChatModelConfig {
                id: "selected-ok".into(), name: "ok".into(), base_url: "https://a.invalid/v1".into(),
                model: "ok".into(), api_key: String::new(), is_default: false, has_api_key: true,
                provider_name: "A".into(), supports_vision: false,
                thinking_mode: String::new(), extra_body: String::new(), context_window_tokens: 0,
                model_type: "chat".into(),
            },
        ];
        c.chat_selected_model = "selected-ok".into();
        assert_eq!(pick_context_model(&c).unwrap().id, "selected-ok");
        // 显式指定 knowledge_context_model 时仍以它为准
        c.knowledge_context_model = "default-bad".into();
        assert_eq!(pick_context_model(&c).unwrap().id, "default-bad");
    }
}
