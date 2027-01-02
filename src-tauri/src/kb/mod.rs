//! 内置知识库（docs/knowledge-base-builtin-plan.md）。
//!
//! 数据真相源全在 SQLite（`kb_*` 表）与 `<data_root>/kb/files/` 下的原文件副本：
//! - `parse.rs`：md/txt/docx/pdf/html 提取（纯本地）
//! - `chunk.rs`：结构优先的分块（单层 / 可选父子）
//! - `repo.rs`：数据访问（文档 / 片段 / 集合 / 状态）
//! - `jobs.rs`：后台串行 worker（解析入库 → 上下文前缀 → 向量化）
//! - `search.rs`：关键词 / 混合检索、RRF、可选 Rerank（`kb_search` 与检索测试共用）
//! - `commands.rs`：`kb_*` Tauri 命令
//!
//! Embedding / Rerank 是**可选增强**：未配置、未就绪或调用失败一律自动回退关键词检索，
//! 不会让知识库不可用。

pub mod chunk;
pub mod commands;
pub mod jobs;
pub mod parse;
pub mod repo;
pub mod search;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// 单文件上限（与界面文案一致：100 MB）
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// 支持导入的扩展名（小写、不含点）
pub const SUPPORTED_EXTENSIONS: &[&str] = &["md", "markdown", "txt", "docx", "pdf", "html", "htm"];

/// 知识库问答范围（会话级持久化在 `chat_sessions.kb_scope`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KbScope {
    /// all / collection / document / documents
    pub kind: String,
    #[serde(default)]
    pub id: Option<i64>,
    /// kind = documents 时的资料 id 列表（知识库页在筛选/搜索状态下「用 AI 助手提问」的范围）
    #[serde(default)]
    pub ids: Option<Vec<i64>>,
}

impl KbScope {
    pub fn all() -> Self {
        Self { kind: "all".into(), id: None, ids: None }
    }

    /// 归一并校验（四种形态；collection/document 必须带 id，documents 必须带非空 ids）。
    pub fn normalized(mut self) -> Result<Self, String> {
        self.kind = self.kind.trim().to_ascii_lowercase();
        match self.kind.as_str() {
            "all" => {
                self.id = None;
                self.ids = None;
                Ok(self)
            }
            "collection" | "document" => {
                self.ids = None;
                if self.id.is_none() {
                    return Err(format!("知识库范围 `{}` 缺少 id", self.kind));
                }
                Ok(self)
            }
            "documents" => {
                self.id = None;
                let ids = self.ids.take().unwrap_or_default();
                let mut seen = std::collections::HashSet::new();
                let mut clean: Vec<i64> =
                    ids.into_iter().filter(|id| *id > 0 && seen.insert(*id)).collect();
                if clean.is_empty() {
                    return Err("知识库范围 `documents` 缺少资料 id".into());
                }
                // 限量：当前筛选范围最多保留 2000 份，避免超长 IN 子句
                clean.truncate(2000);
                self.ids = Some(clean);
                Ok(self)
            }
            _ => Err(format!("未知的知识库范围：{}", self.kind)),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{\"kind\":\"all\"}".into())
    }
}

/// `send_agent_message` 的知识库参数：只有 scope（由宿主注入检索，模型不能自改）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbAskArgs {
    pub scope: KbScope,
}

/// 从 `chat_sessions.kb_scope` 文本解析范围；空/坏值视同关闭。
pub fn parse_scope(raw: Option<&str>) -> Option<KbScope> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let v: KbScope = serde_json::from_str(s).ok()?;
    v.normalized().ok()
}

pub fn kb_dir() -> PathBuf {
    crate::paths::data_root().join("kb")
}

pub fn files_dir() -> PathBuf {
    kb_dir().join("files")
}

/// 写入 FTS / Embedding 的检索文本：`context_prefix + "\n" + heading + "\n" + 原文`。
/// 展示与引用只用原文（`kb_chunks.text`），不让生成的前缀冒充原文。
pub fn retrieval_text(context_prefix: &str, heading: &str, text: &str) -> String {
    let mut s = String::new();
    let prefix = context_prefix.trim();
    if !prefix.is_empty() {
        s.push_str(prefix);
        s.push('\n');
    }
    let heading = heading.trim();
    if !heading.is_empty() {
        s.push_str(heading);
        s.push('\n');
    }
    s.push_str(text);
    s
}

// ---------------- 前端模型（serde camelCase） ----------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbCollection {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
    /// 该集合下资料数（详情/列表辅助）
    pub document_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbDocument {
    pub id: i64,
    pub collection_id: Option<i64>,
    pub collection_name: Option<String>,
    pub title: String,
    pub source_kind: String,
    pub source_url: String,
    pub source_note_id: Option<i64>,
    pub file_path: String,
    pub mime: String,
    pub ext: String,
    pub size_bytes: i64,
    pub page_count: Option<i64>,
    pub content_hash: String,
    pub status: String,
    pub error: String,
    pub chunk_count: i64,
    pub is_favorite: bool,
    pub vector_state: String,
    pub vector_error: String,
    pub context_state: String,
    pub context_error: String,
    pub progress: i64,
    pub created_at: String,
    pub updated_at: String,
    pub indexed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbChunk {
    pub id: i64,
    pub document_id: i64,
    pub ord: i64,
    pub page: Option<i64>,
    pub heading: String,
    pub text: String,
    pub char_len: i64,
    pub parent_id: Option<i64>,
    pub is_parent: bool,
    pub context_prefix: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbDocumentDetail {
    pub document: KbDocument,
    pub chunks: Vec<KbChunk>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbOverview {
    pub doc_count: i64,
    pub chunk_count: i64,
    pub collection_count: i64,
    pub last_indexed_at: Option<String>,
    pub status_counts: HashMap<String, i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_normalizes_and_rejects_bad_kinds() {
        assert_eq!(KbScope::all().normalized().unwrap(), KbScope::all());
        let c = KbScope { kind: " Collection ".into(), id: Some(3), ids: None }.normalized().unwrap();
        assert_eq!(c.kind, "collection");
        assert!(KbScope { kind: "collection".into(), id: None, ids: None }.normalized().is_err());
        assert!(KbScope { kind: "everything".into(), id: None, ids: None }.normalized().is_err());
        assert!(parse_scope(Some("")).is_none());
        assert!(parse_scope(Some("not json")).is_none());
        assert_eq!(parse_scope(Some(r#"{"kind":"all"}"#)), Some(KbScope::all()));
    }

    #[test]
    fn retrieval_text_puts_prefix_and_heading_before_original() {
        let t = retrieval_text("来自 Q2 复盘", "2.4 定价", "年付八折。");
        assert_eq!(t, "来自 Q2 复盘\n2.4 定价\n年付八折。");
        assert_eq!(retrieval_text("", "", "原文"), "原文");
    }

    /// 端到端（内存库、绕过 Tauri 命令层）：Markdown 解析 → 分块 → 入库建 FTS → 检索 → 删文档清 FTS。
    #[test]
    fn end_to_end_parse_chunk_index_search_delete() {
        use crate::config::AppConfig;
        use crate::db::init_in_memory;
        let conn = init_in_memory().unwrap();
        let md = "# 定价手册\n\n## 2.4 定价结论\n\n当前月付续费率为 23%，改为年付可以提前锁定收入，建议把年付设为主推方案。\n\n## 2.5 折扣策略\n\n年付折扣定为八折，首月年付占比从 18% 提升到 34%。";
        let parsed = parse::parse_markdown_text(md, "定价手册");
        let drafts = chunk::chunk_document(&parsed, false);
        assert!(!drafts.is_empty());
        let id = repo::insert_document(
            &conn,
            &repo::NewDocument {
                collection_id: None,
                title: "定价手册".into(),
                source_kind: "file".into(),
                source_url: String::new(),
                source_note_id: None,
                file_path: "kb/files/e2e.md".into(),
                mime: "text/markdown".into(),
                ext: "md".into(),
                size_bytes: md.len() as i64,
                content_hash: "e2e-hash".into(),
            },
        )
        .unwrap();
        repo::replace_chunks(&conn, id, "定价手册", &drafts).unwrap();
        repo::set_index_mode(&conn, id, "single").unwrap();
        repo::mark_ready(&conn, id, None, false, false).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let out = rt
            .block_on(search::search_with_config(
                &conn,
                search::SearchRequest { queries: vec!["年付".into(), "折扣".into()], limit: Some(8), ..Default::default() },
                &AppConfig::default(),
            ))
            .unwrap();
        assert_eq!(out.mode, "keyword");
        assert!(!out.hits.is_empty(), "解析入库后应能检索到片段");
        assert!(out.hits.iter().any(|h| h.title == "定价手册"));
        assert!(format!("{:?}", out.hits).contains("2.4 定价结论") || format!("{:?}", out.hits).contains("折扣"));
        assert!(repo::detail(&conn, id).unwrap().unwrap().chunks.iter().all(|c| c.text.contains("年付")));
        // 删除文档：chunks / FTS 连带清理
        repo::delete_document(&conn, id).unwrap();
        let fts: i64 = conn.query_row("SELECT COUNT(*) FROM kb_chunks_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(fts, 0);
        assert!(repo::get_document(&conn, id).unwrap().is_none());
    }
}
