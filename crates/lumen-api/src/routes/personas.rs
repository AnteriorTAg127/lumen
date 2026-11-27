//! 人设（Persona）：系统提示词 + 采样参数 + 工具/记忆/审批策略的预设组合。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use lumen_core::ids::prefixed;
use lumen_core::models::{ApprovalMode, MemoryScope, Persona};
use lumen_core::time::now_iso;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/personas", get(list_personas).post(create_persona))
        .route(
            "/personas/{id}",
            patch(update_persona).delete(delete_persona),
        )
        .route("/personas/{id}/default", post(set_default))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonaInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub approval: Option<String>,
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default)]
    pub memory_scope: Option<String>,
    #[serde(default)]
    pub time_awareness: Option<bool>,
    #[serde(default)]
    pub auto_compact: Option<bool>,
}

fn optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// 就地应用可空输入的字段（`None` 表示“不改”）。
fn apply(persona: &mut Persona, input: PersonaInput) {
    if let Some(name) = optional_text(input.name) {
        persona.name = name;
    }
    if let Some(description) = optional_text(input.description) {
        persona.description = Some(description);
    }
    if let Some(system_prompt) = input.system_prompt {
        // 系统提示词允许显式置空（只在内存里 trim 掉尾部空白）。
        persona.system_prompt = system_prompt.trim_end().to_string();
    }
    if let Some(avatar) = optional_text(input.avatar) {
        persona.avatar = Some(avatar);
    }
    if let Some(color) = optional_text(input.color) {
        persona.color = Some(color);
    }
    if let Some(provider_id) = optional_text(input.provider_id) {
        persona.provider_id = Some(provider_id);
    }
    if let Some(model_id) = optional_text(input.model_id) {
        persona.model_id = Some(model_id);
    }
    if let Some(temperature) = input.temperature {
        persona.temperature = temperature.clamp(0.0, 2.0);
    }
    if let Some(top_p) = input.top_p {
        persona.top_p = top_p.clamp(0.0, 1.0);
    }
    if let Some(max_tokens) = input.max_tokens {
        persona.max_tokens = max_tokens.clamp(1, 200_000);
    }
    if let Some(approval) = input.approval.as_deref().filter(|v| !v.trim().is_empty()) {
        persona.approval = ApprovalMode::parse(approval);
    }
    if let Some(allowed_tools) = input.allowed_tools {
        persona.allowed_tools = allowed_tools
            .into_iter()
            .map(|tool| tool.trim().to_string())
            .filter(|tool| !tool.is_empty())
            .collect();
    }
    if let Some(scope) = input
        .memory_scope
        .as_deref()
        .filter(|v| !v.trim().is_empty())
    {
        persona.memory_scope = MemoryScope::parse(scope);
    }
    if let Some(time_awareness) = input.time_awareness {
        persona.time_awareness = time_awareness;
    }
    if let Some(auto_compact) = input.auto_compact {
        persona.auto_compact = auto_compact;
    }
}

async fn list_personas(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<Persona>>> {
    let personas = state.store.list_personas().await.api()?;
    Ok(Json(personas))
}

async fn create_persona(
    State(state): State<Arc<AppState>>,
    Json(input): Json<PersonaInput>,
) -> ApiResult<Json<Persona>> {
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let Some(name) = name else {
        return Err(ApiError::bad_request("name 不能为空"));
    };

    let now = now_iso();
    let mut persona = Persona {
        id: input.id.clone().unwrap_or_else(|| prefixed("persona")),
        name,
        description: None,
        system_prompt: String::new(),
        avatar: None,
        color: None,
        provider_id: None,
        model_id: None,
        temperature: 0.7,
        top_p: 1.0,
        max_tokens: 4096,
        approval: ApprovalMode::Ask,
        allowed_tools: Vec::new(),
        memory_scope: MemoryScope::Session,
        time_awareness: true,
        auto_compact: true,
        is_default: false,
        is_builtin: false,
        created_at: now.clone(),
        updated_at: now,
    };
    apply(&mut persona, input);
    persona.updated_at = now_iso();

    let saved = state.store.upsert_persona(persona).await.api()?;
    Ok(Json(saved))
}

async fn update_persona(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<PersonaInput>,
) -> ApiResult<Json<Persona>> {
    let mut persona = state.store.get_persona(&id).await.api()?;
    apply(&mut persona, input);
    persona.updated_at = now_iso();
    let saved = state.store.upsert_persona(persona).await.api()?;
    Ok(Json(saved))
}

async fn delete_persona(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.delete_persona(&id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

async fn set_default(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    // 先确认人设存在，否则默认人设指向空气，新建会话会拿不到人设。
    state.store.get_persona(&id).await.api()?;
    state.store.set_default_persona(&id).await.api()?;
    Ok(Json(json!({ "ok": true, "defaultPersonaId": id })))
}
