//! 路由层共用的小工具：工作区解析、上下文窗口、审批模式归一化。

use std::path::PathBuf;

use lumen_core::config::{resolve_workspace_path, AppConfig};
use lumen_core::models::{ApprovalDecision, ApprovalMode, ModelSpec, Persona, Session};
use lumen_store::Store;

use crate::error::ApiError;
use crate::state::AppState;

/// 分页参数归一化（`None` → 默认值，越界裁剪）。
pub fn clamp_limit(value: Option<i64>, default: i64, max: i64) -> i64 {
    value.unwrap_or(default).clamp(1, max)
}

/// 去空白；空串当没填。
pub fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 必填字符串字段。
pub fn required(value: Option<&str>, field: &str) -> Result<String, ApiError> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => Ok(v.to_string()),
        None => Err(ApiError::bad_request(format!("缺少必填字段：{field}"))),
    }
}

/// 把请求里的 `workspaceDir` 解析成绝对路径（相对路径相对工作区根，且不得越界）。
pub fn resolve_workspace(config: &AppConfig, raw: Option<&str>) -> lumen_core::Result<PathBuf> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => resolve_workspace_path(&config.workspace_root, value),
        None => Ok(config.workspace_root.clone()),
    }
}

/// 会话实际生效的工作区目录（未设置或已失效时回落到全局工作区根）。
pub fn session_workspace(config: &AppConfig, session: &Session) -> PathBuf {
    session
        .workspace_dir
        .as_deref()
        .and_then(|raw| resolve_workspace_path(&config.workspace_root, raw).ok())
        .unwrap_or_else(|| config.workspace_root.clone())
}

async fn window_of(
    store: &Store,
    provider_id: Option<&str>,
    model_id: Option<&str>,
) -> Option<u32> {
    let provider_id = provider_id?;
    let provider = store.get_provider(provider_id).await.ok()?;
    let spec = match model_id {
        Some(model_id) => provider.model(model_id).cloned(),
        None => provider.default_model().cloned(),
    }
    .or_else(|| provider.default_model().cloned())?;
    Some(spec.context_window)
}

/// 会话的上下文窗口大小：会话模型 → 设置里的默认模型 → 模型默认值。
pub async fn context_window(state: &AppState, session: &Session) -> u32 {
    if let Some(window) = window_of(
        &state.store,
        session.provider_id.as_deref(),
        session.model_id.as_deref(),
    )
    .await
    {
        return window;
    }
    if let Ok(settings) = state.store.app_settings().await {
        if let Some(window) = window_of(
            &state.store,
            settings.default_provider_id.as_deref(),
            settings.default_model_id.as_deref(),
        )
        .await
        {
            return window;
        }
    }
    ModelSpec::default().context_window
}

/// 当前上下文占用的 token 数（可见消息 + 折叠块摘要）。
pub async fn context_tokens(store: &Store, session_id: &str) -> u64 {
    let visible = store.visible_token_total(session_id).await.unwrap_or(0);
    let blocks = store.blocks_token_total(session_id).await.unwrap_or(0);
    visible + blocks
}

/// 本轮真正生效的审批模式：请求体优先，其次人设，最后 `auto`。
pub fn effective_approval(
    mode: Option<&str>,
    persona: Option<&Persona>,
) -> Result<ApprovalMode, ApiError> {
    if let Some(raw) = mode.map(str::trim).filter(|v| !v.is_empty()) {
        return ApprovalMode::parse_checked(raw).ok_or_else(|| {
            ApiError::bad_request(format!(
                "未知的审批模式：{raw}（可选 auto / ask / read_only）"
            ))
        });
    }
    Ok(persona.map(|p| p.approval).unwrap_or_default())
}

/// 审批决定解析（兼容 camelCase 写法）。
pub fn parse_decision(raw: &str) -> Result<ApprovalDecision, ApiError> {
    match raw.trim() {
        "approve" | "allow" => Ok(ApprovalDecision::Approve),
        "deny" | "reject" => Ok(ApprovalDecision::Deny),
        "always_allow" | "alwaysAllow" | "always" => Ok(ApprovalDecision::AlwaysAllow),
        other => Err(ApiError::bad_request(format!(
            "未知的审批决定：{other}（可选 approve / deny / always_allow）"
        ))),
    }
}

/// 校验消息属于该会话。
pub fn ensure_same_session(
    session_id: &str,
    message: &lumen_core::models::Message,
) -> Result<(), ApiError> {
    if message.session_id != session_id {
        return Err(ApiError::bad_request(format!(
            "消息 {} 不属于会话 {session_id}",
            message.id
        )));
    }
    Ok(())
}
