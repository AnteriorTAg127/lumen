//! 领域模型：会话、消息、人设、提供商、上下文块、记忆、用量。

pub mod cost;
pub mod devices;
pub use cost::*;
pub mod knowledge;
pub mod teams;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids;
use crate::time::now_iso;

pub const DEFAULT_CONTEXT_WINDOW: u32 = 128_000;

// ---------------------------------------------------------------------------
// 提供商 / 模型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI Chat Completions 兼容协议（OpenAI / DeepSeek / Moonshot / Groq / OpenRouter / Ollama / vLLM ...）
    OpenAi,
    /// Anthropic Messages API
    Anthropic,
    /// Google Gemini generateContent
    Gemini,
    /// 本地演示用，不需要任何密钥
    Mock,
    /// Jev 决策 API（一次请求回答一组问题，不产出对话流）
    Jev,
    /// MiniMax：对话走 OpenAI 兼容入口，图像/音乐/语音/视频走 MiniMax 原生接口
    MiniMax,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "open_ai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
            ProviderKind::Mock => "mock",
            ProviderKind::Jev => "jev",
            ProviderKind::MiniMax => "minimax",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "anthropic" => ProviderKind::Anthropic,
            "gemini" => ProviderKind::Gemini,
            "mock" => ProviderKind::Mock,
            "jev" => ProviderKind::Jev,
            "minimax" => ProviderKind::MiniMax,
            _ => ProviderKind::OpenAi,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "OpenAI 兼容",
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::Gemini => "Google Gemini",
            ProviderKind::Mock => "本地 Mock",
            ProviderKind::Jev => "Jev 决策 API",
            ProviderKind::MiniMax => "MiniMax",
        }
    }
}

/// 模型输出的模态/用途。决定它出现在哪一类选择器里，以及能不能当对话模型路由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModelModality {
    /// 对话与工具调用（默认）。
    #[default]
    Chat,
    /// 文本嵌入向量。
    Embedding,
    /// 图像生成 / 编辑。
    Image,
    /// 语音合成与识别。
    Audio,
    /// 音乐生成。
    Music,
    /// 视频生成。
    Video,
    /// 一次性判断：给状态与问题，返回是非 / 分类 / 评分。
    Decision,
    /// 重排（cross-encoder）。
    Rerank,
}

impl ModelModality {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelModality::Chat => "chat",
            ModelModality::Embedding => "embedding",
            ModelModality::Image => "image",
            ModelModality::Audio => "audio",
            ModelModality::Music => "music",
            ModelModality::Video => "video",
            ModelModality::Decision => "decision",
            ModelModality::Rerank => "rerank",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "embedding" | "embed" | "vector" => ModelModality::Embedding,
            "image" | "vision_gen" | "picture" => ModelModality::Image,
            "audio" | "speech" | "tts" | "asr" => ModelModality::Audio,
            "music" | "song" => ModelModality::Music,
            "video" | "movie" => ModelModality::Video,
            "decision" | "judge" | "classify" => ModelModality::Decision,
            "rerank" | "reranker" => ModelModality::Rerank,
            _ => ModelModality::Chat,
        }
    }
    /// 从模型 id 猜模态：上游的 `/models` 只给名字，只能按关键词归类。
    pub fn guess(id: &str) -> Self {
        let id = id.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| id.contains(needle));
        if has(&["rerank", "re-rank"]) {
            ModelModality::Rerank
        } else if has(&["embed", "bge-", "gte-", "e5-", "text-embedding", "nomic"]) {
            ModelModality::Embedding
        } else if has(&["music", "suno", "udio", "ace-step", "song"]) {
            ModelModality::Music
        } else if has(&[
            "dall-e",
            "dalle",
            "flux",
            "sdxl",
            "stable-diffusion",
            "imagen",
            "seedream",
            "midjourney",
            "image",
        ]) {
            ModelModality::Image
        } else if has(&[
            "video",
            "veo",
            "sora",
            "kling",
            "runway",
            "pika",
            "hailuo",
            "seedance",
            "wan2",
            // MiniMax H3 家族：`MiniMax-H3` / `-Lite` / `-Max` / `-MG` / `-NC` /
            // `-Highspeed` 都是视频模型；带 `image` 的兄弟型号会先被图像分支接住。
            "minimax-h3",
            "h3-",
        ]) {
            ModelModality::Video
        } else if has(&["tts", "whisper", "speech", "audio", "voice", "asr"]) {
            ModelModality::Audio
        } else if has(&["decision", "judge", "jev-"]) {
            ModelModality::Decision
        } else {
            ModelModality::Chat
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ModelModality::Chat => "对话",
            ModelModality::Embedding => "嵌入",
            ModelModality::Image => "图像",
            ModelModality::Audio => "语音",
            ModelModality::Music => "音乐",
            ModelModality::Video => "视频",
            ModelModality::Decision => "决策",
            ModelModality::Rerank => "重排",
        }
    }
    /// 能挂到对话回合上做路由的只有对话模型。
    pub fn is_chat(self) -> bool {
        matches!(self, ModelModality::Chat)
    }
    pub const ALL: [ModelModality; 8] = [
        ModelModality::Chat,
        ModelModality::Embedding,
        ModelModality::Image,
        ModelModality::Audio,
        ModelModality::Music,
        ModelModality::Video,
        ModelModality::Decision,
        ModelModality::Rerank,
    ];
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpec {
    /// 供应商侧的模型 key，例如 `gpt-5.2`、`claude-sonnet-4.5`。
    pub id: String,
    pub display_name: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default = "default_max_output")]
    pub max_output: u32,
    /// 每百万 token 价格（美元）。
    #[serde(default)]
    pub price_in: f64,
    #[serde(default)]
    pub price_out: f64,
    #[serde(default)]
    pub price_cache_read: f64,
    #[serde(default)]
    pub price_cache_write: f64,
    #[serde(default = "default_true")]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_cache: bool,
    /// 是否推理模型（可输出 reasoning 内容）。
    #[serde(default)]
    pub reasoning: bool,
    /// 是否发送 `stream_options.include_usage`。
    #[serde(default = "default_true")]
    pub stream_usage: bool,
    /// 模态与用途；旧数据缺省为对话。
    #[serde(default)]
    pub modality: ModelModality,
}

fn default_context_window() -> u32 {
    DEFAULT_CONTEXT_WINDOW
}
fn default_max_output() -> u32 {
    8192
}
fn default_true() -> bool {
    true
}

impl Default for ModelSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: String::new(),
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output: 8192,
            price_in: 0.0,
            price_out: 0.0,
            price_cache_read: 0.0,
            price_cache_write: 0.0,
            supports_tools: true,
            supports_vision: false,
            supports_cache: false,
            reasoning: false,
            stream_usage: true,
            modality: ModelModality::Chat,
        }
    }
}

impl ModelSpec {
    pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        let id = id.into();
        let display_name = display_name.into();
        Self {
            id,
            display_name,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub models: Vec<ModelSpec>,
    pub created_at: String,
    pub updated_at: String,
}

impl Provider {
    pub fn model(&self, model_id: &str) -> Option<&ModelSpec> {
        self.models.iter().find(|m| m.id == model_id)
    }

    pub fn default_model(&self) -> Option<&ModelSpec> {
        self.models.first()
    }
}

// ---------------------------------------------------------------------------
// 消息
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "system" => Role::System,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            _ => Role::User,
        }
    }
}

/// 消息内容分区：文本、思维链、图片、文件。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Image {
        mime: String,
        /// data URL 或纯 base64。
        data: String,
        #[serde(default)]
        name: Option<String>,
    },
    File {
        name: String,
        mime: String,
        path: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        extracted_text: Option<String>,
    },
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        ContentPart::Text { text: text.into() }
    }
    pub fn reasoning(text: impl Into<String>) -> Self {
        ContentPart::Reasoning { text: text.into() }
    }
    pub fn as_text(&self) -> Option<&str> {
        match self {
            ContentPart::Text { text } => Some(text),
            ContentPart::Reasoning { text } => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// 原始 JSON 字符串（流式增量拼接后即为完整参数）。
    #[serde(default)]
    pub arguments: String,
}

impl ToolCall {
    pub fn args(&self) -> Value {
        if self.arguments.trim().is_empty() {
            Value::Object(Default::default())
        } else {
            serde_json::from_str(&self.arguments).unwrap_or(Value::Null)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Pending,
    Streaming,
    Complete,
    Error,
    Cancelled,
}

impl MessageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MessageStatus::Pending => "pending",
            MessageStatus::Streaming => "streaming",
            MessageStatus::Complete => "complete",
            MessageStatus::Error => "error",
            MessageStatus::Cancelled => "cancelled",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "pending" => MessageStatus::Pending,
            "streaming" => MessageStatus::Streaming,
            "error" => MessageStatus::Error,
            "cancelled" => MessageStatus::Cancelled,
            _ => MessageStatus::Complete,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub session_id: String,
    /// 会话内单调递增序号，前端展示为 `m00012`。
    pub seq: i64,
    pub role: Role,
    #[serde(default)]
    pub parts: Vec<ContentPart>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub status: MessageStatus,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub error: Option<String>,
    /// 若该消息已被折叠进某个上下文块，这里是块 ID。
    #[serde(default)]
    pub folded_block_id: Option<String>,
    #[serde(default)]
    pub token_estimate: u32,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub meta: Value,
}

impl Message {
    pub fn new(session_id: impl Into<String>, seq: i64, role: Role) -> Self {
        let now = now_iso();
        Self {
            id: ids::new_id(),
            session_id: session_id.into(),
            seq,
            role,
            parts: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            status: MessageStatus::Complete,
            model: None,
            usage: None,
            error: None,
            folded_block_id: None,
            token_estimate: 0,
            created_at: now.clone(),
            updated_at: now,
            meta: Value::Null,
        }
    }

    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn reasoning(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Reasoning { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn display_ref(&self) -> String {
        ids::message_ref(self.seq)
    }

    /// 估算整条消息 token（含工具调用）。
    pub fn estimate_tokens(&self) -> u32 {
        let mut n = 0;
        for p in &self.parts {
            match p {
                ContentPart::Text { text } | ContentPart::Reasoning { text } => {
                    n += crate::tokens::estimate_tokens(text)
                }
                ContentPart::Image { name, .. } => {
                    n += 800
                        + name
                            .as_deref()
                            .map(crate::tokens::estimate_tokens)
                            .unwrap_or(0)
                }
                ContentPart::File {
                    name,
                    extracted_text,
                    ..
                } => {
                    n += crate::tokens::estimate_tokens(name);
                    n += extracted_text
                        .as_deref()
                        .map(crate::tokens::estimate_tokens)
                        .unwrap_or(0);
                }
            }
        }
        for tc in &self.tool_calls {
            n += crate::tokens::estimate_tokens(&tc.name)
                + crate::tokens::estimate_tokens(&tc.arguments);
        }
        n + 4
    }
}

// ---------------------------------------------------------------------------
// 用量 / 计费
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    /// 命中缓存的输入 token。
    #[serde(default)]
    pub cached_tokens: u32,
    /// 写入缓存的 token（Anthropic cache_creation）。
    #[serde(default)]
    pub cache_write_tokens: u32,
    #[serde(default)]
    pub reasoning_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
    #[serde(default)]
    pub cost_usd: f64,
    /// 首 token 延迟（毫秒）。
    #[serde(default)]
    pub ttft_ms: Option<u64>,
    /// 整轮耗时（毫秒）。
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// 输出速度（token/s），按首 token 之后的时间计算。
    #[serde(default)]
    pub tokens_per_sec: Option<f64>,
}

impl Usage {
    pub fn finalize(&mut self) {
        if self.total_tokens == 0 {
            self.total_tokens = self.prompt_tokens + self.completion_tokens;
        }
        if let (Some(ttft), Some(duration)) = (self.ttft_ms, self.duration_ms) {
            if duration > ttft {
                let secs = (duration - ttft) as f64 / 1000.0;
                if secs > 0.0 {
                    self.tokens_per_sec = Some(self.completion_tokens as f64 / secs);
                }
            }
        }
    }

    pub fn cache_hit_rate(&self) -> f64 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            self.cached_tokens as f64 / self.prompt_tokens as f64
        }
    }

    pub fn price(&self, model: &ModelSpec) -> f64 {
        let m = 1_000_000.0;
        let uncached_in = self
            .prompt_tokens
            .saturating_sub(self.cached_tokens)
            .saturating_sub(self.cache_write_tokens);
        (uncached_in as f64 * model.price_in
            + self.cached_tokens as f64 * model.price_cache_read
            + self.cache_write_tokens as f64 * model.price_cache_write
            + self.completion_tokens as f64 * model.price_out)
            / m
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageEvent {
    pub id: String,
    pub session_id: String,
    #[serde(default)]
    pub message_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub prompt_tokens: u32,
    pub cached_tokens: u32,
    pub cache_write_tokens: u32,
    pub completion_tokens: u32,
    pub reasoning_tokens: u32,
    pub cost_usd: f64,
    pub ttft_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub tokens_per_sec: Option<f64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsPoint {
    pub date: String,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
    pub requests: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub provider_id: String,
    pub model_id: String,
    pub requests: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    pub session_id: String,
    pub requests: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub cache_hit_rate: f64,
    pub avg_ttft_ms: f64,
    pub avg_tokens_per_sec: f64,
    pub context_tokens: u64,
    pub context_window: u32,
    pub context_usage: f64,
    pub timeline: Vec<StatsPoint>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverview {
    pub requests: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
    pub cache_hit_rate: f64,
    pub avg_tokens_per_sec: f64,
    pub timeline: Vec<StatsPoint>,
    pub by_model: Vec<ModelUsage>,
}

// ---------------------------------------------------------------------------
// 会话
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Archived,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Active => "active",
            SessionStatus::Archived => "archived",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "archived" => SessionStatus::Archived,
            _ => SessionStatus::Active,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    pub status: SessionStatus,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub forked_from_seq: Option<i64>,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub last_message_preview: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub last_message_at: Option<String>,
    #[serde(default)]
    pub meta: Value,
}

impl Session {
    pub fn new(title: impl Into<String>) -> Self {
        let now = now_iso();
        Self {
            id: ids::prefixed("s"),
            title: title.into(),
            persona_id: None,
            provider_id: None,
            model_id: None,
            system_prompt_override: None,
            workspace_dir: None,
            status: SessionStatus::Active,
            pinned: false,
            parent_session_id: None,
            forked_from_seq: None,
            message_count: 0,
            last_message_preview: None,
            created_at: now.clone(),
            updated_at: now,
            last_message_at: None,
            meta: Value::Null,
        }
    }
}

// ---------------------------------------------------------------------------
// 人设
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// 读写工具都不询问。
    #[default]
    Auto,
    /// 只读工具自动执行，写入/执行类工具需确认。
    Ask,
    /// 只允许只读工具。
    ReadOnly,
}

impl ApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalMode::Auto => "auto",
            ApprovalMode::Ask => "ask",
            ApprovalMode::ReadOnly => "read_only",
        }
    }
    /// 严格解析：无法识别的写法返回 `None`，由接口层给出 400，而不是悄悄降级成 Ask。
    pub fn parse_checked(s: &str) -> Option<Self> {
        match s.trim() {
            "auto" | "Auto" | "AUTO" => Some(ApprovalMode::Auto),
            "ask" | "Ask" | "ASK" => Some(ApprovalMode::Ask),
            "read_only" | "readonly" | "readOnly" | "read-only" | "ReadOnly" => {
                Some(ApprovalMode::ReadOnly)
            }
            _ => None,
        }
    }

    /// 宽松解析：留给不经过接口层的内部调用，未知值按 `Ask` 处理（更保守）。
    pub fn parse(s: &str) -> Self {
        Self::parse_checked(s).unwrap_or(ApprovalMode::Ask)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    #[default]
    Off,
    Session,
    Global,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryScope::Off => "off",
            MemoryScope::Session => "session",
            MemoryScope::Global => "global",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "session" => MemoryScope::Session,
            "global" => MemoryScope::Global,
            _ => MemoryScope::Off,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Persona {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub system_prompt: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: u32,
    pub approval: ApprovalMode,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub memory_scope: MemoryScope,
    #[serde(default)]
    pub time_awareness: bool,
    #[serde(default)]
    pub auto_compact: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_builtin: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl Persona {
    pub fn builtin_default() -> Self {
        let now = now_iso();
        Self {
            id: "persona_default".into(),
            name: "Lumen".into(),
            description: Some("通用对话与工作助手".into()),
            system_prompt: DEFAULT_PERSONA_PROMPT.into(),
            avatar: Some("✦".into()),
            color: Some("#7c9cff".into()),
            provider_id: None,
            model_id: None,
            temperature: 0.7,
            top_p: 1.0,
            max_tokens: 4096,
            approval: ApprovalMode::Ask,
            allowed_tools: vec![],
            memory_scope: MemoryScope::Global,
            time_awareness: true,
            auto_compact: true,
            is_default: true,
            is_builtin: true,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

pub const DEFAULT_PERSONA_PROMPT: &str = "你是 Lumen，一个可靠、直接、注重产出的 AI 工作伙伴。\n\
- 默认使用用户的语言回答，代码、命令、日志保持原文。\n\
- 先行动后解释：需要查资料、读写文件、运行命令时直接调用工具，不要空谈。\n\
- 回答简洁、结构清晰，避免空洞的客套与免责声明。\n\
- 不确定时明确说出假设；发现用户需求有问题时直接指出并给出更好的方案。\n\
- 你有长期记忆：遇到值得记住的偏好、事实、决定时，用 memory_save 保存。";

// ---------------------------------------------------------------------------
// 会话预设（Agent Preset）
// ---------------------------------------------------------------------------

/// 可复用的「会话起点」：人格 + 模型 + 工具白名单 + 提示词模板 + 工作区。
///
/// 与 [`Persona`] 的关系见 `docs/features/agent-presets.md`：预设本身不参与回合
/// 组装，套用时会**物化**成 `id = "preset:<preset_id>"` 的人格记录，agent 侧只读人格。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPreset {
    /// `pres_` + 16 个 hex 字符（8 字节）。
    pub id: String,
    /// 去空白后 1..=40 个字符，全局唯一（大小写不折叠）。
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: u32,
    pub approval: ApprovalMode,
    /// 空 = 不限制（与 [`Persona`] 语义一致）。
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// 技能白名单：只允许使用这些技能（目录名）；空 = 不限制。
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub memory_scope: MemoryScope,
    #[serde(default)]
    pub time_awareness: bool,
    #[serde(default)]
    pub auto_compact: bool,
    #[serde(default)]
    pub prompt_template: Option<String>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    /// 被**真正套用**（落库到会话）的次数——服务端维护，新建为 0。
    ///
    /// 预览不增、撤销不回退：它记的是「这个配方被用过几次」的历史事实，
    /// 不是会话当前状态。客户端在 `POST` / `PATCH` 里传这个键会被忽略。
    #[serde(default)]
    pub use_count: u32,
    /// 最近一次真正套用的时刻（RFC3339 毫秒）；从没套用过是 `None`。
    #[serde(default)]
    pub last_used_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl AgentPreset {
    /// `pres_` + 16 hex（8 字节随机数）——够短、够稳，方便前端当 key 用。
    pub fn new_id() -> String {
        let uuid = ids::new_id();
        format!("pres_{}", &uuid[..16])
    }

    /// 空预设：名称由调用方补，其余字段与新建人设的默认值一致。
    pub fn new(name: impl Into<String>) -> Self {
        let now = now_iso();
        Self {
            id: Self::new_id(),
            name: name.into(),
            description: None,
            system_prompt: String::new(),
            provider_id: None,
            model_id: None,
            temperature: 0.7,
            top_p: 1.0,
            max_tokens: 4096,
            approval: ApprovalMode::Ask,
            allowed_tools: Vec::new(),
            skills: Vec::new(),
            memory_scope: MemoryScope::Session,
            time_awareness: true,
            auto_compact: true,
            prompt_template: None,
            workspace_dir: None,
            use_count: 0,
            last_used_at: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// 套用预设时物化人格用的固定 ID：一个预设对应一条人格，重复套用即刷新。
    pub fn persona_id(&self) -> String {
        format!("preset:{}", self.id)
    }

    /// 物化人格的展示名。
    pub fn persona_name(&self) -> String {
        format!("预设 · {}", self.name)
    }
}

// ---------------------------------------------------------------------------
// 上下文块（billion-context 风格）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBlock {
    pub id: String,
    pub session_id: String,
    /// 会话内块序号，展示为 `b1`、`b2`。
    pub ordinal: i64,
    /// 折叠层级：1=原始消息摘要，2=摘要的摘要。
    pub level: i32,
    pub title: String,
    pub summary: String,
    /// 覆盖的消息 seq 区间（含端点）。
    pub start_seq: i64,
    pub end_seq: i64,
    pub token_estimate: u32,
    pub source_count: i64,
    #[serde(default)]
    pub parent_block_id: Option<String>,
    #[serde(default)]
    pub active: bool,
    /// 摘要来源：auto / manual。
    pub origin: String,
    pub created_at: String,
    pub updated_at: String,
}

impl ContextBlock {
    pub fn display_ref(&self) -> String {
        format!("b{}", self.ordinal)
    }
}

// ---------------------------------------------------------------------------
// 记忆
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    pub id: String,
    /// global / session / project
    pub scope: String,
    /// session id 或 project 名；global 时为空。
    #[serde(default)]
    pub scope_ref: Option<String>,
    /// fact / preference / decision / insight / task
    pub kind: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub importance: f64,
    #[serde(default)]
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub source_message_id: Option<String>,
    pub hit_count: i64,
    pub last_hit_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryHit {
    #[serde(flatten)]
    pub entry: MemoryEntry,
    pub score: f64,
}

// ---------------------------------------------------------------------------
// 待办
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Completed => "completed",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "in_progress" => TodoStatus::InProgress,
            "completed" => TodoStatus::Completed,
            _ => TodoStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub id: String,
    pub session_id: String,
    pub content: String,
    pub status: TodoStatus,
    pub position: i64,
    pub created_at: String,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// 工具 / 插件
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub dangerous: bool,
    #[serde(default)]
    pub source: ToolSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToolSource {
    #[default]
    Builtin,
    Plugin {
        plugin_id: String,
        plugin_name: String,
    },
    Mcp {
        server: String,
        tool: String,
    },
}

/// 一次「把宿主搞挂」的记录（[`PluginInfo::last_crash`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCrash {
    /// UTC ISO8601。
    pub at: String,
    /// `trap`（wasm 指令级失败）或 `panic`（宿主线程 panic）。
    pub kind: String,
    /// 出问题的那次调用是什么操作：工具名、`lumen_alloc` 或钩子点。
    pub op: String,
    /// 人话说明，可能含 `file:line`。
    pub detail: String,
    /// 当时传进来的参数摘要（脱敏后截断）。只留摘要：它要能出现在界面与报告里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_preview: Option<String>,
    /// panic 时的调用栈（前若干帧，已裁剪到最常见的几层）。
    ///
    /// 只有 panic 会有：wasm trap 是 wasm 自己的栈，宿主这里看不到源码帧。留 8 帧是
    /// 权衡——再多就得考虑界面怎么展示，再少就分不清是宿主代码还是插件触发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    pub path: String,
    pub enabled: bool,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    #[serde(default)]
    pub permissions: Value,
    #[serde(default)]
    pub manifest: Value,
    pub status: String,
    #[serde(default)]
    pub last_error: Option<String>,
    /// 加载期的「声明与实际不符」：钩子 `kind` 与真实能力不符、`reads`/`writes` 越界、
    /// 页面入口缺失、`min_lumen` 比较不了之类。
    ///
    /// 这些**不是**错误：插件照样加载、工具照样注册，`status` 仍然是 `loaded`。
    /// 每次 scan / reload 重算（不落库），空数组不序列化，保持既有 JSON 形状稳定。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 这个实例最后一次把宿主搞挂的样子（wasm trap 或宿主线程 panic）。
    ///
    /// 只在内存里：实例重载 / 进程重启就清空——旧崩溃不该在「已经修好了」之后
    /// 还挂在清单上吓人。`kind` 取 `trap` / `panic`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_crash: Option<PluginCrash>,
    pub installed_at: String,
    pub updated_at: String,
}

/// 一条能力授权事件（`plugin_grant_events` 的一行）。
///
/// 只追加不改写：`action` 取 `grant`（用户在界面/CLI 授予）、`revoke`（撤销）
/// 或 `auto`（首次加载自动授予常规能力）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginGrantEvent {
    pub id: i64,
    pub plugin_id: String,
    pub capability: String,
    pub action: String,
    pub at: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// 一条统一审批日志（`approval_events` 的一行）。
///
/// 两类来源共用一张表：`kind = 'tool'` 是工具调用的审批决定（`allow` / `deny` /
/// `always`），`kind = 'plugin'` 是插件能力授权（`grant` / `revoke` / `auto`）。
/// 只追加、不可修改；`meta` 是附加信息的 JSON 字符串（工具调用 id、插件 id 等），
/// 解析失败也不影响这一行的可读性。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalEvent {
    pub id: i64,
    /// `tool` 或 `plugin`。
    pub kind: String,
    /// 工具名，或 `<pluginId>:<capability>`。
    pub subject: String,
    /// `allow` / `deny` / `always` / `grant` / `revoke` / `auto`。
    pub action: String,
    /// 谁做的决定；当前只有 `user`，留给以后的服务账号。
    pub actor: String,
    pub at: String,
    #[serde(default)]
    pub session_id: Option<String>,
    /// 关联会话的标题（只读派生，来自 `LEFT JOIN sessions`，不落库）。
    ///
    /// 会话被删后历史仍然保留，此时这里是 `None`，前端回落到 `session_id`
    /// 前 12 位——这也是 `approval_events` 不建外键的原因。
    #[serde(default)]
    pub session_title: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub meta: Option<String>,
}

// ---------------------------------------------------------------------------
// 审批
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    pub id: String,
    pub session_id: String,
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
    #[serde(default)]
    pub reason: Option<String>,
    /// 写文件类工具的 diff 预览（两阶段写入的暂存结果），审批弹窗直接渲染它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<FileDiff>,
    pub created_at: String,
}

/// 暂存写入的 diff 预览。文本行级 unified diff，前端渲染成红绿块。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub stage_id: String,
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub diff: String,
    pub base_hash: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    Deny,
    AlwaysAllow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalReply {
    pub decision: ApprovalDecision,
    #[serde(default)]
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// 设置
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub default_provider_id: Option<String>,
    pub default_model_id: Option<String>,
    pub default_persona_id: Option<String>,
    /// 上下文占用超过该比例自动折叠。
    pub auto_compact_threshold: f64,
    /// 自动折叠时保留最近消息条数。
    pub compact_keep_recent: u32,
    pub memory_enabled: bool,
    /// 允许模型自动提取记忆。
    pub memory_auto_extract: bool,
    /// 每多少个用户回合批量抽取一次记忆（1~10，默认 4）。
    #[serde(default = "default_memory_extract_every")]
    pub memory_extract_every: u32,
    /// 抽取出的记忆重要度低于该值时直接丢弃（0~1，默认 0.45）。
    #[serde(default = "default_memory_min_importance")]
    pub memory_min_importance: f64,
    pub time_awareness: bool,
    pub timezone: String,
    pub max_turn_steps: u32,
    /// 工作区根目录（为空时使用数据目录下的 workspace）。
    pub workspace_root: Option<String>,
    pub theme: String,
    pub language: String,
    pub telemetry: bool,
    pub show_reasoning: bool,
    #[serde(default)]
    pub desktop: DesktopSettings,
    #[serde(default)]
    pub knowledge: KnowledgeSettings,
    #[serde(default)]
    pub teams: TeamSettings,
    /// 各类非对话能力各自指定用哪个模型。
    #[serde(default)]
    pub capabilities: CapabilitySettings,
    /// 出网设置：代理、直连域与连接超时。
    #[serde(default)]
    pub network: NetworkSettings,
    /// 插件设置：市场仓库的信任公钥。
    #[serde(default)]
    pub plugins: PluginSettings,
}

/// 插件设置。
///
/// 市场仓库的信任公钥（ed25519，32 字节 hex）分两档：
///
/// - `trusted_keys`（当前密钥 / active）：新包用，签名必须验过。
/// - `retired_keys`（已退役密钥 / retired）：旧包用，验签通过即放行，但 UI 与安装响应
///   会打标提醒用新密钥重签。retired 不参与「是否强制验签」的判断。
///
/// **`trusted_keys` 默认空列表 = 不强制签名**，任何仓库（包括没有 `signature` 字段的
/// 老索引）照旧能装；一旦填了公钥，未签名或 keyId 不匹配的仓库就会被拒装。
/// 新增 `retired_keys` 只是扩大「可接受」集合，不改变这条既有语义。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginSettings {
    /// 当前密钥，一行一个公钥 hex；`0x` 前缀、大小写、空白都会被忽略。
    pub trusted_keys: Vec<String>,
    /// 已退役密钥：只用于放过旧包，命中时提示重签。缺省为空（老配置照旧）。
    pub retired_keys: Vec<String>,
    /// 收藏的插件仓库：`http(s)://…` 或绝对路径；顺序即界面展示顺序。
    pub market_repos: Vec<String>,
    /// 自动升级策略：只出建议，落盘前一定有人确认。
    pub auto_upgrade: AutoUpgrade,
}

/// 自动升级策略（`plugins.autoUpgrade`）。
///
/// 三件套：总开关、通道（补丁 / 次版本）、是否只装可信签名。
///
/// **策略只做建议**：`GET /api/plugins/market/upgrade-plan` 只算出一份建议清单，
/// 真正安装要走 `upgrade-plan/apply`（界面上是一个确认层），CLI 同理
/// （`lumen plugin market plan` 只看，`auto --apply` 才动手）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoUpgrade {
    /// 总开关。关掉后其余字段照旧留着，下次打开不用重填。
    pub enabled: bool,
    /// 通道：`patch`（只升补丁号）或 `minor`（次版本也升）。
    ///
    /// 反序列化时只认这两个值，别的（含空串）一律回落 `patch`；
    /// `PATCH /api/settings` 另有一道 400，让写错在保存时就被人看见。
    #[serde(
        default = "default_upgrade_channel",
        deserialize_with = "deserialize_upgrade_channel"
    )]
    pub channel: String,
    /// 只装可信签名：仓库签名不是 `active` 时，计划里每条更新都 blocked。
    pub trust_required: bool,
    /// 定期检查间隔（小时）：`0` = 不自动检查；`1..=168` = 每 N 小时给收藏源各算一次建议。
    ///
    /// 这一项只调度「算计划」：结果进进程内快照（`GET /api/plugins/market/upgrade-plan/last`），
    /// 一个字节都不装。上限一周（168），避免「每 999 小时」这种既不会发生又难解释的值。
    ///
    /// 序列化时**关着就省略**（`0` 不出现在 JSON 里）：这是 0.57 就有的老对象，少一个字段
    /// 比多一个字段安全，读的一方按「缺省 = 关闭」处理即可。显式传 `0` 仍然合法。
    #[serde(default, skip_serializing_if = "check_every_hours_is_zero")]
    pub check_every_hours: u32,
}

/// 自动升级通道的合法取值。
pub const UPGRADE_CHANNELS: [&str; 2] = ["patch", "minor"];

/// 只升补丁号（默认通道）。
pub const UPGRADE_CHANNEL_PATCH: &str = "patch";

/// 次版本也升。
pub const UPGRADE_CHANNEL_MINOR: &str = "minor";

/// 定期检查间隔的上限（一周）。`0` 表示不调度。
pub const UPGRADE_CHECK_MAX_HOURS: u32 = 168;

/// 序列化用的判零：间隔关着时不写这个字段（见 [`AutoUpgrade::check_every_hours`]）。
fn check_every_hours_is_zero(hours: &u32) -> bool {
    *hours == 0
}

/// 间隔是否合法：`0..=168`（含两端，0 = 关闭）。
pub fn check_every_hours_is_valid(hours: u32) -> bool {
    hours <= UPGRADE_CHECK_MAX_HOURS
}

/// 间隔不合法时的 400 文案。`raw` 原样回显用户填的值，别让人猜「到底收到什么」。
pub fn check_every_hours_error(raw: impl std::fmt::Display) -> String {
    format!(
        "检查间隔只支持 0–{} 小时（0 表示不自动检查），收到：{raw}",
        UPGRADE_CHECK_MAX_HOURS
    )
}

fn default_upgrade_channel() -> String {
    UPGRADE_CHANNEL_PATCH.to_string()
}

/// 反序列化通道：非法值静默回落 `patch`（老配置里塞过别的字也照常能读）。
fn deserialize_upgrade_channel<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw
        .as_deref()
        .filter(|value| AutoUpgrade::channel_is_valid(value))
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_else(default_upgrade_channel))
}

impl Default for AutoUpgrade {
    fn default() -> Self {
        Self {
            enabled: false,
            channel: default_upgrade_channel(),
            trust_required: true,
            check_every_hours: 0,
        }
    }
}

impl AutoUpgrade {
    /// 通道写法是否合法（去空白、忽略大小写）。
    pub fn channel_is_valid(raw: &str) -> bool {
        UPGRADE_CHANNELS
            .iter()
            .any(|channel| raw.trim().eq_ignore_ascii_case(channel))
    }

    /// 归一化后的通道：只会有 `patch` / `minor` 两种。
    pub fn normalized_channel(&self) -> &'static str {
        if self
            .channel
            .trim()
            .eq_ignore_ascii_case(UPGRADE_CHANNEL_MINOR)
        {
            UPGRADE_CHANNEL_MINOR
        } else {
            UPGRADE_CHANNEL_PATCH
        }
    }

    /// 是否把次版本也算进可升级范围。
    pub fn allows_minor(&self) -> bool {
        self.normalized_channel() == UPGRADE_CHANNEL_MINOR
    }
}

impl PluginSettings {
    /// 归一化后的信任公钥：去空白、去 `0x`、小写、丢掉空串。
    pub fn normalized_keys(&self) -> Vec<String> {
        normalize_public_keys(&self.trusted_keys)
    }

    /// 归一化后的退役公钥，规则与 [`Self::normalized_keys`] 一致。
    pub fn normalized_retired_keys(&self) -> Vec<String> {
        normalize_public_keys(&self.retired_keys)
    }

    /// 是否启用了强制签名。只看当前密钥：退役密钥不产生强制力。
    pub fn enforces_signature(&self) -> bool {
        !self.normalized_keys().is_empty()
    }

    /// 归一化后的收藏仓库：去空白、丢弃非法地址、去重保序，最多 12 条。
    ///
    /// 合法地址只有两种：`http(s)://` 开头的远程仓库，或以 `/` 开头的绝对路径。
    /// 相对路径、空串与其它协议一律丢弃；重复地址保留第一次出现的位置。
    pub fn normalized_market_repos(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        self.market_repos
            .iter()
            .map(|repo| repo.trim())
            .filter(|repo| is_market_repo(repo))
            .filter(|repo| seen.insert(*repo))
            .take(MAX_MARKET_REPOS)
            .map(str::to_string)
            .collect()
    }
}

/// 收藏仓库上限：再多下拉框就不好用了，也让设置体积可控。
const MAX_MARKET_REPOS: usize = 12;

/// 是否是合法的仓库地址：`http(s)://…` 或绝对路径。
///
/// 绝对路径不能只看 `/` 开头——Windows 上 `C:\data\plugin-repo` 也是绝对路径，
/// 之前这种写法会被静默丢掉，导致「保存成功但列表是空的」。
fn is_market_repo(repo: &str) -> bool {
    let lower = repo.to_ascii_lowercase();
    let remote = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .is_some_and(|rest| !rest.trim().is_empty());
    if remote {
        return true;
    }
    if repo.len() < 2 {
        return false;
    }
    std::path::Path::new(repo).is_absolute()
}

fn normalize_public_keys(keys: &[String]) -> Vec<String> {
    keys.iter()
        .map(|key| key.trim().trim_start_matches("0x").to_ascii_lowercase())
        .filter(|key| !key.is_empty())
        .collect()
}

/// 出网设置。国内直连 api.minimax.io / api.openai.com 常常不通，
/// 这里给一个显式代理开关，而不是只依赖环境变量。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NetworkSettings {
    /// `None`/空 = 跟随环境变量；`direct` = 强制直连（忽略环境变量）；否则是代理 URL，
    /// 支持 `http://`、`https://`、`socks5://`、`socks5h://`。
    pub proxy: Option<String>,
    /// 直连域名（逗号或空格分隔，支持 `example.com`、`.example.com`、`10.0.0.0/8`）。
    pub no_proxy: Option<String>,
    /// 连接超时（秒）；`None` 用内置默认 20 秒。
    pub connect_timeout_secs: Option<u32>,
}

impl NetworkSettings {
    /// 代理模式：跟随环境 / 直连 / 显式代理。
    pub fn proxy_mode(&self) -> ProxyMode {
        match self.proxy.as_deref().map(str::trim) {
            None | Some("") => ProxyMode::Environment,
            Some(mode)
                if mode.eq_ignore_ascii_case("direct") || mode.eq_ignore_ascii_case("none") =>
            {
                ProxyMode::Direct
            }
            Some(url) => ProxyMode::Explicit(url.to_string()),
        }
    }

    /// 连接超时（秒），非法值回落 20。
    pub fn connect_timeout(&self) -> u64 {
        match self.connect_timeout_secs {
            Some(secs) if secs > 0 => u64::from(secs),
            _ => 20,
        }
    }

    /// 直连域列表，已去掉空项与两端的逗号。
    pub fn no_proxy_list(&self) -> Vec<String> {
        self.no_proxy
            .as_deref()
            .unwrap_or_default()
            .split([',', ' ', ';'])
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect()
    }
}

/// 代理来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyMode {
    /// 读 `HTTPS_PROXY` / `ALL_PROXY` 等环境变量。
    Environment,
    /// 强制直连。
    Direct,
    /// 使用显式配置的代理 URL。
    Explicit(String),
}

/// 能力模型：把「决策 / 音乐 / 视频 / 图像 / 语音 / 嵌入 / 重排」分别绑到一个模型上。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CapabilitySettings {
    /// 一次性判断模型：给状态与问题，返回是非 / 分类 / 评分。
    pub decision: Option<crate::models::cost::ModelRef>,
    pub music: Option<crate::models::cost::ModelRef>,
    pub video: Option<crate::models::cost::ModelRef>,
    pub image: Option<crate::models::cost::ModelRef>,
    /// 语音合成（TTS）：文字转音频。
    pub audio: Option<crate::models::cost::ModelRef>,
    pub embedding: Option<crate::models::cost::ModelRef>,
    pub rerank: Option<crate::models::cost::ModelRef>,
}

impl CapabilitySettings {
    /// 按模态取对应绑定，便于路由与设置面板复用。
    pub fn slot(&self, modality: ModelModality) -> Option<&crate::models::cost::ModelRef> {
        match modality {
            ModelModality::Decision => self.decision.as_ref(),
            ModelModality::Music => self.music.as_ref(),
            ModelModality::Video => self.video.as_ref(),
            ModelModality::Image => self.image.as_ref(),
            ModelModality::Audio => self.audio.as_ref(),
            ModelModality::Embedding => self.embedding.as_ref(),
            ModelModality::Rerank => self.rerank.as_ref(),
            _ => None,
        }
    }
    pub fn slot_mut(
        &mut self,
        modality: ModelModality,
    ) -> Option<&mut Option<crate::models::cost::ModelRef>> {
        match modality {
            ModelModality::Decision => Some(&mut self.decision),
            ModelModality::Music => Some(&mut self.music),
            ModelModality::Video => Some(&mut self.video),
            ModelModality::Image => Some(&mut self.image),
            ModelModality::Audio => Some(&mut self.audio),
            ModelModality::Embedding => Some(&mut self.embedding),
            ModelModality::Rerank => Some(&mut self.rerank),
            _ => None,
        }
    }
}

/// 知识库与语义记忆相关设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KnowledgeSettings {
    /// 是否启用文档知识库（关闭时知识工具只读已有数据）。
    pub enabled: bool,
    /// 远程嵌入提供商（`providers` 表里的 id）；为空表示只用本地 n-gram 兜底。
    pub embed_provider_id: Option<String>,
    /// 远程嵌入模型 id（OpenAI 兼容如 text-embedding-3-small、Gemini 如 text-embedding-004）。
    pub embed_model_id: Option<String>,
    /// 向量维度，需与模型一致（本地兜底固定 768）。
    pub embed_dims: u32,
    /// 允许把文档正文发送到远程嵌入接口（隐私开关，默认关闭）。
    pub remote_embed: bool,
    /// 分片目标字数（中文按字符计）。
    pub chunk_chars: u32,
    /// 分片重叠字数。
    pub chunk_overlap: u32,
    /// 单文档入库上限（字节）。
    pub max_document_bytes: u64,
    /// 未启用/未引用的文档保留天数（0 = 永久）。
    pub retention_days: u32,
    /// 每轮结束后是否做记忆关联（写 memory_links）。
    pub auto_link_memory: bool,
}

impl Default for KnowledgeSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            embed_provider_id: None,
            embed_model_id: None,
            embed_dims: 768,
            remote_embed: false,
            chunk_chars: 600,
            chunk_overlap: 80,
            max_document_bytes: 32 * 1024 * 1024,
            retention_days: 30,
            auto_link_memory: true,
        }
    }
}

/// 多智能体编排相关设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TeamSettings {
    /// 同一 run 内并行的 teammate 上限。
    pub max_parallel: u32,
    /// 默认回合上限（run 未指定时使用）。
    pub default_max_rounds: u32,
    /// 默认预算（美元，run 未指定时使用）。
    pub default_budget_usd: f64,
    /// 任务完成后是否要求结构化报告（关闭时只保存自由文本）。
    pub require_report: bool,
    /// 是否允许 teammate 使用写文件工具。
    pub allow_write_tools: bool,
}

impl Default for TeamSettings {
    fn default() -> Self {
        Self {
            max_parallel: 3,
            default_max_rounds: 6,
            default_budget_usd: 1.0,
            require_report: true,
            allow_write_tools: true,
        }
    }
}

fn default_memory_extract_every() -> u32 {
    4
}

fn default_memory_min_importance() -> f64 {
    0.45
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_provider_id: None,
            default_model_id: None,
            default_persona_id: None,
            auto_compact_threshold: 0.72,
            compact_keep_recent: 12,
            memory_enabled: true,
            memory_auto_extract: true,
            memory_extract_every: default_memory_extract_every(),
            memory_min_importance: default_memory_min_importance(),
            time_awareness: true,
            timezone: "Asia/Shanghai".into(),
            max_turn_steps: 12,
            workspace_root: None,
            theme: "dark".into(),
            language: "zh-CN".into(),
            telemetry: false,
            show_reasoning: true,
            desktop: DesktopSettings::default(),
            knowledge: KnowledgeSettings::default(),
            teams: TeamSettings::default(),
            capabilities: CapabilitySettings::default(),
            network: NetworkSettings::default(),
            plugins: PluginSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DesktopSettings {
    pub shortcut: String,
    pub autostart: bool,
    pub close_to_tray: bool,
    pub notify_on_finish: bool,
    pub float_window: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            shortcut: "Ctrl+Alt+Space".into(),
            autostart: false,
            close_to_tray: true,
            notify_on_finish: true,
            float_window: true,
        }
    }
}

// ---------------------------------------------------------------------------
// 搜索
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageHit {
    pub message_id: String,
    pub session_id: String,
    pub session_title: String,
    pub seq: i64,
    pub role: String,
    pub snippet: String,
    pub created_at: String,
    /// 命中摘要块时的块引用（`bN`），消息命中为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchHit {
    #[serde(flatten)]
    pub session: Session,
    #[serde(default)]
    pub snippet: Option<String>,
}

#[cfg(test)]
mod approval_mode_tests {
    use super::ApprovalMode;

    #[test]
    fn parse_accepts_documented_and_camel_forms() {
        assert_eq!(
            ApprovalMode::parse_checked("auto"),
            Some(ApprovalMode::Auto)
        );
        assert_eq!(ApprovalMode::parse_checked("ask"), Some(ApprovalMode::Ask));
        assert_eq!(
            ApprovalMode::parse_checked("read_only"),
            Some(ApprovalMode::ReadOnly)
        );
        assert_eq!(
            ApprovalMode::parse_checked("readonly"),
            Some(ApprovalMode::ReadOnly)
        );
        assert_eq!(
            ApprovalMode::parse_checked("readOnly"),
            Some(ApprovalMode::ReadOnly)
        );
        assert_eq!(
            ApprovalMode::parse_checked(" read-only "),
            Some(ApprovalMode::ReadOnly)
        );
    }

    #[test]
    fn unknown_mode_is_rejected_and_falls_back_conservatively() {
        assert_eq!(ApprovalMode::parse_checked("yolo"), None);
        assert_eq!(ApprovalMode::parse("yolo"), ApprovalMode::Ask);
    }
}

#[cfg(test)]
mod market_repo_tests {
    use super::is_market_repo;

    #[test]
    fn accepts_http_urls_and_rejects_relative_paths() {
        assert!(is_market_repo("https://example.com/plugins"));
        assert!(is_market_repo("http://127.0.0.1:7890/repo"));
        assert!(!is_market_repo("relative/dir"));
        assert!(!is_market_repo("https://"));
        assert!(!is_market_repo(""));
    }

    #[cfg(unix)]
    #[test]
    fn accepts_unix_absolute_paths() {
        assert!(is_market_repo("/srv/lumen/plugin-repo"));
    }

    #[cfg(windows)]
    #[test]
    fn accepts_windows_absolute_paths() {
        assert!(is_market_repo(r"C:\data\plugin-repo"));
        assert!(is_market_repo(r"\\server\share\plugin-repo"));
        assert!(!is_market_repo(r"data\plugin-repo"));
    }
}

#[cfg(test)]
mod check_interval_tests {
    use super::{check_every_hours_error, check_every_hours_is_valid, AutoUpgrade};

    #[test]
    fn accepts_zero_through_one_week_and_rejects_the_rest() {
        assert!(check_every_hours_is_valid(0));
        assert!(check_every_hours_is_valid(1));
        assert!(check_every_hours_is_valid(168));
        assert!(!check_every_hours_is_valid(169));
        assert!(!check_every_hours_is_valid(u32::MAX));
    }

    #[test]
    fn defaults_to_off_and_reads_camel_case_field() {
        let policy: AutoUpgrade = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(policy.check_every_hours, 0, "老配置没有这个字段 = 不调度");
        let policy: AutoUpgrade =
            serde_json::from_value(serde_json::json!({ "checkEveryHours": 6 })).unwrap();
        assert_eq!(policy.check_every_hours, 6);
        assert_eq!(AutoUpgrade::default().check_every_hours, 0);
    }

    #[test]
    fn zero_interval_is_omitted_from_json_but_kept_when_on() {
        let off = serde_json::to_value(AutoUpgrade::default()).unwrap();
        assert!(
            off.get("checkEveryHours").is_none(),
            "关着时不写这个键，0.57 的默认对象形状不变：{off}"
        );
        let on = serde_json::to_value(AutoUpgrade {
            check_every_hours: 6,
            ..AutoUpgrade::default()
        })
        .unwrap();
        assert_eq!(on["checkEveryHours"], serde_json::json!(6));
        // 显式传 0 仍然合法，落回来还是关闭。
        let explicit: AutoUpgrade =
            serde_json::from_value(serde_json::json!({ "checkEveryHours": 0 })).unwrap();
        assert_eq!(explicit.check_every_hours, 0);
    }

    #[test]
    fn rejected_interval_echoes_what_was_received() {
        assert_eq!(
            check_every_hours_error(999),
            "检查间隔只支持 0–168 小时（0 表示不自动检查），收到：999"
        );
        assert!(check_every_hours_error("\"6\"").ends_with("收到：\"6\""));
    }
}
