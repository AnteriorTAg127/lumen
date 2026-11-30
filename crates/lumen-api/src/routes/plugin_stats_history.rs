//! 插件运行时台账的**按天历史**：重启之后还能看到「昨天谁崩了多少次」。
//!
//! 数据源是 `plugin_stats_daily`（迁移 v11）：宿主每 60 秒把内存台账的增量按
//! `(plugin, UTC 日期)` 累加落库（见 `crates/lumen-server/src/main.rs`），所以这里
//! 读到的不是「这个进程」，而是「过去 N 天」。
//!
//! 两条路由：
//!
//! - `GET /api/plugins/stats/history?days=14&plugin=hello`：全部插件或按插件筛；
//! - `GET /api/plugins/{id}/stats/history?days=14`：路径里已经指定插件。
//!
//! `days` 夹在 `1..=90`：越界不是错误，前端传 0 或 999 都只拿到合法窗口。
//! 行按 `day` 升序、同天按插件 id 升序——正好是前端按天分组的顺序。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_store::{DailyStats, Store};
use serde::{Deserialize, Serialize};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 不传 `days` 时的默认窗口（两周，够看出一周的节奏）。
const DEFAULT_DAYS: i64 = 14;
/// 上限：三个月。再长前端也放不下，查询也没意义。
const MAX_DAYS: i64 = 90;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // 静态段在 `{id}` 之前（axum 的静态段本来就优先，这里按可读性放前面）
        .route("/plugins/stats/history", get(history))
        .route("/plugins/{id}/stats/history", get(plugin_history))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryQuery {
    /// 最近多少天；越界夹取，非法值按默认。
    days: Option<i64>,
    /// 只看某个插件；省略/空白表示全部。
    plugin: Option<String>,
}

/// 一行按天台账的 HTTP 形状：`avgMs` / `maxMs` 是给人看的毫秒（两位小数）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryRow {
    plugin_id: String,
    day: String,
    calls: i64,
    failures: i64,
    hook_runs: i64,
    hook_denials: i64,
    timeouts: i64,
    avg_ms: f64,
    max_ms: f64,
    last_error: Option<String>,
    updated_at: String,
}

#[derive(Debug, Serialize)]
struct HistoryResponse {
    /// 实际生效的窗口（夹取之后），前端据此回填 chip。
    days: i64,
    rows: Vec<HistoryRow>,
}

/// 微秒 → 毫秒，保留两位小数（与 `routes::plugin_stats` 同口径）。
fn millis(micros: i64) -> f64 {
    let value = micros.max(0) as f64 / 1000.0;
    (value * 100.0).round() / 100.0
}

fn clamp_days(days: Option<i64>) -> i64 {
    days.unwrap_or(DEFAULT_DAYS).clamp(1, MAX_DAYS)
}

fn plugin_filter(raw: Option<String>) -> Option<String> {
    raw.map(|plugin| plugin.trim().to_string())
        .filter(|plugin| !plugin.is_empty())
}

fn row(stats: DailyStats) -> HistoryRow {
    // 平均值的分母是「调用 + 钩子」：两者都进了 total_micros（与内存台账一致）。
    let runs = stats.calls + stats.hook_runs;
    let avg_ms = if runs > 0 {
        millis(stats.total_micros / runs)
    } else {
        0.0
    };
    HistoryRow {
        plugin_id: stats.plugin_id,
        day: stats.day,
        calls: stats.calls,
        failures: stats.failures,
        hook_runs: stats.hook_runs,
        hook_denials: stats.hook_denials,
        timeouts: stats.timeouts,
        avg_ms,
        max_ms: millis(stats.max_micros),
        last_error: stats.last_error,
        updated_at: stats.updated_at,
    }
}

async fn load(store: &Store, days: i64, plugin: Option<&str>) -> ApiResult<Vec<HistoryRow>> {
    let rows = store
        .list_plugin_stats_daily(days, plugin)
        .await
        .map_err(ApiError::from)?;
    Ok(rows.into_iter().map(row).collect())
}

async fn history(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<Json<HistoryResponse>> {
    let days = clamp_days(query.days);
    let plugin = plugin_filter(query.plugin);
    let rows = load(&state.store, days, plugin.as_deref()).await?;
    Ok(Json(HistoryResponse { days, rows }))
}

async fn plugin_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<Json<HistoryResponse>> {
    let days = clamp_days(query.days);
    // 路径里的 id 优先：`?plugin=` 在单插件端点上没有意义，直接忽略。
    let rows = load(&state.store, days, Some(id.trim())).await?;
    Ok(Json(HistoryResponse { days, rows }))
}
