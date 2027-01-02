//! 知识库数据访问层（kb_collections / kb_documents / kb_chunks / kb_chunks_fts / kb_vectors）。
//!
//! 约定：文本时间戳统一用 `crate::repo::now()`（无时区 UTC 串，与全库一致）；
//! 此处不做文件系统 I/O（原文件进出由 commands / jobs 处理）。

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Result};

use super::chunk::ChunkDraft;
use super::{
    retrieval_text, KbChunk, KbCollection, KbDocument, KbDocumentDetail, KbOverview,
};

const DOC_COLS: &str = "d.id, d.collection_id, (SELECT c.name FROM kb_collections c WHERE c.id = d.collection_id), \
d.title, d.source_kind, d.source_url, d.source_note_id, d.file_path, d.mime, d.ext, d.size_bytes, \
d.page_count, d.content_hash, d.status, d.error, d.chunk_count, d.is_favorite, d.vector_state, \
d.vector_error, d.context_state, d.context_error, d.progress, d.created_at, d.updated_at, d.indexed_at";

const CHUNK_COLS: &str = "id, document_id, ord, page, heading, text, char_len, parent_id, is_parent, context_prefix";

fn now() -> String {
    crate::repo::now()
}

fn row_to_collection(row: &rusqlite::Row) -> Result<KbCollection> {
    Ok(KbCollection {
        id: row.get(0)?,
        name: row.get(1)?,
        color: row.get(2)?,
        sort_order: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        document_count: row.get(6)?,
    })
}

fn row_to_document(row: &rusqlite::Row) -> Result<KbDocument> {
    Ok(KbDocument {
        id: row.get(0)?,
        collection_id: row.get(1)?,
        collection_name: row.get(2)?,
        title: row.get(3)?,
        source_kind: row.get(4)?,
        source_url: row.get(5)?,
        source_note_id: row.get(6)?,
        file_path: row.get(7)?,
        mime: row.get(8)?,
        ext: row.get(9)?,
        size_bytes: row.get(10)?,
        page_count: row.get(11)?,
        content_hash: row.get(12)?,
        status: row.get(13)?,
        error: row.get(14)?,
        chunk_count: row.get(15)?,
        is_favorite: row.get::<_, i64>(16)? != 0,
        vector_state: row.get(17)?,
        vector_error: row.get(18)?,
        context_state: row.get(19)?,
        context_error: row.get(20)?,
        progress: row.get(21)?,
        created_at: row.get(22)?,
        updated_at: row.get(23)?,
        indexed_at: row.get(24)?,
    })
}

pub fn row_to_chunk(row: &rusqlite::Row) -> Result<KbChunk> {
    Ok(KbChunk {
        id: row.get(0)?,
        document_id: row.get(1)?,
        ord: row.get(2)?,
        page: row.get(3)?,
        heading: row.get(4)?,
        text: row.get(5)?,
        char_len: row.get(6)?,
        parent_id: row.get(7)?,
        is_parent: row.get::<_, i64>(8)? != 0,
        context_prefix: row.get(9)?,
    })
}

// ---------------- 集合 ----------------

pub fn list_collections(conn: &Connection) -> Result<Vec<KbCollection>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.name, c.color, c.sort_order, c.created_at, c.updated_at,
                (SELECT COUNT(*) FROM kb_documents d WHERE d.collection_id = c.id)
           FROM kb_collections c ORDER BY c.sort_order ASC, c.id ASC",
    )?;
    let rows = stmt.query_map([], row_to_collection)?;
    rows.collect()
}

pub fn get_collection(conn: &Connection, id: i64) -> Result<Option<KbCollection>> {
    conn.query_row(
        "SELECT c.id, c.name, c.color, c.sort_order, c.created_at, c.updated_at,
                (SELECT COUNT(*) FROM kb_documents d WHERE d.collection_id = c.id)
           FROM kb_collections c WHERE c.id = ?1",
        params![id],
        row_to_collection,
    )
    .optional()
}

pub fn create_collection(conn: &Connection, name: &str, color: &str) -> Result<KbCollection> {
    let ts = now();
    let next_order: i64 = conn
        .query_row("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM kb_collections", [], |r| r.get(0))
        .unwrap_or(1);
    conn.execute(
        "INSERT INTO kb_collections (name, color, sort_order, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![name.trim(), color.trim(), next_order, ts],
    )?;
    let id = conn.last_insert_rowid();
    Ok(get_collection(conn, id)?.expect("刚创建的集合必须能读回"))
}

pub fn update_collection(conn: &Connection, id: i64, name: &str, color: &str) -> Result<Option<KbCollection>> {
    let n = conn.execute(
        "UPDATE kb_collections SET name = ?1, color = ?2, updated_at = ?3 WHERE id = ?4",
        params![name.trim(), color.trim(), now(), id],
    )?;
    if n == 0 {
        return Ok(None);
    }
    get_collection(conn, id)
}

pub fn delete_collection(conn: &Connection, id: i64) -> Result<usize> {
    // kb_documents.collection_id 外键 ON DELETE SET NULL：资料不跟着删，变为未归类
    conn.execute("DELETE FROM kb_collections WHERE id = ?1", params![id])
}

// ---------------- 文档 ----------------

pub struct ListDocsQuery {
    pub collection_id: Option<i64>,
    pub filter: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub query: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

pub fn list_documents(conn: &Connection, q: &ListDocsQuery) -> Result<Vec<KbDocument>> {
    let mut clauses: Vec<String> = Vec::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(cid) = q.collection_id {
        clauses.push("d.collection_id = ?".into());
        values.push(SqlValue::Integer(cid));
    }
    match q.filter.as_deref() {
        Some("favorite") => clauses.push("d.is_favorite = 1".into()),
        Some("uncategorized") => clauses.push("d.collection_id IS NULL".into()),
        _ => {}
    }
    if let Some(kind) = q.kind.as_deref().filter(|s| !s.trim().is_empty()) {
        clauses.push("d.source_kind = ?".into());
        values.push(SqlValue::Text(kind.trim().to_string()));
    }
    if let Some(status) = q.status.as_deref().filter(|s| !s.trim().is_empty()) {
        clauses.push("d.status = ?".into());
        values.push(SqlValue::Text(status.trim().to_string()));
    }
    if let Some(query) = q.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let pat = format!("%{}%", escape_like(query));
        clauses.push("d.title LIKE ? ESCAPE '\\'".into());
        values.push(SqlValue::Text(pat));
    }
    let where_sql = if clauses.is_empty() { String::new() } else { format!(" WHERE {}", clauses.join(" AND ")) };
    let order = if q.filter.as_deref() == Some("recent") {
        " ORDER BY d.created_at DESC, d.id DESC"
    } else {
        " ORDER BY d.updated_at DESC, d.id DESC"
    };
    let limit = q.limit.clamp(1, 1000);
    let offset = q.offset.max(0);
    let sql = format!(
        "SELECT {DOC_COLS} FROM kb_documents d{where_sql}{order} LIMIT ? OFFSET ?"
    );
    values.push(SqlValue::Integer(limit));
    values.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), row_to_document)?;
    rows.collect()
}

pub fn get_document(conn: &Connection, id: i64) -> Result<Option<KbDocument>> {
    conn.query_row(
        &format!("SELECT {DOC_COLS} FROM kb_documents d WHERE d.id = ?1"),
        params![id],
        row_to_document,
    )
    .optional()
}

pub fn find_by_hash(conn: &Connection, hash: &str) -> Result<Option<KbDocument>> {
    if hash.trim().is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!("SELECT {DOC_COLS} FROM kb_documents d WHERE d.content_hash = ?1 ORDER BY d.id ASC LIMIT 1"),
        params![hash],
        row_to_document,
    )
    .optional()
}

pub fn list_chunks(conn: &Connection, document_id: i64) -> Result<Vec<KbChunk>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {CHUNK_COLS} FROM kb_chunks WHERE document_id = ?1 ORDER BY ord ASC, id ASC"
    ))?;
    let rows = stmt.query_map(params![document_id], row_to_chunk)?;
    rows.collect()
}

pub fn list_searchable_chunks(conn: &Connection, document_id: i64) -> Result<Vec<KbChunk>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {CHUNK_COLS} FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0 ORDER BY ord ASC, id ASC"
    ))?;
    let rows = stmt.query_map(params![document_id], row_to_chunk)?;
    rows.collect()
}

pub fn detail(conn: &Connection, id: i64) -> Result<Option<KbDocumentDetail>> {
    let Some(document) = get_document(conn, id)? else {
        return Ok(None);
    };
    let chunks = list_chunks(conn, id)?;
    Ok(Some(KbDocumentDetail { document, chunks }))
}

pub fn overview(conn: &Connection) -> Result<KbOverview> {
    let doc_count: i64 = conn.query_row("SELECT COUNT(*) FROM kb_documents", [], |r| r.get(0))?;
    let chunk_count: i64 =
        conn.query_row("SELECT COALESCE(SUM(chunk_count), 0) FROM kb_documents", [], |r| r.get(0))?;
    let collection_count: i64 = conn.query_row("SELECT COUNT(*) FROM kb_collections", [], |r| r.get(0))?;
    let last_indexed_at: Option<String> =
        conn.query_row("SELECT MAX(indexed_at) FROM kb_documents", [], |r| r.get(0))?;
    let mut status_counts: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM kb_documents GROUP BY status")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            status_counts.insert(k, v);
        }
    }
    Ok(KbOverview { doc_count, chunk_count, collection_count, last_indexed_at, status_counts })
}

pub struct NewDocument {
    pub collection_id: Option<i64>,
    pub title: String,
    pub source_kind: String,
    pub source_url: String,
    pub source_note_id: Option<i64>,
    pub file_path: String,
    pub mime: String,
    pub ext: String,
    pub size_bytes: i64,
    pub content_hash: String,
}

pub fn insert_document(conn: &Connection, d: &NewDocument) -> Result<i64> {
    let ts = now();
    conn.execute(
        "INSERT INTO kb_documents
          (collection_id, title, source_kind, source_url, source_note_id, file_path, mime, ext,
           size_bytes, content_hash, status, progress, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'queued', 0, ?11, ?11)",
        params![
            d.collection_id,
            d.title.trim(),
            d.source_kind,
            d.source_url,
            d.source_note_id,
            d.file_path,
            d.mime,
            d.ext,
            d.size_bytes,
            d.content_hash,
            ts
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn delete_document(conn: &Connection, id: i64) -> Result<Option<String>> {
    let file: Option<Option<String>> = conn
        .query_row("SELECT file_path FROM kb_documents WHERE id = ?1", params![id], |r| r.get(0))
        .optional()?;
    let Some(file_path) = file else { return Ok(None) };
    conn.execute("DELETE FROM kb_documents WHERE id = ?1", params![id])?;
    Ok(Some(file_path.unwrap_or_default()))
}

/// 批量移出知识库：返回 (删除的文档数, 被删文档的 file_path 列表)。
/// 与单删同一口径：外键级联删 kb_chunks / kb_vectors，触发器清 FTS。
pub fn delete_documents(conn: &Connection, ids: &[i64]) -> Result<(usize, Vec<String>)> {
    // 整批一个事务：中途失败全部回滚（不会留下删了一半的资料）
    let tx = conn.unchecked_transaction()?;
    let mut files = Vec::new();
    let mut deleted = 0usize;
    for &id in ids {
        if let Some(rel) = delete_document(&tx, id)? {
            deleted += 1;
            if !rel.trim().is_empty() {
                files.push(rel);
            }
        }
    }
    tx.commit()?;
    Ok((deleted, files))
}

/// 批量移动资料到集合（collection_id = None → 未归类）。返回更新行数。
pub fn move_documents(conn: &Connection, ids: &[i64], collection_id: Option<i64>) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut sql = String::from("UPDATE kb_documents SET collection_id = ?1, updated_at = ?2 WHERE id IN (");
    for i in 0..ids.len() {
        if i > 0 {
            sql.push(',');
        }
        sql.push_str(&format!("?{}", i + 3));
    }
    sql.push(')');
    let mut params: Vec<rusqlite::types::Value> = vec![
        match collection_id {
            Some(c) => rusqlite::types::Value::Integer(c),
            None => rusqlite::types::Value::Null,
        },
        rusqlite::types::Value::Text(now()),
    ];
    for &id in ids {
        params.push(rusqlite::types::Value::Integer(id));
    }
    let n = conn.execute(&sql, rusqlite::params_from_iter(params.iter()))?;
    Ok(n)
}

/// 同一物理文件（相对路径）是否仍被其它资料引用（删除/重建时按引用计数清理）。
pub fn file_path_referenced(conn: &Connection, file_path: &str) -> Result<bool> {
    if file_path.trim().is_empty() {
        return Ok(false);
    }
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM kb_documents WHERE file_path = ?1",
        params![file_path],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

pub fn set_favorite(conn: &Connection, id: i64, on: bool) -> Result<bool> {
    let n = conn.execute(
        "UPDATE kb_documents SET is_favorite = ?1, updated_at = ?2 WHERE id = ?3",
        params![if on { 1 } else { 0 }, now(), id],
    )?;
    Ok(n > 0)
}

/// 重新索引 / 重试：清空旧 chunks（触发器清 FTS、外键级联清 vectors），重置各阶段状态。
pub fn reset_for_reindex(conn: &Connection, id: i64) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let exists: i64 = tx.query_row("SELECT COUNT(*) FROM kb_documents WHERE id = ?1", params![id], |r| r.get(0))?;
    if exists == 0 {
        return Ok(false);
    }
    tx.execute("DELETE FROM kb_chunks WHERE document_id = ?1", params![id])?;
    tx.execute(
        "UPDATE kb_documents SET status = 'queued', error = '', chunk_count = 0, vector_state = 'none',
                vector_error = '', context_state = 'none', context_error = '', progress = 0,
                indexed_at = NULL, updated_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    tx.commit()?;
    Ok(true)
}

pub fn recover_incomplete(conn: &Connection) -> Result<usize> {
    conn.execute(
        "UPDATE kb_documents SET status = 'queued', progress = 0, error = '' WHERE status IN ('parsing', 'indexing')",
        [],
    )
}

pub fn set_progress(conn: &Connection, id: i64, status: &str, progress: i64) -> Result<()> {
    conn.execute(
        "UPDATE kb_documents SET status = ?1, progress = ?2, updated_at = ?3 WHERE id = ?4",
        params![status, progress, now(), id],
    )?;
    Ok(())
}

pub fn mark_failed(conn: &Connection, id: i64, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE kb_documents SET status = 'failed', error = ?1, progress = 100, updated_at = ?2 WHERE id = ?3",
        params![error, now(), id],
    )?;
    Ok(())
}

pub fn mark_needs_ocr(conn: &Connection, id: i64, page_count: i64) -> Result<()> {
    conn.execute(
        "UPDATE kb_documents SET status = 'needs_ocr', page_count = ?1, error = '', progress = 100, updated_at = ?2 WHERE id = ?3",
        params![page_count, now(), id],
    )?;
    Ok(())
}

/// 写新 chunks（先清本 doc 旧块）+ FTS 行（仅 is_parent=0）。返回可检索块数。
pub fn replace_chunks(conn: &Connection, doc_id: i64, title: &str, drafts: &[ChunkDraft]) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    // 清旧块：DELETE 触发器同步清 FTS（recursive_triggers=ON），vectors 由外键级联清
    tx.execute("DELETE FROM kb_chunks WHERE document_id = ?1", params![doc_id])?;
    let mut ids: Vec<i64> = Vec::with_capacity(drafts.len());
    let mut active = 0usize;
    for (ord, d) in drafts.iter().enumerate() {
        tx.execute(
            "INSERT INTO kb_chunks
              (document_id, ord, page, heading, text, char_len, parent_id, is_parent, context_prefix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)",
            params![
                doc_id,
                ord as i64,
                d.page,
                d.heading,
                d.text,
                d.char_len,
                if d.is_parent { 1 } else { 0 },
                d.context_prefix
            ],
        )?;
        let id = tx.last_insert_rowid();
        if let Some(pidx) = d.parent_index {
            let pid = *ids.get(pidx).ok_or_else(|| {
                rusqlite::Error::InvalidParameterName("parent_index out of range".into())
            })?;
            tx.execute("UPDATE kb_chunks SET parent_id = ?1 WHERE id = ?2", params![pid, id])?;
        }
        ids.push(id);
        if !d.is_parent {
            active += 1;
            let fts_text = retrieval_text(&d.context_prefix, &d.heading, &d.text);
            tx.execute(
                "INSERT INTO kb_chunks_fts (rowid, text, heading, doc_title) VALUES (?1, ?2, ?3, ?4)",
                params![id, fts_text, d.heading, title],
            )?;
        }
    }
    tx.execute(
        "UPDATE kb_documents SET chunk_count = ?1, error = '', updated_at = ?2 WHERE id = ?3",
        params![active as i64, now(), doc_id],
    )?;
    tx.commit()?;
    Ok(active)
}

/// 文档入库成功：ready + indexed_at + 后续增强状态初值。
pub fn mark_ready(
    conn: &Connection,
    id: i64,
    page_count: Option<i64>,
    embed_configured: bool,
    context_enabled: bool,
) -> Result<()> {
    let has_chunks: i64 =
        conn.query_row("SELECT COUNT(*) FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0", params![id], |r| r.get(0))?;
    let vector_state = if embed_configured && has_chunks > 0 { "pending" } else { "none" };
    let context_state = if context_enabled && has_chunks > 0 { "pending" } else { "none" };
    let ts = now();
    conn.execute(
        "UPDATE kb_documents SET status = 'ready', error = '', progress = 100, page_count = COALESCE(?1, page_count),
            indexed_at = ?2, updated_at = ?2, vector_state = ?3, vector_error = '',
            context_state = ?4, context_error = '' WHERE id = ?5",
        params![page_count, ts, vector_state, context_state, id],
    )?;
    Ok(())
}

// ---------------- Contextual Retrieval 前缀 ----------------

pub fn update_context_prefix(conn: &Connection, chunk_id: i64, prefix: &str) -> Result<()> {
    conn.execute("UPDATE kb_chunks SET context_prefix = ?1 WHERE id = ?2", params![prefix, chunk_id])?;
    Ok(())
}

pub fn set_context_state(conn: &Connection, doc_id: i64, state: &str, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE kb_documents SET context_state = ?1, context_error = ?2, updated_at = ?3 WHERE id = ?4",
        params![state, error, now(), doc_id],
    )?;
    Ok(())
}

/// 用当前 context_prefix 重建整篇文档的 FTS 行（前缀进检索文本、原文仍留给引用）。
pub fn refresh_fts_for_doc(conn: &Connection, doc_id: i64, title: &str) -> Result<()> {
    let chunks = list_searchable_chunks(conn, doc_id)?;
    let tx = conn.unchecked_transaction()?;
    for c in &chunks {
        tx.execute("DELETE FROM kb_chunks_fts WHERE rowid = ?1", params![c.id])?;
        let fts_text = retrieval_text(&c.context_prefix, &c.heading, &c.text);
        tx.execute(
            "INSERT INTO kb_chunks_fts (rowid, text, heading, doc_title) VALUES (?1, ?2, ?3, ?4)",
            params![c.id, fts_text, c.heading, title],
        )?;
    }
    tx.commit()?;
    Ok(())
}

// ---------------- 向量 ----------------

pub fn set_vector_state(conn: &Connection, doc_id: i64, state: &str, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE kb_documents SET vector_state = ?1, vector_error = ?2, updated_at = ?3 WHERE id = ?4",
        params![state, error, now(), doc_id],
    )?;
    Ok(())
}

pub fn clear_vectors_for_doc(conn: &Connection, doc_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM kb_vectors WHERE chunk_id IN (SELECT id FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0)",
        params![doc_id],
    )?;
    Ok(())
}

/// 把某文档当前所有可检索块按新模型重算：先清旧向量再逐条写入（同一事务）。
pub fn replace_doc_vectors(
    conn: &Connection,
    doc_id: i64,
    model_key: &str,
    dim: i64,
    vectors: &[(i64, Vec<f32>)],
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM kb_vectors WHERE chunk_id IN (SELECT id FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0)",
        params![doc_id],
    )?;
    let ts = now();
    for (chunk_id, v) in vectors {
        let mut bytes = Vec::with_capacity(v.len() * 4);
        for f in v {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        tx.execute(
            "INSERT OR REPLACE INTO kb_vectors (chunk_id, model_key, dim, vec, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![chunk_id, model_key, dim, bytes, ts],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 待向量化的文档（ready、无父块干扰，且上下文前缀阶段不在进行中）。
pub fn next_vector_job(conn: &Connection) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM kb_documents
          WHERE status = 'ready' AND vector_state = 'pending' AND context_state != 'pending'
          ORDER BY id ASC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

pub fn next_context_job(conn: &Connection) -> Result<Option<i64>> {
    conn.query_row(
        // 按 updated_at 轮转：大文档分批让出后重新排队，不会一直霸占 worker 饿死其它文档
        "SELECT id FROM kb_documents WHERE status = 'ready' AND context_state = 'pending' ORDER BY updated_at ASC, id ASC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

pub fn next_ingest_job(conn: &Connection) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM kb_documents WHERE status IN ('queued', 'parsing', 'indexing') ORDER BY id ASC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

/// 当前 model_key 下还没有完整向量覆盖的 ready 文档（有可检索块且至少缺一个向量）。
pub fn missing_vector_docs(conn: &Connection, model_key: &str) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT d.id FROM kb_documents d
          WHERE d.status = 'ready' AND d.chunk_count > 0
            AND EXISTS (
              SELECT 1 FROM kb_chunks c
               WHERE c.document_id = d.id AND c.is_parent = 0
                 AND NOT EXISTS (
                   SELECT 1 FROM kb_vectors v WHERE v.chunk_id = c.id AND v.model_key = ?1
                 )
            )
          ORDER BY d.id ASC",
    )?;
    let rows = stmt.query_map(params![model_key], |r| r.get(0))?;
    rows.collect()
}

#[derive(Debug, Default, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbVectorStats {
    pub total_docs: i64,
    pub ready_docs: i64,
    pub pending_docs: i64,
    pub stale_docs: i64,
    pub failed_docs: i64,
    pub none_docs: i64,
    /// 当前模型下仍缺向量（至少一块没覆盖）的 ready 文档数
    pub missing_docs: i64,
}

pub fn vector_stats(conn: &Connection, current_model_key: Option<&str>) -> Result<KbVectorStats> {
    let mut s = KbVectorStats::default();
    s.total_docs = conn.query_row("SELECT COUNT(*) FROM kb_documents", [], |r| r.get(0))?;
    s.ready_docs = conn.query_row("SELECT COUNT(*) FROM kb_documents WHERE status = 'ready'", [], |r| r.get(0))?;
    for (state, slot) in [
        ("pending", &mut s.pending_docs),
        ("stale", &mut s.stale_docs),
        ("failed", &mut s.failed_docs),
        ("none", &mut s.none_docs),
    ] {
        *slot = conn.query_row(
            "SELECT COUNT(*) FROM kb_documents WHERE status = 'ready' AND vector_state = ?1",
            params![state],
            |r| r.get(0),
        )?;
    }
    if let Some(key) = current_model_key {
        s.missing_docs = missing_vector_docs(conn, key)?.len() as i64;
    }
    Ok(s)
}

/// 设置变更后的状态回填：把 ready 文档的 vector_state 按当前配置/实际向量重新归类。
/// `current_model_key = None`（未配置、清空或尚未测试出维度）时：有旧向量的清为 stale。
pub fn reclassify_vector_states(conn: &Connection, current_model_key: Option<&str>) -> Result<()> {
    let docs: Vec<(i64, String)> = {
        let mut stmt = conn.prepare("SELECT id, vector_state FROM kb_documents WHERE status = 'ready'")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    for (id, state) in docs {
        let active: i64 = conn.query_row(
            "SELECT COUNT(*) FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0",
            params![id],
            |r| r.get(0),
        )?;
        let matched: i64 = match current_model_key {
            Some(key) => conn.query_row(
                "SELECT COUNT(*) FROM kb_chunks c JOIN kb_vectors v ON v.chunk_id = c.id
                  WHERE c.document_id = ?1 AND c.is_parent = 0 AND v.model_key = ?2",
                params![id, key],
                |r| r.get(0),
            )?,
            None => 0,
        };
        let any_vectors: i64 = conn.query_row(
            "SELECT COUNT(*) FROM kb_chunks c JOIN kb_vectors v ON v.chunk_id = c.id
              WHERE c.document_id = ?1 AND c.is_parent = 0",
            params![id],
            |r| r.get(0),
        )?;
        let next = if active == 0 {
            "none"
        } else if current_model_key.is_some() && matched == active {
            "ready"
        } else if any_vectors > 0 {
            "stale"
        } else if current_model_key.is_none() && matches!(state.as_str(), "ready" | "pending" | "failed") {
            "stale"
        } else {
            "none"
        };
        if next != state {
            conn.execute(
                "UPDATE kb_documents SET vector_state = ?1, vector_error = '' WHERE id = ?2",
                params![next, id],
            )?;
        }
    }
    Ok(())
}

/// 批量标 pending（用户点「开始向量化 / 重新向量化」时）；只动 ready 文档。
pub fn mark_missing_vectors_pending(conn: &Connection, model_key: &str) -> Result<usize> {
    let ids = missing_vector_docs(conn, model_key)?;
    let tx = conn.unchecked_transaction()?;
    for id in &ids {
        tx.execute(
            "UPDATE kb_documents SET vector_state = 'pending', vector_error = '', updated_at = ?1 WHERE id = ?2",
            params![now(), id],
        )?;
    }
    tx.commit()?;
    Ok(ids.len())
}

// ---------------- Context 统计 ----------------

#[derive(Debug, Default, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KbContextStats {
    pub pending_docs: i64,
    pub failed_docs: i64,
    pub ready_docs: i64,
    pub missing_docs: i64,
    /// 最近一条失败原因（设置页展示，提示用户换模型 / 排查）
    pub context_error: String,
}

pub fn set_index_mode(conn: &Connection, doc_id: i64, mode: &str) -> Result<()> {
    conn.execute("UPDATE kb_documents SET index_mode = ?1 WHERE id = ?2", params![mode, doc_id])?;
    Ok(())
}

/// 有多少 ready 文档的切块方式与当前设置不一致（提示「需要重新索引」）。
pub fn layout_mismatch_docs(conn: &Connection, parent_child: bool) -> Result<i64> {
    let want = if parent_child { "parent_child" } else { "single" };
    conn.query_row(
        "SELECT COUNT(*) FROM kb_documents WHERE status = 'ready' AND chunk_count > 0 AND index_mode != ?1",
        params![want],
        |r| r.get(0),
    )
}

/// 禁用上下文前缀后，仍带着旧前缀索引（context_state != none 或 index_mode 来自旧配置）的文档数。
pub fn context_off_mismatch_docs(conn: &Connection) -> Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM kb_documents WHERE status = 'ready' AND context_state IN ('ready', 'failed', 'stale', 'pending')",
        [],
        |r| r.get(0),
    )
}

/// 最近一条向量失败原因（设置页提示用；没有失败为空）。
pub fn latest_vector_error(conn: &Connection) -> Result<Option<String>> {
    conn.query_row(
        "SELECT vector_error FROM kb_documents WHERE vector_state = 'failed' AND vector_error != '' ORDER BY updated_at DESC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

/// 清空/停用 Embedding 后：文档保持原状态也没关系，检索只按 model_key 匹配；
/// 这里只把带旧向量的文档标 stale，避免 UI 继续显示「已向量化」。
pub fn mark_all_with_vectors_stale(conn: &Connection) -> Result<usize> {
    conn.execute(
        "UPDATE kb_documents SET vector_state = 'stale', vector_error = '', updated_at = ?1
          WHERE status = 'ready' AND vector_state IN ('ready', 'pending', 'failed')
            AND EXISTS (SELECT 1 FROM kb_chunks c JOIN kb_vectors v ON v.chunk_id = c.id
                         WHERE c.document_id = kb_documents.id AND c.is_parent = 0)",
        params![now()],
    )
}

pub fn context_stats(conn: &Connection) -> Result<KbContextStats> {
    let mut s = KbContextStats::default();
    s.ready_docs = conn.query_row("SELECT COUNT(*) FROM kb_documents WHERE status='ready' AND context_state='ready'", [], |r| r.get(0))?;
    s.pending_docs = conn.query_row("SELECT COUNT(*) FROM kb_documents WHERE status='ready' AND context_state='pending'", [], |r| r.get(0))?;
    s.failed_docs = conn.query_row("SELECT COUNT(*) FROM kb_documents WHERE status='ready' AND context_state='failed'", [], |r| r.get(0))?;
    s.missing_docs = conn.query_row(
        "SELECT COUNT(*) FROM kb_documents WHERE status='ready' AND chunk_count > 0 AND context_state != 'ready'",
        [],
        |r| r.get(0),
    )?;
    s.context_error = conn.query_row(
        "SELECT COALESCE((SELECT context_error FROM kb_documents WHERE status='ready' AND context_state='failed' AND context_error != '' ORDER BY updated_at DESC LIMIT 1), '')",
        [],
        |r| r.get(0),
    )?;
    Ok(s)
}

/// 用户点「生成上下文前缀 / 开始生成 / 继续重试」：
/// - 只排队，worker 才请求 LLM（不自动扣费）；
/// - 对 stale / failed / none 的文档清空旧 context_prefix（模型变更 / 失败重试时需重新生成），
///   并清掉旧向量让 worker 用新前缀重新向量化；
/// - **跳过 `pending`（正在生成中）的文档**：清空前缀会让在途 worker 的跳过判断失效、
///   最终标 ready 却缺前缀；让 worker 自己按库里当前状态继续补齐。
pub fn mark_context_pending(conn: &Connection) -> Result<usize> {
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM kb_documents WHERE status = 'ready' AND chunk_count > 0 AND context_state NOT IN ('ready', 'pending')",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    let tx = conn.unchecked_transaction()?;
    for id in &ids {
        tx.execute(
            "UPDATE kb_chunks SET context_prefix = '' WHERE document_id = ?1 AND is_parent = 0",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM kb_vectors WHERE chunk_id IN (SELECT id FROM kb_chunks WHERE document_id = ?1 AND is_parent = 0)",
            params![id],
        )?;
        tx.execute(
            "UPDATE kb_documents SET context_state = 'pending', context_error = '', updated_at = ?1 WHERE id = ?2",
            params![now(), id],
        )?;
    }
    tx.commit()?;
    Ok(ids.len())
}

/// 上下文前缀的生成模型变化：把已有前缀的 ready/failed 文档标 stale（等用户点生成）。
pub fn mark_context_stale(conn: &Connection) -> Result<usize> {
    conn.execute(
        "UPDATE kb_documents SET context_state = 'stale', context_error = '', updated_at = ?1
          WHERE status = 'ready' AND context_state IN ('ready', 'failed')",
        params![now()],
    )
}

/// 扫描件 / 解析失败行若还想重新尝试：与 reindex 同口径（清旧块、重排队）。
pub fn reset_all_ready_for_reindex(conn: &Connection) -> Result<usize> {
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM kb_documents ORDER BY id")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    // 整批一个事务：失败可回滚，不会留下索引清了一半的文档
    let tx = conn.unchecked_transaction()?;
    for id in &ids {
        reset_for_reindex(&tx, *id)?;
    }
    tx.commit()?;
    Ok(ids.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;

    fn new_doc(conn: &Connection, title: &str, hash: &str) -> i64 {
        insert_document(
            conn,
            &NewDocument {
                collection_id: None,
                title: title.into(),
                source_kind: "file".into(),
                source_url: String::new(),
                source_note_id: None,
                file_path: format!("kb/files/{hash}.md"),
                mime: "text/markdown".into(),
                ext: "md".into(),
                size_bytes: 10,
                content_hash: hash.into(),
            },
        )
        .unwrap()
    }

    fn drafts() -> Vec<ChunkDraft> {
        vec![
            ChunkDraft {
                page: None,
                heading: "一".into(),
                text: "一\n第一段正文，年付方案。".into(),
                char_len: 14,
                is_parent: false,
                parent_index: None,
                context_prefix: String::new(),
            },
            ChunkDraft {
                page: Some(2),
                heading: "二".into(),
                text: "二\n第二段正文，月付方案。".into(),
                char_len: 15,
                is_parent: false,
                parent_index: None,
                context_prefix: String::new(),
            },
        ]
    }

    #[test]
    fn insert_list_detail_and_delete_document() {
        let conn = init_in_memory().unwrap();
        let id = new_doc(&conn, "资料一", "h1");
        let doc = get_document(&conn, id).unwrap().unwrap();
        assert_eq!(doc.status, "queued");
        assert_eq!(doc.title, "资料一");
        assert!(find_by_hash(&conn, "h1").unwrap().is_some());
        list_documents(&conn, &ListDocsQuery {
            collection_id: None,
            filter: None,
            kind: None,
            status: None,
            query: Some("资料".into()),
            limit: 10,
            offset: 0,
        })
        .unwrap();
        let drafts = drafts();
        let active = replace_chunks(&conn, id, "资料一", &drafts).unwrap();
        assert_eq!(active, 2);
        mark_ready(&conn, id, Some(2), false, false).unwrap();
        let d = detail(&conn, id).unwrap().unwrap();
        assert_eq!(d.document.status, "ready");
        assert_eq!(d.chunks.len(), 2);
        assert_eq!(d.document.chunk_count, 2);
        assert_eq!(d.chunks[0].text, "一\n第一段正文，年付方案。".replace("一\n", "一\n"));
        let ov = overview(&conn).unwrap();
        assert_eq!(ov.doc_count, 1);
        assert_eq!(ov.chunk_count, 2);
        assert_eq!(ov.status_counts.get("ready"), Some(&1));
        // FTS 行已写入、删文档 cascades 清掉 chunks/FTS
        let fts_n: i64 = conn.query_row("SELECT COUNT(*) FROM kb_chunks_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(fts_n, 2);
        let fp = delete_document(&conn, id).unwrap();
        assert_eq!(fp.as_deref(), Some("kb/files/h1.md"));
        assert!(get_document(&conn, id).unwrap().is_none());
        let fts_n: i64 = conn.query_row("SELECT COUNT(*) FROM kb_chunks_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(fts_n, 0, "删文档必须同步删 FTS 行（删除触发器）");
        assert!(!file_path_referenced(&conn, "kb/files/h1.md").unwrap());
    }

    #[test]
    fn collections_delete_sets_documents_null() {
        let conn = init_in_memory().unwrap();
        let c = create_collection(&conn, " 产品 ", "").unwrap();
        assert_eq!(c.name, "产品");
        let d = insert_document(&conn, &NewDocument {
            collection_id: Some(c.id),
            title: "x".into(),
            source_kind: "file".into(),
            source_url: String::new(),
            source_note_id: None,
            file_path: String::new(),
            mime: String::new(),
            ext: "md".into(),
            size_bytes: 0,
            content_hash: "x".into(),
        }).unwrap();
        assert_eq!(get_document(&conn, d).unwrap().unwrap().collection_id, Some(c.id));
        assert_eq!(list_collections(&conn).unwrap()[0].document_count, 1);
        delete_collection(&conn, c.id).unwrap();
        assert!(get_document(&conn, d).unwrap().unwrap().collection_id.is_none());
        assert!(list_documents(&conn, &ListDocsQuery { collection_id: None, filter: Some("uncategorized".into()), kind: None, status: None, query: None, limit: 10, offset: 0 }).unwrap().len() == 1);
    }

    #[test]
    fn reset_for_reindex_clears_chunks_vectors_and_sets_queued() {
        let conn = init_in_memory().unwrap();
        let id = new_doc(&conn, "资料", "h2");
        replace_chunks(&conn, id, "资料", &drafts()).unwrap();
        mark_ready(&conn, id, None, true, false).unwrap();
        let chunks = list_searchable_chunks(&conn, id).unwrap();
        set_vector_state(&conn, id, "pending", "").unwrap();
        replace_doc_vectors(&conn, id, "k", 2, &[(chunks[0].id, vec![1.0, 0.0])]).unwrap();
        assert_eq!(vector_stats(&conn, Some("k")).unwrap().missing_docs, 1);
        reset_for_reindex(&conn, id).unwrap();
        let d = get_document(&conn, id).unwrap().unwrap();
        assert_eq!(d.status, "queued");
        assert_eq!(d.chunk_count, 0);
        let v: i64 = conn.query_row("SELECT COUNT(*) FROM kb_vectors", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 0);
    }

    #[test]
    fn missing_vectors_detected_and_marked_pending() {
        let conn = init_in_memory().unwrap();
        let id = new_doc(&conn, "资料", "h3");
        replace_chunks(&conn, id, "资料", &drafts()).unwrap();
        mark_ready(&conn, id, None, true, false).unwrap();
        let missing = missing_vector_docs(&conn, "k").unwrap();
        assert_eq!(missing, vec![id]);
        assert_eq!(mark_missing_vectors_pending(&conn, "k").unwrap(), 1);
        assert_eq!(get_document(&conn, id).unwrap().unwrap().vector_state, "pending");
    }
}
