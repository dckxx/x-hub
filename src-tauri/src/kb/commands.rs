//! 知识库 Tauri 命令（`kb_*` / `embedding_*` / `rerank_*`）与设置读写。

use std::path::Path;
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{Emitter, State};

use super::{repo, KbCollection, KbDocument, KbDocumentDetail, KbOverview, KbScope};
use crate::commands::DbState;
use crate::config::{self, AppConfig};
use crate::embedding::{self, EmbeddingInput, EmbeddingSettingsView, EmbeddingTestResult};
use crate::rerank::{self, RerankInput, RerankSettingsView, RerankTestResult};

const URL_FETCH_MAX_BYTES: usize = 10 * 1024 * 1024;
const URL_FETCH_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbAddDuplicate {
    pub source: String,
    pub document_id: i64,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbAddError {
    pub source: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KbAddResult {
    pub doc_ids: Vec<i64>,
    pub duplicates: Vec<KbAddDuplicate>,
    pub errors: Vec<KbAddError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbVectorStatus {
    pub configured: bool,
    pub ready: bool,
    pub has_key: bool,
    pub model: String,
    pub dim: Option<u32>,
    pub pending_docs: i64,
    pub stale_docs: i64,
    pub failed_docs: i64,
    pub none_docs: i64,
    /// 当前模型下仍缺向量的 ready 文档数
    pub missing_docs: i64,
    pub total_docs: i64,
    /// status='ready' 的文档数（含尚未向量化的）
    pub ready_docs: i64,
    /// 所有 ready 文档都已被当前模型向量覆盖
    pub vectors_ready: bool,
    /// 可用于「混合检索」：Embedding 就绪 且 范围内所有 ready 文档已向量化
    pub hybrid_available: bool,
    pub last_error: Option<String>,
    pub rerank_configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbEnhancementStatus {
    pub parent_child_enabled: bool,
    pub context_enabled: bool,
    pub context_model: String,
    /// 切块方式与当前设置不一致、需要重新索引的 ready 文档数
    pub layout_mismatch_docs: i64,
    /// 关闭上下文前缀后，仍有旧前缀索引需要重新索引才完全生效的文档数
    pub context_off_mismatch_docs: i64,
    pub context_pending_docs: i64,
    pub context_failed_docs: i64,
    pub context_ready_docs: i64,
    pub context_missing_docs: i64,
    /// 最近一条上下文前缀生成失败原因（空 = 无）
    pub context_error: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbResolvedChunk {
    pub chunk_id: i64,
    pub document_id: i64,
    pub title: String,
    pub source_kind: String,
    pub ext: String,
    pub page: Option<i64>,
    pub heading: String,
    pub parent_id: Option<i64>,
    pub excerpt: String,
}

fn kb_changed(app: &tauri::AppHandle) {
    let _ = app.emit("kb-changed", ());
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn valid_collection(conn: &rusqlite::Connection, cid: Option<i64>) -> Result<(), String> {
    if let Some(id) = cid {
        if repo::get_collection(conn, id).map_err(err_str)?.is_none() {
            return Err(format!("知识库集合不存在（id={id}）"));
        }
    }
    Ok(())
}

// ---------------- 概览 / 集合 / 文档 ----------------

#[tauri::command]
pub fn kb_overview(state: State<'_, DbState>) -> Result<KbOverview, String> {
    let conn = state.0.lock().map_err(err_str)?;
    repo::overview(&conn).map_err(err_str)
}

#[tauri::command]
pub fn kb_collections_list(state: State<'_, DbState>) -> Result<Vec<KbCollection>, String> {
    let conn = state.0.lock().map_err(err_str)?;
    repo::list_collections(&conn).map_err(err_str)
}

#[tauri::command]
pub fn kb_collection_create(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    name: String,
    color: Option<String>,
) -> Result<KbCollection, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("集合名不能为空".into());
    }
    let conn = state.0.lock().map_err(err_str)?;
    let created = repo::create_collection(&conn, name, color.as_deref().unwrap_or(""))
        .map_err(|e| {
            if e.to_string().to_lowercase().contains("unique") {
                "已存在同名集合".to_string()
            } else {
                format!("创建集合失败：{e}")
            }
        })?;
    drop(conn);
    // 集合变化要通知其它窗口（知识库问答范围下拉依赖 kb-changed 刷新）
    kb_changed(&app);
    Ok(created)
}

#[tauri::command]
pub fn kb_collection_update(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    id: i64,
    name: String,
    color: Option<String>,
) -> Result<KbCollection, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("集合名不能为空".into());
    }
    let conn = state.0.lock().map_err(err_str)?;
    let prev = repo::get_collection(&conn, id).map_err(err_str)?;
    let Some(prev) = prev else { return Err("集合不存在".into()) };
    let updated = repo::update_collection(&conn, id, name, color.as_deref().unwrap_or(&prev.color))
        .map_err(|e| {
            if e.to_string().to_lowercase().contains("unique") {
                "已存在同名集合".to_string()
            } else {
                format!("更新集合失败：{e}")
            }
        })?
        .ok_or_else(|| "集合不存在".to_string())?;
    drop(conn);
    kb_changed(&app);
    Ok(updated)
}

#[tauri::command]
pub fn kb_collection_delete(app: tauri::AppHandle, state: State<'_, DbState>, id: i64) -> Result<(), String> {
    let conn = state.0.lock().map_err(err_str)?;
    repo::delete_collection(&conn, id).map_err(err_str)?;
    drop(conn);
    kb_changed(&app);
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn kb_documents_list(
    state: State<'_, DbState>,
    collection_id: Option<i64>,
    filter: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    query: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
) -> Result<Vec<KbDocument>, String> {
    let conn = state.0.lock().map_err(err_str)?;
    repo::list_documents(
        &conn,
        &repo::ListDocsQuery {
            collection_id,
            filter,
            kind,
            status,
            query,
            limit: limit.unwrap_or(200),
            offset: offset.unwrap_or(0),
        },
    )
    .map_err(err_str)
}

#[tauri::command]
pub fn kb_document_detail(state: State<'_, DbState>, id: i64) -> Result<KbDocumentDetail, String> {
    let conn = state.0.lock().map_err(err_str)?;
    repo::detail(&conn, id).map_err(err_str)?.ok_or_else(|| "资料不存在".into())
}

#[tauri::command]
pub fn kb_set_favorite(state: State<'_, DbState>, id: i64, on: bool) -> Result<bool, String> {
    let conn = state.0.lock().map_err(err_str)?;
    let ok = repo::set_favorite(&conn, id, on).map_err(err_str)?;
    if !ok {
        return Err("资料不存在".into());
    }
    Ok(true)
}

// ---------------- 导入：文件 / URL / 速记 ----------------

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("打开文件失败：{e}"))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取文件失败：{e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "md" | "markdown" => "text/markdown",
        "txt" => "text/plain",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html",
        _ => "application/octet-stream",
    }
}

fn title_from_path(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(300).collect())
        .unwrap_or_else(|| "未命名资料".into())
}

fn write_kb_file(rel_name: &str, bytes: &[u8]) -> Result<String, String> {
    let dir = super::files_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建知识库目录失败：{e}"))?;
    let path = dir.join(rel_name);
    std::fs::write(&path, bytes).map_err(|e| format!("写入知识库文件失败：{e}"))?;
    Ok(format!("kb/files/{rel_name}"))
}

fn add_one_file(
    state: &DbState,
    path: &str,
    collection_id: Option<i64>,
    result: &mut KbAddResult,
) {
    let source = path.to_string();
    let p = Path::new(path);
    let meta = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) => {
            result.errors.push(KbAddError { source, error: format!("文件不存在或无法读取：{e}") });
            return;
        }
    };
    if !meta.is_file() {
        result.errors.push(KbAddError { source, error: "不是文件".into() });
        return;
    }
    if meta.len() > super::MAX_FILE_BYTES {
        result.errors.push(KbAddError {
            source,
            error: format!("文件超过 100 MB 上限（{} MB）", meta.len() / 1024 / 1024),
        });
        return;
    }
    let ext = p
        .extension()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !super::SUPPORTED_EXTENSIONS.contains(&ext.as_str()) {
        result.errors.push(KbAddError {
            source,
            error: format!("不支持的格式「.{ext}」（支持 md / txt / docx / pdf / html）"),
        });
        return;
    }
    let hash = match sha256_file(p) {
        Ok(h) => h,
        Err(e) => {
            result.errors.push(KbAddError { source, error: e });
            return;
        }
    };
    {
        let conn = match state.0.lock() {
            Ok(c) => c,
            Err(e) => {
                result.errors.push(KbAddError { source, error: format!("数据库不可用：{e}") });
                return;
            }
        };
        if let Ok(Some(dup)) = repo::find_by_hash(&conn, &hash) {
            result.duplicates.push(KbAddDuplicate {
                source,
                document_id: dup.id,
                title: dup.title,
            });
            return;
        }
    }
    let rel_name = format!("{hash}.{ext}");
    if let Err(e) = std::fs::copy(p, super::files_dir().join(&rel_name)) {
        // 目录可能尚不存在
        if let Err(e2) = std::fs::create_dir_all(super::files_dir())
            .and_then(|_| std::fs::copy(p, super::files_dir().join(&rel_name)))
        {
            result.errors.push(KbAddError { source, error: format!("复制文件失败：{e} / {e2}") });
            return;
        }
    }
    let new_doc = repo::NewDocument {
        collection_id,
        title: title_from_path(path),
        source_kind: "file".into(),
        source_url: String::new(),
        source_note_id: None,
        file_path: format!("kb/files/{rel_name}"),
        mime: mime_for_ext(&ext).into(),
        ext,
        size_bytes: meta.len() as i64,
        content_hash: hash,
    };
    let conn = match state.0.lock() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_file(super::files_dir().join(&rel_name));
            result.errors.push(KbAddError { source, error: format!("数据库不可用：{e}") });
            return;
        }
    };
    match repo::insert_document(&conn, &new_doc) {
        Ok(id) => result.doc_ids.push(id),
        Err(e) => {
            // 入库失败：清掉刚复制的副本，避免留下无人引用的孤儿文件
            let _ = std::fs::remove_file(super::files_dir().join(&rel_name));
            result.errors.push(KbAddError { source, error: format!("写入数据库失败：{e}") });
        }
    }
}

#[tauri::command]
pub async fn kb_add_files(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    paths: Vec<String>,
    collection_id: Option<i64>,
) -> Result<KbAddResult, String> {
    let mut result = KbAddResult::default();
    {
        let conn = state.0.lock().map_err(err_str)?;
        valid_collection(&conn, collection_id)?;
    }
    for path in &paths {
        // 重活（SHA-256、复制大文件）在 DB 锁外做，只在查重 / 入库时短暂加锁
        add_one_file(&state, path, collection_id, &mut result);
    }
    if !result.doc_ids.is_empty() {
        super::jobs::kick(app.clone());
        kb_changed(&app);
    }
    Ok(result)
}

async fn fetch_url_html(url: &str) -> Result<(String, String, String), String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "网址格式不正确".to_string())?;
    if !(parsed.scheme() == "http" || parsed.scheme() == "https") {
        return Err("仅支持 http/https 网页链接".into());
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(URL_FETCH_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败：{e}"))?;
    let resp = client
        .get(parsed)
        .header("User-Agent", "Mozilla/5.0 (compatible; x-hub-knowledge-base)")
        .send()
        .await
        .map_err(|e| format!("网页抓取失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("网页抓取失败：HTTP {}", status.as_u16()));
    }
    if let Some(len) = resp.content_length() {
        if len as usize > URL_FETCH_MAX_BYTES {
            return Err("网页内容超过 10 MB 上限".into());
        }
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/html; charset=utf-8")
        .to_string();
    let final_url = resp.url().to_string();
    // 流式读取并实时限额：服务器不给 Content-Length 时也不能把超大响应整段读进内存
    use futures_util::StreamExt;
    let mut bytes: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("读取网页内容失败：{e}"))?;
        if bytes.len() + chunk.len() > URL_FETCH_MAX_BYTES {
            return Err("网页内容超过 10 MB 上限".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let html = super::parse::decode_html(&bytes, &content_type);
    Ok((html, content_type, final_url))
}

#[tauri::command]
pub async fn kb_add_url(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    url: String,
    collection_id: Option<i64>,
) -> Result<KbAddResult, String> {
    let url = url.trim().to_string();
    if url.is_empty() {
        return Err("网址不能为空".into());
    }
    let (html, _content_type, final_url) = fetch_url_html(&url).await?;
    let mut result = KbAddResult::default();
    {
        let conn = state.0.lock().map_err(err_str)?;
        valid_collection(&conn, collection_id)?;
    }
    let bytes = html.as_bytes();
    let hash = sha256_bytes(bytes);
    {
        let conn = state.0.lock().map_err(err_str)?;
        if let Some(dup) = repo::find_by_hash(&conn, &hash).map_err(err_str)? {
            result.duplicates.push(KbAddDuplicate { source: url.clone(), document_id: dup.id, title: dup.title });
            return Ok(result);
        }
    }
    // 先验证确实能抽到正文：JS 页面 / 需登录页面明确报错，不假装成功（解析放 DB 锁外）
    let parsed = match super::parse::parse_html(&html, &final_url) {
        Ok(p) => p,
        Err(e) => {
            result.errors.push(KbAddError { source: url.clone(), error: e });
            return Ok(result);
        }
    };
    let title = if parsed.title.trim().is_empty() || parsed.title == "未命名资料" {
        reqwest::Url::parse(&final_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_else(|| "网页资料".into())
    } else {
        parsed.title.chars().take(300).collect()
    };
    let rel_name = format!("{hash}.html");
    let rel_path = write_kb_file(&rel_name, bytes)?;
    let new_doc = repo::NewDocument {
        collection_id,
        title,
        source_kind: "url".into(),
        source_url: final_url,
        source_note_id: None,
        file_path: rel_path,
        // 网页原文统一存成 html 副本；来源 Content-Type 仅用于抓取时解码，不再信任
        mime: "text/html".into(),
        ext: "html".into(),
        size_bytes: bytes.len() as i64,
        content_hash: hash,
    };
    let conn = state.0.lock().map_err(err_str)?;
    match repo::insert_document(&conn, &new_doc) {
        Ok(id) => result.doc_ids.push(id),
        Err(e) => {
            let _ = std::fs::remove_file(super::files_dir().join(&rel_name));
            result.errors.push(KbAddError { source: url, error: format!("写入数据库失败：{e}") });
        }
    }
    if !result.doc_ids.is_empty() {
        super::jobs::kick(app.clone());
        kb_changed(&app);
    }
    Ok(result)
}

#[tauri::command]
pub async fn kb_add_notes(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    note_ids: Vec<i64>,
    collection_id: Option<i64>,
) -> Result<KbAddResult, String> {
    let mut result = KbAddResult::default();
    {
        let conn = state.0.lock().map_err(err_str)?;
        valid_collection(&conn, collection_id)?;
        for nid in &note_ids {
            let source = format!("note:{nid}");
            let note = match crate::repo::note::get(&conn, *nid) {
                Ok(n) => n,
                Err(_) => {
                    result.errors.push(KbAddError { source, error: "速记不存在".into() });
                    continue;
                }
            };
            if note.deleted_at.is_some() {
                result.errors.push(KbAddError { source, error: "该速记在回收站里，不能导入".into() });
                continue;
            }
            if note.kind != "text" {
                result.errors.push(KbAddError { source, error: "表格笔记暂不支持加入知识库".into() });
                continue;
            }
            let title = if note.title.trim().is_empty() { "未命名速记".to_string() } else { note.title.trim().chars().take(300).collect() };
            let body = format!("# {title}\n\n{}", note.content);
            let bytes = body.as_bytes();
            let hash = sha256_bytes(bytes);
            if let Some(dup) = repo::find_by_hash(&conn, &hash).map_err(err_str)? {
                result.duplicates.push(KbAddDuplicate { source, document_id: dup.id, title: dup.title });
                continue;
            }
            let rel_name = format!("{hash}.md");
            let rel_path = match write_kb_file(&rel_name, bytes) {
                Ok(p) => p,
                Err(e) => {
                    result.errors.push(KbAddError { source, error: e });
                    continue;
                }
            };
            let new_doc = repo::NewDocument {
                collection_id,
                title,
                source_kind: "note".into(),
                source_url: String::new(),
                source_note_id: Some(*nid),
                file_path: rel_path,
                mime: "text/markdown".into(),
                ext: "md".into(),
                size_bytes: bytes.len() as i64,
                content_hash: hash,
            };
            match repo::insert_document(&conn, &new_doc).map_err(err_str) {
                Ok(id) => result.doc_ids.push(id),
                Err(e) => {
                    let _ = std::fs::remove_file(super::files_dir().join(&rel_name));
                    result.errors.push(KbAddError { source, error: e });
                }
            }
        }
    }
    if !result.doc_ids.is_empty() {
        super::jobs::kick(app.clone());
        kb_changed(&app);
    }
    Ok(result)
}

/// 列出可导入的文本速记（前端「从速记选择」用；不含回收站与表格笔记）。
#[tauri::command]
pub fn kb_importable_notes(state: State<'_, DbState>) -> Result<Vec<serde_json::Value>, String> {
    let conn = state.0.lock().map_err(err_str)?;
    let notes = crate::repo::note::list(&conn).map_err(err_str)?;
    Ok(notes
        .into_iter()
        .filter(|n| n.kind == "text" && n.deleted_at.is_none())
        .map(|n| {
            serde_json::json!({
                "id": n.id,
                "title": n.title,
                "updatedAt": n.updated_at,
                "snippet": n.content.chars().take(80).collect::<String>(),
            })
        })
        .collect())
}

// ---------------- 重试 / 删除 / 引用解析 ----------------

#[tauri::command]
pub fn kb_retry_document(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    id: i64,
) -> Result<(), String> {
    reset_and_kick(&app, &state, id)
}

#[tauri::command]
pub fn kb_reindex_document(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    id: i64,
) -> Result<(), String> {
    reset_and_kick(&app, &state, id)
}

fn reset_and_kick(app: &tauri::AppHandle, state: &State<'_, DbState>, id: i64) -> Result<(), String> {
    {
        let conn = state.0.lock().map_err(err_str)?;
        if repo::get_document(&conn, id).map_err(err_str)?.is_none() {
            return Err("资料不存在".into());
        }
        repo::reset_for_reindex(&conn, id).map_err(err_str)?;
    }
    super::jobs::kick(app.clone());
    kb_changed(app);
    Ok(())
}

/// 删除物理副本（仅当没有其它资料再引用同一相对路径；只动 kb/files 下自有文件）。
fn remove_kb_file_if_unused(conn: &rusqlite::Connection, rel: &str) {
    if rel.trim().is_empty() {
        return;
    }
    if !rel.starts_with("kb/files/") || rel.contains("..") {
        return;
    }
    match repo::file_path_referenced(conn, rel) {
        Ok(true) => return,
        Ok(false) => {}
        Err(_) => return,
    }
    let path = crate::paths::data_root().join(rel);
    if let Err(e) = std::fs::remove_file(&path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("[知识库] 清理原文件失败 {}: {e}", path.display());
        }
    }
}

#[tauri::command]
pub fn kb_delete_document(app: tauri::AppHandle, state: State<'_, DbState>, id: i64) -> Result<(), String> {
    let conn = state.0.lock().map_err(err_str)?;
    let Some(rel) = repo::delete_document(&conn, id).map_err(err_str)? else {
        return Err("资料不存在".into());
    };
    remove_kb_file_if_unused(&conn, &rel);
    drop(conn);
    kb_changed(&app);
    Ok(())
}

/// 批量移出知识库（每份同样级联删分块 / 向量 / FTS 索引；原文件副本仅在无引用时清理）
#[tauri::command]
pub fn kb_delete_documents(app: tauri::AppHandle, state: State<'_, DbState>, ids: Vec<i64>) -> Result<usize, String> {
    let conn = state.0.lock().map_err(err_str)?;
    let (deleted, files) = repo::delete_documents(&conn, &ids).map_err(err_str)?;
    for rel in &files {
        remove_kb_file_if_unused(&conn, rel);
    }
    drop(conn);
    kb_changed(&app);
    Ok(deleted)
}

/// 批量移动资料到集合（collection_id = None → 未归类）
#[tauri::command]
pub fn kb_move_documents(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    ids: Vec<i64>,
    collection_id: Option<i64>,
) -> Result<usize, String> {
    let conn = state.0.lock().map_err(err_str)?;
    if let Some(cid) = collection_id {
        let exists: i64 = conn
            .query_row("SELECT COUNT(*) FROM kb_collections WHERE id = ?1", rusqlite::params![cid], |r| r.get(0))
            .map_err(err_str)?;
        if exists == 0 {
            return Err("集合不存在".into());
        }
    }
    let n = repo::move_documents(&conn, &ids, collection_id).map_err(err_str)?;
    drop(conn);
    kb_changed(&app);
    Ok(n)
}

/// 「在文件夹中显示」：打开数据根 kb/files 下这份资料的原文副本（file / url / note 都有副本）。
#[tauri::command]
pub fn kb_reveal_document(state: State<'_, DbState>, id: i64) -> Result<(), String> {
    let conn = state.0.lock().map_err(err_str)?;
    let doc = repo::get_document(&conn, id).map_err(err_str)?.ok_or_else(|| "资料不存在".to_string())?;
    if doc.file_path.trim().is_empty() {
        return Err("这份资料没有保存的原文件副本".into());
    }
    if !doc.file_path.starts_with("kb/files/") || doc.file_path.contains("..") {
        return Err("原文件路径不合法".into());
    }
    let path = crate::paths::data_root().join(&doc.file_path);
    if !path.exists() {
        return Err("原文件副本不存在（可能已被清理）".into());
    }
    crate::process::reveal_in_explorer(&path.to_string_lossy()).map_err(|e| format!("打开原文件位置失败：{e}"))
}

#[tauri::command]
pub fn kb_resolve_chunks(state: State<'_, DbState>, ids: Vec<i64>) -> Result<Vec<KbResolvedChunk>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let conn = state.0.lock().map_err(err_str)?;
    let mut out: Vec<KbResolvedChunk> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        if let Some(c) = conn
            .query_row(
                "SELECT c.id, c.document_id, d.title, d.source_kind, d.ext, c.page, c.heading, c.parent_id, c.text
                   FROM kb_chunks c JOIN kb_documents d ON d.id = c.document_id WHERE c.id = ?1",
                rusqlite::params![id],
                |r| {
                    let text: String = r.get(8)?;
                    let mut excerpt: String = text.chars().take(240).collect();
                    if text.chars().count() > 240 {
                        excerpt.push('…');
                    }
                    Ok(KbResolvedChunk {
                        chunk_id: r.get(0)?,
                        document_id: r.get(1)?,
                        title: r.get(2)?,
                        source_kind: r.get(3)?,
                        ext: r.get(4)?,
                        page: r.get(5)?,
                        heading: r.get(6)?,
                        parent_id: r.get(7)?,
                        excerpt,
                    })
                },
            )
            .optional()
            .map_err(err_str)?
        {
            out.push(c);
        }
    }
    Ok(out)
}

// ---------------- Embedding 设置 / 状态 ----------------

#[tauri::command]
pub fn embedding_settings_get() -> EmbeddingSettingsView {
    embedding::view(&config::load())
}

#[tauri::command]
pub async fn embedding_test(cfg: EmbeddingInput) -> EmbeddingTestResult {
    embedding::test_embedding(&cfg).await
}

#[tauri::command]
pub fn embedding_settings_save(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    input: EmbeddingInput,
) -> Result<EmbeddingSettingsView, String> {
    let base = input.base_url.trim().trim_end_matches('/').to_string();
    let model = input.model.trim().to_string();
    let mut cfg = {
        let _g = config::lock();
        let mut cfg = config::load();
        if !input.api_key.trim().is_empty() {
            embedding::save_api_key(input.api_key.trim())?;
        }
        let same_target =
            cfg.embedding_base_url.trim().trim_end_matches('/') == base && cfg.embedding_model.trim() == model;
        let dim = if base.is_empty() || model.is_empty() {
            None
        } else if let Some(d) = input.dim.filter(|d| *d > 0) {
            Some(d)
        } else if same_target {
            cfg.embedding_dim
        } else {
            None
        };
        cfg.embedding_provider_name = input.provider_name.trim().to_string();
        cfg.embedding_base_url = base;
        cfg.embedding_model = model;
        cfg.embedding_dim = dim;
        config::save(&cfg)?;
        cfg
    };
    // 设置变化后向量状态按当前 model_key 重新归类（更换模型 → 有旧向量的标 stale）
    {
        let conn = state.0.lock().map_err(err_str)?;
        let key = embedding::current_model_key(&cfg);
        repo::reclassify_vector_states(&conn, key.as_deref()).map_err(err_str)?;
    }
    super::jobs::kick(app.clone());
    kb_changed(&app);
    Ok(embedding::view(&cfg))
}

#[tauri::command]
pub fn embedding_settings_clear(app: tauri::AppHandle, state: State<'_, DbState>) -> Result<EmbeddingSettingsView, String> {
    {
        let _g = config::lock();
        let mut cfg = config::load();
        cfg.embedding_provider_name.clear();
        cfg.embedding_base_url.clear();
        cfg.embedding_model.clear();
        cfg.embedding_dim = None;
        config::save(&cfg)?;
    }
    embedding::clear_api_key();
    {
        let conn = state.0.lock().map_err(err_str)?;
        repo::reclassify_vector_states(&conn, None).map_err(err_str)?;
    }
    super::jobs::kick(app.clone());
    kb_changed(&app);
    Ok(embedding::view(&config::load()))
}

/// 选择向量模型（来自供应商已配置的模型条目）：把该条目的 base_url / model / 供应商名写入
/// embedding_* 配置，并把该条目的 API Key 复制到 embedding 独立钥匙串（embedding.rs 保持原样）。
/// model_id 为空 = 清空（等同 embedding_settings_clear）。
#[tauri::command]
pub fn kb_set_embedding_model(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    model_id: String,
) -> Result<EmbeddingSettingsView, String> {
    let model_id = model_id.trim().to_string();
    if model_id.is_empty() {
        return embedding_settings_clear(app, state);
    }
    let cfg = {
        let _g = config::lock();
        let mut cfg = config::load();
        let entry = cfg
            .chat_models
            .iter()
            .find(|m| m.id == model_id)
            .cloned()
            .ok_or_else(|| "所选模型条目不存在（可能已被删除）".to_string())?;
        if entry.model_type.trim() != "embedding" {
            return Err("所选模型不是向量模型（请先在供应商设置里把它添加为向量模型）".into());
        }
        let base = entry.base_url.trim().trim_end_matches('/').to_string();
        let model = entry.model.trim().to_string();
        let same_target =
            cfg.embedding_base_url.trim().trim_end_matches('/') == base && cfg.embedding_model.trim() == model;
        if !same_target {
            cfg.embedding_dim = None;
        }
        cfg.embedding_provider_name = entry.provider_name.clone();
        cfg.embedding_base_url = base;
        cfg.embedding_model = model;
        if let Some(k) = crate::chat::get_api_key(&entry.id) {
            embedding::save_api_key(&k)?;
        } else {
            embedding::clear_api_key();
        }
        config::save(&cfg)?;
        cfg
    };
    {
        let conn = state.0.lock().map_err(err_str)?;
        let key = embedding::current_model_key(&cfg);
        repo::reclassify_vector_states(&conn, key.as_deref()).map_err(err_str)?;
    }
    super::jobs::kick(app.clone());
    kb_changed(&app);
    Ok(embedding::view(&cfg))
}

#[tauri::command]
pub fn kb_vector_status(state: State<'_, DbState>) -> Result<KbVectorStatus, String> {
    let cfg = config::load();
    let key = embedding::current_model_key(&cfg);
    let conn = state.0.lock().map_err(err_str)?;
    let stats = repo::vector_stats(&conn, key.as_deref()).map_err(err_str)?;
    let last_error = repo::latest_vector_error(&conn).map_err(err_str)?;
    let vectors_ready = stats.ready_docs > 0 && stats.missing_docs == 0;
    Ok(KbVectorStatus {
        configured: embedding::is_configured(&cfg),
        ready: embedding::is_ready(&cfg),
        has_key: embedding::get_api_key().is_some(),
        model: cfg.embedding_model.clone(),
        dim: cfg.embedding_dim,
        pending_docs: stats.pending_docs,
        stale_docs: stats.stale_docs,
        failed_docs: stats.failed_docs,
        none_docs: stats.none_docs,
        missing_docs: stats.missing_docs,
        total_docs: stats.total_docs,
        ready_docs: stats.ready_docs,
        vectors_ready,
        hybrid_available: embedding::is_ready(&cfg) && vectors_ready,
        last_error,
        rerank_configured: rerank::is_configured(&cfg),
    })
}

#[tauri::command]
pub fn kb_revectorize_all(app: tauri::AppHandle, state: State<'_, DbState>) -> Result<usize, String> {
    let cfg = config::load();
    let Some(key) = embedding::current_model_key(&cfg) else {
        return Err("请先配置并测试连通 Embedding 模型（拿到向量维度）".into());
    };
    let n = {
        let conn = state.0.lock().map_err(err_str)?;
        repo::mark_missing_vectors_pending(&conn, &key).map_err(err_str)?
    };
    if n > 0 {
        super::jobs::kick(app.clone());
        kb_changed(&app);
    }
    Ok(n)
}

// ---------------- Rerank 设置 ----------------

#[tauri::command]
pub fn rerank_settings_get() -> RerankSettingsView {
    rerank::view(&config::load())
}

#[tauri::command]
pub async fn rerank_test(cfg: RerankInput) -> RerankTestResult {
    rerank::test_rerank(&cfg).await
}

#[tauri::command]
pub fn rerank_settings_save(app: tauri::AppHandle, input: RerankInput) -> Result<RerankSettingsView, String> {
    let mut cfg = {
        let _g = config::lock();
        let mut cfg = config::load();
        if !input.api_key.trim().is_empty() {
            rerank::save_api_key(input.api_key.trim())?;
        }
        cfg.rerank_provider_name = input.provider_name.trim().to_string();
        cfg.rerank_base_url = input.base_url.trim().trim_end_matches('/').to_string();
        cfg.rerank_model = input.model.trim().to_string();
        config::save(&cfg)?;
        cfg
    };
    let _ = &mut cfg;
    let _ = app.emit("kb-changed", ());
    Ok(rerank::view(&cfg))
}

#[tauri::command]
pub fn rerank_settings_clear(app: tauri::AppHandle) -> Result<RerankSettingsView, String> {
    {
        let _g = config::lock();
        let mut cfg = config::load();
        cfg.rerank_provider_name.clear();
        cfg.rerank_base_url.clear();
        cfg.rerank_model.clear();
        config::save(&cfg)?;
    }
    rerank::clear_api_key();
    let _ = app.emit("kb-changed", ());
    Ok(rerank::view(&config::load()))
}

/// 选择重排模型（来自供应商已配置的模型条目）：写入 rerank_* 配置并复制该条目的 API Key。
/// model_id 为空 = 清空（等同 rerank_settings_clear）。
#[tauri::command]
pub fn kb_set_rerank_model(app: tauri::AppHandle, model_id: String) -> Result<RerankSettingsView, String> {
    let model_id = model_id.trim().to_string();
    if model_id.is_empty() {
        return rerank_settings_clear(app);
    }
    let cfg = {
        let _g = config::lock();
        let mut cfg = config::load();
        let entry = cfg
            .chat_models
            .iter()
            .find(|m| m.id == model_id)
            .cloned()
            .ok_or_else(|| "所选模型条目不存在（可能已被删除）".to_string())?;
        if entry.model_type.trim() != "rerank" {
            return Err("所选模型不是重排模型（请先在供应商设置里把它添加为重排模型）".into());
        }
        cfg.rerank_provider_name = entry.provider_name.clone();
        cfg.rerank_base_url = entry.base_url.trim().trim_end_matches('/').to_string();
        cfg.rerank_model = entry.model.trim().to_string();
        if let Some(k) = crate::chat::get_api_key(&entry.id) {
            rerank::save_api_key(&k)?;
        } else {
            rerank::clear_api_key();
        }
        config::save(&cfg)?;
        cfg
    };
    let _ = &cfg;
    let _ = app.emit("kb-changed", ());
    Ok(rerank::view(&cfg))
}

// ---------------- 上下文前缀 / 父子分块设置 ----------------

fn enhancement_status(conn: &rusqlite::Connection, cfg: &AppConfig) -> Result<KbEnhancementStatus, String> {
    let stats = repo::context_stats(conn).map_err(err_str)?;
    let layout_mismatch_docs = repo::layout_mismatch_docs(conn, cfg.knowledge_parent_child_enabled).map_err(err_str)?;
    let context_off_mismatch_docs = if cfg.knowledge_context_enabled {
        0
    } else {
        repo::context_off_mismatch_docs(conn).map_err(err_str)?
    };
    Ok(KbEnhancementStatus {
        parent_child_enabled: cfg.knowledge_parent_child_enabled,
        context_enabled: cfg.knowledge_context_enabled,
        context_model: cfg.knowledge_context_model.clone(),
        layout_mismatch_docs,
        context_off_mismatch_docs,
        context_pending_docs: stats.pending_docs,
        context_failed_docs: stats.failed_docs,
        context_ready_docs: stats.ready_docs,
        context_missing_docs: stats.missing_docs,
        context_error: stats.context_error,
    })
}

#[tauri::command]
pub fn kb_enhancement_status(state: State<'_, DbState>) -> Result<KbEnhancementStatus, String> {
    let cfg = config::load();
    let conn = state.0.lock().map_err(err_str)?;
    enhancement_status(&conn, &cfg)
}

#[tauri::command]
pub fn kb_enhancement_settings_save(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
    context_enabled: bool,
    context_model: String,
    parent_child_enabled: bool,
) -> Result<KbEnhancementStatus, String> {
    let model = context_model.trim().to_string();
    let (old_model, old_context_enabled, cfg) = {
        let _g = config::lock();
        let mut cfg = config::load();
        let old_model = cfg.knowledge_context_model.clone();
        let old_context_enabled = cfg.knowledge_context_enabled;
        cfg.knowledge_context_enabled = context_enabled;
        cfg.knowledge_context_model = model.clone();
        cfg.knowledge_parent_child_enabled = parent_child_enabled;
        config::save(&cfg)?;
        (old_model, old_context_enabled, cfg)
    };
    {
        let conn = state.0.lock().map_err(err_str)?;
        // 改生成模型：已有前缀可能不再对口味/口径，标 stale 等用户点「生成」（不自动消耗额度）
        if context_enabled && model != old_model && (old_context_enabled || !model.is_empty()) {
            repo::mark_context_stale(&conn).map_err(err_str)?;
        }
    }
    let conn = state.0.lock().map_err(err_str)?;
    let status = enhancement_status(&conn, &cfg)?;
    drop(conn);
    super::jobs::kick(app.clone());
    kb_changed(&app);
    Ok(status)
}

#[tauri::command]
pub fn kb_context_generate_all(
    app: tauri::AppHandle,
    state: State<'_, DbState>,
) -> Result<usize, String> {
    let cfg = config::load();
    if !cfg.knowledge_context_enabled {
        return Err("请先开启 Contextual 上下文前缀".into());
    }
    let n = {
        let conn = state.0.lock().map_err(err_str)?;
        repo::mark_context_pending(&conn).map_err(err_str)?
    };
    if n > 0 {
        super::jobs::kick(app.clone());
        kb_changed(&app);
    }
    Ok(n)
}

#[tauri::command]
pub fn kb_reindex_all(app: tauri::AppHandle, state: State<'_, DbState>) -> Result<usize, String> {
    let n = {
        let conn = state.0.lock().map_err(err_str)?;
        repo::reset_all_ready_for_reindex(&conn).map_err(err_str)?
    };
    if n > 0 {
        super::jobs::kick(app.clone());
        kb_changed(&app);
    }
    Ok(n)
}

// ---------------- 检索测试 ----------------

#[tauri::command]
pub async fn kb_debug_search(
    state: State<'_, DbState>,
    query: String,
    queries: Option<Vec<String>>,
    scope: Option<KbScope>,
    limit: Option<usize>,
) -> Result<super::search::SearchOutcome, String> {
    let q = query.trim().to_string();
    let queries = queries
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let queries = if queries.is_empty() { vec![q.clone()] } else { queries };
    let req = super::search::SearchRequest {
        queries,
        semantic_query: Some(q),
        limit,
        document_id: None,
        scope,
    };
    let fut = {
        let conn = state.0.lock().map_err(err_str)?;
        super::search::search_with_conn(&conn, req)
    };
    fut.await
}
