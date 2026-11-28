//! 公共 HTTP 工具。

use std::error::Error as _;
use std::time::{Duration, SystemTime};

use eventsource_stream::EventStreamError;
use lumen_core::error::{FailureKind, UpstreamFailure};
use lumen_core::models::{ModelSpec, Provider, ProviderKind, Usage};
use lumen_core::{Error, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, RETRY_AFTER};
use reqwest::RequestBuilder;
use serde_json::Value;

/// 当前出网客户端：连接池复用对流式请求很重要，代理配置由 [`crate::net`] 管。
///
/// 返回的是 `reqwest::Client`（内部 `Arc`，clone 只加一个引用计数），
/// 这样设置里换了代理就自然换到新的连接池，进行中的请求不受影响。
pub fn http_client() -> reqwest::Client {
    crate::net::client()
}

pub fn default_base_url(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAi => "https://api.openai.com/v1",
        ProviderKind::Anthropic => "https://api.anthropic.com",
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com/v1beta",
        ProviderKind::Mock => "mock://local",
        ProviderKind::Jev => "https://jevapi.net/api/v1",
        ProviderKind::MiniMax => "https://api.minimax.io/v1",
    }
}

/// 去掉末尾斜杠。
pub fn trim_base(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
}

/// 去掉 base 末尾的 API 版本段（目前只认 `/v1`），得到厂商根地址。
///
/// MiniMax 的 base 默认带 `/v1`，但视频接口在 `/v2/...` 下，所以拼原生端点前
/// 必须先把版本段退掉一层再统一补，否则会出现 `/v1/v2/video_generation`。
pub fn root(base: &str) -> String {
    let base = trim_base(base);
    let base = base.strip_suffix("/v1").unwrap_or(&base);
    base.trim_end_matches('/').to_string()
}

/// 提供商实际使用的 base：没填就退回该类别的默认地址。
pub fn base_of(provider: &Provider) -> String {
    if provider.base_url.trim().is_empty() {
        default_base_url(provider.kind).to_owned()
    } else {
        trim_base(&provider.base_url)
    }
}

/// 在 base 后面拼一个端点段（`suffix` 以 `/` 开头）；base 已包含该段时不重复拼。
pub fn api_url(provider: &Provider, suffix: &str, what: &str) -> Result<reqwest::Url> {
    join_url(&base_of(provider), suffix, what)
}

/// 由厂商根地址（[`root`]）拼原生端点：MiniMax 的 `/v1/...`、`/v2/...` 都走这里。
pub fn vendor_url(provider: &Provider, path: &str, what: &str) -> Result<reqwest::Url> {
    join_url(&root(&base_of(provider)), path, what)
}

fn join_url(base: &str, suffix: &str, what: &str) -> Result<reqwest::Url> {
    let invalid = || {
        Error::config(format!(
            "{what}端点 URL 无效：请在「设置 → 提供商」检查 Base URL"
        ))
    };
    let mut url = reqwest::Url::parse(base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(invalid());
    }
    url.set_fragment(None);
    url.set_query(None);
    let prefix = url.path().trim_end_matches('/').to_string();
    let path = if prefix.ends_with(suffix) {
        prefix
    } else {
        format!("{prefix}{suffix}")
    };
    url.set_path(&path);
    Ok(url)
}

/// 去空白；空串当「没给」。
pub fn clean_text(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

/// 严格十六进制解码（忽略内部空白），用于 MiniMax 的 hex 音频结果。
pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let clean: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if clean.len() % 2 != 0 {
        return Err(Error::provider("音频 hex 解码失败：字符数为奇数"));
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.chunks(2) {
        let (Some(high), Some(low)) = (hex_value(pair[0]), hex_value(pair[1])) else {
            return Err(Error::provider("音频 hex 解码失败：含非十六进制字符"));
        };
        out.push(high << 4 | low);
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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

const MAX_ERROR_BYTES: usize = 8 * 1024;

/// 保留成功响应以供流式读取；失败体只保留前 8 KiB。
pub async fn ensure_ok(resp: &mut reqwest::Response, provider: &str, model: &str) -> Result<()> {
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let retry_after = resp
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BYTES {
        let Ok(Some(chunk)) = resp.chunk().await else {
            break;
        };
        let n = chunk.len().min(MAX_ERROR_BYTES - body.len());
        body.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&body);
    Err(Error::from(classify_http_failure(
        status.as_u16(),
        retry_after.as_deref(),
        &body,
        provider,
        model,
    )))
}

pub fn classify_http_failure(
    status: u16,
    retry_after: Option<&str>,
    body: &str,
    provider: &str,
    model: &str,
) -> UpstreamFailure {
    use FailureKind::*;
    let body = bound_raw(body).trim();
    let kind = if status == 402 || has_payment_marker(body) {
        Payment
    } else {
        match status {
            401 | 403 => Auth,
            408 => Timeout,
            429 => RateLimit,
            500..=599 => ServerError,
            400 | 422 => BadRequest,
            404 => NotFound,
            _ => Unknown,
        }
    };
    failure(
        kind,
        Some(status),
        retry_after.and_then(parse_retry_after),
        body,
        provider,
        model,
    )
}

fn parse_retry_after(value: &str) -> Option<i64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return Some(
            value
                .parse::<i64>()
                .unwrap_or(i64::MAX)
                .saturating_mul(1000),
        );
    }
    let date = httpdate::parse_http_date(value).ok()?;
    let delay = date.duration_since(SystemTime::now()).unwrap_or_default();
    Some(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX))
}

fn has_payment_marker(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    [
        "insufficient_quota",
        "billing",
        "quota_exceeded",
        "payment_required",
        "insufficient_balance",
        "credit_balance",
    ]
    .iter()
    .any(|marker| body.contains(marker))
}

pub fn classify_reqwest_error(
    err: &reqwest::Error,
    provider: &str,
    model: &str,
) -> UpstreamFailure {
    use FailureKind::*;
    if let Some(status) = err.status() {
        return classify_http_failure(status.as_u16(), None, "", provider, model);
    }
    let kind = if err.is_timeout() {
        Timeout
    } else if err.is_builder() || err.is_redirect() {
        BadRequest
    } else if err.is_connect() {
        // reqwest 暴露连接错误谓词，但没有证书/握手谓词。仅检查源链中
        // TLS 后端的诊断标记，且不在错误中保留可能含密钥的 URL。
        let mut source = err.source();
        let mut tls = false;
        while let Some(cause) = source {
            let detail = cause.to_string().to_ascii_lowercase();
            tls |= [
                "certificate",
                "invalid dnsname",
                "not valid for name",
                "tls alert",
                "tls handshake",
                "peer is incompatible",
                "invalid peer message",
                "corrupt message",
                "invalidcontenttype",
            ]
            .iter()
            .any(|marker| detail.contains(marker));
            source = cause.source();
        }
        if tls {
            Protocol
        } else {
            Network
        }
    } else if err.is_decode() {
        // bytes_stream 也用 Decode 包装 HTTP body 传输错误，例如 Content-Length 未读满。
        let mut source = err.source();
        let mut disconnected = false;
        while let Some(cause) = source {
            disconnected |= cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::ConnectionReset
                )
            });
            source = cause.source();
        }
        if disconnected {
            Network
        } else {
            Protocol
        }
    } else if err.is_request() || err.is_body() {
        Network
    } else {
        Unknown
    };
    failure(kind, None, None, "", provider, model)
}

pub fn classify_stream_error_text(
    data: &str,
    provider: &str,
    model: &str,
) -> Option<UpstreamFailure> {
    classify_stream_value(&serde_json::from_str(data).ok()?, data, provider, model)
}

fn classify_stream_value(
    value: &Value,
    data: &str,
    provider: &str,
    model: &str,
) -> Option<UpstreamFailure> {
    use FailureKind::*;
    let error = value.get("error").filter(|error| !error.is_null());
    if error.is_none() && value.get("type").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let error = error.unwrap_or(value);
    let labels = ["type", "status", "code"].map(|key| error.get(key).and_then(Value::as_str));
    let is = |variants: &[&str]| {
        labels
            .into_iter()
            .flatten()
            .any(|label| variants.contains(&label))
    };
    let data = bound_raw(data);
    let kind = if has_payment_marker(data) {
        Payment
    } else if is(&["rate_limit_error", "RESOURCE_EXHAUSTED"]) {
        RateLimit
    } else if is(&["overloaded_error", "api_error", "UNAVAILABLE", "INTERNAL"]) {
        ServerError
    } else if is(&["timeout_error", "DEADLINE_EXCEEDED"]) {
        Timeout
    } else if is(&[
        "authentication_error",
        "permission_error",
        "invalid_api_key",
        "UNAUTHENTICATED",
        "PERMISSION_DENIED",
    ]) {
        Auth
    } else if is(&[
        "invalid_request_error",
        "INVALID_ARGUMENT",
        "FAILED_PRECONDITION",
    ]) {
        BadRequest
    } else if is(&["not_found_error", "NOT_FOUND"]) {
        NotFound
    } else {
        Unknown
    };
    Some(failure(kind, None, None, data, provider, model))
}

pub(crate) fn parse_stream_event(
    event: &eventsource_stream::Event,
    provider: &str,
    model: &str,
) -> Result<Value> {
    let data = event.data.trim();
    let value: Value = serde_json::from_str(data)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| {
            stream_failure(
                FailureKind::Protocol,
                "上游 SSE 帧应为 JSON 对象",
                provider,
                model,
            )
        })?;
    if let Some(failure) = classify_stream_value(&value, data, provider, model) {
        return Err(Error::from(failure));
    }
    if event.event == "error" {
        return Err(stream_failure(FailureKind::Unknown, data, provider, model));
    }
    Ok(value)
}

pub(crate) fn stream_read_failure(
    err: &EventStreamError<reqwest::Error>,
    provider: &str,
    model: &str,
) -> Error {
    match err {
        EventStreamError::Transport(err) => {
            Error::from(classify_reqwest_error(err, provider, model))
        }
        EventStreamError::Utf8(_) | EventStreamError::Parser(_) => {
            stream_failure(FailureKind::Protocol, "无效的 SSE 编码", provider, model)
        }
    }
}

pub(crate) fn stream_failure(
    kind: FailureKind,
    detail: &str,
    provider: &str,
    model: &str,
) -> Error {
    Error::from(failure(kind, None, None, detail, provider, model))
}

fn bound_raw(text: &str) -> &str {
    let mut n = text.len().min(MAX_ERROR_BYTES);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    &text[..n]
}

fn failure(
    kind: FailureKind,
    status: Option<u16>,
    retry_after_ms: Option<i64>,
    raw: &str,
    provider: &str,
    model: &str,
) -> UpstreamFailure {
    use FailureKind::*;
    let raw = bound_raw(raw);
    let summary = match kind {
        RateLimit => "模型提供商限流",
        ServerError => "模型提供商暂不可用",
        Network => "模型提供商连接中断",
        Timeout => "模型提供商请求超时",
        StreamBroken => "模型提供商的流提前结束",
        Auth => "模型提供商鉴权失败",
        Payment => "模型提供商余额或账单异常",
        BadRequest => "模型提供商请求或地址配置无效",
        NotFound => "模型提供商资源未找到",
        Protocol => "模型提供商协议或连接配置异常",
        Unknown => "模型提供商返回未知错误",
    };
    let mut message = summary.to_string();
    if let Some(status) = status {
        message.push_str(&format!("（HTTP {status}）"));
    }
    if !raw.is_empty() {
        let detail = extract_error_message(raw).unwrap_or_else(|| raw.to_owned());
        message.push('：');
        // truncate 会另外添加一个省略号。
        let remaining = 512 - message.chars().count();
        if detail.chars().count() > remaining {
            message.push_str(&truncate(&detail, remaining - 1));
        } else {
            message.push_str(&detail);
        }
    }
    let retryable = matches!(
        kind,
        RateLimit | ServerError | Network | Timeout | StreamBroken
    );
    let same_provider_excluded = matches!(kind, Auth | Payment);
    UpstreamFailure {
        kind,
        status,
        provider: provider.to_owned(),
        model: model.to_owned(),
        message,
        raw: (!raw.is_empty()).then(|| raw.to_owned()),
        retry_after_ms,
        retryable,
        switchable: retryable || same_provider_excluded,
        same_provider_excluded,
        counts_for_breaker: retryable,
    }
}

pub(crate) fn valid_tool_args(args: &str) -> bool {
    // 兼容没有参数、且省略了参数增量的提供商。
    args.is_empty() || serde_json::from_str::<Value>(args).is_ok_and(|value| value.is_object())
}

pub(crate) fn token_count(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .map(|count| u32::try_from(count).unwrap_or(u32::MAX))
}

/// 用量主字段独立归一；供应商原报 total 只供差异诊断，不用于计算价格。
pub(crate) fn finish_usage(usage: &mut Usage, reported_total: Option<u32>, model: &ModelSpec) {
    // 先填入治理口径的总数，避免 finalize 对异常高计数做无保护加法。
    usage.total_tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
    usage.finalize();
    if let Some(total) = reported_total {
        usage.total_tokens = total;
    }
    usage.cost_usd = usage.price(model);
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
/// 等响应头的上限（秒）：与治理层的「首事件 20 秒」同口径。
const HEADER_DEADLINE_SECS: u64 = 20;

pub fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}")
}

/// 等待响应头的硬性截止：20 秒。
///
/// 适配器只看单次协议调用，所以这里只负责「连接 + 响应头」这一段；
/// 首事件/读空闲/整步截止由 Agent 治理层用流超时实现（与 20 秒对齐：
/// 中转站高峰期实测首个字节常要 10 秒以上，10 秒会把「能用但慢」判成失败）。
pub async fn send_with_deadline(
    rb: RequestBuilder,
    provider: &str,
    model: &str,
) -> Result<reqwest::Response> {
    match tokio::time::timeout(Duration::from_secs(HEADER_DEADLINE_SECS), rb.send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err)) => Err(Error::from(classify_reqwest_error(&err, provider, model))),
        Err(_) => Err(Error::from(failure(
            FailureKind::Timeout,
            None,
            None,
            "响应头等待超过 20 秒",
            provider,
            model,
        ))),
    }
}
