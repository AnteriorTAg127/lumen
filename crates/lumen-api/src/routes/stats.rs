//! 统计：单会话用量与会话总览。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::SessionStats;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiResult, IntoApi};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/stats", get(overview))
        .route("/sessions/{id}/stats", get(session_stats))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsQuery {
    #[serde(default)]
    pub days: Option<i64>,
}

fn days(value: Option<i64>) -> i64 {
    value.unwrap_or(7).clamp(1, 365)
}

async fn session_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<StatsQuery>,
) -> ApiResult<Json<SessionStats>> {
    let session = state.store.get_session(&id).await.api()?;
    let window = util::context_window(&state, &session).await;
    let tokens = util::context_tokens(&state.store, &id).await;
    let stats = state
        .store
        .session_stats(&id, tokens, window, days(query.days))
        .await
        .api()?;
    Ok(Json(stats))
}

async fn overview(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatsQuery>,
) -> ApiResult<Json<Value>> {
    let overview = state.store.usage_overview(days(query.days)).await.api()?;
    let lifetime = state.store.usage_lifetime().await.api()?;
    let window_days = days(query.days);
    Ok(Json(json!({
        "days": window_days,
        "requests": overview.requests,
        "promptTokens": overview.prompt_tokens,
        "cachedTokens": overview.cached_tokens,
        "cacheWriteTokens": overview.cache_write_tokens,
        "completionTokens": overview.completion_tokens,
        "costUsd": overview.cost_usd,
        "cacheHitRate": overview.cache_hit_rate,
        "avgTokensPerSec": overview.avg_tokens_per_sec,
        "timeline": overview.timeline,
        "byModel": overview.by_model,
        "lifetime": {
            "requests": lifetime.requests,
            "promptTokens": lifetime.prompt_tokens,
            "cachedTokens": lifetime.cached_tokens,
            "cacheWriteTokens": lifetime.cache_write_tokens,
            "completionTokens": lifetime.completion_tokens,
            "costUsd": lifetime.cost_usd,
            "cacheHitRate": lifetime.cache_hit_rate,
            "avgTokensPerSec": lifetime.avg_tokens_per_sec,
        },
    })))
}
