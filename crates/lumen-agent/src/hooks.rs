//! 钩子「试跑」的取样：把一条**真实**的工具调用（或一轮真实对话）还原成 payload。
//!
//! 为什么需要这一层：真实回合里喂给插件的 `arguments` 是模型当时给的那份 JSON，
//! `sessionId` 是真实会话 id，`tool.after` 还带 `result`（见
//! `crates/lumen-plugins/src/hooks.rs` 的 `before_payload` / `after_payload`）。
//! 而 0.35.0 之前 `plugin hooks try` 只发一份写死的
//! `{"tool":"time_now","arguments":{},"sessionId":"cli"}`，作者复现不了真正出问题的那一次调用。
//!
//! 三种来源，优先级从高到低，**互斥**（见 [`SampleRequest::validate`]）：
//!
//! 1. [`SampleRequest::payload`]：调用方直接给的 JSON，原样发送（手调 / 回归用）；
//! 2. [`SampleRequest::from_audit`]：`approval_events` 里一条 `kind=tool` 的记录
//!    （`subject` 是工具名，`meta.arguments` 是 0.35.0 起一起记下的参数原文）；
//! 3. [`SampleRequest::from_session`]：会话消息里**最近一次**该工具的调用
//!    （0.35.0 的工具调用挂在 `Message::tool_calls` 上，不在 `ContentPart` 里）。
//!    `turn.*` 没有工具调用可取，取最近一轮用户 / 助手文本，与运行时载荷同形。
//!
//! 三者都不给就是**默认载荷**——只有这一种情况 payload 是编的，所以 `source` 会照实写
//! `default`，不装作这是真实样本。
//!
//! 取样是只读的：不执行工具、不写审计、不调模型。`arguments` 一律用当时的原文，
//! 解不动就报错（半截 JSON 重放出去只会骗自己），绝不悄悄换成 `{}`。

use std::sync::LazyLock;

use lumen_core::models::{ContentPart, Message, Role};
use lumen_plugins::HookPoint;
use lumen_store::Store;
use regex::Regex;
use serde_json::{json, Map, Value};

/// 预览上限（字符）：与 API 的 `payloadPreview` 契约一致。
pub const PREVIEW_MAX: usize = 2000;
/// 取样列表里单条调用的参数预览上限（字符）。
pub const HIT_PREVIEW_MAX: usize = 300;
/// 脱敏后的占位符。
pub const REDACTED: &str = "••••";
/// 写进审计 `meta.arguments` 的参数上限（字节）：超过就只记长度 + 截断标记，
/// 重放时明确拒绝，而不是拿半份参数去骗钩子。
pub const AUDIT_ARGUMENTS_MAX: usize = 4000;
/// 与 `crates/lumen-plugins/src/hooks.rs` 的 `MAX_USER_TEXT_CHARS` 对齐。
const MAX_USER_TEXT_CHARS: usize = 2000;
/// 与 `crates/lumen-plugins/src/hooks.rs` 的 `MAX_PREVIEW_CHARS` 对齐。
const MAX_PREVIEW_CHARS: usize = 200;

/// payload 从哪来；对应 API / CLI 的 `source`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadSource {
    /// 手填 JSON（`--payload` / `payload`）。
    Payload,
    /// 审计记录（`--from-audit` / `fromAuditId`）。
    Audit,
    /// 会话里的真实调用（`--from-session` / `fromSessionId`）。
    Session,
    /// 按钩子点编的默认载荷（没有给任何来源）。
    Default,
}

impl PayloadSource {
    /// 线上契约里的字面值。
    pub fn as_str(self) -> &'static str {
        match self {
            PayloadSource::Payload => "payload",
            PayloadSource::Audit => "audit",
            PayloadSource::Session => "session",
            PayloadSource::Default => "default",
        }
    }

    /// 中文名（CLI / 前端用）。
    pub fn label(self) -> &'static str {
        match self {
            PayloadSource::Payload => "手填 JSON",
            PayloadSource::Audit => "审计记录",
            PayloadSource::Session => "会话历史",
            PayloadSource::Default => "默认载荷",
        }
    }
}

/// 一次试跑想要的取样方式（CLI 的 `--payload/--from-audit/--from-session`，
/// API body 的 `payload/fromAuditId/fromSessionId`）。
#[derive(Debug, Clone, Default)]
pub struct SampleRequest {
    /// 手填 JSON；给了就是最高优先级。
    pub payload: Option<Value>,
    /// `approval_events.id`。
    pub from_audit: Option<i64>,
    /// 会话 id。
    pub from_session: Option<String>,
    /// 只和 `from_session` 一起用：挑哪个工具（缺省取最近一次任意工具调用）。
    pub tool: Option<String>,
}

impl SampleRequest {
    /// 互斥校验：一次只能选一种取样方式。
    pub fn validate(&self) -> Result<(), String> {
        let mut chosen: Vec<&str> = Vec::new();
        if self.payload.is_some() {
            chosen.push("payload（手填 JSON）");
        }
        if self.from_audit.is_some() {
            chosen.push("fromAuditId（审计记录）");
        }
        if self.from_session.is_some() {
            chosen.push("fromSessionId（会话历史）");
        }
        if chosen.len() > 1 {
            return Err(format!(
                "只能选一种取样方式，收到 {} 种：{}",
                chosen.len(),
                chosen.join(" / ")
            ));
        }
        if self.tool.is_some() && self.from_session.is_none() {
            return Err(
                "工具名只能和会话取样一起用：toolName 需要 fromSessionId（CLI 是 --tool 需要 --from-session）"
                    .to_string(),
            );
        }
        if let Some(session_id) = &self.from_session {
            if session_id.trim().is_empty() {
                return Err("会话 id 不能为空".to_string());
            }
        }
        Ok(())
    }

    /// 这次取样要不要读库。
    pub fn needs_store(&self) -> bool {
        self.from_audit.is_some() || self.from_session.is_some()
    }

    /// 来源标签（没给任何来源时是 `Default`）。
    pub fn source(&self) -> PayloadSource {
        if self.payload.is_some() {
            PayloadSource::Payload
        } else if self.from_audit.is_some() {
            PayloadSource::Audit
        } else if self.from_session.is_some() {
            PayloadSource::Session
        } else {
            PayloadSource::Default
        }
    }
}

/// 取样结果：发出去的 payload + 它从哪来 + 脱敏后的预览。
#[derive(Debug, Clone)]
pub struct SampledPayload {
    pub payload: Value,
    pub source: PayloadSource,
    /// 人话来源：`会话 abc12345 · 工具 time_now · 消息 m00012`。
    pub note: String,
    /// 脱敏 + 截断到 [`PREVIEW_MAX`] 的 JSON 文本。
    pub preview: String,
}

/// 一条取样到的工具调用（会话里的一条 `Message::tool_calls[i]`）。
#[derive(Debug, Clone)]
pub struct ToolCallHit {
    pub tool: String,
    pub call_id: String,
    /// 所在消息的 id（前端 `m00012` 是 `seq`）。
    pub message_id: String,
    pub message_seq: i64,
    pub at: String,
    /// 模型当时给的原始字符串。
    pub raw_arguments: String,
    /// 解析后的参数。
    pub arguments: Value,
}

impl ToolCallHit {
    /// 给选择列表看的参数预览（脱敏 + 300 字符）。
    pub fn preview(&self) -> String {
        preview_of(&self.arguments, HIT_PREVIEW_MAX)
    }
}

/// 取样入口。
///
/// `store` 只在 `from_audit` / `from_session` 时用到；`payload` / 默认载荷不碰库，
/// 所以试跑可以在「本机还没有数据库」时照旧用 `--payload` 跑。
pub async fn sample(
    store: Option<&Store>,
    point: HookPoint,
    request: SampleRequest,
) -> Result<SampledPayload, String> {
    request.validate()?;
    if let Some(payload) = request.payload.clone() {
        return Ok(SampledPayload {
            preview: preview_of(&payload, PREVIEW_MAX),
            payload,
            source: PayloadSource::Payload,
            note: "手填 JSON，原样发送".to_string(),
        });
    }
    let Some(store) = store else {
        if request.needs_store() {
            return Err("取样需要本机的 Lumen 数据库，但这里没有可读的 store".to_string());
        }
        return Ok(default_sample(point));
    };
    if let Some(audit_id) = request.from_audit {
        return audit_sample(store, point, audit_id).await;
    }
    if let Some(session_id) = request.from_session.clone() {
        return session_sample(store, point, &session_id, request.tool.as_deref()).await;
    }
    Ok(default_sample(point))
}

/// 默认载荷：与宿主真实调用同形，但工具名 / 参数是写死的。
pub fn default_payload(point: HookPoint) -> Value {
    let name = point.as_str();
    if name.starts_with("turn.") {
        json!({ "hook": name, "sessionId": "cli", "userText": "hello" })
    } else {
        json!({
            "hook": name,
            "tool": "time_now",
            "arguments": {},
            "sessionId": "cli",
        })
    }
}

fn default_sample(point: HookPoint) -> SampledPayload {
    let payload = default_payload(point);
    SampledPayload {
        preview: preview_of(&payload, PREVIEW_MAX),
        payload,
        source: PayloadSource::Default,
        note: "没有指定来源：工具名写死 time_now、参数为空（要重放真实调用请用 --from-session）"
            .to_string(),
    }
}

/// 从审计记录取样：`subject` 是工具名，`meta.arguments` 是审批时一起记下的参数。
pub async fn audit_sample(
    store: &Store,
    point: HookPoint,
    audit_id: i64,
) -> Result<SampledPayload, String> {
    let event = store
        .audit_event(audit_id)
        .await
        .map_err(|err| format!("读审计记录失败：{err}"))?
        .ok_or_else(|| format!("没有 id 为 {audit_id} 的审计记录"))?;
    if event.kind != "tool" {
        return Err(format!(
            "审计记录 {audit_id} 的 kind 是 `{}`；只有 kind=tool 的工具审批记录能重放",
            event.kind
        ));
    }
    if point.as_str().starts_with("turn.") {
        return Err(format!(
            "审计记录是工具审批，不携带回合文本；{} 取样请用 --from-session 或 --payload",
            point.as_str()
        ));
    }
    let meta: Value = event
        .meta
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Null);
    if meta.get("argumentsTruncated").and_then(Value::as_bool) == Some(true) {
        let bytes = meta
            .get("argumentsBytes")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        return Err(format!(
            "审计记录 {audit_id} 的参数超过 {AUDIT_ARGUMENTS_MAX} 字节（原文 {bytes} 字节），只留了长度：\
             用半份参数重放会失真，请改用 --from-session 或 --payload"
        ));
    }
    let Some(arguments) = meta
        .get("arguments")
        .filter(|value| !value.is_null())
        .cloned()
    else {
        return Err(format!(
            "审计记录 {audit_id}（工具 `{}`）没有参数：0.35.0 之前的审批事件只记了工具名，\
             请改用 --from-session 或 --payload",
            event.subject
        ));
    };
    let session_id = event
        .session_id
        .clone()
        .unwrap_or_else(|| "audit".to_string());
    let mut note = format!(
        "审计记录 #{audit_id} · 工具 {} · {} · {}",
        event.subject, event.action, event.at
    );
    let payload = match point {
        HookPoint::ToolBefore => tool_before_payload(&event.subject, &arguments, &session_id),
        _ => {
            note.push_str("；审计里没有工具结果，result.preview 留空");
            tool_after_payload(&event.subject, &arguments, &session_id, false, "")
        }
    };
    Ok(SampledPayload {
        preview: preview_of(&payload, PREVIEW_MAX),
        payload,
        source: PayloadSource::Audit,
        note,
    })
}

/// 从会话取样：`tool.*` 取最近一次调用，`turn.*` 取最近一轮文本。
pub async fn session_sample(
    store: &Store,
    point: HookPoint,
    session_id: &str,
    tool: Option<&str>,
) -> Result<SampledPayload, String> {
    match point {
        HookPoint::ToolBefore | HookPoint::ToolAfter => {
            let hit = latest_tool_call(store, session_id, tool).await?;
            let head = format!(
                "会话 {} · 工具 {} · 消息 m{:05}",
                short_id(session_id),
                hit.tool,
                hit.message_seq
            );
            if point == HookPoint::ToolBefore {
                let payload = tool_before_payload(&hit.tool, &hit.arguments, session_id);
                Ok(SampledPayload {
                    preview: preview_of(&payload, PREVIEW_MAX),
                    payload,
                    source: PayloadSource::Session,
                    note: head,
                })
            } else {
                let (is_error, preview, result_note) = tool_result(store, session_id, &hit).await;
                let payload =
                    tool_after_payload(&hit.tool, &hit.arguments, session_id, is_error, &preview);
                Ok(SampledPayload {
                    preview: preview_of(&payload, PREVIEW_MAX),
                    payload,
                    source: PayloadSource::Session,
                    note: format!("{head}{result_note}"),
                })
            }
        }
        HookPoint::TurnBefore => {
            let (text, seq) = last_text(store, session_id, Role::User).await?;
            let payload = turn_before(&head_chars(&text, MAX_USER_TEXT_CHARS), session_id);
            Ok(SampledPayload {
                preview: preview_of(&payload, PREVIEW_MAX),
                payload,
                source: PayloadSource::Session,
                note: format!(
                    "会话 {} · 最近一条用户消息 m{:05}",
                    short_id(session_id),
                    seq
                ),
            })
        }
        HookPoint::TurnAfter => {
            let (text, seq) = last_text(store, session_id, Role::Assistant).await?;
            let payload = turn_after(
                &text.chars().take(MAX_PREVIEW_CHARS).collect::<String>(),
                session_id,
            );
            Ok(SampledPayload {
                preview: preview_of(&payload, PREVIEW_MAX),
                payload,
                source: PayloadSource::Session,
                note: format!(
                    "会话 {} · 最近一条助手消息 m{:05}",
                    short_id(session_id),
                    seq
                ),
            })
        }
    }
}

/// 会话里最近一次工具调用（`tool` 为空时取任意工具）。
pub async fn latest_tool_call(
    store: &Store,
    session_id: &str,
    tool: Option<&str>,
) -> Result<ToolCallHit, String> {
    let messages = store
        .all_messages(session_id)
        .await
        .map_err(|err| format!("读会话消息失败：{err}"))?;
    if messages.is_empty() {
        return Err(format!(
            "会话 {} 还没有消息；先在这个会话里真跑一次工具调用再来取样",
            short_id(session_id)
        ));
    }
    let mut saw_call = false;
    for message in messages.iter().rev() {
        for call in message.tool_calls.iter().rev() {
            saw_call = true;
            if tool.is_some_and(|want| call.name != want) {
                continue;
            }
            let arguments = parse_arguments(session_id, message, &call.name, &call.arguments)?;
            return Ok(ToolCallHit {
                tool: call.name.clone(),
                call_id: call.id.clone(),
                message_id: message.id.clone(),
                message_seq: message.seq,
                at: message.created_at.clone(),
                raw_arguments: call.arguments.clone(),
                arguments,
            });
        }
    }
    let what = match tool {
        Some(tool) => format!("工具 `{tool}` 的调用记录"),
        None => "任何工具调用".to_string(),
    };
    if saw_call {
        Err(format!("会话 {} 里没有{what}", short_id(session_id)))
    } else {
        Err(format!(
            "会话 {} 里没有{what}；先真跑一次再来取样",
            short_id(session_id)
        ))
    }
}

/// 会话里最近 N 次工具调用，按工具名去重（保留最新的那次）。
///
/// 前端要「用最近一次会话里的真实调用」，而契约只带 `toolName`——
/// 去重后每条工具只留最新一次，用户点哪条，重放的就是哪条。
/// 半截 JSON（流式中断）不进列表：那条重放不了。
pub async fn recent_tool_calls(
    store: &Store,
    session_id: &str,
    limit: usize,
) -> Result<Vec<ToolCallHit>, String> {
    let messages = store
        .all_messages(session_id)
        .await
        .map_err(|err| format!("读会话消息失败：{err}"))?;
    let mut out: Vec<ToolCallHit> = Vec::new();
    for message in messages.iter().rev() {
        for call in message.tool_calls.iter().rev() {
            if out.iter().any(|hit| hit.tool == call.name) {
                continue;
            }
            // 半截 JSON（流式中断）不进列表：那条重放不了，不能假装能用。
            let arguments = if call.arguments.trim().is_empty() {
                json!({})
            } else {
                match serde_json::from_str::<Value>(&call.arguments) {
                    Ok(value) if !value.is_null() => value,
                    _ => continue,
                }
            };
            out.push(ToolCallHit {
                tool: call.name.clone(),
                call_id: call.id.clone(),
                message_id: message.id.clone(),
                message_seq: message.seq,
                at: message.created_at.clone(),
                raw_arguments: call.arguments.clone(),
                arguments,
            });
            if out.len() >= limit {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// `tool.before` 的 payload：与 `crates/lumen-plugins/src/hooks.rs` 的
/// `before_payload` 同形（那份没有导出，这里按契约构造，测试里钉住字段）。
fn tool_before_payload(tool: &str, arguments: &Value, session_id: &str) -> Value {
    json!({
        "hook": HookPoint::ToolBefore.as_str(),
        "tool": tool,
        "arguments": arguments,
        "sessionId": session_id,
    })
}

/// `tool.after` 的 payload：在 before 的基础上加 `result`（`isError` + 200 字符预览）。
fn tool_after_payload(
    tool: &str,
    arguments: &Value,
    session_id: &str,
    is_error: bool,
    preview: &str,
) -> Value {
    json!({
        "hook": HookPoint::ToolAfter.as_str(),
        "tool": tool,
        "arguments": arguments,
        "sessionId": session_id,
        "result": {
            "isError": is_error,
            "preview": preview.chars().take(MAX_PREVIEW_CHARS).collect::<String>(),
        },
    })
}

/// `turn.before` 的 payload（`userText` 截断 2000 字符，与运行时一致）。
fn turn_before(user_text: &str, session_id: &str) -> Value {
    json!({
        "hook": HookPoint::TurnBefore.as_str(),
        "sessionId": session_id,
        "userText": user_text,
    })
}

/// `turn.after` 的 payload（`assistantPreview` 截断 200 字符，与运行时一致）。
fn turn_after(assistant_preview: &str, session_id: &str) -> Value {
    json!({
        "hook": HookPoint::TurnAfter.as_str(),
        "sessionId": session_id,
        "assistantPreview": assistant_preview,
    })
}

/// `tool.after` 取样时顺手找那条调用的结果消息：`role=tool` 且 `tool_call_id` 对得上。
///
/// 找不到不编造：`preview` 留空、`isError=false`，并在 note 里说清楚。
async fn tool_result(store: &Store, session_id: &str, hit: &ToolCallHit) -> (bool, String, String) {
    let Ok(messages) = store.all_messages(session_id).await else {
        return (
            false,
            String::new(),
            "；读结果失败，result.preview 留空".to_string(),
        );
    };
    for message in messages.iter().rev() {
        if message.tool_call_id.as_deref() != Some(hit.call_id.as_str()) {
            continue;
        }
        let text = text_of(message);
        let is_error =
            message.status == lumen_core::models::MessageStatus::Error || message.error.is_some();
        return (is_error, text, format!(" · 结果消息 m{:05}", message.seq));
    }
    (
        false,
        String::new(),
        "；历史里没有这条调用的结果，result.preview 留空".to_string(),
    )
}

/// 会话里最近一条指定角色的文本（跳过空文本与纯图片消息）。
async fn last_text(store: &Store, session_id: &str, role: Role) -> Result<(String, i64), String> {
    let messages = store
        .all_messages(session_id)
        .await
        .map_err(|err| format!("读会话消息失败：{err}"))?;
    for message in messages.iter().rev() {
        if message.role != role {
            continue;
        }
        let text = text_of(message);
        if text.trim().is_empty() {
            continue;
        }
        return Ok((text, message.seq));
    }
    let who = if role == Role::User {
        "用户"
    } else {
        "助手"
    };
    Err(format!(
        "会话 {} 里还没有{who}文本；先聊一轮再来取样",
        short_id(session_id)
    ))
}

fn text_of(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 模型当时给的 `arguments` 原文 → `Value`；解不动就报错，不退回 `{}`。
fn parse_arguments(
    session_id: &str,
    message: &Message,
    tool: &str,
    raw: &str,
) -> Result<Value, String> {
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(raw).map_err(|err| {
        format!(
            "会话 {} 消息 m{:05} 里工具 `{tool}` 的 arguments 不是完整 JSON（{err}）；\
             多半是流式中断留下的半截，换一条调用再取样。原文前 120 字符：{}",
            short_id(session_id),
            message.seq,
            raw.chars().take(120).collect::<String>()
        )
    })?;
    if value.is_null() {
        return Err(format!(
            "会话 {} 消息 m{:05} 里工具 `{tool}` 的 arguments 是 `null`，重放没有意义",
            short_id(session_id),
            message.seq
        ));
    }
    Ok(value)
}

/// `approval_events.meta` 里要记的参数：小就整份记，大就只记字节数与截断标记。
///
/// 返回 `(要写进 meta 的参数, 字节数, 是否截断)`。
pub fn audit_arguments(arguments: &Value) -> (Option<Value>, usize, bool) {
    let text = serde_json::to_string(arguments).unwrap_or_default();
    let bytes = text.len();
    if bytes <= AUDIT_ARGUMENTS_MAX {
        (Some(arguments.clone()), bytes, false)
    } else {
        (None, bytes, true)
    }
}

/// 载荷预览：先按字段名脱敏，再按文本规则脱敏，最后截断到 `max` 字符。
pub fn preview_of(value: &Value, max: usize) -> String {
    let redacted = redact_value(value);
    let text = serde_json::to_string(&redacted).unwrap_or_default();
    let text = redact_text(&text);
    clip_chars(&text, max)
}

/// `sk-` 令牌：保留前缀，后面一律打码。
static SK_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"sk-[A-Za-z0-9_\-]{4,}").expect("sk- 正则写错了"));

/// `key=` / `token=`（含 `api_key=` / `access_token=` / `x-api-key=`）：等号后的值打码。
static KEY_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)((?:api[_-]?key|access[_-]?token|key|token)=)[^&\s"'<>,}\]]+"#)
        .expect("key=/token= 正则写错了")
});

/// 文本级脱敏：`sk-…` 与 `key=/token=` 的值换成 `••••`。
pub fn redact_text(text: &str) -> String {
    let tokens = SK_TOKEN.replace_all(text, "sk-••••");
    KEY_VALUE.replace_all(&tokens, "${1}••••").into_owned()
}

/// 字段级脱敏：键名像密钥的（`token` / `secret` / `key` …），整份值打码。
pub fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| {
                let value = if sensitive_key(key) {
                    Value::String(REDACTED.to_string())
                } else {
                    redact_value(value)
                };
                (key.clone(), value)
            })
            .collect::<Map<String, Value>>()
            .into(),
        Value::Array(items) => items.iter().map(redact_value).collect::<Vec<_>>().into(),
        Value::String(text) => Value::String(redact_text(text)),
        other => other.clone(),
    }
}

fn sensitive_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    lower == "key"
        || lower.ends_with("_key")
        || lower.ends_with("-key")
        || lower.ends_with("apikey")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("authorization")
}

/// 按字符截断，超了补省略号。
pub fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// CLI / 前端展示用的短会话 id（`abc12345`）。
pub fn short_id(session_id: &str) -> String {
    session_id.chars().take(8).collect()
}

/// 按字符硬截断（不加省略号）：与运行时 `lumen-plugins` 的 `clip_chars` 一致。
fn head_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_masks_sk_and_key_value() {
        let payload = json!({
            "tool": "http_get",
            "arguments": {
                "url": "https://api.example.com/v1?key=zzz&token=yyy",
                "note": "bearer sk-live-1234567890",
                "api_key": "plain-secret",
                "count": 3
            },
            "sessionId": "s_abc"
        });
        let preview = preview_of(&payload, PREVIEW_MAX);
        assert!(!preview.contains("1234567890"), "{preview}");
        assert!(!preview.contains("zzz"), "{preview}");
        assert!(!preview.contains("yyy"), "{preview}");
        assert!(!preview.contains("plain-secret"), "{preview}");
        assert!(preview.contains("sk-••••"), "{preview}");
        assert!(preview.contains("key=••••"), "{preview}");
        assert!(preview.matches(REDACTED).count() >= 4, "{preview}");
        assert!(preview.contains("\"count\":3"), "{preview}");
    }

    #[test]
    fn preview_is_truncated_at_limit() {
        let payload = json!({ "big": "x".repeat(PREVIEW_MAX + 100) });
        let preview = preview_of(&payload, PREVIEW_MAX);
        assert_eq!(preview.chars().count(), PREVIEW_MAX + 1);
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn only_one_source_is_allowed() {
        let request = SampleRequest {
            payload: Some(json!({"hook": "tool.before"})),
            from_audit: Some(7),
            from_session: None,
            tool: None,
        };
        let message = request.validate().unwrap_err();
        assert!(message.contains("只能选一种取样方式"), "{message}");

        let request = SampleRequest {
            tool: Some("time_now".into()),
            ..SampleRequest::default()
        };
        let message = request.validate().unwrap_err();
        assert!(message.contains("--tool 需要 --from-session"), "{message}");
    }

    #[test]
    fn audit_arguments_only_recorded_when_small() {
        let small = json!({ "format": "%H:%M" });
        let (kept, bytes, truncated) = audit_arguments(&small);
        assert_eq!(kept, Some(small));
        assert!(!truncated);
        assert!(bytes > 0);

        let big = json!({ "blob": "y".repeat(AUDIT_ARGUMENTS_MAX) });
        let (kept, bytes, truncated) = audit_arguments(&big);
        assert_eq!(kept, None);
        assert!(truncated);
        assert!(bytes > AUDIT_ARGUMENTS_MAX);
    }

    #[test]
    fn default_payload_shape_matches_contract() {
        let payload = default_payload(HookPoint::ToolBefore);
        assert_eq!(payload["hook"], "tool.before");
        assert_eq!(payload["tool"], "time_now");
        assert_eq!(payload["arguments"], json!({}));
        assert_eq!(payload["sessionId"], "cli");

        let payload = default_payload(HookPoint::TurnAfter);
        assert_eq!(payload["hook"], "turn.after");
        assert!(payload.get("tool").is_none());
        assert_eq!(payload["userText"], "hello");
    }
}
