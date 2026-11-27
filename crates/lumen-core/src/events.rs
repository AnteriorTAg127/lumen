//! 流式事件：既用于 SSE 传输，也用于内部编排与日志。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{ApprovalDecision, ApprovalRequest, ContextBlock, Message, Session, Usage};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ChatEvent {
    /// 一轮开始。
    TurnStarted {
        turn_id: String,
        #[serde(default)]
        trace_id: String,
        session_id: String,
        user_message: Option<Message>,
        assistant_message_id: String,
    },
    RouteChosen {
        turn_id: String,
        step: usize,
        phase: String,
        from_provider_id: Option<String>,
        from_model_id: Option<String>,
        degraded: bool,
        provider_id: String,
        model_id: String,
        reason: String,
        candidates: Vec<String>,
    },
    AttemptFailed {
        turn_id: String,
        step: usize,
        provider_id: String,
        model_id: String,
        kind: String,
        message: String,
        retryable: bool,
        switchable: bool,
        retry_in_ms: Option<u64>,
        retry_index: u32,
        delay_ms: Option<u64>,
        reason: String,
        next_provider_id: Option<String>,
        next_model_id: Option<String>,
    },
    BudgetNotice {
        turn_id: String,
        scope: String,
        percent: f64,
        metric: String,
        used: i64,
        reserved: i64,
        limit: Option<i64>,
        action: String,
        message: String,
    },
    /// 助手消息落库（初始为空）。
    MessageCreated { message: Message },
    /// 助手文本增量。
    TextDelta { message_id: String, delta: String },
    /// 推理内容增量。
    ReasoningDelta { message_id: String, delta: String },
    /// 工具调用参数增量（用于流式展示）。
    ToolCallDelta {
        message_id: String,
        index: usize,
        id: String,
        name: String,
        arguments_delta: String,
    },
    /// 用量（可能在流式过程中多次出现，最后一次为权威值）。
    Usage { message_id: String, usage: Usage },
    /// 工具开始执行。
    ToolStarted {
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    },
    /// 工具执行完成。
    ToolFinished {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
        duration_ms: u64,
        truncated: bool,
        /// 工具自带的展示数据；写文件类工具会带 diff（`kind: "committed"`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<Value>,
    },
    /// 需要用户审批。
    ApprovalRequired { request: ApprovalRequest },
    /// 审批已处理。
    ApprovalResolved {
        approval_id: String,
        decision: ApprovalDecision,
    },
    /// 新的上下文折叠块。
    BlockCreated { block: ContextBlock },
    /// 自动折叠状态提示。
    ContextUpdated {
        used_tokens: u64,
        context_window: u32,
        blocks: usize,
    },
    /// 消息落库完成。
    MessageUpdated { message: Message },
    /// 会话元信息更新（标题、模型等）。
    SessionUpdated { session: Session },
    /// 一轮结束。
    TurnFinished {
        #[serde(default)]
        trace_id: String,
        session_id: String,
        message_id: String,
        status: String,
        usage: Option<Usage>,
        error: Option<String>,
        /// 工具循环轮数。
        steps: u32,
    },
    /// 非致命错误。
    Error { message: String, code: String },
    /// 心跳（防止代理断开）。
    Heartbeat,
}

impl ChatEvent {
    /// SSE event 名称。
    pub fn name(&self) -> &'static str {
        match self {
            ChatEvent::TurnStarted { .. } => "turn_started",
            ChatEvent::RouteChosen { .. } => "route_chosen",
            ChatEvent::AttemptFailed { .. } => "attempt_failed",
            ChatEvent::BudgetNotice { .. } => "budget_notice",
            ChatEvent::MessageCreated { .. } => "message_created",
            ChatEvent::TextDelta { .. } => "text_delta",
            ChatEvent::ReasoningDelta { .. } => "reasoning_delta",
            ChatEvent::ToolCallDelta { .. } => "tool_call_delta",
            ChatEvent::Usage { .. } => "usage",
            ChatEvent::ToolStarted { .. } => "tool_started",
            ChatEvent::ToolFinished { .. } => "tool_finished",
            ChatEvent::ApprovalRequired { .. } => "approval_required",
            ChatEvent::ApprovalResolved { .. } => "approval_resolved",
            ChatEvent::BlockCreated { .. } => "block_created",
            ChatEvent::ContextUpdated { .. } => "context_updated",
            ChatEvent::MessageUpdated { .. } => "message_updated",
            ChatEvent::SessionUpdated { .. } => "session_updated",
            ChatEvent::TurnFinished { .. } => "turn_finished",
            ChatEvent::Error { .. } => "error",
            ChatEvent::Heartbeat => "heartbeat",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, ChatEvent::TurnFinished { .. })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            "{\"type\":\"error\",\"message\":\"事件序列化失败\",\"code\":\"serialize\"}".into()
        })
    }
}

/// 非流式通知事件（目前使用轮询 + SSE，保留给 WebSocket 扩展）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[allow(clippy::large_enum_variant)]
pub enum GlobalEvent {
    SessionUpdated {
        session: Session,
    },
    SessionDeleted {
        session_id: String,
    },
    PluginChanged {
        plugin_id: String,
    },
    McpServerChanged {
        name: String,
        status: String,
        tool_count: u32,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SseFrame {
    pub event: String,
    pub data: String,
}

impl SseFrame {
    pub fn from_event(ev: &ChatEvent) -> Self {
        Self {
            event: ev.name().to_string(),
            data: ev.to_json(),
        }
    }

    pub fn encode(&self) -> String {
        format!(
            "event: {}\ndata: {}\n\n",
            self.event,
            self.data.replace('\n', "\\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_type_tag() {
        let ev = ChatEvent::TextDelta {
            message_id: "m1".into(),
            delta: "hi".into(),
        };
        let json = ev.to_json();
        assert!(json.contains("\"type\":\"textDelta\""));
        assert!(json.contains("\"delta\":\"hi\""));
    }
}
