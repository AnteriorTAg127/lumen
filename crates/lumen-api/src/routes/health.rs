//! 元信息：健康检查、服务概览、OpenAPI 路由表。

use std::sync::Arc;

use axum::extract::{
    rejection::{PathRejection, QueryRejection},
    Path, Query, State,
};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_core::models::ProviderHealth;
use serde_json::{json, Value};

use crate::plugins_bridge;
use crate::{path, query, ApiResult, AppState, CostPage, VERSION};

/// 公开路由（不需要令牌）。
pub fn public_router() -> Router<Arc<AppState>> {
    Router::new().route("/health", get(health))
}

/// 需要令牌的元信息路由。
///
/// `/diagnostics` 不在这里：诊断包由 [`crate::routes::diagnostics`] 提供（同一路径只能有
/// 一个 `GET` 处理器，axum 合并重复路由会直接 panic）。
pub fn meta_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/meta", get(meta))
        .route("/openapi.json", get(openapi))
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "name": "lumen",
        "version": VERSION,
        "uptimeSecs": state.uptime_secs(),
    }))
}

async fn meta(State(state): State<Arc<AppState>>) -> Json<Value> {
    let sessions = state.store.session_count().await.unwrap_or(0);
    let memories = state.store.count_memory().await.unwrap_or(0);
    let providers = state
        .store
        .list_providers()
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let plugins = plugins_bridge::list(&state.plugins)
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let tool_count = state.agent.registry.len();

    Json(json!({
        "name": "lumen",
        "version": VERSION,
        "features": {
            "wasmPlugins": true,
            "contextManagement": true
        },
        "counts": {
            "sessions": sessions,
            "memories": memories,
            "plugins": plugins,
            "providers": providers
        },
        "toolCount": tool_count
    }))
}

async fn openapi() -> Json<Value> {
    Json(crate::openapi::document())
}

pub(crate) fn provider_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/provider-health", get(list))
        .route("/provider-health/{providerId}/recover", post(recover))
}

async fn list(
    State(s): State<Arc<AppState>>,
    args: Result<Query<CostPage>, QueryRejection>,
) -> ApiResult<Json<Vec<ProviderHealth>>> {
    Ok(Json(
        query(args)?.apply(s.store.list_provider_health().await?),
    ))
}

async fn recover(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<ProviderHealth>> {
    Ok(Json(
        s.store
            .recover_provider(&path(id)?, chrono::Utc::now().timestamp_millis())
            .await?,
    ))
}
