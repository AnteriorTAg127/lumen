//! 公共 HTTP 工具。

use std::sync::OnceLock;
use std::time::Duration;

use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::RequestBuilder;

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// 全局复用的 HTTP 客户端（连接池复用对流式请求很重要）。
pub fn http_client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(format!("Lumen/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_default()
    })
}

pub fn default_base_url(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAi => "https://api.openai.com/v1",
        ProviderKind::Anthropic => "https://api.anthropic.com",
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com/v1beta",
        ProviderKind::Mock => "mock://local",
    }
}

/// 去掉末尾斜杠。
pub fn trim_base(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
}

pub fn apply_headers(mut rb: RequestBuilder, provider: &Provider) -> RequestBuilder {
    let mut headers = HeaderMap::new();
    for (k, v) in &provider.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v.as_str()),
        ) {
            headers.insert(name, value);
        }
    }
    if !headers.is_empty() {
        rb = rb.headers(headers);
    }
    rb
}

/// 检查响应状态；失败时读出错误体并包装成可读的错误。
pub async fn ensure_ok(resp: reqwest::Response, who: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = resp.text().await.unwrap_or_default();
    let body = text.trim();
    let detail = extract_error_message(body).unwrap_or_else(|| truncate(body, 600));
    Err(Error::provider(format!(
        "{who} 返回 {status}: {}",
        if detail.is_empty() {
            "无错误详情".to_string()
        } else {
            detail
        }
    )))
}

fn extract_error_message(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    for path in [
        &["error", "message"][..],
        &["error", "msg"][..],
        &["message"][..],
        &["detail"][..],
    ] {
        let mut cur = &v;
        let mut ok = true;
        for key in path {
            match cur.get(*key) {
                Some(next) => cur = next,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            if let Some(s) = cur.as_str() {
                return Some(s.to_string());
            }
        }
    }
    None
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

/// data URL / 纯 base64 归一成 (mime, base64)。
pub fn split_data_url(data: &str, fallback_mime: &str) -> (String, String) {
    if let Some(rest) = data.strip_prefix("data:") {
        if let Some((meta, payload)) = rest.split_once(',') {
            let mime = meta.split(';').next().unwrap_or(fallback_mime).to_string();
            return (mime, payload.to_string());
        }
    }
    (fallback_mime.to_string(), data.to_string())
}

pub fn json_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h
}
/// 生成一小段随机后缀（用于补齐缺失的工具调用 ID）。
pub fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}")
}
