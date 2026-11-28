//! Lumen 提供商适配层。
//!
//! 统一入口 [`stream_chat`]，把各家的流式协议归一成 [`StreamEvent`]：
//! 文本增量、思维链增量、工具调用增量、用量、结束原因。
//!
//! 目前支持：
//! - `open_ai`：OpenAI Chat Completions 兼容协议（OpenAI / DeepSeek / Moonshot /
//!   Groq / OpenRouter / xAI / Ollama / vLLM / LM Studio ...）
//! - `anthropic`：Anthropic Messages API（含 prompt caching 断点）
//! - `gemini`：Google Gemini streamGenerateContent
//! - `mock`：本地演示提供商，零密钥，可演示工具调用与时间感知

use std::pin::Pin;

use futures_util::Stream;
use lumen_core::models::{Message, ModelSpec, Provider, ProviderKind, ToolSpec};
use lumen_core::Result;

mod anthropic;
pub mod decision;
pub mod discover;
pub mod embedding;
pub mod gemini;
pub mod image;
pub mod media;
pub mod mock;
pub mod net;
pub mod openai;
pub mod speech;
pub mod util;

pub use discover::{discover_models, DiscoveredModel};
pub use util::{default_base_url, http_client};

/// 一次补全请求。系统提示单独传递，便于维持稳定前缀（缓存命中）。
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub provider: Provider,
    pub model: ModelSpec,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: u32,
    /// 是否在支持的服务商上写入 prompt cache 断点。
    pub enable_cache: bool,
}

impl ChatRequest {
    /// 请求里真正发送的最大输出 token。
    pub fn effective_max_tokens(&self) -> u32 {
        let requested = if self.max_tokens == 0 {
            self.model.max_output
        } else {
            self.max_tokens
        };
        requested.min(self.model.max_output.max(256)).max(1)
    }

    pub fn supports_tools(&self) -> bool {
        self.model.supports_tools && !self.tools.is_empty()
    }
}

/// 归一化后的流式事件。
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// 思维链增量（reasoning / thinking）。
    Reasoning(String),
    /// 正文增量。
    Text(String),
    /// 工具调用开始（参数随后以增量补齐）。
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    /// 工具调用参数 JSON 片段。
    ToolCallArgs { index: usize, delta: String },
    /// 同一次尝试的累计用量；新快照覆盖旧值，不按帧相加。
    UsageSnapshot(lumen_core::models::Usage),
    /// 正常结束时，同一次尝试的末次用量快照。
    Usage(lumen_core::models::Usage),
    /// 正常结束原因，如 stop / tool_calls / length / content_filter。
    Finish { reason: String },
}

pub type LlmStream = Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>;

/// 根据提供商类型选择适配器。
pub fn stream_chat(req: ChatRequest) -> LlmStream {
    match req.provider.kind {
        ProviderKind::OpenAi => Box::pin(openai::stream(req)),
        ProviderKind::Anthropic => Box::pin(anthropic::stream(req)),
        ProviderKind::Gemini => Box::pin(gemini::stream(req)),
        ProviderKind::Mock => Box::pin(mock::stream(req)),
        ProviderKind::Jev => Box::pin(futures_util::stream::once(async {
            Err(lumen_core::Error::config(
                "Jev 决策 API 不提供对话流；请在「设置 → 能力模型」里把它绑成决策模型",
            ))
        })),
        ProviderKind::MiniMax => Box::pin(openai::stream(req)),
    }
}

/// 校验模型是否可用，返回 (provider, model)。
pub fn resolve_model(provider: &Provider, model_id: &str) -> Result<ModelSpec> {
    if let Some(m) = provider.model(model_id) {
        return Ok(m.clone());
    }
    if let Some(m) = provider.default_model() {
        return Ok(m.clone());
    }
    Err(lumen_core::Error::bad_request(format!(
        "提供商 {} 未配置任何模型",
        provider.name
    )))
}

/// 一段消息的纯文本表示（不含工具调用），用于摘要、记忆、标题。
pub fn message_plain_text(msg: &Message) -> String {
    let mut out = String::new();
    for part in &msg.parts {
        match part {
            lumen_core::models::ContentPart::Text { text } => out.push_str(text),
            lumen_core::models::ContentPart::Reasoning { .. } => {}
            lumen_core::models::ContentPart::Image { name, .. } => {
                out.push_str(&format!("[图片 {}]", name.clone().unwrap_or_default()))
            }
            lumen_core::models::ContentPart::File { name, .. } => {
                out.push_str(&format!("[文件 {name}]"))
            }
        }
    }
    if !msg.tool_calls.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        for tc in &msg.tool_calls {
            out.push_str(&format!("[调用工具 {} {}]\n", tc.name, tc.arguments));
        }
    }
    out.trim().to_string()
}
