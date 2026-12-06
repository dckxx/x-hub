//! x-hub-server /sync 的 HTTP 客户端（docs/sync-protocol.md §7.2）。
//!
//! 两种身份：主人操作走平台账号 token（account.rs 同一枚），数据端点走设备 token（钥匙串）。
//! 客户端策略与 account.rs 同口径：强制直连（不被本机代理带偏）、20s 超时、X-Device-* 头。

use serde_json::{json, Value};

const TIMEOUT_SECS: u64 = 20;

pub fn base_url() -> String {
    crate::account::server_url()
}

fn client() -> Result<reqwest::Client, String> {
    crate::net::direct()
        .timeout(std::time::Duration::from_secs(TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败: {e}"))
}

fn device_headers(id: Option<&str>) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(id) = id {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(id) {
            headers.insert(reqwest::header::HeaderName::from_static("x-device-id"), v);
        }
    }
    if let Ok(v) = reqwest::header::HeaderValue::from_str(crate::account::device_label().as_str()) {
        headers.insert(reqwest::header::HeaderName::from_static("x-device-label"), v);
    }
    headers
}

async fn send(method: reqwest::Method, path: &str, token: &str, device_id: Option<&str>, body: Option<Value>) -> Result<Value, String> {
    let url = format!("{}{}", base_url(), path);
    let c = client()?;
    let mut req = c
        .request(method, &url)
        .bearer_auth(token)
        .headers(device_headers(device_id));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.map_err(|e| format!("NETWORK_ERROR: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        let code = parsed
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("HTTP_ERROR");
        let msg = parsed
            .as_ref()
            .and_then(|v| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("");
        // 401/403 = 会话或设备失效。错误码前缀固定为 `AUTH_*`，调用方（commands 层）
        // 据此清掉本地设备绑定、回到「未配对」让用户重新开启——否则设备被撤销后
        // 本机永远 401，而同步面板还显示「已开启」，用户没有任何自愈路径
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(format!("AUTH_REVOKED: {}", if msg.is_empty() { "登录或设备授权已失效，请重新开启云同步" } else { msg }));
        }
        return Err(format!("{}: {}", code.to_uppercase(), if msg.is_empty() { format!("服务端返回 {}", status.as_u16()) } else { msg.to_string() }));
    }
    serde_json::from_str(&text).map_err(|e| format!("INTERNAL: 响应解析失败 {e}"))
}


/// 主人操作（建空间 / 配对 / 撤销设备 / 换口令）：平台账号 token
pub async fn owner_post(path: &str, body: Value) -> Result<Value, String> {
    let token = crate::account::load_token().ok_or("NOT_LOGGED_IN: 请先在设置中登录 x-hub 账号")?;
    send(reqwest::Method::POST, path, &token, None, Some(body)).await
}

pub async fn owner_put(path: &str, body: Value) -> Result<Value, String> {
    let token = crate::account::load_token().ok_or("NOT_LOGGED_IN: 请先在设置中登录 x-hub 账号")?;
    send(reqwest::Method::PUT, path, &token, None, Some(body)).await
}

pub async fn owner_delete(path: &str) -> Result<Value, String> {
    let token = crate::account::load_token().ok_or("NOT_LOGGED_IN: 请先在设置中登录 x-hub 账号")?;
    send(reqwest::Method::DELETE, path, &token, None, None).await
}

/// 数据端点（state / changes / push）：设备 token + X-Device-Id
pub async fn device_get(path: &str, token: &str, device_id: &str) -> Result<Value, String> {
    send(reqwest::Method::GET, path, token, Some(device_id), None).await
}

pub async fn device_post(path: &str, token: &str, device_id: &str, body: Value) -> Result<Value, String> {
    send(reqwest::Method::POST, path, token, Some(device_id), Some(body)).await
}

pub async fn device_delete(path: &str, token: &str, device_id: &str) -> Result<Value, String> {
    send(reqwest::Method::DELETE, path, token, Some(device_id), None).await
}

/// 下载一张图片的密文（原始字节）+ 解密所需的头。
///
/// 与 `device_get` 分开：资产端点回的是 `application/octet-stream`，走 JSON 解析必失败。
/// 返回 `(密文, nonce_b64, key_version)`——服务端把这两个值放头里（协议 §13.3）。
pub async fn device_get_asset(
    path: &str,
    token: &str,
    device_id: &str,
) -> Result<(Vec<u8>, String, i64), String> {
    let url = format!("{}{}", base_url(), path);
    let c = client()?;
    let resp = c
        .request(reqwest::Method::GET, &url)
        .bearer_auth(token)
        .headers(device_headers(Some(device_id)))
        .send()
        .await
        .map_err(|e| format!("NETWORK_ERROR: {e}"))?;
    let status = resp.status();
    let header = |name: &str| -> String {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    let nonce_b64 = header("x-asset-nonce");
    let key_version: i64 = header("x-asset-key-version").parse().unwrap_or(0);
    if !status.is_success() {
        // 404 = 云端没有这张图（还没传到 / 已被回收）。调用方据此跳过而不是报错——
        // 一张图缺失不该阻断整轮同步（协议 §13.4「失败不阻断」）。
        if status.as_u16() == 404 {
            return Err("ASSET_NOT_FOUND".into());
        }
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err("AUTH_REVOKED: 设备授权已失效".into());
        }
        return Err(format!("HTTP_{}: 下载图片失败", status.as_u16()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("NETWORK_ERROR: {e}"))?
        .to_vec();
    Ok((bytes, nonce_b64, key_version))
}

/// 带 body 的 DELETE（图片回收要上报保留清单）。
/// reqwest 的 DELETE 允许 body，服务端用 `c.req.json()` 读取——与 GET 不能带 body 不同。
pub async fn device_delete_json(
    path: &str,
    token: &str,
    device_id: &str,
    body: Value,
) -> Result<Value, String> {
    send(reqwest::Method::DELETE, path, token, Some(device_id), Some(body)).await
}

/// 上传一张图片的密文（原始字节，不走 base64——大图 base64 会让体积与内存都翻倍）。
/// nonce / key_version 走头：它们是解密所需的明文元数据（与 sync_records 那两个字段同性质）。
pub async fn device_put_asset(
    path: &str,
    token: &str,
    device_id: &str,
    nonce_b64: &str,
    key_version: i64,
    bytes: Vec<u8>,
) -> Result<Value, String> {
    let url = format!("{}{}", base_url(), path);
    let c = client()?;
    let mut headers = device_headers(Some(device_id));
    if let Ok(v) = reqwest::header::HeaderValue::from_str(nonce_b64) {
        headers.insert(reqwest::header::HeaderName::from_static("x-asset-nonce"), v);
    }
    if let Ok(v) = reqwest::header::HeaderValue::from_str(&key_version.to_string()) {
        headers.insert(reqwest::header::HeaderName::from_static("x-key-version"), v);
    }
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/octet-stream"),
    );
    let resp = c
        .request(reqwest::Method::PUT, &url)
        .bearer_auth(token)
        .headers(headers)
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("NETWORK_ERROR: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        let code = parsed
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("HTTP_ERROR");
        let msg = parsed
            .as_ref()
            .and_then(|v| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(format!("AUTH_REVOKED: {}", if msg.is_empty() { "设备授权已失效" } else { msg }));
        }
        return Err(format!(
            "{}: {}",
            code.to_uppercase(),
            if msg.is_empty() { format!("服务端返回 {}", status.as_u16()) } else { msg.to_string() }
        ));
    }
    serde_json::from_str(&text).map_err(|e| format!("INTERNAL: 响应解析失败 {e}"))
}

/// 设备名（X-Device-Label 复用 account 的口径：COMPUTERNAME 优先）
pub fn device_name() -> String {
    crate::account::device_label()
}

pub fn qr_payload(pairing_id: &str, secret: &str, desktop_name: &str) -> Value {
    json!({
        "v": 1,
        "srv": base_url(),
        "pid": pairing_id,
        "secret": secret,
        "name": desktop_name,
    })
}

pub async fn owner_get(path: &str) -> Result<Value, String> {
    let token = crate::account::load_token().ok_or("NOT_LOGGED_IN: 请先在设置中登录 x-hub 账号")?;
    send(reqwest::Method::GET, path, &token, None, None).await
}
