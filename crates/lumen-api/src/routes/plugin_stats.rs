//! 插件运行时台账：谁被调用了多少次、失败几次、钩子跑了几趟、每次跑多久、最近一次错误是什么。
//!
//! 数据源是宿主进程内的 [`StatsRegistry`]（`PluginHost` 里那一份），所以：
//!
//! - 只反映**这个进程**跑过的东西，重启清零；
//! - 没有记录的插件不出现在列表里（不是 0，是「没跑过」）；
//! - 和 `GET /api/plugins/{id}/logs` 不是一回事：那边是插件自己写的日志。
//!
//! 三条路由都在 `/api/plugins/{id}` 之外，不会和 `routes::plugins` 的注册冲突：
//! `/plugins/stats` 是静态段（优先于 `{id}`），`/plugins/{id}/stats` 多一段。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_plugins::PluginStats;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // 静态路径排在 `{id}` 之前（axum 的静态段本来就优先，这里按可读性放前面）
        .route("/plugins/stats", get(list_stats))
        .route("/plugins/{id}/stats", get(plugin_stats))
        .route("/plugins/{id}/stats/reset", post(reset_stats))
}

/// 微秒 → 毫秒，保留两位小数。
///
/// 插件调用常在亚毫秒量级（空转的 wasm 调用也就几十微秒），整数毫秒会把它们全抹成 0，
/// 所以这里给两位小数；足够看出「这次是 0.08ms 还是 8ms」。
fn millis(micros: u64) -> f64 {
    let value = micros as f64 / 1000.0;
    (value * 100.0).round() / 100.0
}

/// 一行台账摊成 JSON：字段名给前端，`avgMs` / `maxMs` 给人和图表。
fn row(id: &str, stats: &PluginStats) -> Value {
    json!({
        "id": id,
        "calls": stats.calls,
        "failures": stats.failures,
        "hookRuns": stats.hook_runs,
        "hookDenials": stats.hook_denials,
        "timeouts": stats.timeouts,
        "avgMs": millis(stats.avg_micros()),
        "maxMs": millis(stats.max_micros),
        "lastError": stats.last_error,
        "lastErrorAt": stats.last_error_at,
        "lastCallAt": stats.last_call_at,
    })
}

async fn list_stats(State(state): State<Arc<AppState>>) -> Json<Value> {
    let snapshot: BTreeMap<String, PluginStats> = state.plugins.stats();
    let plugins: Vec<Value> = snapshot.iter().map(|(id, stats)| row(id, stats)).collect();
    Json(json!({ "plugins": plugins }))
}

async fn plugin_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let stats = state
        .plugins
        .stats_of(&id)
        .ok_or_else(|| ApiError::not_found(format!("插件 `{id}` 没有运行时记录")))?;
    Ok(Json(row(&id, &stats)))
}

async fn reset_stats(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Json<Value> {
    // 清零是幂等的：本来就没有记录也回 200，前端少一个要处理的分支。
    state.plugins.reset_stats(&id);
    Json(json!({ "ok": true, "id": id }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_plugins::{CallOutcome, StatsRegistry};

    #[test]
    fn millis_keeps_two_decimals() {
        assert_eq!(millis(0), 0.0);
        assert_eq!(millis(80), 0.08);
        assert_eq!(millis(8_500_000), 8500.0);
        assert_eq!(millis(1_234_567), 1234.57);
    }

    #[test]
    fn row_carries_every_ledger_field() {
        let registry = StatsRegistry::new();
        registry.record_call("hello", CallOutcome::Ok, 1_500, "2026-11-30T00:00:00.000Z");
        registry.record_call(
            "hello",
            CallOutcome::Error {
                message: "炸了".into(),
            },
            500,
            "2026-11-30T00:00:01.000Z",
        );
        let stats = registry.snapshot_of("hello").expect("有记录");
        let value = row("hello", &stats);
        assert_eq!(value["id"], "hello");
        assert_eq!(value["calls"], 2);
        assert_eq!(value["failures"], 1);
        assert_eq!(value["avgMs"], 1.0);
        assert_eq!(value["maxMs"], 1.5);
        assert_eq!(value["lastError"], "炸了");
        assert_eq!(value["lastErrorAt"], "2026-11-30T00:00:01.000Z");
        assert_eq!(value["lastCallAt"], "2026-11-30T00:00:01.000Z");
        assert!(value["hookRuns"].is_number(), "0 也要给出来，前端不用判空");
    }
}
