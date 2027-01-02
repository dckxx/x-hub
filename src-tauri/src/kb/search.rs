//! 知识库检索：关键词（FTS5 trigram + 短词 LIKE 兜底）、可选向量混合（RRF）、
//! 可选 Rerank、父子分块上下文。`kb_search` 工具与「检索测试」共用这一份实现。
//!
//! 回退原则：Embedding / Rerank 未配置、未就绪或调用失败时，本次检索仍返回可用结果，
//! 并用 `degraded` / `mode` / `rerank` 标出降级原因，不向上抛错。

use std::collections::HashMap;
use std::time::Instant;

use futures_util::future::BoxFuture;
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection};
use serde::{Deserialize, Serialize};

use super::KbScope;
use crate::config::AppConfig;

pub const RRF_K: f64 = 60.0;
pub const VECTOR_TOP_N: usize = 20;
pub const RERANK_CANDIDATES: usize = 30;
pub const KB_MODEL_RESULT_MAX_CHARS: usize = 24_000;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    /// 模型改写出的短关键词/同义词（1–4 组；调试页可只给 query）
    #[serde(default)]
    pub queries: Vec<String>,
    /// 语义查询（追问的自然语言重述）；不传时用 queries 唯一项兜底
    #[serde(default)]
    pub semantic_query: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// 在当前范围之内再聚焦一份文档（必须属于 scope）
    #[serde(default)]
    pub document_id: Option<i64>,
    #[serde(default)]
    pub scope: Option<KbScope>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub chunk_id: i64,
    pub document_id: i64,
    pub title: String,
    pub source_kind: String,
    pub ext: String,
    pub page: Option<i64>,
    pub heading: String,
    /// 原文（展示 / 引用只用这个；不含生成的前缀）
    pub text: String,
    /// 父子分块命中子块时：父块的完整正文
    pub context: Option<String>,
    pub parent_id: Option<i64>,
    /// 最终展示分：rerank 的 relevance_score，或归一化到 0–1 的 RRF
    pub score: f64,
    pub rrf: f64,
    /// 关键词分支贡献的 RRF（多组 queries 的倒数排名和）
    pub keyword_rrf: f64,
    /// 关键词原始分（BM25 取正，或 LIKE 命中加权）
    pub keyword_score: Option<f64>,
    pub vector_score: Option<f64>,
    pub vector_rank: Option<usize>,
    pub rerank_score: Option<f64>,
    /// fts / vector / both
    pub via: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    /// keyword / hybrid
    pub mode: String,
    /// skipped / applied / failed
    pub rerank: String,
    /// embedding_failed: … / rerank_failed: … / no_vectors
    pub degraded: Vec<String>,
    pub scope_total_docs: i64,
    pub hit_docs: i64,
    pub candidate_count: usize,
    pub elapsed_ms: u64,
    pub limit: usize,
    pub queries: Vec<String>,
    pub scope_label: String,
    /// 本轮语义查询（用于调试；没配置/没走向量时也可能有）
    pub semantic_query: Option<String>,
    pub embedding_configured: bool,
    pub vector_candidates: usize,
}

#[derive(Debug, Clone)]
struct HitMeta {
    chunk_id: i64,
    document_id: i64,
    title: String,
    source_kind: String,
    ext: String,
    page: Option<i64>,
    heading: String,
    text: String,
    parent_id: Option<i64>,
    parent_text: Option<String>,
    context_prefix: String,
}

#[derive(Debug, Clone, Default)]
struct Acc {
    keyword_rrf: f64,
    keyword_score: f64,
    keyword_hit: bool,
    vector_score: Option<f64>,
    vector_rank: Option<usize>,
    rrf: f64,
}

struct ScopeInfo {
    /// scope + document_id 的 WHERE 片段
    where_clause: String,
    values: Vec<SqlValue>,
    label: String,
    total_docs: i64,
}

fn scope_base_sql(extra: &str) -> String {
    if extra.trim().is_empty() {
        "d.status = 'ready'".to_string()
    } else {
        format!("d.status = 'ready' AND {extra}")
    }
}

fn resolve_scope(conn: &Connection, scope: &KbScope, document_id: Option<i64>) -> Result<ScopeInfo, String> {
    let scope = scope.clone().normalized()?;
    let mut scope_clause = String::new();
    let mut scope_values: Vec<SqlValue> = Vec::new();
    let mut label = "全部资料".to_string();
    match scope.kind.as_str() {
        "all" => {}
        "collection" => {
            let id = scope.id.unwrap_or_default();
            let name: Option<String> = conn
                .query_row("SELECT name FROM kb_collections WHERE id = ?1", params![id], |r| r.get(0))
                .ok();
            let Some(name) = name else {
                return Err(format!("知识库集合不存在（id={id}）"));
            };
            scope_clause = "d.collection_id = ?".into();
            scope_values.push(SqlValue::Integer(id));
            label = format!("集合《{name}》");
        }
        "document" => {
            let id = scope.id.unwrap_or_default();
            let title: Option<String> = conn
                .query_row("SELECT title FROM kb_documents WHERE id = ?1", params![id], |r| r.get(0))
                .ok();
            let Some(title) = title else {
                return Err(format!("知识库资料不存在（id={id}）"));
            };
            scope_clause = "d.id = ?".into();
            scope_values.push(SqlValue::Integer(id));
            label = format!("文档《{title}》");
        }
        "documents" => {
            let ids = scope.ids.clone().unwrap_or_default();
            if ids.is_empty() {
                return Err("知识库范围缺少资料 id".into());
            }
            let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            scope_clause = format!("d.id IN ({placeholders})");
            for id in &ids {
                scope_values.push(SqlValue::Integer(*id));
            }
            label = format!("当前筛选（{} 份资料）", ids.len());
        }
        _ => return Err("未知的知识库范围".into()),
    }

    let scope_where = scope_base_sql(&scope_clause);
    let total_docs: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM kb_documents d WHERE {scope_where}"),
            params_from_iter(scope_values.iter()),
            |r| r.get(0),
        )
        .map_err(|e| format!("统计知识库范围失败：{e}"))?;

    let (where_clause, values) = if let Some(did) = document_id {
        let doc: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT title, collection_id FROM kb_documents WHERE id = ?1",
                params![did],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        let Some((title, cid)) = doc else {
            return Err(format!("知识库资料不存在（id={did}）"));
        };
        match scope.kind.as_str() {
            "collection" if cid != scope.id => {
                return Err(format!("资料《{title}》不在当前集合范围内"));
            }
            "document" if Some(did) != scope.id => {
                return Err(format!("资料《{title}》不在当前文档范围内"));
            }
            "documents" if !scope.ids.as_deref().unwrap_or(&[]).contains(&did) => {
                return Err(format!("资料《{title}》不在当前筛选范围内"));
            }
            _ => {}
        }
        let clause = scope_base_sql(&format!("{} AND d.id = ?", if scope_clause.is_empty() { "1=1" } else { &scope_clause }));
        let mut v = scope_values.clone();
        v.push(SqlValue::Integer(did));
        (clause, v)
    } else {
        (scope_where, scope_values.clone())
    };
    Ok(ScopeInfo { where_clause, values, label, total_docs })
}

/// 校验范围是否存在并返回可读标签（"全部资料" / "集合《…》" / "文档《…》"）。
pub fn describe_scope(conn: &Connection, scope: &KbScope) -> Result<String, String> {
    Ok(resolve_scope(conn, scope, None)?.label)
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn trim_char_count(s: &str) -> usize {
    s.chars().count()
}

/// 把一组关键词拆成空白/标点分隔的 token（保留中文短语本身，不做分词）。
fn query_tokens(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let is_sep = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | '，' | '、' | ';' | '；' | ':' | '：' | '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】' | '“' | '”' | '‘' | '’' | '"' | '\''
            )
    };
    for c in q.chars() {
        if is_sep(c) {
            let t = cur.trim().to_string();
            if !t.is_empty() {
                out.push(t);
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    let t = cur.trim().to_string();
    if !t.is_empty() {
        out.push(t);
    }
    out.sort();
    out.dedup();
    out
}

fn quote_fts(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn like_count(hay: &str, needle: &str) -> usize {
    if needle.is_empty() || hay.is_empty() {
        return 0;
    }
    let hay = hay.to_lowercase();
    let needle = needle.to_lowercase();
    hay.matches(&needle).count()
}

/// 单组 query 的关键词检索，返回按得分降序的 (chunk_id, score)。
fn keyword_query(conn: &Connection, q: &str, scope: &ScopeInfo) -> Result<Vec<(i64, f64)>, String> {
    let tokens = query_tokens(q);
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let long: Vec<&String> = tokens.iter().filter(|t| trim_char_count(t) >= 3).collect();
    let short: Vec<&String> = tokens.iter().filter(|t| trim_char_count(t) < 3).collect();

    let base = format!("c.is_parent = 0 AND {}", scope.where_clause);

    if !long.is_empty() {
        let expr = long.iter().map(|t| quote_fts(t)).collect::<Vec<_>>().join(" AND ");
        let mut clauses = vec![base.clone()];
        let mut vals: Vec<SqlValue> = vec![SqlValue::Text(expr)];
        vals.extend(scope.values.clone());
        // 短词（1–2 字）不能用 trigram：用 LIKE 过滤兜底（仍是同一批候选内）
        for t in &short {
            clauses.push("(c.text LIKE ? ESCAPE '\\' OR c.heading LIKE ? ESCAPE '\\' OR d.title LIKE ? ESCAPE '\\')".into());
            let pat = format!("%{}%", escape_like(t));
            vals.push(SqlValue::Text(pat.clone()));
            vals.push(SqlValue::Text(pat.clone()));
            vals.push(SqlValue::Text(pat));
        }
        let sql = format!(
            "SELECT c.id, -bm25(kb_chunks_fts, 1.0, 2.0, 3.0) AS kw
               FROM kb_chunks_fts
               JOIN kb_chunks c ON c.id = kb_chunks_fts.rowid
               JOIN kb_documents d ON d.id = c.document_id
              WHERE kb_chunks_fts MATCH ? AND {}
              ORDER BY kw DESC, c.id ASC LIMIT 80",
            clauses.join(" AND ")
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            let rows = stmt.query_map(params_from_iter(vals.iter()), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)));
            if let Ok(rows) = rows {
                let mut out: Vec<(i64, f64)> = Vec::new();
                for row in rows.flatten() {
                    out.push(row);
                }
                if !out.is_empty() {
                    out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                    return Ok(out);
                }
            }
        }
        // FTS 表达式/索引异常或 0 命中 → 落入 LIKE 兜底
    }

    // LIKE 兜底：短词（或 FTS 无命中）走 SQL LIKE，再在 Rust 里按命中次数加权
    let mut sql = format!(
        "SELECT c.id, c.text, c.heading, d.title
           FROM kb_chunks c JOIN kb_documents d ON d.id = c.document_id
          WHERE {}",
        base
    );
    let mut vals: Vec<SqlValue> = scope.values.clone();
    for t in &tokens {
        sql.push_str(" AND (c.text LIKE ? ESCAPE '\\' OR c.heading LIKE ? ESCAPE '\\' OR d.title LIKE ? ESCAPE '\\')");
        let pat = format!("%{}%", escape_like(t));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    sql.push_str(" ORDER BY c.id ASC LIMIT 200");
    let mut stmt = conn.prepare(&sql).map_err(|e| format!("关键词查询失败：{e}"))?;
    let mut scored: Vec<(i64, f64)> = Vec::new();
    {
        let rows = stmt
            .query_map(params_from_iter(vals.iter()), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
            })
            .map_err(|e| format!("关键词查询失败：{e}"))?;
        for row in rows.flatten() {
            let (id, text, heading, title) = row;
            let mut score = 0.0f64;
            for t in &tokens {
                score += like_count(&text, t) as f64;
                score += like_count(&heading, t) as f64 * 2.0;
                score += like_count(&title, t) as f64 * 3.0;
            }
            if score > 0.0 {
                scored.push((id, score));
            }
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    scored.truncate(80);
    Ok(scored)
}

fn meta_select(conn: &Connection, scope: &ScopeInfo, ids: &[i64]) -> Result<HashMap<i64, HitMeta>, String> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = std::iter::repeat("?").take(ids.len()).collect::<Vec<_>>().join(",");
    let sql = format!(
        "SELECT c.id, c.document_id, d.title, d.source_kind, d.ext, c.page, c.heading, c.text,
                c.parent_id, c.context_prefix,
                (SELECT pt.text FROM kb_chunks pt WHERE pt.id = c.parent_id)
           FROM kb_chunks c JOIN kb_documents d ON d.id = c.document_id
          WHERE c.id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| format!("读取检索片段失败：{e}"))?;
    let vals: Vec<SqlValue> = ids.iter().map(|i| SqlValue::Integer(*i)).collect();
    let rows = stmt
        .query_map(params_from_iter(vals.iter()), |r| {
            Ok(HitMeta {
                chunk_id: r.get(0)?,
                document_id: r.get(1)?,
                title: r.get(2)?,
                source_kind: r.get(3)?,
                ext: r.get(4)?,
                page: r.get(5)?,
                heading: r.get(6)?,
                text: r.get(7)?,
                parent_id: r.get(8)?,
                parent_text: r.get(10)?,
                context_prefix: r.get(9)?,
            })
        })
        .map_err(|e| format!("读取检索片段失败：{e}"))?;
    let mut map = HashMap::new();
    for row in rows {
        if let Ok(m) = row {
            map.insert(m.chunk_id, m);
        }
    }
    let _ = scope;
    Ok(map)
}

struct VectorRow {
    meta: HitMeta,
    vec: Vec<f32>,
}

fn load_vectors(conn: &Connection, scope: &ScopeInfo, model_key: &str) -> Result<Vec<VectorRow>, String> {
    let sql = format!(
        "SELECT c.id, c.document_id, d.title, d.source_kind, d.ext, c.page, c.heading, c.text,
                c.parent_id, c.context_prefix,
                (SELECT pt.text FROM kb_chunks pt WHERE pt.id = c.parent_id),
                v.vec, v.dim
           FROM kb_chunks c
           JOIN kb_documents d ON d.id = c.document_id
           JOIN kb_vectors v ON v.chunk_id = c.id AND v.model_key = ?1
          WHERE c.is_parent = 0 AND {}
          ORDER BY c.id ASC",
        scope.where_clause
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| format!("读取向量池失败：{e}"))?;
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(model_key.to_string())];
    vals.extend(scope.values.clone());
    let rows = stmt
        .query_map(params_from_iter(vals.iter()), |r| {
            let bytes: Vec<u8> = r.get(11)?;
            let dim: i64 = r.get(12)?;
            Ok((
                HitMeta {
                    chunk_id: r.get(0)?,
                    document_id: r.get(1)?,
                    title: r.get(2)?,
                    source_kind: r.get(3)?,
                    ext: r.get(4)?,
                    page: r.get(5)?,
                    heading: r.get(6)?,
                    text: r.get(7)?,
                    parent_id: r.get(8)?,
                    parent_text: r.get(10)?,
                    context_prefix: r.get(9)?,
                },
                bytes,
                dim as usize,
            ))
        })
        .map_err(|e| format!("读取向量池失败：{e}"))?;
    let mut out = Vec::new();
    for row in rows.flatten() {
        let (meta, bytes, dim) = row;
        if dim == 0 || bytes.len() != dim * 4 {
            continue;
        }
        let mut vec = Vec::with_capacity(dim);
        let mut ok = true;
        for ch in bytes.chunks_exact(4) {
            let v = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
            if !v.is_finite() {
                ok = false;
                break;
            }
            vec.push(v);
        }
        if ok {
            out.push(VectorRow { meta, vec });
        }
    }
    Ok(out)
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return f64::NEG_INFINITY;
    }
    a.iter().zip(b.iter()).map(|(x, y)| (*x as f64) * (*y as f64)).sum()
}

/// 按当前配置执行一次检索（异步：可能有一次 query embedding + 一次 rerank 请求）。
/// 所有 DB 工作在进入 async 之前同步完成；之后只碰已加载到内存的数据，future 为 `'static`。
pub fn search_with_conn(
    conn: &Connection,
    req: SearchRequest,
) -> BoxFuture<'static, Result<SearchOutcome, String>> {
    let cfg = crate::config::load();
    search_with_config(conn, req, &cfg)
}

/// 同 `search_with_conn`，但显式传入配置（测试用，避免读取真实用户配置）。
pub fn search_with_config(
    conn: &Connection,
    req: SearchRequest,
    cfg: &AppConfig,
) -> BoxFuture<'static, Result<SearchOutcome, String>> {
    match prepare(conn, req, cfg) {
        Ok(prepared) => Box::pin(run_prepared(prepared)),
        Err(e) => Box::pin(async move { Err(e) }),
    }
}

struct Prepared {
    started: Instant,
    cfg_embed: Option<EmbedCfg>,
    rerank_cfg: Option<RerankCfg>,
    scope_total_docs: i64,
    scope_label: String,
    limit: usize,
    queries: Vec<String>,
    semantic_query: Option<String>,
    keyword_acc: HashMap<i64, Acc>,
    vector_rows: Vec<VectorRow>,
    metas: HashMap<i64, HitMeta>,
}

struct EmbedCfg {
    base_url: String,
    model: String,
    dim: u32,
    api_key: Option<String>,
}

struct RerankCfg {
    base_url: String,
    model: String,
    api_key: Option<String>,
}

fn prepare(conn: &Connection, req: SearchRequest, cfg: &AppConfig) -> Result<Prepared, String> {
    let started = Instant::now();
    let scope = req.scope.clone().unwrap_or_else(KbScope::all).normalized()?;
    let limit = req.limit.unwrap_or(8).clamp(1, 12);
    let mut queries: Vec<String> = req.queries.into_iter().map(|q| q.trim().to_string()).filter(|q| !q.is_empty()).collect();
    queries.dedup();
    queries.truncate(8);
    let semantic_query = req
        .semantic_query
        .clone()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| if queries.len() == 1 { Some(queries[0].clone()) } else { None });
    if queries.is_empty() && semantic_query.is_none() {
        return Err("知识库检索至少需要一个关键词或语义查询".into());
    }
    let scope_info = resolve_scope(conn, &scope, req.document_id)?;

    // --- 关键词分支：每个 query 取一组排名，按 chunk 做 RRF ---
    let mut keyword_acc: HashMap<i64, Acc> = HashMap::new();
    for q in &queries {
        let ranked = keyword_query(conn, q, &scope_info)?;
        for (rank, (id, score)) in ranked.into_iter().enumerate() {
            let e = keyword_acc.entry(id).or_default();
            e.keyword_rrf += 1.0 / (RRF_K + rank as f64 + 1.0);
            e.keyword_hit = true;
            if score > e.keyword_score {
                e.keyword_score = score;
            }
            e.rrf = e.keyword_rrf;
        }
    }

    // --- 向量池：只有配置完整 + 有维度 + 当前 model_key 才加载 ---
    let embed_cfg_id = crate::embedding::current_model_key(cfg);
    let mut embed_cfg: Option<EmbedCfg> = None;
    let mut vector_rows: Vec<VectorRow> = Vec::new();
    // 纯关键词检索（没有语义查询）不加载全部向量：省掉大库的 BLOB 读取与反序列化
    if semantic_query.is_some() {
        if let (Some(key), true) = (embed_cfg_id.as_deref(), crate::embedding::is_ready(cfg)) {
            if let Some(dim) = cfg.embedding_dim.filter(|d| *d > 0) {
                embed_cfg = Some(EmbedCfg {
                    base_url: cfg.embedding_base_url.trim().to_string(),
                    model: cfg.embedding_model.trim().to_string(),
                    dim,
                    api_key: crate::chat::api_key_for_provider(&cfg.embedding_provider_name, &cfg.embedding_base_url)
                        .or_else(crate::embedding::get_api_key),
                });
                vector_rows = load_vectors(conn, &scope_info, key)?;
            }
        }
    }
    // 向量池的元数据先放进 metas，后面统一按 chunk id 取
    let mut metas: HashMap<i64, HitMeta> = HashMap::new();
    if !vector_rows.is_empty() {
        for row in vector_rows.iter() {
            metas.insert(row.meta.chunk_id, row.meta.clone());
        }
    }

    // 关键词候选的元数据（不在向量池里的补齐）
    let kw_ids: Vec<i64> = keyword_acc.keys().copied().collect();
    let missing_meta_ids: Vec<i64> = kw_ids.iter().filter(|id| !metas.contains_key(id)).copied().collect();
    if !missing_meta_ids.is_empty() {
        let m = meta_select(conn, &scope_info, &missing_meta_ids)?;
        metas.extend(m);
    }

    // Rerank 配置
    let rerank_cfg = if crate::rerank::is_configured(cfg) {
        Some(RerankCfg {
            base_url: cfg.rerank_base_url.trim().to_string(),
            model: cfg.rerank_model.trim().to_string(),
            api_key: crate::chat::api_key_for_provider(&cfg.rerank_provider_name, &cfg.rerank_base_url)
                .or_else(crate::rerank::get_api_key),
        })
    } else {
        None
    };

    Ok(Prepared {
        started,
        cfg_embed: embed_cfg,
        rerank_cfg,
        scope_total_docs: scope_info.total_docs,
        scope_label: scope_info.label,
        limit,
        queries,
        semantic_query,
        keyword_acc,
        vector_rows,
        metas,
    })
}

async fn run_prepared(p: Prepared) -> Result<SearchOutcome, String> {
    let Prepared {
        started,
        cfg_embed,
        rerank_cfg,
        scope_total_docs,
        scope_label,
        limit,
        queries,
        semantic_query,
        mut keyword_acc,
        vector_rows,
        mut metas,
        ..
    } = p;
    let mut degraded: Vec<String> = Vec::new();
    let mut vector_candidates = 0usize;
    let mut mode = "keyword".to_string();
    let mut embedding_configured = cfg_embed.is_some();

    // --- 向量分支：query 只 embed 一次（semantic_query || 唯一 query）---
    if let (Some(ec), Some(sem)) = (cfg_embed.as_ref(), semantic_query.as_deref()) {
        if !vector_rows.is_empty() {
            vector_candidates = vector_rows.len();
            match crate::embedding::embed_texts(
                &ec.base_url,
                &ec.model,
                ec.api_key.as_deref(),
                &[sem.to_string()],
                Some(ec.dim),
            )
            .await
            {
                Ok(mut vs) => {
                    if let Some(qv) = vs.pop() {
                        let mut scored: Vec<(usize, f64)> = vector_rows
                            .iter()
                            .enumerate()
                            .map(|(i, row)| (i, cosine(&qv, &row.vec)))
                            .filter(|(_, s)| s.is_finite())
                            .collect();
                        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                        scored.truncate(VECTOR_TOP_N);
                        for (rank, (idx, sim)) in scored.into_iter().enumerate() {
                            let row = &vector_rows[idx];
                            let e = keyword_acc.entry(row.meta.chunk_id).or_default();
                            e.vector_score = Some(sim);
                            e.vector_rank = Some(rank + 1);
                            e.rrf = e.keyword_rrf + 1.0 / (RRF_K + rank as f64 + 1.0);
                            metas.entry(row.meta.chunk_id).or_insert_with(|| row.meta.clone());
                        }
                        mode = "hybrid".to_string();
                    }
                }
                Err(e) => {
                    degraded.push(format!("embedding_failed: {e}"));
                    embedding_configured = true;
                }
            }
        } else {
            degraded.push("no_vectors".into());
        }
    }

    let mut candidate_ids: Vec<i64> = keyword_acc
        .iter()
        .filter(|(_, a)| a.keyword_hit || a.vector_score.is_some())
        .map(|(id, _)| *id)
        .collect();
    candidate_ids.sort_by(|a, b| {
        let sa = keyword_acc.get(a).map(|x| x.rrf).unwrap_or(0.0);
        let sb = keyword_acc.get(b).map(|x| x.rrf).unwrap_or(0.0);
        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal).then(a.cmp(b))
    });

    // 候选 ≤ 30 交给（可选）Rerank；未配置 rerank 时也是 30 候选里按 RRF 排序取最终 top-k
    let mut cands: Vec<i64> = candidate_ids.clone();
    cands.truncate(RERANK_CANDIDATES);

    let mut rerank_state = "skipped".to_string();
    let mut rerank_scores: HashMap<i64, f64> = HashMap::new();
    if let Some(rc) = rerank_cfg.as_ref() {
        if !cands.is_empty() {
            let semantic_q = semantic_query.clone().unwrap_or_else(|| queries.first().cloned().unwrap_or_default());
            // 先取到 meta 的候选再生成文档，并记录对应 id：rerank 返回的 index 是 docs 的下标，
            // 不能用它去索引 cands（缺 meta 时 filter_map 会让下标整体错位、分数加给错片段）
            let doc_pairs: Vec<(i64, String)> = cands
                .iter()
                .filter_map(|id| metas.get(id))
                .map(|m| {
                    let mut s = super::retrieval_text(&m.context_prefix, &m.heading, &m.text);
                    if s.chars().count() > 4000 {
                        s = s.chars().take(4000).collect();
                    }
                    (m.chunk_id, s)
                })
                .collect();
            let doc_ids: Vec<i64> = doc_pairs.iter().map(|(id, _)| *id).collect();
            let docs: Vec<String> = doc_pairs.into_iter().map(|(_, s)| s).collect();
            let top_n = doc_ids.len();
            match crate::rerank::rerank(
                &rc.base_url,
                &rc.model,
                rc.api_key.as_deref(),
                &semantic_q,
                &docs,
                top_n,
            )
            .await
            {
                Ok(hits) => {
                    if hits.is_empty() {
                        // 空结果等同调用失败：回退融合排序（不能把全部候选当 0 分硬塞给模型）
                        rerank_state = "failed".to_string();
                        degraded.push("rerank_failed: Rerank 返回空结果".into());
                    } else {
                        for h in &hits {
                            if let Some(id) = doc_ids.get(h.index) {
                                rerank_scores.insert(*id, h.relevance_score);
                            }
                        }
                        rerank_state = "applied".to_string();
                    }
                }
                Err(e) => {
                    rerank_state = "failed".to_string();
                    degraded.push(format!("rerank_failed: {e}"));
                }
            }
        }
    }

    // 排序：有 rerank 分按 rerank 分降序（没被返回的候选排后）；否则按 RRF
    if rerank_state == "applied" {
        // 只保留 Rerank 真正打过分（即服务端返回）的候选，避免没分的候选以 0 分混进答案
        cands.retain(|id| rerank_scores.contains_key(id));
        cands.sort_by(|a, b| {
            let sa = rerank_scores.get(a).copied().unwrap_or(f64::NEG_INFINITY);
            let sb = rerank_scores.get(b).copied().unwrap_or(f64::NEG_INFINITY);
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal).then(a.cmp(b))
        });
    }
    let max_rrf = cands
        .iter()
        .filter_map(|id| keyword_acc.get(id).map(|a| a.rrf))
        .fold(0.0f64, f64::max)
        .max(1e-12);

    // 按文档去重：每份资料最多保留 2 个片段，再按排序补足 top-k
    let mut per_doc: HashMap<i64, usize> = HashMap::new();
    let mut selected: Vec<SearchHit> = Vec::new();
    for id in &cands {
        if selected.len() >= limit {
            break;
        }
        let Some(meta) = metas.get(id) else { continue };
        let cnt = per_doc.entry(meta.document_id).or_insert(0);
        if *cnt >= 2 {
            continue;
        }
        *cnt += 1;
        let acc = keyword_acc.get(id).cloned().unwrap_or_default();
        let rerank_score = rerank_scores.get(id).copied();
        let score = if rerank_state == "applied" {
            rerank_score.unwrap_or(0.0)
        } else {
            (acc.rrf / max_rrf).clamp(0.0, 1.0)
        };
        let via = match (acc.keyword_hit, acc.vector_score.is_some()) {
            (true, true) => "both",
            (false, true) => "vector",
            _ => "fts",
        }
        .to_string();
        selected.push(SearchHit {
            chunk_id: meta.chunk_id,
            document_id: meta.document_id,
            title: meta.title.clone(),
            source_kind: meta.source_kind.clone(),
            ext: meta.ext.clone(),
            page: meta.page,
            heading: meta.heading.clone(),
            text: meta.text.clone(),
            context: meta.parent_text.clone(),
            parent_id: meta.parent_id,
            score,
            rrf: acc.rrf,
            keyword_rrf: acc.keyword_rrf,
            keyword_score: acc.keyword_hit.then_some(acc.keyword_score),
            vector_score: acc.vector_score,
            vector_rank: acc.vector_rank,
            rerank_score,
            via,
        });
    }
    let hit_docs = selected
        .iter()
        .map(|h| h.document_id)
        .collect::<std::collections::HashSet<_>>()
        .len() as i64;
    Ok(SearchOutcome {
        hits: selected,
        mode,
        rerank: rerank_state,
        degraded,
        scope_total_docs,
        hit_docs,
        candidate_count: candidate_ids.len().max(0),
        elapsed_ms: started.elapsed().as_millis() as u64,
        limit,
        queries,
        scope_label,
        semantic_query,
        embedding_configured,
        vector_candidates,
    })
}

/// 文档类型短标签（工具输出/来源卡用）。
pub fn type_label(source_kind: &str, ext: &str) -> String {
    match source_kind {
        "url" => "网页".into(),
        "note" => "速记".into(),
        _ => {
            let e = ext.trim().to_uppercase();
            if e.is_empty() { "文件".into() } else { e }
        }
    }
}

/// 位置串：第 3 页 · 2.4 定价结论（没有就省略）。
pub fn location_label(page: Option<i64>, heading: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = page {
        parts.push(format!("第 {p} 页"));
    }
    if !heading.trim().is_empty() {
        parts.push(heading.trim().to_string());
    }
    parts.join(" · ")
}

fn clean_for_header(s: &str) -> String {
    s.replace(['\n', '\r'], " ").trim().to_string()
}

/// 给模型的检索结果文本（`kb_search` 的 detail）。命中块的原文完整给出（受工具层 24k 截断）。
pub fn format_for_model(out: &SearchOutcome) -> String {
    let mode_label = if out.mode == "hybrid" { "混合检索（关键词 + 语义）" } else { "关键词检索" };
    let mut s = format!(
        "范围：{}（{} 份）· 命中 {} 份 / 返回 {} 个片段 · {} · 用时 {}ms",
        out.scope_label, out.scope_total_docs, out.hit_docs, out.hits.len(), mode_label, out.elapsed_ms
    );
    if out.rerank == "applied" {
        s.push_str(" · 已重排");
    } else if out.rerank == "failed" {
        s.push_str(" · Rerank 调用失败（已回退融合排序）");
    }
    for d in &out.degraded {
        if d.starts_with("embedding_failed") {
            s.push_str("\n提示：Embedding 调用失败，本次已用关键词检索，准确率会下降。");
        }
    }
    if out.hits.is_empty() {
        s.push_str("\n没有找到与关键词匹配的资料片段。请换一组更短/更常见的关键词，或查看当前范围是否正确。");
        return s;
    }
    s.push('\n');
    for h in &out.hits {
        let loc = location_label(h.page, &h.heading);
        s.push_str(&format!(
            "\n[kb:{}] 《{}》 · {}{} · score {:.2}\n",
            h.chunk_id,
            clean_for_header(&h.title),
            type_label(&h.source_kind, &h.ext),
            if loc.is_empty() { String::new() } else { format!(" · {loc}") },
            h.score
        ));
        s.push_str(&h.text);
        s.push('\n');
        if let Some(parent) = &h.context {
            if !parent.trim().is_empty() && parent.trim() != h.text.trim() {
                s.push_str("[父段完整上下文]\n");
                s.push_str(parent);
                s.push('\n');
            }
        }
    }
    s
}

/// 摘要（工具卡片/统计行）：检索 N 个片段 · 来自 M 份资料 · 关键词检索 · 12ms
pub fn summary_line(out: &SearchOutcome) -> String {
    let mode = if out.mode == "hybrid" { "混合检索" } else { "关键词检索" };
    let mut s = format!(
        "检索 {} 个片段 · 来自 {} 份资料 · {} · {}ms",
        out.hits.len(),
        out.hit_docs,
        mode,
        out.elapsed_ms
    );
    if out.rerank == "applied" {
        s.push_str(" · 已重排");
    }
    s
}

/// 把 agent 工具参数解析成 SearchRequest；scope 只能由宿主传入。
pub fn request_from_tool_args(args: &serde_json::Value, scope: &KbScope, user_query: Option<&str>) -> Result<SearchRequest, String> {
    let queries_val = args.get("queries").cloned().unwrap_or(serde_json::Value::Null);
    let queries: Vec<String> = match queries_val.as_array() {
        Some(arr) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => Vec::new(),
    };
    if queries.is_empty() || queries.len() > 4 {
        return Err("queries 必须是 1–4 个非空关键词（字符串数组）".into());
    }
    let semantic_query = args
        .get("semantic_query")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| user_query.map(str::to_string));
    let limit = args.get("limit").and_then(|v| v.as_u64()).map(|n| n as usize);
    let document_id = args.get("document_id").and_then(|v| v.as_i64());
    Ok(SearchRequest {
        queries,
        semantic_query,
        limit,
        document_id,
        scope: Some(scope.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;
    use crate::kb::{chunk::ChunkDraft, repo};

    /// 当前线程临时 tokio runtime：这些检索单测走关键词分支（无网络），不会挂起。
    fn block_on_local<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn seed_doc(conn: &Connection, title: &str, texts: &[(&str, &str, Option<i64>)], hash: &str) -> i64 {
        let id = repo::insert_document(
            conn,
            &repo::NewDocument {
                collection_id: None,
                title: title.into(),
                source_kind: "file".into(),
                source_url: String::new(),
                source_note_id: None,
                file_path: format!("kb/files/{hash}.md"),
                mime: "text/markdown".into(),
                ext: "md".into(),
                size_bytes: 100,
                content_hash: hash.into(),
            },
        )
        .unwrap();
        let drafts: Vec<ChunkDraft> = texts
            .iter()
            .map(|(heading, text, page)| ChunkDraft {
                page: *page,
                heading: (*heading).into(),
                text: (*text).into(),
                char_len: text.chars().count() as i64,
                is_parent: false,
                parent_index: None,
                context_prefix: String::new(),
            })
            .collect();
        repo::replace_chunks(conn, id, title, &drafts).unwrap();
        repo::mark_ready(conn, id, None, false, false).unwrap();
        id
    }

    fn run(conn: &Connection, req: SearchRequest) -> SearchOutcome {
        let cfg = AppConfig::default();
        let fut = search_with_config(conn, req, &cfg);
        block_on_local(fut).unwrap()
    }

    #[test]
    fn keyword_search_returns_ranked_hits_and_metadata() {
        let conn = init_in_memory().unwrap();
        let a = seed_doc(&conn, "定价策略", &[("2.4 定价结论", "当前月付续费率为 23%，我们建议把年付设为主推方案，年付折扣定为 8 折。", Some(3))], "ha");
        let b = seed_doc(&conn, "Q4 复盘", &[("折扣实验", "首月年付占比从 18% 提升到 34%，年付用户更愿意续费。", None)], "hb");
        let out = run(&conn, SearchRequest { queries: vec!["年付".into()], ..Default::default() });
        assert_eq!(out.mode, "keyword");
        assert_eq!(out.rerank, "skipped");
        assert!(!out.hits.is_empty());
        assert_eq!(out.scope_total_docs, 2);
        assert!(out.hits[0].keyword_score.unwrap() > 0.0);
        assert!(out.hits.iter().any(|h| h.document_id == a));
        assert!(out.hits.iter().any(|h| h.document_id == b));
        // 短词（<3 字）走 LIKE 兜底仍能命中
        let three = run(&conn, SearchRequest { queries: vec!["年付折扣".into()], ..Default::default() });
        assert!(!three.hits.is_empty());
        assert!(three.hits[0].keyword_score.unwrap() > 0.0);
    }

    #[test]
    fn multi_query_rrf_boosts_chunks_hit_by_multiple_queries() {
        let conn = init_in_memory().unwrap();
        seed_doc(&conn, "A", &[("x", "年付方案打八折，月付续费率为 23%。", None)], "ha");
        seed_doc(&conn, "B", &[("y", "年度订阅与年付优惠，年付折扣明显。", None)], "hb");
        let out = run(&conn, SearchRequest { queries: vec!["年付".into(), "年付折扣".into()], ..Default::default() });
        assert!(!out.hits.is_empty());
        // 同时被两组词命中的 B 的块 keyword_rrf 应高于只被一组命中的块
        let b = out.hits.iter().find(|h| h.title == "B").unwrap();
        let a = out.hits.iter().find(|h| h.title == "A").unwrap();
        assert!(b.keyword_rrf > a.keyword_rrf);
    }

    #[test]
    fn document_diversity_caps_two_chunks_per_doc() {
        let conn = init_in_memory().unwrap();
        let many: Vec<(&str, &str, Option<i64>)> = (0..5)
            .map(|i| ("h", if i % 2 == 0 { "年付方案说明，年付折扣。" } else { "年付优惠说明，年付续费。" }, None))
            .collect();
        seed_doc(&conn, "只有一份资料", &many, "ha");
        seed_doc(&conn, "另一份", &[("h", "年付折扣八折。", None)], "hb");
        let out = run(&conn, SearchRequest { queries: vec!["年付".into()], limit: Some(5), ..Default::default() });
        let per_doc: HashMap<i64, usize> = out.hits.iter().fold(HashMap::new(), |mut m, h| {
            *m.entry(h.document_id).or_insert(0) += 1;
            m
        });
        assert!(per_doc.values().all(|n| *n <= 2), "每份资料最多 2 个片段");
        assert_eq!(out.hits.len(), 3);
    }

    #[test]
    fn scope_filters_by_collection_document_and_respects_document_id() {
        let conn = init_in_memory().unwrap();
        let a = seed_doc(&conn, "定价", &[("h", "年付方案打八折。", None)], "ha");
        let b = seed_doc(&conn, "复盘", &[("h", "年付占比 34%。", None)], "hb");
        let c = repo::create_collection(&conn, "产品", "").unwrap();
        conn.execute("UPDATE kb_documents SET collection_id = ?1 WHERE id = ?2", params![c.id, b]).unwrap();
        let all = run(&conn, SearchRequest { queries: vec!["年付".into()], ..Default::default() });
        assert_eq!(all.hits.len(), 2);
        let col = run(&conn, SearchRequest { queries: vec!["年付".into()], scope: Some(KbScope { kind: "collection".into(), id: Some(c.id), ids: None }), ..Default::default() });
        assert_eq!(col.scope_total_docs, 1);
        assert!(col.hits.iter().all(|h| h.document_id == b));
        let doc = run(&conn, SearchRequest { queries: vec!["年付".into()], scope: Some(KbScope { kind: "document".into(), id: Some(a), ids: None }), ..Default::default() });
        assert!(doc.hits.iter().all(|h| h.document_id == a));
        // document_id 不在当前范围内 → 报错
        let cfg = AppConfig::default();
        let err = block_on_local(search_with_config(&conn, SearchRequest { queries: vec!["年付".into()], scope: Some(KbScope { kind: "collection".into(), id: Some(c.id), ids: None }), document_id: Some(a), ..Default::default() }, &cfg));
        assert!(err.is_err());
    }

    #[test]
    fn no_match_returns_empty_hits_not_error() {
        let conn = init_in_memory().unwrap();
        seed_doc(&conn, "定价", &[("h", "年付方案打八折。", None)], "ha");
        let out = run(&conn, SearchRequest { queries: vec!["食堂营业时间".into()], ..Default::default() });
        assert!(out.hits.is_empty());
        assert!(format_for_model(&out).contains("没有找到"));
    }

    #[test]
    fn format_for_model_has_citation_tokens_and_location() {
        let conn = init_in_memory().unwrap();
        seed_doc(&conn, "定价策略", &[("2.4 定价结论", "年付折扣定为 8 折。", Some(3))], "ha");
        let out = run(&conn, SearchRequest { queries: vec!["年付".into()], ..Default::default() });
        let text = format_for_model(&out);
        let id = out.hits[0].chunk_id;
        assert!(text.contains(&format!("[kb:{id}]")));
        assert!(text.contains("第 3 页"));
        assert!(text.contains("2.4 定价结论"));
        assert!(text.contains("关键词检索"));
        assert!(summary_line(&out).contains("检索 1 个片段"));
    }

    #[test]
    fn embedding_failure_falls_back_to_keyword_with_degraded_mark() {
        let conn = init_in_memory().unwrap();
        let doc = seed_doc(&conn, "定价", &[("定价", "年付折扣定为八折，月付续费率为 23%。", None)], "h-emb-fail");
        let chunk_id = repo::list_searchable_chunks(&conn, doc).unwrap()[0].id;
        let mut cfg = AppConfig::default();
        cfg.embedding_base_url = "http://127.0.0.1:9/v1".into();
        cfg.embedding_model = "mock-embed".into();
        cfg.embedding_dim = Some(4);
        let key = crate::embedding::model_key(&cfg.embedding_base_url, &cfg.embedding_model, 4);
        repo::replace_doc_vectors(&conn, doc, &key, 4, &[(chunk_id, vec![0.5, 0.5, 0.5, 0.5])]).unwrap();
        let out = block_on_local(search_with_config(
            &conn,
            SearchRequest { queries: vec!["年付折扣".into()], semantic_query: Some("年付折扣".into()), ..Default::default() },
            &cfg,
        ))
        .unwrap();
        // 向量分支不可达时本轮仍返回关键词结果，并标 degraded
        assert_eq!(out.mode, "keyword");
        assert!(out.degraded.iter().any(|d| d.starts_with("embedding_failed")), "{:?}", out.degraded);
        assert!(!out.hits.is_empty());
    }

    fn mock_rerank_server(body: &'static str) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[test]
    fn rerank_applied_reorders_candidates_before_diversity() {
        let conn = init_in_memory().unwrap();
        seed_doc(&conn, "A", &[("h", "年付折扣八折，年付续费率高。", None)], "rr-a");
        seed_doc(&conn, "B", &[("h", "年付折扣八折，年付更划算。", None)], "rr-b");
        let baseline = run(&conn, SearchRequest { queries: vec!["年付折扣".into()], ..Default::default() });
        assert!(baseline.hits.len() >= 2);
        let second_id = baseline.hits[1].chunk_id;
        let body = r#"{"results":[{"index":0,"relevance_score":0.01},{"index":1,"relevance_score":0.99}]}"#;
        let (base, handle) = mock_rerank_server(body);
        let mut cfg = AppConfig::default();
        cfg.rerank_base_url = base;
        cfg.rerank_model = "mock-reranker".into();
        let out = block_on_local(search_with_config(
            &conn,
            SearchRequest { queries: vec!["年付折扣".into()], ..Default::default() },
            &cfg,
        ))
        .unwrap();
        handle.join().unwrap();
        assert_eq!(out.rerank, "applied");
        assert_eq!(out.hits[0].chunk_id, second_id, "应被 Rerank 的分数重新排序");
        assert_eq!(out.hits[0].rerank_score, Some(0.99));
        assert_eq!(out.hits[0].score, 0.99);
        assert!(out.degraded.is_empty());
    }

    #[test]
    fn rerank_failure_falls_back_to_rrf_with_degraded_mark() {
        let conn = init_in_memory().unwrap();
        seed_doc(&conn, "定价", &[("定价", "年付折扣定为八折，月付续费率为 23%。", None)], "h-rr-fail");
        let mut cfg = AppConfig::default();
        cfg.rerank_base_url = "http://127.0.0.1:9/v1".into();
        cfg.rerank_model = "mock-rerank".into();
        let out = block_on_local(search_with_config(
            &conn,
            SearchRequest { queries: vec!["年付折扣".into()], ..Default::default() },
            &cfg,
        ))
        .unwrap();
        assert_eq!(out.rerank, "failed");
        assert!(out.degraded.iter().any(|d| d.starts_with("rerank_failed")), "{:?}", out.degraded);
        assert!(!out.hits.is_empty(), "Rerank 失败不能丢掉关键词结果");
        assert_eq!(out.hits[0].rerank_score, None);
        assert!(out.hits[0].score > 0.0, "回退后 score 用归一化 RRF");
    }

    #[test]
    fn cosine_dot_product_is_used_for_normalized_vectors() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert!(!cosine(&[1.0], &[1.0, 0.0]).is_finite());
    }

    /// 真实 Embedding 混合检索冒烟（手动跑；环境变量同 embedding 的 live test）。
    /// 关键词查不到（queries=["价格政策"]），只有语义查询 "订阅一整年有什么折扣" 应命中「年付八折」。
    #[test]
    #[ignore]
    fn live_hybrid_search_qwen() {
        let key = std::env::var("XHUB_TEST_EMBEDDING_KEY").expect("需要 XHUB_TEST_EMBEDDING_KEY");
        let base = std::env::var("XHUB_TEST_EMBEDDING_BASE").unwrap_or_else(|_| "https://www.acctoken.com/v1".into());
        let model = std::env::var("XHUB_TEST_EMBEDDING_MODEL").unwrap_or_else(|_| "qwen3.7-text-embedding-flash".into());
        let conn = init_in_memory().unwrap();
        let doc_rel = seed_doc(&conn, "年付套餐", &[("定价", "年付方案享受八折优惠，购买全年套餐可以节省费用。", None)], "live-rel");
        let doc_irrel = seed_doc(&conn, "咖啡机说明", &[("设备", "办公室咖啡机的清洁步骤与日常保养。", None)], "live-irrel");
        let rel_chunk = repo::list_searchable_chunks(&conn, doc_rel).unwrap()[0].id;
        let irrel_chunk = repo::list_searchable_chunks(&conn, doc_irrel).unwrap()[0].id;
        let texts = vec![
            "定价 年付方案享受八折优惠，购买全年套餐可以节省费用。".to_string(),
            "设备 办公室咖啡机的清洁步骤与日常保养。".to_string(),
            "订阅一整年有什么折扣".to_string(),
        ];
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let vecs = rt.block_on(crate::embedding::embed_texts(&base, &model, Some(&key), &texts, None)).unwrap();
        let dim = vecs[0].len() as u32;
        let mut cfg = AppConfig::default();
        cfg.embedding_base_url = base;
        cfg.embedding_model = model;
        cfg.embedding_dim = Some(dim);
        let mk = crate::embedding::current_model_key(&cfg).unwrap();
        repo::replace_doc_vectors(&conn, doc_rel, &mk, dim as i64, &[(rel_chunk, vecs[0].clone())]).unwrap();
        repo::replace_doc_vectors(&conn, doc_irrel, &mk, dim as i64, &[(irrel_chunk, vecs[1].clone())]).unwrap();
        repo::reclassify_vector_states(&conn, Some(&mk)).unwrap();
        // 生产路径的 Embedding Key 从系统钥匙串读；这里临时用 acctoken 测试 Key，跑完恢复原值
        let prev_key = crate::embedding::get_api_key();
        crate::embedding::save_api_key(&key).expect("写入临时 Embedding 测试 Key");
        let searched = rt.block_on(search_with_config(
            &conn,
            SearchRequest {
                queries: vec!["价格政策".into()],
                semantic_query: Some("订阅一整年有什么折扣".into()),
                limit: Some(5),
                ..Default::default()
            },
            &cfg,
        ));
        if let Some(p) = prev_key {
            let _ = crate::embedding::save_api_key(&p);
        } else {
            crate::embedding::clear_api_key();
        }
        let out = searched.unwrap();
        eprintln!(
            "[live] mode={} rerank={} hits={} top={:?} vector_score={:?} degraded={:?}",
            out.mode,
            out.rerank,
            out.hits.len(),
            out.hits.first().map(|h| h.title.clone()),
            out.hits.first().and_then(|h| h.vector_score),
            out.degraded
        );
        assert_eq!(out.mode, "hybrid", "应走向量混合检索: {:?}", out.degraded);
        let top = out.hits.first().expect("语义检索应命中");
        assert_eq!(top.document_id, doc_rel, "语义最相近的应是年付套餐，而不是咖啡机");
        assert!(top.vector_score.is_some());
        assert_eq!(top.via, "vector", "关键词查询“价格政策”不该命中，命中来自向量分支");
        if let Some(irr) = out.hits.iter().find(|h| h.document_id == doc_irrel) {
            assert!(
                irr.vector_score.unwrap_or(0.0) < top.vector_score.unwrap_or(1.0),
                "无关的咖啡机片段即使被返回，语义分也必须低于年付套餐"
            );
        }
    }

    #[test]
    fn parent_child_hit_returns_parent_context_but_keeps_child_id() {
        let conn = init_in_memory().unwrap();
        let id = repo::insert_document(&conn, &repo::NewDocument { collection_id: None, title: "父子".into(), source_kind: "file".into(), source_url: String::new(), source_note_id: None, file_path: String::new(), mime: String::new(), ext: "md".into(), size_bytes: 0, content_hash: "hp".into() }).unwrap();
        let drafts = vec![
            ChunkDraft { page: None, heading: "h".into(), text: "父段全文：年付方案与月付方案都讲了。".into(), char_len: 20, is_parent: true, parent_index: None, context_prefix: String::new() },
            ChunkDraft { page: None, heading: "h".into(), text: "子块命中：年付折扣八折。".into(), char_len: 15, is_parent: false, parent_index: Some(0), context_prefix: String::new() },
        ];
        repo::replace_chunks(&conn, id, "父子", &drafts).unwrap();
        repo::mark_ready(&conn, id, None, false, false).unwrap();
        let out = run(&conn, SearchRequest { queries: vec!["年付折扣".into()], ..Default::default() });
        assert_eq!(out.hits.len(), 1);
        assert!(out.hits[0].text.contains("子块命中"));
        assert_eq!(out.hits[0].context.as_deref(), Some("父段全文：年付方案与月付方案都讲了。"));
        assert!(format_for_model(&out).contains("[父段完整上下文]"));
    }
}
