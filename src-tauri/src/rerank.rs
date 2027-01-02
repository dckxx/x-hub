//! 可选 Rerank 客户端（Jina / Cohere 风格的 `POST {base_url}/rerank`）。
//!
//! 未配置即跳过；调用失败由检索层回退 RRF 排序并标 `rerank_failed`，不阻塞回答。
//! API Key 单独存系统钥匙串（x-hub-kb / rerank_api_key）。

use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::config::AppConfig;

const KEYRING_SERVICE: &str = "x-hub-kb";
const KEYRING_USER: &str = "rerank_api_key";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RerankSettingsView {
    pub provider_name: String,
    pub base_url: String,
    pub model: String,
    pub has_api_key: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RerankInput {
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RerankHit {
    pub index: usize,
    pub relevance_score: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RerankTestResult {
    pub ok: bool,
    pub count: Option<usize>,
    pub error: Option<String>,
}

pub fn get_api_key() -> Option<String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .ok()
        .and_then(|e| e.get_password().ok())
        .filter(|k| !k.trim().is_empty())
}

pub fn save_api_key(key: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| e.to_string())?;
    entry
        .set_password(key)
        .map_err(|e| format!("钥匙串写入失败，未保存明文：{e}"))
}

pub fn clear_api_key() {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
        let _ = entry.delete_credential();
    }
}

pub fn is_configured(cfg: &AppConfig) -> bool {
    !cfg.rerank_base_url.trim().is_empty() && !cfg.rerank_model.trim().is_empty()
}

pub fn view(cfg: &AppConfig) -> RerankSettingsView {
    RerankSettingsView {
        provider_name: cfg.rerank_provider_name.clone(),
        base_url: cfg.rerank_base_url.clone(),
        model: cfg.rerank_model.clone(),
        has_api_key: get_api_key().is_some()
            || crate::chat::api_key_for_provider(&cfg.rerank_provider_name, &cfg.rerank_base_url).is_some(),
        configured: is_configured(cfg),
    }
}

fn endpoint(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/rerank") {
        base.to_string()
    } else {
        format!("{base}/rerank")
    }
}

/// 对候选文档重排。返回项按 relevance_score 降序；调用失败返回 Err（由调用方回退 RRF）。
pub async fn rerank(
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    query: &str,
    documents: &[String],
    top_n: usize,
) -> Result<Vec<RerankHit>, String> {
    if documents.is_empty() {
        return Ok(Vec::new());
    }
    if base_url.trim().is_empty() || model.trim().is_empty() {
        return Err("Rerank 模型未配置".into());
    }
    let url = endpoint(base_url);
    crate::credentials::validate_endpoint(&url)?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败：{e}"))?;
    let payload = serde_json::json!({
        "model": model.trim(),
        "query": query,
        "documents": documents,
        "top_n": top_n.max(1),
    });
    let mut req = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&payload);
    if let Some(k) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        req = req.bearer_auth(k);
    }
    let resp = req.send().await.map_err(|e| format!("Rerank 请求失败：{e}"))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = body.chars().take(300).collect();
        let hint = if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            "（请检查 API Key）"
        } else {
            ""
        };
        return Err(format!("Rerank HTTP {}：{}{}", status.as_u16(), snippet.trim(), hint));
    }
    let value: serde_json::Value = serde_json::from_str(&body).map_err(|_| "Rerank 响应不是合法 JSON".to_string())?;
    let arr = value
        .get("results")
        .and_then(|v| v.as_array())
        .or_else(|| value.get("data").and_then(|v| v.as_array()))
        .ok_or_else(|| "Rerank 响应缺少 results 数组".to_string())?;
    let mut hits = Vec::with_capacity(arr.len());
    for item in arr {
        let index = item
            .get("index")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "Rerank 结果缺少 index".to_string())? as usize;
        if index >= documents.len() {
            return Err("Rerank 返回的 index 越界".into());
        }
        let score = item
            .get("relevance_score")
            .or_else(|| item.get("score"))
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "Rerank 结果缺少 relevance_score".to_string())?;
        hits.push(RerankHit { index, relevance_score: score });
    }
    hits.sort_by(|a, b| b.relevance_score.partial_cmp(&a.relevance_score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(top_n.max(1));
    Ok(hits)
}

/// 用固定 query + 两条文档验证连通/响应结构。
pub async fn test_rerank(input: &RerankInput) -> RerankTestResult {
    let base = input.base_url.trim().to_string();
    let model = input.model.trim().to_string();
    if base.is_empty() || model.is_empty() {
        return RerankTestResult { ok: false, count: None, error: Some("请先填写 Base URL 与模型名".into()) };
    }
    let key = if input.api_key.trim().is_empty() {
        // 先按 base_url 找供应商条目的 Key，找不到再回退 rerank 独立钥匙串
        crate::chat::api_key_for_provider(&input.provider_name, &base).or_else(get_api_key)
    } else {
        Some(input.api_key.trim().to_string())
    };
    let docs = vec!["知识库检索测试文档：年付方案打八折。".to_string(), "完全无关的示例文本。".to_string()];
    match rerank(&base, &model, key.as_deref(), "年付有什么折扣", &docs, 2).await {
        Ok(hits) => {
            if hits.is_empty() {
                RerankTestResult { ok: false, count: None, error: Some("返回空结果".into()) }
            } else {
                RerankTestResult { ok: true, count: Some(hits.len()), error: None }
            }
        }
        Err(e) => RerankTestResult { ok: false, count: None, error: Some(e) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_requires_both_fields() {
        let mut c = AppConfig::default();
        assert!(!is_configured(&c));
        c.rerank_base_url = "https://example.invalid/v1".into();
        assert!(!is_configured(&c));
        c.rerank_model = "m".into();
        assert!(is_configured(&c));
    }

    #[test]
    fn endpoint_appends_once() {
        assert_eq!(endpoint("https://a/v1/"), "https://a/v1/rerank");
        assert_eq!(endpoint("https://a/v1/rerank"), "https://a/v1/rerank");
    }

    /// 启动一个只应答一次的本机 HTTP 桩，返回 base_url（.../v1）和线程句柄。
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
    fn rerank_parses_jina_cohere_style_results_and_sorts_by_score() {
        let body = r#"{"results":[{"index":0,"relevance_score":0.21},{"index":1,"relevance_score":0.93}]}"#;
        let (base, handle) = mock_rerank_server(body);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let hits = rt
            .block_on(rerank(
                &base,
                "test-reranker",
                None,
                "年付有什么优惠",
                &["无关内容".to_string(), "年付八折优惠".to_string()],
                2,
            ))
            .unwrap();
        handle.join().unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].index, 1, "relevance_score 更高的应排前");
        assert!((hits[0].relevance_score - 0.93).abs() < 1e-9);
    }
}
