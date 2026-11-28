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
pub fn meta_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/meta", get(meta))
        .route("/diagnostics", get(diagnostics))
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

/// 一次拿到"实例是否健康"需要的全部数字：表规模、悬挂任务、文件体积、外部集成状态。
async fn diagnostics(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let counters = state.store.diagnostics_counters().await?;
    let db = state.config.db_path();
    let file_size =
        |path: &std::path::Path| -> u64 { std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) };
    let wal = std::path::PathBuf::from(format!("{}-wal", db.display()));
    let shm = std::path::PathBuf::from(format!("{}-shm", db.display()));
    let dir_bytes = dir_size(&state.config.data_dir);
    let plugins = plugins_bridge::list(&state.plugins)
        .await
        .unwrap_or_default();
    let enabled_plugins = plugins.iter().filter(|p| p.enabled).count();
    let servers = state.mcp.statuses();
    let connected = servers
        .iter()
        .filter(|s| matches!(s.status, lumen_mcp::Status::Connected))
        .count();
    let pending_approvals = state.agent.approvals.pending().len();
    let registry_tools = state.agent.registry.len();
    let rss = resident_bytes();

    Ok(Json(json!({
        "version": VERSION,
        "uptimeSecs": state.uptime_secs(),
        "schemaVersion": counters.schema_version,
        "counts": counters,
        "storage": {
            "dataDir": state.config.data_dir,
            "dbBytes": file_size(&db),
            "walBytes": file_size(&wal),
            "shmBytes": file_size(&shm),
            "dataDirBytes": dir_bytes,
        },
        "integrations": {
            "tools": registry_tools,
            "plugins": plugins.len(),
            "pluginsEnabled": enabled_plugins,
            "mcpServers": servers.len(),
            "mcpConnected": connected,
            "pendingApprovals": pending_approvals,
        },
        "process": {
            "residentBytes": rss,
            "threads": thread_count(),
        }
    })))
}

fn dir_size(root: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let rss_pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(rss_pages * 4096)
}

#[cfg(not(target_os = "linux"))]
fn resident_bytes() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn thread_count() -> Option<usize> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .and_then(|value| value.trim().parse().ok())
}

#[cfg(not(target_os = "linux"))]
fn thread_count() -> Option<usize> {
    None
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
