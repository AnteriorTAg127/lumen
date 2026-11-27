//! 插件管理：列表、详情、扫描、安装、启停、卸载、重载。

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use lumen_core::models::PluginInfo;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::plugins_bridge;
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/plugins", get(list_plugins))
        .route("/plugins/scan", post(scan_plugins))
        .route("/plugins/install", post(install_plugin))
        .route("/plugins/reload", post(reload_plugins))
        .route("/plugins/{id}", get(get_plugin).delete(remove_plugin))
        .route("/plugins/{id}/enabled", post(set_enabled))
        // DELETE 与 GET 同路径，分别注册一次以保持代码可读
        .route("/plugins/{id}/delete", delete(remove_plugin_alias))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallBody {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnabledBody {
    #[serde(default)]
    pub enabled: Option<bool>,
}

async fn list_plugins(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<PluginInfo>>> {
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    Ok(Json(plugins))
}

async fn get_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<PluginInfo>> {
    let plugin = plugins_bridge::get(&state.plugins, &id).await.api()?;
    Ok(Json(plugin))
}

async fn scan_plugins(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<PluginInfo>>> {
    let plugins = plugins_bridge::scan(&state.plugins).await.api()?;
    Ok(Json(plugins))
}

async fn install_plugin(
    State(state): State<Arc<AppState>>,
    Json(body): Json<InstallBody>,
) -> ApiResult<Json<PluginInfo>> {
    let raw = util::required(body.path.as_deref(), "path")?;
    let path = PathBuf::from(&raw);
    let path = if path.is_absolute() {
        path
    } else {
        state.config.plugins_dir.join(path)
    };
    if !path.exists() {
        return Err(ApiError::bad_request(format!(
            "插件路径不存在：{}",
            path.display()
        )));
    }
    let plugin = plugins_bridge::install(&state.plugins, &path).await.api()?;
    Ok(Json(plugin))
}

async fn set_enabled(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<EnabledBody>,
) -> ApiResult<Json<PluginInfo>> {
    let enabled = body
        .enabled
        .ok_or_else(|| ApiError::bad_request("enabled 不能为空"))?;
    let plugin = plugins_bridge::set_enabled(&state.plugins, &id, enabled)
        .await
        .api()?;
    Ok(Json(plugin))
}

async fn remove_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    plugins_bridge::remove(&state.plugins, &id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

async fn remove_plugin_alias(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    remove_plugin(State(state), Path(id)).await
}

async fn reload_plugins(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<PluginInfo>>> {
    let plugins = plugins_bridge::reload(&state.plugins).await.api()?;
    Ok(Json(plugins))
}
