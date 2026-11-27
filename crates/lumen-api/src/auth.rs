//! Bearer Token 认证中间件。
//!
//! 规则（见 docs/API.md）：
//! - `config.token` 为 `None` / 空串 → 不鉴权；
//! - 其余请求必须带 `Authorization: Bearer <token>`；
//! - SSE（`EventSource` 不能自定义请求头）允许用 `?token=<token>` 查询参数兜底，
//!   这里对 GET 请求统一放行查询参数写法（GET 都是读操作，不影响安全边界）。

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::error::{ApiError, ErrorPayload};
use crate::state::AppState;

/// 常量时间比较，避免按字节提前返回。
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn bearer_from_headers(req: &Request) -> Option<&str> {
    let value = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(token.trim())
    } else {
        None
    }
}

fn token_from_query(req: &Request) -> Option<String> {
    let query = req.uri().query()?;
    for pair in query.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some(kv) => kv,
            None => continue,
        };
        if key == "token" {
            return Some(percent_decode(value));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unauthorized_response(message: &str) -> Response {
    let payload = ErrorPayload {
        error: message.to_string(),
        code: "unauthorized",
        detail: None,
    };
    let mut res = (StatusCode::UNAUTHORIZED, Json(payload)).into_response();
    res.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"lumen\""),
    );
    res
}

/// axum 中间件：校验访问令牌。
pub async fn require_token(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let expected = match state.config.token.as_deref().map(str::trim) {
        Some(token) if !token.is_empty() => token.to_string(),
        _ => return next.run(req).await,
    };

    let header_token = bearer_from_headers(&req).map(str::to_string);
    let query_token = if req.method() == axum::http::Method::GET {
        token_from_query(&req)
    } else {
        None
    };

    let provided = header_token.or(query_token);
    match provided {
        Some(token) if constant_time_eq(token.as_bytes(), expected.as_bytes()) => {
            next.run(req).await
        }
        Some(_) => unauthorized_response("访问令牌无效"),
        None => unauthorized_response(
            "缺少访问令牌：请带上 Authorization: Bearer <token>（SSE 可用 ?token=）",
        ),
    }
}

/// 给 handler 用的辅助：直接构造 401（例如未来做 per-route 校验）。
pub fn unauthorized(message: impl Into<String>) -> ApiError {
    ApiError::unauthorized(message)
}
