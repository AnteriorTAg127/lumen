//! 插件运行时台账**按天历史**在 HTTP 层的契约：
//!
//! - `GET /api/plugins/stats/history?days=14&plugin=hello` 返回
//!   `{days, rows:[{pluginId, day, calls, ..., avgMs, maxMs, lastError, updatedAt}]}`，
//!   行按 `day` 升序、同天按插件 id 升序；
//! - `GET /api/plugins/{id}/stats/history?days=14` 只给一个插件；
//! - `days` 越界（0 或 999）被夹到合法窗口，而不是 400。
//!
//! 这里直接往 `plugin_stats_daily` 里造数据：接口的形状与排序跟宿主 60 秒 flush
//! 怎么来的无关，flush 本身由 `crates/lumen-server` 的后台任务负责。

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_store::plugin_stats::{utc_day_before, utc_today};
use lumen_store::{DailyStats, Store};
use lumen_tools::ToolRegistry;
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "plugin-stats-history-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn row(plugin: &str, day: &str) -> DailyStats {
    DailyStats {
        plugin_id: plugin.to_string(),
        day: day.to_string(),
        calls: 0,
        failures: 0,
        hook_runs: 0,
        hook_denials: 0,
        timeouts: 0,
        total_micros: 0,
        max_micros: 0,
        last_error: None,
        updated_at: format!("{day}T12:00:00+00:00"),
    }
}

/// 起一个带 HTTP 层的临时实例：昨天/今天各造几行，覆盖排序、过滤、平均与错误。
async fn fixture() -> (TempDir, Router) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-stats-history-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();

    let yesterday = utc_day_before(1);
    let today = utc_today();

    // hello 昨天：3 次调用、1 次失败、总 2500µs、最慢 1200µs → 平均 833µs = 0.83ms。
    let mut hello_yesterday = row("hello", &yesterday);
    hello_yesterday.calls = 3;
    hello_yesterday.failures = 1;
    hello_yesterday.total_micros = 2_500;
    hello_yesterday.max_micros = 1_200;
    hello_yesterday.last_error = Some("勾子 `no_such_tool` 不存在".to_string());
    store
        .upsert_plugin_stats_daily(&hello_yesterday)
        .await
        .unwrap();

    // 同一天另一个插件：验证同天按 plugin_id 升序（hello 在 other 前面）。
    let mut other_yesterday = row("other", &yesterday);
    other_yesterday.calls = 1;
    other_yesterday.total_micros = 2_000;
    other_yesterday.max_micros = 2_000;
    store
        .upsert_plugin_stats_daily(&other_yesterday)
        .await
        .unwrap();

    // hello 今天：只有钩子调用，没有错误。
    let mut hello_today = row("hello", &today);
    hello_today.calls = 1;
    hello_today.hook_runs = 1;
    hello_today.total_micros = 800;
    hello_today.max_micros = 800;
    store.upsert_plugin_stats_daily(&hello_today).await.unwrap();

    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(
        store.clone(),
        config,
        agent,
        plugins,
        mcp,
    )));
    (dir, app)
}

async fn send(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn history_lists_days_ascending_with_avg_and_filter() {
    let (_dir, app) = fixture().await;
    let yesterday = utc_day_before(1);
    let today = utc_today();

    let (status, body) = send(&app, "/api/plugins/stats/history?days=2").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 2);
    let rows = body["rows"].as_array().expect("rows 是数组");
    assert_eq!(rows.len(), 3, "两个插件 × 两天，共三行: {body}");

    // day 升序、同天按插件 id 升序。
    assert_eq!(rows[0]["day"], yesterday.as_str());
    assert_eq!(rows[0]["pluginId"], "hello");
    assert_eq!(rows[1]["day"], yesterday.as_str());
    assert_eq!(rows[1]["pluginId"], "other");
    assert_eq!(rows[2]["day"], today.as_str());
    assert_eq!(rows[2]["pluginId"], "hello");

    // 2500µs / 3 = 833µs → 0.83ms；最大 1200µs → 1.2ms。
    assert_eq!(rows[0]["calls"], 3);
    assert_eq!(rows[0]["failures"], 1);
    assert_eq!(rows[0]["avgMs"], 0.83);
    assert_eq!(rows[0]["maxMs"], 1.2);
    assert_eq!(rows[0]["lastError"], "勾子 `no_such_tool` 不存在");
    assert!(
        rows[0]["updatedAt"].as_str().unwrap().ends_with("+00:00"),
        "updatedAt 是 RFC3339: {}",
        rows[0]["updatedAt"]
    );

    // 今天的 hello：钩子也算进平均分母（800 / 2 = 400µs → 0.4ms）。
    assert_eq!(rows[2]["hookRuns"], 1);
    assert_eq!(rows[2]["avgMs"], 0.4);
    assert!(rows[2]["lastError"].is_null(), "没出错就是 null: {body}");

    // 按插件筛：只剩 other 的那一行。
    let (status, body) = send(&app, "/api/plugins/stats/history?days=2&plugin=other").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["pluginId"], "other");
    assert_eq!(rows[0]["avgMs"], 2.0);

    // 单插件端点：路径里的 id 生效，回两天的行。
    let (status, body) = send(&app, "/api/plugins/hello/stats/history?days=2").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 2);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{body}");
    assert!(rows.iter().all(|row| row["pluginId"] == "hello"));
}

#[tokio::test]
async fn history_clamps_days_instead_of_failing() {
    let (_dir, app) = fixture().await;

    // 0 天 → 1 天（今天），不是空数组也不是 400。
    let (status, body) = send(&app, "/api/plugins/stats/history?days=0").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 1);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "只看今天: {body}");
    assert_eq!(rows[0]["day"], utc_today().as_str());

    // 999 天 → 90 天，数据照常全给。
    let (status, body) = send(&app, "/api/plugins/stats/history?days=999").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 90);
    assert_eq!(body["rows"].as_array().unwrap().len(), 3);

    // 负数同样夹到 1；单插件端点也走同一套夹取。
    let (status, body) = send(&app, "/api/plugins/hello/stats/history?days=-3").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 1);
    assert_eq!(body["rows"].as_array().unwrap().len(), 1);
}
