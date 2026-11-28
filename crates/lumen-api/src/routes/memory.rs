//! 长期记忆：列表、写入、修改、删除、检索。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::{get, patch};
use axum::{Json, Router};
use lumen_core::ids::prefixed;
use lumen_core::models::{MemoryEntry, MemoryHit};
use lumen_core::time::now_iso;
use lumen_store::MemoryFilter;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/memory", get(list_memory).post(create_memory))
        .route("/memory/search", get(search_memory))
        .route("/memory/{id}", patch(update_memory).delete(delete_memory))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryQuery {
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scope_ref: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySearchQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    /// 限定某个会话（会话记忆 + 全局记忆）。
    #[serde(default)]
    pub session_id: Option<String>,
    /// 是否包含 global 记忆，默认 true。
    #[serde(default)]
    pub include_global: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scope_ref: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub importance: Option<f64>,
    #[serde(default)]
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub source_message_id: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

async fn list_memory(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MemoryQuery>,
) -> ApiResult<Json<Vec<MemoryEntry>>> {
    let filter = MemoryFilter {
        scope: util::non_empty(query.scope),
        scope_ref: util::non_empty(query.scope_ref),
        kind: util::non_empty(query.kind),
        query: util::non_empty(query.query),
        limit: util::clamp_limit(query.limit, 200, 500),
        offset: query.offset.unwrap_or(0).max(0),
    };
    let entries = state.store.list_memory(filter).await.api()?;
    Ok(Json(entries))
}

async fn search_memory(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MemorySearchQuery>,
) -> ApiResult<Json<Vec<MemoryHit>>> {
    let q = query
        .q
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .ok_or_else(|| ApiError::bad_request("q 不能为空"))?;
    let limit = util::clamp_limit(query.limit, 20, 200);
    let hits = state
        .store
        .search_memory(
            &q,
            query.session_id.as_deref(),
            query.include_global.unwrap_or(true),
            limit,
        )
        .await
        .api()?;
    Ok(Json(hits))
}

async fn create_memory(
    State(state): State<Arc<AppState>>,
    Json(input): Json<MemoryInput>,
) -> ApiResult<Json<MemoryEntry>> {
    let content = util::required(input.content.as_deref(), "content")?;
    let now = now_iso();
    let scope = input
        .scope
        .map(|scope| scope.trim().to_lowercase())
        .filter(|scope| !scope.is_empty())
        .unwrap_or_else(|| "global".to_string());
    let entry = MemoryEntry {
        id: input.id.unwrap_or_else(|| prefixed("mem")),
        scope,
        scope_ref: util::non_empty(input.scope_ref),
        kind: util::non_empty(input.kind).unwrap_or_else(|| "fact".to_string()),
        content,
        tags: input
            .tags
            .unwrap_or_default()
            .into_iter()
            .map(|tag| tag.trim().to_string())
            .filter(|tag| !tag.is_empty())
            .collect(),
        importance: input.importance.unwrap_or(0.5).clamp(0.0, 1.0),
        source_session_id: util::non_empty(input.source_session_id),
        source_message_id: util::non_empty(input.source_message_id),
        hit_count: 0,
        last_hit_at: None,
        created_at: now.clone(),
        updated_at: now,
        expires_at: util::non_empty(input.expires_at),
    };
    // 走合并写入：同一事实（近义改写）落成一条，避免列表里出现多条近似记忆。
    let saved = state
        .store
        .upsert_memory_by_content(entry)
        .await
        .api()?;
    Ok(Json(saved))
}

async fn update_memory(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<MemoryInput>,
) -> ApiResult<Json<MemoryEntry>> {
    let mut entry = state.store.get_memory(&id).await.api()?;

    if let Some(content) = input.content {
        let content = content.trim().to_string();
        if content.is_empty() {
            return Err(ApiError::bad_request("content 不能为空"));
        }
        entry.content = content;
    }
    if let Some(scope) = input
        .scope
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
    {
        entry.scope = scope;
    }
    if let Some(scope_ref) = input.scope_ref {
        entry.scope_ref = util::non_empty(Some(scope_ref));
    }
    if let Some(kind) = util::non_empty(input.kind) {
        entry.kind = kind;
    }
    if let Some(tags) = input.tags {
        entry.tags = tags
            .into_iter()
            .map(|tag| tag.trim().to_string())
            .filter(|tag| !tag.is_empty())
            .collect();
    }
    if let Some(importance) = input.importance {
        entry.importance = importance.clamp(0.0, 1.0);
    }
    if let Some(expires_at) = input.expires_at {
        entry.expires_at = util::non_empty(Some(expires_at));
    }
    entry.updated_at = now_iso();

    let saved = state.store.update_memory(entry).await.api()?;
    Ok(Json(saved))
}

async fn delete_memory(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.delete_memory(&id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}
