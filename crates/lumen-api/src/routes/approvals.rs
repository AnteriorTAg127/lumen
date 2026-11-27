//! 审批：查询挂起的审批请求、提交决定。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_core::models::ApprovalRequest;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/approvals", get(list_approvals))
        .route("/approvals/{id}", post(resolve_approval))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionBody {
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

async fn list_approvals(State(state): State<Arc<AppState>>) -> Json<Vec<ApprovalRequest>> {
    let pending = state.agent.approvals.pending();
    Json(pending.into_iter().map(|item| item.request).collect())
}

async fn resolve_approval(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<DecisionBody>,
) -> ApiResult<Json<Value>> {
    let raw = util::required(body.decision.as_deref(), "decision")?;
    let decision = util::parse_decision(&raw)?;
    let resolved = state.agent.approvals.resolve(&id, decision);
    if !resolved {
        return Err(ApiError::not_found(format!(
            "审批 {id} 不存在或已处理（可能是等待超时自动拒绝）"
        )));
    }

    if decision == lumen_core::models::ApprovalDecision::AlwaysAllow {
        tracing::info!(approval = %id, "用户选择始终允许该工具");
    }

    Ok(Json(json!({
        "ok": true,
        "resolved": resolved,
        "id": id,
        "decision": decision,
        "note": util::non_empty(body.note)
    })))
}
