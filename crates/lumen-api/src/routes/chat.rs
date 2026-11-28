//! 对话：发消息 / 重新生成 / 取消，全部以 SSE 流式返回。
//!
//! 流程：HTTP handler 只做校验和状态登记，真正的回合跑在 `tokio::spawn` 里，
//! 通过 `mpsc` 把 `ChatEvent` 交给 [`crate::sse`] 转成 SSE 帧；连接断开不影响回合
//! （回合仍会写库），但客户端可以调 `/cancel` 停止。

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use lumen_agent::TurnRequest;
use lumen_core::events::ChatEvent;
use lumen_core::models::{ContentPart, MessageStatus};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::openapi;
use crate::sse;
use crate::state::AppState;
use crate::util;

/// 消息体上限：图片以 base64 内联在 `parts` 里，一张 4 MB 的截图编码后约 5.4 MB，
/// 2 MB 的默认限制会让"贴图提问"直接 413。放宽到 32 MB，并在计数后按单张 8 MB 校验。
const MAX_CHAT_BYTES: usize = 32 * 1024 * 1024;
/// 单张图片（base64 解码后）上限。
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/sessions/{id}/messages", post(send_message))
        .route("/sessions/{id}/regenerate", post(regenerate))
        .route("/sessions/{id}/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(MAX_CHAT_BYTES))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatBody {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub parts: Option<Vec<ContentPart>>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub approval_mode: Option<String>,
    /// 路由模式：`fixed` 用显式 provider/model，`auto` 交给路由规则。
    #[serde(default)]
    pub routing_mode: Option<String>,
    /// 任务标签，用于匹配路由规则。
    #[serde(default)]
    pub task_tags: Vec<String>,
    /// 仅 `/regenerate` 使用：要重新生成的 assistant 消息 id。
    #[serde(default)]
    pub message_id: Option<String>,
}

/// 单条消息最多带几张图。
const MAX_IMAGES_PER_MESSAGE: usize = 6;
/// 允许的图片类型：三家提供商都能吃下的最小公共集合。
const IMAGE_MIME_ALLOWLIST: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// 校验内联图片：数量、类型、体积。
///
/// 图片以 base64 内联在 `parts` 里，解码前的字符串长度约为原始字节的 4/3，
/// 这里按长度反推，避免为了"算一下大小"真的去解码。
fn validate_images(parts: &[ContentPart]) -> ApiResult<()> {
    let mut count = 0usize;
    for part in parts {
        let ContentPart::Image { mime, data, name } = part else {
            continue;
        };
        count += 1;
        if count > MAX_IMAGES_PER_MESSAGE {
            return Err(ApiError::bad_request(format!(
                "一条消息最多带 {MAX_IMAGES_PER_MESSAGE} 张图片"
            )));
        }
        let mime = mime.trim().to_ascii_lowercase();
        let declared = data
            .strip_prefix("data:")
            .and_then(|rest| rest.split(';').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase());
        let effective = declared.unwrap_or(mime);
        if !IMAGE_MIME_ALLOWLIST.contains(&effective.as_str()) {
            return Err(ApiError::bad_request(format!(
                "不支持的图片类型：{effective}（可选 {}）",
                IMAGE_MIME_ALLOWLIST.join(" / ")
            )));
        }
        let payload = data.rsplit(',').next().unwrap_or(data);
        let bytes = payload.len() * 3 / 4;
        if bytes > MAX_IMAGE_BYTES {
            let label = name.clone().unwrap_or_else(|| "图片".into());
            return Err(ApiError::bad_request(format!(
                "{label} 超过 {} MB 上限（约 {} MB）",
                MAX_IMAGE_BYTES / 1024 / 1024,
                bytes / 1024 / 1024
            )));
        }
    }
    Ok(())
}

async fn send_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ChatBody>,
) -> ApiResult<Response> {
    let session = state.store.get_session(&id).await.api()?;

    let text = body.text.clone().unwrap_or_default();
    let parts = body.parts.clone().unwrap_or_default();
    if text.trim().is_empty() && parts.is_empty() {
        return Err(ApiError::bad_request("text 与 parts 至少提供一个"));
    }

    validate_images(&parts)?;

    let persona = resolve_persona(
        &state,
        body.persona_id.as_deref(),
        session.persona_id.as_deref(),
    )
    .await;
    let approval_mode = util::effective_approval(body.approval_mode.as_deref(), persona.as_ref())?;

    let mut request = TurnRequest::new(&id, text);
    request.parts = parts;
    request.provider_id = util::non_empty(body.provider_id.clone());
    request.model_id = util::non_empty(body.model_id.clone());
    request.persona_id = util::non_empty(body.persona_id.clone());
    request.approval_mode = approval_mode;
    apply_routing(&mut request, &body, &session)?;

    start_turn(state, id, request).await
}

async fn regenerate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ChatBody>,
) -> ApiResult<Response> {
    let session = state.store.get_session(&id).await.api()?;
    let message_id = util::required(body.message_id.as_deref(), "messageId")?;
    let message = state.store.get_message(&message_id).await.api()?;
    util::ensure_same_session(&id, &message)?;
    if message.role != lumen_core::models::Role::Assistant {
        return Err(ApiError::bad_request("messageId 必须是 assistant 消息"));
    }
    if message.status == MessageStatus::Streaming {
        return Err(ApiError::conflict("这条消息还在生成中，先取消再重新生成"));
    }

    let persona = resolve_persona(
        &state,
        body.persona_id.as_deref(),
        session.persona_id.as_deref(),
    )
    .await;
    let approval_mode = util::effective_approval(body.approval_mode.as_deref(), persona.as_ref())?;

    // 重新生成要复用「这条回复所回应的那条用户消息」：把该用户消息及其之后的内容整体删掉后重放，
    // 而不是把助手自己的回答当成新的用户输入再发一遍。
    let history = state
        .store
        .messages_range(&id, 0, message.seq.saturating_sub(1))
        .await
        .api()?;
    let anchor = history
        .iter()
        .rev()
        .find(|m| m.role == lumen_core::models::Role::User)
        .ok_or_else(|| ApiError::bad_request("这条消息之前没有可复用的用户消息"))?;

    let mut request = TurnRequest::new(&id, anchor.text());
    request.parts = anchor
        .parts
        .iter()
        .filter(|part| {
            !matches!(
                part,
                ContentPart::Text { .. } | ContentPart::Reasoning { .. }
            )
        })
        .cloned()
        .collect();
    request.provider_id = util::non_empty(body.provider_id.clone());
    request.model_id = util::non_empty(body.model_id.clone());
    request.persona_id = util::non_empty(body.persona_id.clone());
    request.approval_mode = approval_mode;
    request.regenerate_message_id = Some(anchor.id.clone());
    apply_routing(&mut request, &body, &session)?;

    start_turn(state, id, request).await
}

/// 把 `routingMode` / `taskTags` 应用到回合请求上（未知模式 400）。
fn apply_routing(
    request: &mut TurnRequest,
    body: &ChatBody,
    session: &lumen_core::models::Session,
) -> ApiResult<()> {
    request.task_tags = body
        .task_tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect();
    let from_body = body
        .routing_mode
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty());
    let from_session = session
        .meta
        .get("routing")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|raw| !raw.is_empty());
    request.routing_mode = match from_body.or(from_session) {
        None => None,
        Some(raw) => Some(
            raw.parse::<lumen_core::models::RoutingMode>()
                .map_err(|_| {
                    ApiError::bad_request(format!("未知的路由模式：{raw}（可选 fixed / auto）"))
                })?,
        ),
    };
    Ok(())
}

async fn cancel(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let canceled = state.request_cancel(&id);
    // 挂起的审批也一并按拒绝处理，否则回合会卡在等待审批上。
    state.agent.approvals.cancel_session(&id);
    Ok(Json(json!({ "ok": true, "cancelled": canceled })))
}

/// 找到本次回合生效的人设：显式传入 > 会话绑定 > 默认人设。
async fn resolve_persona(
    state: &AppState,
    explicit: Option<&str>,
    session_persona: Option<&str>,
) -> Option<lumen_core::models::Persona> {
    if let Some(id) = util::non_empty(explicit.map(str::to_string))
        .or_else(|| util::non_empty(session_persona.map(str::to_string)))
    {
        if let Ok(persona) = state.store.get_persona(&id).await {
            return Some(persona);
        }
    }
    state.store.default_persona().await.ok()
}

/// 登记取消标志 → 起后台任务 → 立即返回 SSE 响应。
async fn start_turn(
    state: Arc<AppState>,
    session_id: String,
    mut request: TurnRequest,
) -> ApiResult<Response> {
    // 与维护性恢复互斥：登记新回合前先拿读锁，恢复端点拿写锁。
    let gate = state.recovery_gate.read().await;
    if state.is_running(&session_id) {
        return Err(ApiError::conflict(
            "该会话已有正在进行的回复：先等待完成，或调用 POST /api/sessions/{id}/cancel",
        ));
    }

    let cancel = state.begin_turn(&session_id);
    drop(gate);
    request.cancel = Some(cancel);

    let (tx, rx) = mpsc::channel::<ChatEvent>(256);
    let agent = state.agent.clone();
    let task_state = state.clone();
    let task_session = session_id.clone();

    tokio::spawn(async move {
        let result = agent.run_turn(request, tx.clone()).await;
        match result {
            Ok(outcome) => {
                if outcome.canceled {
                    tracing::info!(session = %task_session, "回合已取消");
                }
            }
            Err(err) => {
                tracing::warn!(session = %task_session, error = %err, "回合失败");
                let message = err.to_string();
                let _ = tx
                    .send(ChatEvent::Error {
                        message: message.clone(),
                        code: err.code().to_string(),
                    })
                    .await;
                // 兜底终止事件：确保前端一定收到 turn_finished 而不是挂着。
                let _ = tx
                    .send(ChatEvent::TurnFinished {
                        trace_id: String::new(),
                        session_id: task_session.clone(),
                        message_id: String::new(),
                        status: "error".to_string(),
                        usage: None,
                        error: Some(message),
                        steps: 0,
                    })
                    .await;
            }
        }
        drop(tx);
        task_state.finish_turn(&task_session);
    });

    Ok(sse::response(rx))
}

/// 让 `openapi` 模块确认这两条是 SSE 端点（编译期即可，不需要运行时调用）。
#[allow(dead_code)]
fn _sse_routes() -> Vec<&'static str> {
    openapi::routes()
        .into_iter()
        .filter(|route| route.4)
        .map(|route| route.1)
        .collect()
}
