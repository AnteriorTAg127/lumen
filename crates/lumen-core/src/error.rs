use serde::{Deserialize, Serialize};

/// 单次上游尝试的失败分类，不含用户取消或本地预算拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    RateLimit,
    ServerError,
    Network,
    Timeout,
    StreamBroken,
    Auth,
    Payment,
    BadRequest,
    NotFound,
    Protocol,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpstreamFailure {
    pub kind: FailureKind,
    /// 上游 HTTP 状态；没有失败响应状态（如 SSE 内错误）时为 None。
    pub status: Option<u16>,
    /// 提供商 ID（不是展示名称）。
    pub provider: String,
    pub model: String,
    /// 面向用户的简短中文消息（最多 512 字符）。
    pub message: String,
    /// 受限诊断原文（最多 8 KiB）；不进入公开 API 或持久 trace。
    #[serde(skip_serializing)]
    pub raw: Option<String>,
    /// 上游要求的最短等待时间，单位毫秒。
    pub retry_after_ms: Option<i64>,
    /// 是否允许重试当前目标；调用方仍须检查提交水位和重试预算。
    pub retryable: bool,
    /// 未提交内容时，是否允许沿候选链继续。
    pub switchable: bool,
    /// 鉴权／付费失败时排除同提供商的所有后继，仍可切到其它提供商。
    pub same_provider_excluded: bool,
    /// 此失败是否属于应累计的提供商熔断失败。
    pub counts_for_breaker: bool,
}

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
    #[error("模型提供商错误: {}", .0.message)]
    Upstream(Box<UpstreamFailure>),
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
            // 上游鉴权等失败不等于 Lumen 客户端请求失败；统一暴露为 502。
            Error::Provider(_) | Error::Upstream(_) => 502,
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
            Error::Upstream(_) => "upstream",
            Error::Tool(_) => "tool_error",
            Error::Io(_) => "io_error",
            Error::Config(_) => "config_error",
            Error::Internal(_) => "internal_error",
        }
    }
}

impl From<UpstreamFailure> for Error {
    fn from(failure: UpstreamFailure) -> Self {
        // 仅失败时分配，保持全应用共享的 Result 错误类型足够小。
        Self::Upstream(Box::new(failure))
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
