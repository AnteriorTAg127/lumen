//! 只读尝试账本。
use crate::{cost_limit, path, query, ApiResult, AppState};
use axum::{
    extract::{
        rejection::{PathRejection, QueryRejection},
        Path, Query, State,
    },
    routing::get,
    Json, Router,
};
use lumen_core::models::LlmAttempt;
use lumen_store::AttemptFilter;
use serde::Deserialize;
use std::sync::Arc;

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/attempts", get(list))
        .route("/attempts/{id}", get(detail))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerQuery {
    turn_id: Option<String>,
    session_id: Option<String>,
    limit: Option<i64>,
}

async fn list(
    State(s): State<Arc<AppState>>,
    args: Result<Query<LedgerQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<LlmAttempt>>> {
    let args = query(args)?;
    Ok(Json(
        s.store
            .list_attempts(AttemptFilter {
                turn_id: args.turn_id,
                session_id: args.session_id,
                limit: cost_limit(args.limit),
            })
            .await?,
    ))
}

async fn detail(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<LlmAttempt>> {
    Ok(Json(s.store.get_attempt(&path(id)?).await?))
}
