//! Lumen HTTP API：axum 0.8 REST + SSE。
//!
//! 对外只有两个入口：
//! - [`router`]：把整个应用（`/api` + 内嵌前端 + SPA 回退）组装成一个 `Router`；
//! - [`serve`]：绑定地址并启动（含 Ctrl-C / SIGTERM 优雅退出）。
//!
//! 约定：
//! - 成功响应是裸对象/数组（不包 `data`）；
//! - 失败响应固定为 `{ error, code, detail }`，状态码来自 `Error::status_code()`；
//! - `config.token` 非空时，除 `GET /api/health` 外都需要 `Authorization: Bearer <token>`，
//!   SSE 允许 `?token=` 兜底；
//! - 开发期 CORS 全放开（`CorsLayer::permissive()`）。

pub mod auth;
pub mod error;
pub mod market_remote;
pub mod openapi;
pub mod plugin_grants;
pub mod plugins_bridge;
pub mod routes;
pub mod sse;
pub mod state;
pub mod util;

#[path = "routes/attempts.rs"]
mod attempts;
#[path = "routes/budgets.rs"]
mod budgets;
#[path = "routes/maintenance.rs"]
mod maintenance;
#[path = "routes/prompts.rs"]
mod prompts;
#[path = "routes/routing.rs"]
mod routing;
#[path = "routes/traces.rs"]
mod traces;

// Match the existing teams extractors' JSON rejection contract.
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query};
use axum::Json;

fn query<T>(value: Result<Query<T>, QueryRejection>) -> ApiResult<T> {
    value
        .map(|Query(value)| value)
        .map_err(|e| ApiError::bad_request("查询参数无效").with_detail(e.body_text()))
}

fn path<T>(value: Result<Path<T>, PathRejection>) -> ApiResult<T> {
    value
        .map(|Path(value)| value)
        .map_err(|e| ApiError::bad_request("路径参数无效").with_detail(e.body_text()))
}

fn body<T>(value: Result<Json<T>, JsonRejection>) -> ApiResult<T> {
    value
        .map(|Json(value)| value)
        .map_err(|e| ApiError::bad_request("JSON 请求体无效").with_detail(e.body_text()))
}

#[derive(serde::Deserialize)]
struct CostPage {
    limit: Option<i64>,
    offset: Option<usize>,
}

fn cost_limit(limit: Option<i64>) -> usize {
    util::clamp_limit(limit, 50, 200) as usize
}

impl CostPage {
    fn apply<T>(self, items: Vec<T>) -> Vec<T> {
        items
            .into_iter()
            .skip(self.offset.unwrap_or(0))
            .take(cost_limit(self.limit))
            .collect()
    }
}

// Distinguish omitted PATCH properties from explicit nulls.
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{OriginalUri, Request, State};
use axum::http::Method;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::Router;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

pub use error::{ApiError, ApiResult};
pub use state::AppState;

/// 版本号（与 workspace 一致）。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// SPA 兜底：非 `/api` 的 GET/HEAD 交给前端资源（`--web-dir` 优先，否则用内嵌产物）。
async fn spa_fallback(
    State(state): State<Arc<AppState>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
) -> Response {
    if method == Method::GET || method == Method::HEAD {
        match state.config.web_dir.as_deref() {
            Some(dir) => lumen_webui::serve_dir(dir, uri.path()),
            None => lumen_webui::serve_path(uri.path()),
        }
    } else {
        (
            axum::http::StatusCode::METHOD_NOT_ALLOWED,
            [(axum::http::header::ALLOW, "GET, HEAD")],
            "Method Not Allowed",
        )
            .into_response()
    }
}

/// 只给编排启动流增加 POST 查询令牌，其他写接口仍须使用请求头。
async fn api_token(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: middleware::Next,
) -> Response {
    let start = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|path| path.as_str() == "/api/teams/runs/{id}/start");
    let header = axum::http::header::AUTHORIZATION;
    if start && request.method() == Method::POST && !request.headers().contains_key(&header) {
        #[derive(serde::Deserialize)]
        struct StreamToken {
            token: String,
        }
        if let Ok(axum::extract::Query(query)) =
            axum::extract::Query::<StreamToken>::try_from_uri(request.uri())
        {
            if let Ok(mut value) =
                axum::http::HeaderValue::from_str(&format!("Bearer {}", query.token))
            {
                value.set_sensitive(true);
                request.headers_mut().insert(header, value);
            }
        }
    }
    auth::require_token(State(state), request, next).await
}

/// 组装完整应用。
pub fn router(state: Arc<AppState>) -> Router {
    let public: Router<Arc<AppState>> = routes::health::public_router()
        .merge(routes::devices::public_router())
        .merge(routes::remote::public_router());
    let protected = routes::protected_router()
        .merge(routing::router())
        .merge(budgets::router())
        .merge(routes::health::provider_router())
        .merge(prompts::router())
        .merge(traces::router())
        .merge(attempts::router())
        .merge(maintenance::router())
        .layer(middleware::from_fn_with_state(state.clone(), api_token));
    let api = public.merge(protected).fallback(routes::api_not_found);

    Router::new()
        .nest("/api", api)
        .fallback(spa_fallback)
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

/// 绑定地址并启动服务；地址被占用时返回可读的错误（由 `lumen-server` 打印后退出）。
pub async fn serve(state: Arc<AppState>, addr: SocketAddr) -> lumen_core::Result<()> {
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            return Err(lumen_core::Error::config(format!(
                "端口已被占用：{addr} 无法监听（换个 --port，或先停掉占用该端口的进程）"
            )))
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(lumen_core::Error::config(format!(
                "无权监听 {addr}（1024 以下端口需要特权；把 --port 改大一点，或把 --host 设为 127.0.0.1）"
            )))
        }
        Err(err) => return Err(lumen_core::Error::Io(err)),
    };

    // 绑定成功再启动后台任务；仅构造 Router 的测试不会启动工作线程。
    let knowledge = Arc::clone(&state.knowledge);
    tokio::spawn(async move { knowledge.start().await });
    // 计划调度器：按 TeamSettings.maxParallel 调整并行宽度，然后每 30 秒检查到期计划。
    if let Ok(settings) = state.store.app_settings().await {
        state.teams.apply_team_settings(&settings.teams);
    }
    let _scheduler = state.teams.spawn_scheduler(30);
    let app = router(state);
    tracing::info!(%addr, "HTTP 服务已就绪");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(lumen_core::Error::Io)?;
    tracing::info!("HTTP 服务已退出");
    Ok(())
}

/// 等待 Ctrl-C（或 Unix 的 SIGTERM）。
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("收到退出信号，正在优雅关闭…");
}

/// 供 `lumen-server` 打印路由表用。
pub fn route_summary() -> Vec<String> {
    openapi::routes()
        .into_iter()
        .map(|(method, path, _, summary, sse)| {
            if sse {
                format!("{method:<6} {path:<46} {summary} [SSE]")
            } else {
                format!("{method:<6} {path:<46} {summary}")
            }
        })
        .collect()
}

/// 保留 `Request` 的类型引用（中间件签名变化时减少连锁改动）。
#[allow(dead_code)]
pub(crate) type ApiRequest = Request;
