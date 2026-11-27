//! 上下文管理：状态、压缩、解压、检索、上下文块列表、系统提示词预览。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_core::models::ContextBlock;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/sessions/{id}/context", get(context_status))
        .route("/sessions/{id}/compact", post(compact))
        .route("/sessions/{id}/context/decompress", post(decompress))
        .route("/sessions/{id}/context/search", get(search_context))
        .route("/sessions/{id}/blocks", get(list_blocks))
        .route("/blocks/{block_id}", get(get_block))
        .route("/sessions/{id}/system-prompt", get(system_prompt))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactBody {
    #[serde(default)]
    pub focus: Option<String>,
    #[serde(default)]
    pub keep_recent: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecompressBody {
    #[serde(default)]
    pub block_ref: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlocksQuery {
    #[serde(default)]
    pub active_only: Option<bool>,
}

async fn context_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.get_session(&id).await.api()?;
    let status = state.agent.context_status(&id).await.api()?;
    Ok(Json(status))
}

async fn compact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<CompactBody>>,
) -> ApiResult<Json<Value>> {
    let body = body.map(|Json(body)| body).unwrap_or_default();
    state.store.get_session(&id).await.api()?;
    let focus = util::non_empty(body.focus);
    let result = state
        .agent
        .compact(&id, focus, body.keep_recent)
        .await
        .api()?;
    Ok(Json(result))
}

async fn decompress(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<DecompressBody>,
) -> ApiResult<Json<Value>> {
    let block_ref = util::required(body.block_ref.as_deref(), "blockRef")?;
    state.store.get_session(&id).await.api()?;
    let result = state.agent.decompress(&id, &block_ref).await.api()?;
    Ok(Json(result))
}

async fn search_context(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let q = query
        .q
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .ok_or_else(|| ApiError::bad_request("q 不能为空"))?;
    state.store.get_session(&id).await.api()?;
    let limit = util::clamp_limit(query.limit, 20, 200);
    let result = state.agent.search_context(&id, &q, limit).await.api()?;
    Ok(Json(result))
}

async fn list_blocks(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<BlocksQuery>,
) -> ApiResult<Json<Vec<ContextBlock>>> {
    state.store.get_session(&id).await.api()?;
    let blocks = state
        .store
        .list_blocks(&id, query.active_only.unwrap_or(false))
        .await
        .api()?;
    Ok(Json(blocks))
}

async fn get_block(
    State(state): State<Arc<AppState>>,
    Path(block_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let block = state.store.get_block(&block_id).await.api()?;
    let messages = state.store.block_messages(&block).await.api()?;
    Ok(Json(json!({
        "block": block,
        "messages": messages
    })))
}

async fn system_prompt(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.get_session(&id).await.api()?;
    let prompt = state.agent.build_system_prompt(&id).await.api()?;
    Ok(Json(json!({ "prompt": prompt })))
}
