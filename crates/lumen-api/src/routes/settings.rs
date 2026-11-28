//! 应用设置：读取 / 局部更新。
//!
//! PATCH 采用「深合并」语义：只传要改的字段，其余保持不变。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::AppSettings;
use serde_json::Value;

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/settings", get(get_settings).patch(patch_settings))
}

async fn get_settings(State(state): State<Arc<AppState>>) -> ApiResult<Json<AppSettings>> {
    let settings = state.store.app_settings().await.api()?;
    Ok(Json(settings))
}

async fn patch_settings(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<Value>,
) -> ApiResult<Json<AppSettings>> {
    let patch = patch
        .as_object()
        .ok_or_else(|| ApiError::bad_request("settings 需要一个 JSON 对象"))?
        .clone();

    let current = state.store.app_settings().await.api()?;
    let mut merged = serde_json::to_value(&current).map_err(ApiError::from)?;
    merge(&mut merged, Value::Object(patch));

    let next: AppSettings = serde_json::from_value(merged)
        .map_err(|err| ApiError::bad_request(format!("设置字段不合法：{err}")))?;

    if let Some(root) = next.workspace_root.as_deref() {
        if !root.trim().is_empty() {
            lumen_core::config::resolve_workspace_path(&state.config.workspace_root, root)
                .map_err(|err| ApiError::bad_request(format!("workspaceRoot 不合法：{err}")))?;
        }
    }

    if let Some(raw) = next.network.proxy.as_deref() {
        lumen_llm::net::validate_proxy(raw).map_err(ApiError::bad_request)?;
    }

    state.store.save_app_settings(next.clone()).await.api()?;
    // 代理是全局出网设置，存完立刻生效（不必重启服务）。
    lumen_llm::net::configure(&next.network);
    Ok(Json(next))
}

fn merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                match target.get_mut(&key) {
                    Some(slot) => merge(slot, value),
                    None => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, patch) => *target = patch,
    }
}
