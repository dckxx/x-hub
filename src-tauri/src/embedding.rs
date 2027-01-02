//! 知识库 Embedding 客户端（OpenAI 兼容 `/embeddings`）。
//!
//! 配置字段在 `AppConfig`（embedding_*）；API Key 单独存系统钥匙串（x-hub-kb / embedding），
//! 不进 app.json、不进 chat_models、不出现在 AI 对话的模型下拉里。
//! Embedding 是可选增强：任何异常都由调用方回退关键词检索。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;

use crate::config::AppConfig;

const KEYRING_SERVICE: &str = "x-hub-kb";
const KEYRING_USER: &str = "embedding_api_key";

/// 送 embedding 前的保守字符上限：不改变关键词索引全文，只限制送给向量模型的输入。
/// （不同模型 token 上限不一；长文截断避免 512-token 一类的模型直接 400。）
pub const EMBED_MAX_CHARS: usize = 6000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingSettingsView {
    pub provider_name: String,
    pub base_url: String,
    pub model: String,
    pub dim: Option<u32>,
    pub has_api_key: bool,
    pub configured: bool,
    /// 有 base_url + model + 已测试出的 dim → 可生成 model_key、能向量化
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingInput {
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub dim: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingTestResult {
    pub ok: bool,
    pub dim: Option<u32>,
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

/// 配置了（base_url 与 model 非空）——即使还没测试出 dim。
pub fn is_configured(cfg: &AppConfig) -> bool {
    !cfg.embedding_base_url.trim().is_empty() && !cfg.embedding_model.trim().is_empty()
}

pub fn is_ready(cfg: &AppConfig) -> bool {
    is_configured(cfg) && cfg.embedding_dim.unwrap_or(0) > 0
}

/// model_key = 稳定哈希(base_url + model + dim)，不含 Key。
/// 配置不变即可复用到之前写入的向量；换模型/地址/维度后旧 key 自动不匹配。
pub fn model_key(base_url: &str, model: &str, dim: u32) -> String {
    let mut h = Sha256::new();
    h.update(base_url.trim().trim_end_matches('/').as_bytes());
    h.update(b"\n");
    h.update(model.trim().as_bytes());
    h.update(b"\n");
    h.update(dim.to_string().as_bytes());
    let bytes = h.finalize();
    format!("emb1:{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// 当前配置对应的 model_key（必须已有维度）；配置不完整返回 None。
pub fn current_model_key(cfg: &AppConfig) -> Option<String> {
    let dim = cfg.embedding_dim.filter(|d| *d > 0)?;
    if !is_configured(cfg) {
        return None;
    }
    Some(model_key(&cfg.embedding_base_url, &cfg.embedding_model, dim))
}

pub fn view(cfg: &AppConfig) -> EmbeddingSettingsView {
    EmbeddingSettingsView {
        provider_name: cfg.embedding_provider_name.clone(),
        base_url: cfg.embedding_base_url.clone(),
        model: cfg.embedding_model.clone(),
        dim: cfg.embedding_dim,
        has_api_key: get_api_key().is_some()
            || crate::chat::api_key_for_provider(&cfg.embedding_provider_name, &cfg.embedding_base_url).is_some(),
        configured: is_configured(cfg),
        ready: is_ready(cfg),
    }
}

fn endpoint(base_url: &str, suffix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with(suffix) {
        base.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败：{e}"))
}

/// 把一段错误响应压缩成可读的一句（不打印 Key）。
fn http_error(status: reqwest::StatusCode, body: &str) -> String {
    let snippet: String = body.chars().take(300).collect();
    let mut msg = format!("HTTP {}，{}", status.as_u16(), snippet.trim());
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        msg.push_str("（请检查 API Key）");
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        msg.push_str("（触发限流）");
    }
    msg
}

fn normalize(v: &mut [f32]) -> Result<(), String> {
    let norm = v.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>().sqrt();
    if !norm.is_finite() || norm <= 0.0 {
        return Err("Embedding 返回了全零/非法向量".into());
    }
    for x in v.iter_mut() {
        *x = (*x as f64 / norm) as f32;
    }
    Ok(())
}

/// 调一次 `/embeddings`（带 429/5xx/超时重试）。返回**已归一化**的 f32 向量。
/// `expected_dim` 非空时校验每个向量维度一致且相等。
pub async fn embed_texts(
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    texts: &[String],
    expected_dim: Option<u32>,
) -> Result<Vec<Vec<f32>>, String> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if base_url.trim().is_empty() || model.trim().is_empty() {
        return Err("Embedding 模型未配置（缺少 Base URL 或模型名）".into());
    }
    let url = endpoint(base_url, "/embeddings");
    crate::credentials::validate_endpoint(&url)?;
    let client = http_client()?;
    let inputs: Vec<String> = texts
        .iter()
        .map(|t| t.chars().take(EMBED_MAX_CHARS).collect())
        .collect();
    let payload = serde_json::json!({ "model": model.trim(), "input": inputs });

    let max_attempts = 3usize;
    let mut last_err = String::new();
    for attempt in 0..max_attempts {
        let mut req = client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&payload);
        if let Some(k) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
            req = req.bearer_auth(k);
        }
        let result = req.send().await;
        match result {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    let body = resp.text().await.map_err(|e| format!("读取 Embedding 响应失败：{e}"))?;
                    let value: serde_json::Value =
                        serde_json::from_str(&body).map_err(|_| "Embedding 响应不是合法 JSON".to_string())?;
                    let data = value
                        .get("data")
                        .and_then(|d| d.as_array())
                        .ok_or_else(|| "Embedding 响应缺少 data 数组".to_string())?;
                    if data.len() != texts.len() {
                        return Err(format!(
                            "Embedding 返回条数不符：期望 {}，实际 {}",
                            texts.len(),
                            data.len()
                        ));
                    }
                    let mut pairs: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
                    for (i, item) in data.iter().enumerate() {
                        let idx = item
                            .get("index")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize)
                            .unwrap_or(i);
                        let arr = item
                            .get("embedding")
                            .and_then(|v| v.as_array())
                            .ok_or_else(|| "Embedding 响应条目缺少 embedding 数组".to_string())?;
                        let vec: Vec<f32> = arr
                            .iter()
                            .map(|x| x.as_f64().map(|n| n as f32))
                            .collect::<Option<Vec<f32>>>()
                            .ok_or_else(|| "Embedding 向量包含非数字".to_string())?;
                        if vec.is_empty() {
                            return Err("Embedding 返回了空向量".into());
                        }
                        if let Some(d) = expected_dim {
                            if d > 0 && vec.len() != d as usize {
                                return Err(format!(
                                    "Embedding 维度不符：期望 {d}，实际 {}（模型或配置可能已变化）",
                                    vec.len()
                                ));
                            }
                        }
                        pairs.push((idx, vec));
                    }
                    pairs.sort_by_key(|(i, _)| *i);
                    let dim = pairs[0].1.len();
                    let mut out = Vec::with_capacity(pairs.len());
                    for (_, mut v) in pairs {
                        if v.len() != dim {
                            return Err("同一次 Embedding 返回的向量维度不一致".into());
                        }
                        normalize(&mut v)?;
                        out.push(v);
                    }
                    return Ok(out);
                }
                let body = resp.text().await.unwrap_or_default();
                last_err = http_error(status, &body);
                let retryable = status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
                if !retryable {
                    break;
                }
            }
            Err(e) => {
                last_err = format!("Embedding 请求失败：{e}");
            }
        }
        if attempt + 1 < max_attempts {
            tokio::time::sleep(Duration::from_millis(500 * (1u64 << attempt))).await;
        }
    }
    Err(last_err)
}

/// 用“测试”文本验证连通与维度计算。`api_key` 为空时回退已保存的钥匙串 Key。
pub async fn test_embedding(input: &EmbeddingInput) -> EmbeddingTestResult {
    let base = input.base_url.trim().to_string();
    let model = input.model.trim().to_string();
    if base.is_empty() || model.is_empty() {
        return EmbeddingTestResult {
            ok: false,
            dim: None,
            error: Some("请先填写 Base URL 与模型名".into()),
        };
    }
    let key = if input.api_key.trim().is_empty() {
        // 先按 base_url 找供应商条目的 Key（供应商是 Key 的真相源，换 Key 后不必重选模型），
        // 找不到再回退 embedding 独立钥匙串
        crate::chat::api_key_for_provider(&input.provider_name, &base).or_else(get_api_key)
    } else {
        Some(input.api_key.trim().to_string())
    };
    match embed_texts(&base, &model, key.as_deref(), &["测试".to_string()], None).await {
        Ok(vs) => {
            let dim = vs.first().map(|v| v.len() as u32).unwrap_or(0);
            if dim == 0 {
                EmbeddingTestResult { ok: false, dim: None, error: Some("返回空向量".into()) }
            } else {
                EmbeddingTestResult { ok: true, dim: Some(dim), error: None }
            }
        }
        Err(e) => EmbeddingTestResult { ok: false, dim: None, error: Some(e) },
    }
}

/// 按当前配置的批次调用（worker 用）：不在这里校验/写库，失败由调用方标 failed。
pub async fn embed_for_config(
    cfg: &AppConfig,
    texts: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    if !is_ready(cfg) {
        return Err("Embedding 未配置或尚未测试出维度".into());
    }
    let key = crate::chat::api_key_for_provider(&cfg.embedding_provider_name, &cfg.embedding_base_url)
        .or_else(get_api_key);
    embed_texts(
        &cfg.embedding_base_url,
        &cfg.embedding_model,
        key.as_deref(),
        texts,
        cfg.embedding_dim,
    )
    .await
}

/// 查询向量：用当前配置 embed 一条文本（检索层只调 1 次）。
pub async fn embed_query(cfg: &AppConfig, text: &str) -> Result<Vec<f32>, String> {
    let v = embed_for_config(cfg, &[text.to_string()]).await?;
    v.into_iter().next().ok_or_else(|| "Embedding 返回空结果".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_key_is_stable_and_does_not_include_key() {
        let a = model_key("https://api.example.com/v1/", "m", 8);
        let b = model_key("https://api.example.com/v1", "m", 8);
        assert_eq!(a, b);
        assert_ne!(a, model_key("https://api.example.com/v1", "m2", 8));
        assert_ne!(a, model_key("https://api.example.com/v1", "m", 9));
        assert!(a.starts_with("emb1:"));
        assert!(!a.contains("sk-"));
    }

    #[test]
    fn configured_requires_base_and_model_and_ready_requires_dim() {
        let mut c = AppConfig::default();
        assert!(!is_configured(&c));
        c.embedding_base_url = "http://127.0.0.1:11434/v1".into();
        assert!(!is_configured(&c));
        c.embedding_model = "m".into();
        assert!(is_configured(&c));
        assert!(!is_ready(&c));
        c.embedding_dim = Some(8);
        assert!(is_ready(&c));
        assert!(current_model_key(&c).is_some());
    }

    #[test]
    fn endpoint_join_avoids_double_suffix() {
        assert_eq!(endpoint("https://a/v1", "/embeddings"), "https://a/v1/embeddings");
        assert_eq!(endpoint("https://a/v1/embeddings", "/embeddings"), "https://a/v1/embeddings");
    }

    #[test]
    fn normalize_makes_unit_vector_and_rejects_zero() {
        let mut v = vec![3.0, 4.0];
        normalize(&mut v).unwrap();
        assert!((v.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(normalize(&mut [0.0, 0.0]).is_err());
    }

    /// 临时诊断：acctoken embedding 对 batch 大小的真实行为（手动跑，看第一批失败的尺寸）。
    #[test]
    #[ignore]
    fn live_embedding_batch_probe() {
        let key = std::env::var("XHUB_TEST_EMBEDDING_KEY").unwrap();
        let base = std::env::var("XHUB_TEST_EMBEDDING_BASE").unwrap_or_else(|_| "https://www.acctoken.com/v1".into());
        let model = std::env::var("XHUB_TEST_EMBEDDING_MODEL").unwrap_or_else(|_| "qwen3.7-text-embedding-flash".into());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for n in [1usize, 2, 3, 4, 8, 16] {
            let texts: Vec<String> = (0..n).map(|i| format!("知识库测试文本第{i}段。")).collect();
            let r = rt.block_on(embed_texts(&base, &model, Some(&key), &texts, None));
            match r {
                Ok(v) => eprintln!("[probe] batch={n} OK dim={}", v[0].len()),
                Err(e) => eprintln!("[probe] batch={n} ERR {}", e.chars().take(120).collect::<String>()),
            }
        }
        let special = vec![
            "定价 年付方案享受八折优惠，购买全年套餐可以节省费用。".to_string(),
            "设备 办公室咖啡机的清洁步骤与日常保养。".to_string(),
            "订阅一整年有什么折扣".to_string(),
        ];
        for (i, one) in special.iter().enumerate() {
            let r = rt.block_on(embed_texts(&base, &model, Some(&key), &[one.clone()], None));
            eprintln!("[probe] special[{i}] -> {:?}", r.as_ref().map(|v| v[0].len()).map_err(|e| e.chars().take(100).collect::<String>()));
        }
        let r = rt.block_on(embed_texts(&base, &model, Some(&key), &special[..2], None));
        eprintln!("[probe] special[0..2] -> {:?}", r.as_ref().map(|v| v[0].len()).map_err(|e| e.chars().take(100).collect::<String>()));
        let r = rt.block_on(embed_texts(&base, &model, Some(&key), &special, None));
        eprintln!("[probe] special[0..3] -> {:?}", r.as_ref().map(|v| v[0].len()).map_err(|e| e.chars().take(100).collect::<String>()));
    }

    /// 真实 Embedding 连通冒烟（手动跑）：从环境变量读测试凭据，不把 Key 写进仓库/日志。
    /// XHUB_TEST_EMBEDDING_KEY / XHUB_TEST_EMBEDDING_BASE / XHUB_TEST_EMBEDDING_MODEL
    #[test]
    #[ignore]
    fn live_embedding_qwen_smoke() {
        let key = std::env::var("XHUB_TEST_EMBEDDING_KEY").expect("需要 XHUB_TEST_EMBEDDING_KEY");
        let base = std::env::var("XHUB_TEST_EMBEDDING_BASE").unwrap_or_else(|_| "https://www.acctoken.com/v1".into());
        let model = std::env::var("XHUB_TEST_EMBEDDING_MODEL").unwrap_or_else(|_| "qwen3.7-text-embedding-flash".into());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let test = rt.block_on(test_embedding(&EmbeddingInput {
            provider_name: "acctoken".into(),
            base_url: base.clone(),
            model: model.clone(),
            api_key: key.clone(),
            dim: None,
        }));
        assert!(test.ok, "Embedding 连通失败: {:?}", test.error);
        let dim = test.dim.expect("应返回维度");
        assert!(dim > 0);
        eprintln!("[live] Embedding 可用，维度 {dim}，模型 {model}");

        // 语义：相关句与查询的余弦应高于无关句
        let texts = vec![
            "年付方案享受八折优惠，购买全年套餐可以省钱。".to_string(),
            "天气晴朗，适合出门散步。".to_string(),
        ];
        let vecs = rt.block_on(embed_texts(&base, &model, Some(&key), &texts, Some(dim))).unwrap();
        let q = rt.block_on(embed_texts(&base, &model, Some(&key), &["订阅一整年有什么折扣".to_string()], Some(dim))).unwrap();
        let sim_rel: f64 = q[0].iter().zip(vecs[0].iter()).map(|(a, b)| (*a as f64) * (*b as f64)).sum();
        let sim_irrel: f64 = q[0].iter().zip(vecs[1].iter()).map(|(a, b)| (*a as f64) * (*b as f64)).sum();
        eprintln!("[live] 语义余弦 相关={sim_rel:.4} 无关={sim_irrel:.4}");
        assert!(sim_rel > sim_irrel, "相关句余弦应高于无关句");
    }
}
