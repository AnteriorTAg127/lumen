//! 里程碑 F2：会话同步（导出 / 导入 / 冲突裁决）。

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use lumen_agent::sync::{ImportOptions, ImportResult, PluginStateImport, SyncExport, SYNC_SCHEMA};
use lumen_core::models::devices::{SyncBundle, SyncConflict};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 请求体上限：同步包本身 64 MiB，base64 后约 85 MiB，再留点余量。
const MAX_IMPORT_BODY: usize = 96 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/sync/export", post(export))
        .route("/sync/import", post(import))
        .route("/sync/bundles", get(list_bundles))
        .route("/sync/bundles/{id}/download", get(download))
        .route("/sync/conflicts", get(list_conflicts))
        // 静态路径必须排在 `{id}` 之前，否则会被当成冲突 id。
        .route("/sync/conflicts/stats", get(conflict_stats))
        .route("/sync/conflicts/prune", post(prune_conflicts))
        .route("/sync/conflicts/{id}/resolve", post(resolve_conflict))
        .route("/sync/conflicts/{id}/apply", post(apply_conflict))
        .route("/sync/push", post(push))
        .route("/sync/plugin-state/export", post(plugin_export))
        .route("/sync/plugin-state/import", post(plugin_import))
        .route("/sync/plugin-state/push", post(plugin_push))
        .route("/sync/info", get(info))
        .layer(DefaultBodyLimit::max(MAX_IMPORT_BODY))
}

async fn info(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let secret = state.sync.secret()?;
    let source = state.sync.source().await?;
    let devices = state.store.list_devices(false).await?;
    let pending = state.store.list_sync_conflicts(None, true).await?.len();
    Ok(Json(json!({
        "schema": SYNC_SCHEMA,
        "device": source,
        "secretFingerprint": lumen_agent::sync::secret_fingerprint(&secret),
        "peers": devices.iter().filter(|d| d.role != lumen_core::models::devices::DeviceRole::SelfDevice).count(),
        "pendingConflicts": pending,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportBody {
    session_id: String,
    /// 给定时用该已配对设备的共享密钥封装（对方可解）。
    #[serde(default)]
    peer_id: Option<String>,
}

async fn export(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ExportBody>,
) -> ApiResult<Json<SyncExport>> {
    let result = state
        .sync
        .export(&body.session_id, body.peer_id.as_deref())
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportBody {
    /// 同步包文件的 base64（前端用 `FileReader.readAsDataURL` 后去掉前缀即可）。
    bundle_base64: String,
    #[serde(default)]
    merge_into: Option<String>,
    #[serde(default)]
    title_suffix: Option<String>,
}

async fn import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImportBody>,
) -> ApiResult<Json<ImportResult>> {
    let raw = body.bundle_base64.trim();
    let raw = raw
        .split_once("base64,")
        .map(|(_, tail)| tail)
        .unwrap_or(raw);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.as_bytes())
        .map_err(|err| ApiError::bad_request(format!("同步包不是合法的 base64：{err}")))?;
    let result = state
        .sync
        .import(
            &bytes,
            ImportOptions {
                merge_into: body.merge_into,
                title_suffix: body.title_suffix,
            },
        )
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushBody {
    bundle_id: String,
    device_id: String,
}

async fn push(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PushBody>,
) -> ApiResult<Json<Value>> {
    let result = state.sync.push(&body.bundle_id, &body.device_id).await?;
    Ok(Json(json!({ "ok": true, "remote": result })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BundleQuery {
    session_id: Option<String>,
    limit: Option<i64>,
}

async fn list_bundles(
    State(state): State<Arc<AppState>>,
    Query(query): Query<BundleQuery>,
) -> ApiResult<Json<Vec<SyncBundle>>> {
    let bundles = state
        .store
        .list_sync_bundles(query.session_id.as_deref(), query.limit.unwrap_or(50))
        .await?;
    Ok(Json(bundles))
}

async fn download(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let path = state.sync.bundle_path(&id)?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|err| ApiError::internal(format!("读取同步包失败：{err}")))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CONTENT_DISPOSITION,
                Box::leak(format!("attachment; filename=\"{id}.lumen\"").into_boxed_str())
                    as &'static str,
            ),
        ],
        Body::from(bytes),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConflictQuery {
    session_id: Option<String>,
    pending_only: Option<bool>,
}

async fn list_conflicts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ConflictQuery>,
) -> ApiResult<Json<Vec<SyncConflict>>> {
    let items = state
        .store
        .list_sync_conflicts(
            query.session_id.as_deref(),
            query.pending_only.unwrap_or(true),
        )
        .await?;
    Ok(Json(items))
}

async fn conflict_stats(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let (pending, resolved) = state.store.sync_conflict_stats().await?;
    Ok(Json(json!({ "pending": pending, "resolved": resolved })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PruneBody {
    /// 删除多少天之前的已裁决冲突；`0` 表示只清最近 1 小时之前的。
    older_than_days: i64,
    /// 只报告会删多少，不动数据。
    #[serde(default)]
    dry_run: bool,
}

async fn prune_conflicts(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PruneBody>,
) -> ApiResult<Json<Value>> {
    let removed = if body.dry_run {
        state
            .store
            .count_prunable_sync_conflicts(body.older_than_days)
            .await?
    } else {
        state
            .store
            .prune_sync_conflicts(body.older_than_days, true)
            .await?
    };
    let (pending, resolved) = state.store.sync_conflict_stats().await?;
    Ok(Json(json!({
        "removed": removed,
        "pending": pending,
        "resolved": resolved,
        "olderThanDays": body.older_than_days,
        "dryRun": body.dry_run,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveBody {
    /// local / remote / merged / dismissed
    resolution: String,
}

async fn resolve_conflict(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ResolveBody>,
) -> ApiResult<Json<SyncConflict>> {
    let conflict = state
        .store
        .resolve_sync_conflict(&id, &body.resolution)
        .await?;
    Ok(Json(conflict))
}

/// 插件状态冲突的裁决：改冲突状态，`remote` 时同时把配置写回本机。
///
/// 与 `/resolve` 的区别：`/resolve` 只标记状态（任何实体都能用），这条只服务
/// `entity = "plugin"` 的冲突，会真的落盘，因此单独开一条而不是改旧语义。
async fn apply_conflict(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ResolveBody>,
) -> ApiResult<Json<Value>> {
    let result = state
        .sync
        .resolve_plugin_conflict(&state.plugins, &id, &body.resolution)
        .await?;
    Ok(Json(result))
}

// ---------------------------------------------------------------------------
// 插件状态：同一条加密通道，`kind = "plugin-state"`
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginExportBody {
    /// 给定时用该已配对设备的共享密钥封装（对端才能解）。
    #[serde(default)]
    peer_id: Option<String>,
    /// 默认 false：密钥类配置挖掉，只在 `redacted` 里留键名。
    #[serde(default)]
    include_secrets: bool,
    /// 默认 false：不打包配置历史。打开后 `history` 里每个插件最多 20 条快照，
    /// 密钥**始终**掩码（不受 `includeSecrets` 影响）。
    #[serde(default)]
    include_history: bool,
}

async fn plugin_export(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PluginExportBody>,
) -> ApiResult<Json<Value>> {
    let result = state
        .sync
        .export_plugin_state(
            &state.plugins,
            body.peer_id.as_deref(),
            body.include_secrets,
            body.include_history,
        )
        .await?;
    Ok(Json(json!({
        "sealedBase64": base64::engine::general_purpose::STANDARD.encode(&result.sealed),
        "plugins": result.plugins,
        "redacted": result.redacted,
        "peer": result.peer,
        "history": result.history,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginImportBody {
    sealed_base64: String,
    /// 只报告会发生什么，不落盘。默认 false。
    #[serde(default)]
    dry_run: bool,
    /// 默认 false：忽略包里的 `history`。打开后才把历史快照并进本机。
    #[serde(default)]
    include_history: bool,
}

async fn plugin_import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PluginImportBody>,
) -> ApiResult<Json<PluginStateImport>> {
    let raw = body.sealed_base64.trim();
    let raw = raw
        .split_once("base64,")
        .map(|(_, tail)| tail)
        .unwrap_or(raw);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.as_bytes())
        .map_err(|err| ApiError::bad_request(format!("同步包不是合法的 base64：{err}")))?;
    let result = state
        .sync
        .import_plugin_state(&state.plugins, &bytes, body.dry_run, body.include_history)
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginPushBody {
    device_id: String,
    #[serde(default)]
    include_secrets: bool,
    /// 默认 false：只推启用状态与配置，不带配置历史。
    #[serde(default)]
    include_history: bool,
}

async fn plugin_push(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PluginPushBody>,
) -> ApiResult<Json<Value>> {
    let result = state
        .sync
        .push_plugin_state(
            &state.plugins,
            &body.device_id,
            body.include_secrets,
            body.include_history,
        )
        .await?;
    Ok(Json(result))
}
