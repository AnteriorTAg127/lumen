//! 管理 MCP 服务配置和连接。

use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{header, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use lumen_core::models::ToolSpec;
use lumen_mcp::{ServerConfig, ServerStatus};
use serde::Deserialize;

use crate::{error::IntoApi, ApiError, ApiResult, AppState};

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/mcp/servers", get(statuses).post(upsert))
        .route("/mcp/servers/{name}", delete(remove))
        .route("/mcp/servers/{name}/reload", post(reload))
        .route("/mcp/servers/{name}/tools", get(server_tools))
        .route("/mcp/config", get(config_text).put(replace_config))
}

#[derive(Deserialize)]
struct ServerBody {
    name: String,
    #[serde(flatten)]
    config: ServerConfig,
}

async fn statuses(State(state): State<Arc<AppState>>) -> Json<Vec<ServerStatus>> {
    Json(state.mcp.statuses())
}

async fn upsert(
    State(state): State<Arc<AppState>>,
    body: Result<Json<ServerBody>, JsonRejection>,
) -> ApiResult<Json<ServerStatus>> {
    let Json(body) = body.map_err(|_| ApiError::bad_request("MCP 服务配置格式错误"))?;
    let manager = state.mcp.clone();
    Ok(Json(
        blocking(move || manager.upsert(body.name, body.config)).await?,
    ))
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    let manager = state.mcp.clone();
    blocking(move || manager.remove(&name)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reload(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<Json<ServerStatus>> {
    Ok(Json(state.mcp.reload(&name).api()?))
}

async fn server_tools(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<Json<Vec<ToolSpec>>> {
    Ok(Json(state.mcp.server_tools(&name).api()?))
}

async fn config_text(
    State(state): State<Arc<AppState>>,
) -> ApiResult<([(header::HeaderName, &'static str); 2], String)> {
    let manager = state.mcp.clone();
    let text = blocking(move || manager.config_text()).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    ))
}

async fn replace_config(
    State(state): State<Arc<AppState>>,
    body: Result<String, axum::extract::rejection::StringRejection>,
) -> ApiResult<Json<Vec<ServerStatus>>> {
    let text = body.map_err(|_| ApiError::bad_request("MCP 配置请求体无法读取"))?;
    let manager = state.mcp.clone();
    Ok(Json(blocking(move || manager.replace_config(&text)).await?))
}

async fn blocking<T: Send + 'static>(
    run: impl FnOnce() -> lumen_core::Result<T> + Send + 'static,
) -> ApiResult<T> {
    // 原子写盘含 fsync，交给阻塞线程，避免阻塞 HTTP 调度。
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let _entered = runtime.enter();
        run()
    })
    .await
    .map_err(|_| ApiError::internal("MCP 配置任务异常结束"))?
    .api()
}
