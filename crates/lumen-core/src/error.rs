use serde::{Deserialize, Serialize};

/// 全应用统一错误。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("未找到: {0}")]
    NotFound(String),
    #[error("请求无效: {0}")]
    BadRequest(String),
    #[error("未授权: {0}")]
    Unauthorized(String),
    #[error("冲突: {0}")]
    Conflict(String),
    #[error("模型提供商错误: {0}")]
    Provider(String),
    #[error("工具错误: {0}")]
    Tool(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("配置错误: {0}")]
    Config(String),
    #[error("内部错误: {0}")]
    Internal(String),
}

impl Error {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::BadRequest(msg.into())
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }
    pub fn provider(msg: impl Into<String>) -> Self {
        Self::Provider(msg.into())
    }
    pub fn tool(msg: impl Into<String>) -> Self {
        Self::Tool(msg.into())
    }
    pub fn config(msg: impl Into<String>) -> Self {
        Self::Config(msg.into())
    }
    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::Conflict(msg.into())
    }
    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::Unauthorized(msg.into())
    }

    /// 供 API 层映射 HTTP 状态码。
    pub fn status_code(&self) -> u16 {
        match self {
            Error::NotFound(_) => 404,
            Error::BadRequest(_) | Error::Config(_) | Error::Json(_) => 400,
            Error::Unauthorized(_) => 401,
            Error::Conflict(_) => 409,
            Error::Provider(_) => 502,
            Error::Io(_) | Error::Internal(_) | Error::Tool(_) => 500,
        }
    }

    /// 稳定的机器可读错误码，前端据此做提示。
    pub fn code(&self) -> &'static str {
        match self {
            Error::NotFound(_) => "not_found",
            Error::BadRequest(_) | Error::Json(_) => "bad_request",
            Error::Unauthorized(_) => "unauthorized",
            Error::Conflict(_) => "conflict",
            Error::Provider(_) => "provider_error",
            Error::Tool(_) => "tool_error",
            Error::Io(_) => "io_error",
            Error::Config(_) => "config_error",
            Error::Internal(_) => "internal_error",
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// API 错误响应体。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
