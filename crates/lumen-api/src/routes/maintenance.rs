//! 固定保留策略的清理及空闲时的恢复。
use crate::{ApiError, ApiResult, AppState};
use axum::{extract::State, routing::post, Json, Router};
use chrono::Utc;
use serde::Serialize;
use std::sync::Arc;

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/maintenance/purge", post(purge))
        .route("/maintenance/recover", post(recover))
}

#[derive(Serialize)]
struct Counts {
    traces: usize,
    inflight: usize,
    health: usize,
}

async fn purge(State(s): State<Arc<AppState>>) -> ApiResult<Json<Counts>> {
    let traces = s.store.purge_traces(Utc::now()).await?;
    Ok(Json(Counts {
        traces,
        inflight: 0,
        health: 0,
    }))
}

async fn recover(State(s): State<Arc<AppState>>) -> ApiResult<Json<Counts>> {
    let _gate = s.recovery_gate.write().await;
    if s.has_active_turns() {
        return Err(ApiError::conflict(
            "存在进行中的对话，请等待结束再恢复账本与 Trace",
        ));
    }
    let now = Utc::now();
    let inflight = s.store.recover_inflight(now).await?;
    let health = s
        .store
        .recover_provider_health(now.timestamp_millis())
        .await?;
    let traces = s.store.recover_orphaned_traces().await?;
    Ok(Json(Counts {
        traces,
        inflight,
        health,
    }))
}
