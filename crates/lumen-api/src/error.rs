//! 统一的 API 错误类型。
//!
//! 契约：错误响应永远是 `{ "error": "...", "code": "...", "detail": null }`，
//! HTTP 状态码由 [`lumen_core::Error::status_code`] 决定。
//! 注意 `lumen_core::models::ErrorBody` 的 `detail` 带 `skip_serializing_if`，
//! 缺省时会整个字段消失，所以这里自己定义 payload，保证 `detail` 始终存在。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use lumen_core::Error;
use serde::Serialize;

/// API handler 的返回类型。
pub type ApiResult<T> = Result<T, ApiError>;

/// 包一层 `lumen_core::Error`，并附带可选的 `detail`（调试信息、字段名等）。
#[derive(Debug)]
pub struct ApiError {
    pub err: Error,
    pub detail: Option<String>,
    code_override: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct ErrorPayload {
    pub error: String,
    pub code: &'static str,
    pub detail: Option<String>,
}

impl ApiError {
    pub fn new(mut err: Error) -> Self {
        const PREFIXES: &[(&str, &str)] = &[
            ("prompt_invalid: ", "prompt_invalid"),
            ("budget_exceeded: ", "budget_exceeded"),
            ("no_route: ", "no_route"),
        ];
        let mut code_override = None;
        if let Error::BadRequest(message) = &mut err {
            for &(prefix, code) in PREFIXES {
                if let Some(text) = message.strip_prefix(prefix) {
                    *message = text.to_owned();
                    code_override = Some(code);
                    break;
                }
            }
        }
        Self {
            err,
            detail: None,
            code_override,
        }
    }

    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code_override = Some(code);
        self
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(Error::bad_request(message))
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Error::not_found(message))
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(Error::unauthorized(message))
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(Error::conflict(message))
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Error::internal(message))
    }

    /// 附加 detail（前端可展示，用于定位字段级问题）。
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.err.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    pub fn code(&self) -> &'static str {
        self.code_override.unwrap_or_else(|| self.err.code())
    }

    /// 去掉 `Error` 的中文前缀，只保留人类可读的消息本体。
    pub fn message(&self) -> String {
        match &self.err {
            Error::NotFound(m)
            | Error::BadRequest(m)
            | Error::Unauthorized(m)
            | Error::Conflict(m)
            | Error::Provider(m)
            | Error::Tool(m)
            | Error::Config(m)
            | Error::Internal(m) => m.clone(),
            Error::Upstream(failure) => failure.message.clone(),
            Error::Io(e) => e.to_string(),
            Error::Json(e) => e.to_string(),
        }
    }

    pub fn payload(&self) -> ErrorPayload {
        ErrorPayload {
            error: self.message(),
            code: self.code(),
            detail: self.detail.clone(),
        }
    }
}

impl From<Error> for ApiError {
    fn from(err: Error) -> Self {
        Self::new(err)
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        Self::new(Error::Json(err))
    }
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        Self::new(Error::Io(err))
    }
}

impl From<axum::extract::multipart::MultipartError> for ApiError {
    fn from(err: axum::extract::multipart::MultipartError) -> Self {
        Self::new(Error::bad_request(format!("上传解析失败：{err}")))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let payload = self.payload();
        (status, Json(payload)).into_response()
    }
}

/// 把 `lumen_core::Result` 变成 `ApiResult`，让 handler 里可以 `.api()?`。
pub trait IntoApi<T> {
    fn api(self) -> ApiResult<T>;
}

impl<T> IntoApi<T> for lumen_core::Result<T> {
    fn api(self) -> ApiResult<T> {
        self.map_err(ApiError::from)
    }
}

impl<T> IntoApi<T> for Result<T, serde_json::Error> {
    fn api(self) -> ApiResult<T> {
        self.map_err(ApiError::from)
    }
}

impl<T> IntoApi<T> for Result<T, std::io::Error> {
    fn api(self) -> ApiResult<T> {
        self.map_err(ApiError::from)
    }
}
