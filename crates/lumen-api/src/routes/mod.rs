//! 路由装配：把各业务模块的 `Router` 合并成一个 `/api` 子路由。

pub mod approvals;
pub mod approvals_inbox;
pub mod audit;
pub mod chat;
pub mod context;
pub mod devices;
pub mod diagnostics;
pub mod doctor;
pub mod files;
pub mod fs_type;
pub mod health;
pub mod knowledge;
pub mod mcp;
pub mod memory;
pub mod network;
pub mod personas;
pub mod plugin_hook_log;
pub mod plugin_stats;
pub mod plugin_stats_history;
pub mod plugins;
pub mod presets;
pub mod providers;
pub mod remote;
pub mod schedule_rescue;
pub mod schedules;
pub mod search;
pub mod sessions;
pub mod settings;
pub mod skills;
pub(crate) mod skills_support;
pub mod stats;
pub mod sync;
pub mod teams;
pub mod tools;

use std::sync::Arc;

use axum::extract::OriginalUri;
use axum::http::Method;
use axum::response::{IntoResponse, Response};
use axum::Router;

use crate::error::ApiError;
use crate::state::AppState;

/// 需要令牌的 `/api` 路由集合。
pub fn protected_router() -> Router<Arc<AppState>> {
    Router::new()
        .merge(health::meta_router())
        .merge(diagnostics::router())
        .merge(doctor::router())
        .merge(providers::router())
        .merge(personas::router())
        .merge(presets::router())
        .merge(schedule_rescue::router())
        .merge(schedules::router())
        .merge(sessions::router())
        .merge(chat::router())
        .merge(context::router())
        .merge(stats::router())
        .merge(memory::router())
        .merge(mcp::router())
        .merge(network::router())
        .merge(plugins::router())
        .merge(plugin_stats::router())
        .merge(plugin_stats_history::router())
        .merge(plugin_hook_log::router())
        .merge(tools::router())
        .merge(settings::router())
        .merge(skills::router())
        .merge(search::router())
        .merge(approvals::router())
        .merge(approvals_inbox::router())
        .merge(audit::router())
        .merge(files::router())
        .merge(teams::router())
        .merge(knowledge::router())
        .merge(devices::router())
        .merge(sync::router())
        .merge(remote::router())
}

/// `/api` 下未匹配路径统一返回 JSON 404（不要落到前端 index.html）。
pub async fn api_not_found(method: Method, OriginalUri(uri): OriginalUri) -> Response {
    ApiError::not_found(format!("接口不存在：{method} {}", uri.path())).into_response()
}
