//! 钩子调用记录：最近 [`HOOK_LOG_CAP`] 次「宿主 → 插件」回调的逐条证据。
//!
//! 数据源是宿主进程内的 [`lumen_plugins::hook_log::HookLog`]（`PluginHost` 里那一份），所以：
//!
//! - 只反映**这个进程**跑过的东西，重启清零，也不进库；
//! - 只存**形状**：裁剪后交给插件的顶层键（`payloadKeys`）与载荷字节数（`payloadBytes`），
//!   不存载荷内容——里面有用户文本、工具参数和结果预览（见 `lumen_plugins::hook_log`）；
//! - `verdict` 只有 `allow` / `deny` / `error` / `timeout` 四种，`note` 是 `deny` 的
//!   `reason` 或 `error` / `timeout` 的错误摘要（各截 200 字符）；
//! - 清空是幂等的：本来就没有记录也回 200 与 `cleared: 0`。
//!
//! 和 `GET /api/plugins/{id}/logs`（插件自己写的日志）、`GET /api/plugins/{id}/stats`
//! （按插件聚合的台账）都不是一回事：这里回答「上一次钩子到底看到了哪些键、拦没拦、花多久」。
//!
//! 路由注册在 `routes::plugin_hook_log::router()`，由 `routes::protected_router` 合并。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_plugins::hook_log::HOOK_LOG_CAP;
use lumen_plugins::HookPoint;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// `GET /plugins/{id}/hook-log` 的查询参数。
#[derive(Debug, Deserialize)]
pub struct HookLogQuery {
    /// 只看某个钩子点（`tool.before` 等）；省略 = 全部。
    pub point: Option<String>,
    /// 最多几条（默认 50，clamp 到 1..=200）。
    pub limit: Option<u32>,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/plugins/{id}/hook-log",
        get(plugin_hook_log).delete(clear_plugin_hook_log),
    )
}

/// 解析 `point`：空串视作没给，未知值回 400（文案列出可用值）。
fn parse_point(raw: Option<&str>) -> ApiResult<Option<HookPoint>> {
    let Some(name) = raw.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    HookPoint::parse(name).map(Some).ok_or_else(|| {
        ApiError::bad_request(format!("未知钩子点 `{name}`；可用 {}", HookPoint::list()))
    })
}

/// 最近 N 次钩子调用，倒序（最新在前）。
async fn plugin_hook_log(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<HookLogQuery>,
) -> ApiResult<Json<Value>> {
    let point = parse_point(query.point.as_deref())?;
    let limit = query.limit.map_or(50, |limit| limit as usize);
    let items = state.plugins.hook_calls(Some(&id), point, limit);
    Ok(Json(json!({
        "plugin": id,
        "items": items,
        "capacity": HOOK_LOG_CAP,
    })))
}

/// 清空这个插件的记录，返回删掉的条数；幂等。
async fn clear_plugin_hook_log(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Json<Value> {
    let cleared = state.plugins.clear_hook_calls(Some(&id));
    Json(json!({ "id": id, "cleared": cleared }))
}
