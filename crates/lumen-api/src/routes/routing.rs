//! 路由规则的管理与只读匹配预览。
use std::sync::Arc;

use axum::{
    extract::{
        rejection::{JsonRejection, PathRejection, QueryRejection},
        Path, Query, State,
    },
    routing::{get, post},
    Json, Router,
};
use lumen_core::{
    models::{ModelRef, NewRoutingRule, PhaseStrategy, RoutingRule, RoutingStrategy},
    Error,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{body, nullable, path, query, util, ApiError, ApiResult, AppState, CostPage};

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/routing-rules", get(list).post(create))
        .route("/routing-rules/resolve", post(resolve))
        .route(
            "/routing-rules/{id}",
            get(detail).patch(update).delete(remove),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RulePatch {
    name: Option<String>,
    enabled: Option<bool>,
    priority: Option<i64>,
    #[serde(default, deserialize_with = "nullable")]
    session_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    persona_id: Option<Option<String>>,
    task_tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "nullable")]
    min_input_tokens: Option<Option<i64>>,
    #[serde(default, deserialize_with = "nullable")]
    max_input_tokens: Option<Option<i64>>,
    #[serde(default, deserialize_with = "nullable")]
    max_attempt_microusd: Option<Option<i64>>,
    strategy: Option<RoutingStrategy>,
}

async fn list(
    State(s): State<Arc<AppState>>,
    args: Result<Query<CostPage>, QueryRejection>,
) -> ApiResult<Json<Vec<RoutingRule>>> {
    Ok(Json(
        query(args)?.apply(s.store.list_routing_rules().await?),
    ))
}

async fn create(
    State(s): State<Arc<AppState>>,
    payload: Result<Json<NewRoutingRule>, JsonRejection>,
) -> ApiResult<Json<RoutingRule>> {
    Ok(Json(s.store.create_routing_rule(body(payload)?).await?))
}

async fn rule(s: &AppState, id: &str) -> ApiResult<RoutingRule> {
    s.store.get_routing_rule(id).await.map_err(|e| match e {
        Error::NotFound(_) => ApiError::not_found(format!("未知的路由规则：{id}")),
        e => e.into(),
    })
}

async fn detail(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<RoutingRule>> {
    Ok(Json(rule(&s, &path(id)?).await?))
}

async fn update(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    payload: Result<Json<RulePatch>, JsonRejection>,
) -> ApiResult<Json<RoutingRule>> {
    let patch = body(payload)?;
    let mut current = rule(&s, &path(id)?).await?;
    macro_rules! apply { ($($field:ident),+ $(,)?) => { $(if let Some(value) = patch.$field { current.$field = value; })+ }; }
    apply!(
        name,
        enabled,
        priority,
        session_id,
        persona_id,
        task_tags,
        min_input_tokens,
        max_input_tokens,
        max_attempt_microusd,
        strategy
    );
    Ok(Json(s.store.update_routing_rule(current).await?))
}

async fn remove(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let id = path(id)?;
    if !s.store.delete_routing_rule(&id).await? {
        return Err(ApiError::not_found(format!("未知的路由规则：{id}")));
    }
    Ok(Json(json!({"ok": true, "deleted": id})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveBody {
    session_id: Option<String>,
    persona_id: Option<String>,
    #[serde(default)]
    task_tags: Vec<String>,
    input_tokens: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Resolution {
    rule: Option<RoutingRule>,
    candidates: Vec<ModelRef>,
    tool_loop: Option<Vec<ModelRef>>,
    final_answer: Option<Vec<ModelRef>>,
}

fn chain(primary: &ModelRef, fallbacks: &[ModelRef]) -> Vec<ModelRef> {
    let mut out = Vec::new();
    for target in std::iter::once(primary).chain(fallbacks) {
        if !out.contains(target) {
            out.push(target.clone());
        }
    }
    out
}

async fn resolve(
    State(s): State<Arc<AppState>>,
    payload: Result<Json<ResolveBody>, JsonRejection>,
) -> ApiResult<Json<Resolution>> {
    let mut args = body(payload)?;
    let tokens = args.input_tokens.unwrap_or(0);
    if tokens < 0
        || args.task_tags.len() > 8
        || args.task_tags.iter().any(|tag| {
            tag.is_empty()
                || tag.len() > 32
                || !tag.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
        })
    {
        return Err(ApiError::bad_request(
            "输入 token 须非负；标签最多 8 个，每项须匹配 [a-z0-9_-]{1,32}",
        ));
    }
    args.task_tags.sort_unstable();
    args.task_tags.dedup();
    let session = match args.session_id {
        Some(id) => Some(
            s.store
                .get_session(&util::required(Some(&id), "sessionId")?)
                .await?,
        ),
        None => None,
    };
    let persona_id = args
        .persona_id
        .as_deref()
        .or_else(|| session.as_ref().and_then(|v| v.persona_id.as_deref()));
    let persona = match persona_id {
        Some(id) => Some(
            s.store
                .get_persona(&util::required(Some(id), "personaId")?)
                .await?,
        ),
        None => None,
    };
    let selected = s
        .store
        .list_routing_rules()
        .await?
        .into_iter()
        .find(|rule| {
            rule.enabled
                && rule
                    .session_id
                    .as_ref()
                    .is_none_or(|id| session.as_ref().is_some_and(|v| &v.id == id))
                && rule
                    .persona_id
                    .as_ref()
                    .is_none_or(|id| persona.as_ref().is_some_and(|v| &v.id == id))
                && rule
                    .task_tags
                    .iter()
                    .all(|tag| args.task_tags.contains(tag))
                && rule.min_input_tokens.is_none_or(|min| tokens >= min)
                && rule.max_input_tokens.is_none_or(|max| tokens <= max)
        });
    if let Some(rule) = selected {
        let strategy = &rule.strategy;
        let phase = |p: &PhaseStrategy| chain(&p.primary, &p.fallbacks);
        return Ok(Json(Resolution {
            candidates: chain(&strategy.primary, &strategy.fallbacks),
            tool_loop: strategy.tool_loop.as_ref().map(phase),
            final_answer: strategy.final_answer.as_ref().map(phase),
            rule: Some(rule),
        }));
    }
    let settings = s.store.app_settings().await?;
    let providers = s.store.list_providers().await?;
    let candidates = [
        session.as_ref().map(|v| (&v.provider_id, &v.model_id)),
        persona.as_ref().map(|v| (&v.provider_id, &v.model_id)),
        Some((&settings.default_provider_id, &settings.default_model_id)),
    ]
    .into_iter()
    .flatten()
    .find_map(|(provider, model)| {
        let provider = providers
            .iter()
            .find(|v| Some(&v.id) == provider.as_ref() && v.enabled)?;
        let model = match model {
            Some(id) => provider.model(id)?,
            None => provider.default_model()?,
        };
        Some(ModelRef {
            provider_id: provider.id.clone(),
            model_id: model.id.clone(),
        })
    })
    .into_iter()
    .collect();
    Ok(Json(Resolution {
        rule: None,
        candidates,
        tool_loop: None,
        final_answer: None,
    }))
}
