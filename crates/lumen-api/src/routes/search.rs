//! 全局搜索：跨会话消息命中。

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::MessageHit;
use serde::Deserialize;

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/search", get(search))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

async fn search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Vec<MessageHit>>> {
    let q = query
        .q
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .ok_or_else(|| ApiError::bad_request("q 不能为空"))?;
    let limit = util::clamp_limit(query.limit, 30, 200);
    let hits = state.store.search_messages(&q, limit).await.api()?;
    Ok(Json(hits))
}
