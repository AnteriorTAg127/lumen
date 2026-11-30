//! 插件日志在 HTTP 层的契约：
//!
//! - `GET /api/plugins/{id}/logs` 返回 `{id, entries, total}`，新的在前，
//!   `limit` 只影响 `entries`，`total` 始终是全量；
//! - `DELETE /api/plugins/{id}/logs` 返回 `{id, removed}`，删完再查是空；
//! - `GET /api/plugins/log-counts` 用一条请求给出每个插件的条数；
//! - 插件不存在时列表/清空都 404（空列表会被误读成「它从来没打过日志」）。

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids, models::Session};
use lumen_mcp::McpManager;
use lumen_store::{PluginLogEntry, Store};
use lumen_tools::ToolRegistry;
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "plugin-logs-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能加载、什么都不做的 wasm：这里测的是路由与落库形状，不是 wasm 行为。
fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

fn write_plugin(plugins_dir: &std::path::Path, id: &str) {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        format!(
            r#"id = "{id}"
name = "{id}"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = ["log"]
"#
        ),
    )
    .unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
}

async fn fixture() -> (TempDir, Router) {
    let (dir, _store, app) = fixture_with_store().await;
    (dir, app)
}

/// 和 `fixture` 一样，但把 `Store` 句柄也交出来，方便用例补写带会话的日志。
async fn fixture_with_store() -> (TempDir, Store, Router) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-logs-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, "demo");
    plugins.scan().await.unwrap();

    // 直接落三条日志（新的在前由 `at` 决定），再起 HTTP 层。
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "启动完成").at("2026-11-30T08:00:00.000Z"),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "WARN", "kv 写入被拒").at("2026-11-30T08:01:02.123Z"),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "error", "请求超时").at("2026-11-30T08:02:00.000Z"),
        )
        .await
        .unwrap();
    // 另一个插件的一行：验证 counts 分插件、清空不误伤。
    store
        .insert_plugin_log(PluginLogEntry::new("other", "info", "别家的日志"))
        .await
        .unwrap();

    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(
        store.clone(),
        config,
        agent,
        plugins,
        mcp,
    )));
    (dir, store, app)
}

async fn send(app: &Router, method: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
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
async fn logs_list_clear_and_counts_have_stable_shapes() {
    let (_dir, app) = fixture().await;

    // limit 只影响 entries，total 是全量。
    let (status, body) = send(&app, "GET", "/api/plugins/demo/logs?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "demo");
    assert_eq!(body["total"], 3, "total 不受 limit 影响: {body}");
    let entries = body["entries"].as_array().expect("entries 是数组");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["message"], "请求超时", "新的在前: {body}");
    assert_eq!(entries[1]["level"], "warn", "等级写入时归一: {body}");
    assert_eq!(entries[0]["pluginId"], "demo");
    assert!(entries[0]["sessionId"].is_null(), "没有回合就是 null");
    assert!(entries[0]["at"].as_str().unwrap().ends_with('Z'));

    // 默认 limit（不带查询串）也能用。
    let (status, body) = send(&app, "GET", "/api/plugins/demo/logs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"].as_array().unwrap().len(), 3);

    // 汇总：两个插件各一条/三条，没有日志的插件不出现。
    let (status, body) = send(&app, "GET", "/api/plugins/log-counts").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["demo"], 3, "{body}");
    assert_eq!(body["counts"]["other"], 1, "{body}");

    // 清空只清自己。
    let (status, body) = send(&app, "DELETE", "/api/plugins/demo/logs").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "demo");
    assert_eq!(body["removed"], 3, "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins/demo/logs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0, "{body}");
    assert!(body["entries"].as_array().unwrap().is_empty());

    let (_, body) = send(&app, "GET", "/api/plugins/log-counts").await;
    assert!(body["counts"].get("demo").is_none(), "{body}");
    assert_eq!(body["counts"]["other"], 1, "清空不该动别的插件: {body}");

    // 再清一次是 0，不报错。
    let (status, body) = send(&app, "DELETE", "/api/plugins/demo/logs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["removed"], 0);
}

#[tokio::test]
async fn session_filter_and_summary_are_exposed_over_http() {
    let (_dir, store, app) = fixture_with_store().await;
    let mut session = Session::new("冒烟会话");
    session.id = "s_demo_1234567890".into();
    store.create_session(session).await.unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "这一轮写的")
                .at("2026-11-30T08:03:00.000Z")
                .session("s_demo_1234567890"),
        )
        .await
        .unwrap();
    // 会话行不在 sessions 表里：标题要回落成 id 前 12 位。
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "warn", "孤儿会话")
                .at("2026-11-30T08:04:00.000Z")
                .session("s_orphan_abcdefghijk"),
        )
        .await
        .unwrap();

    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/demo/logs?sessionId=s_demo_1234567890",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "total 跟着会话筛: {body}");
    let entries = body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{body}");
    assert_eq!(entries[0]["sessionId"], "s_demo_1234567890");
    assert_eq!(entries[0]["message"], "这一轮写的");
    // `sessions` 不受 sessionId 筛选影响，列出该插件出现过的全部会话，最近活跃在前。
    let sessions = body["sessions"].as_array().expect("sessions 是数组");
    assert_eq!(sessions.len(), 2, "{body}");
    assert_eq!(sessions[0]["id"], "s_orphan_abcdefghijk");
    assert_eq!(
        sessions[0]["title"], "s_orphan_abc",
        "无标题回落 id 前 12 位"
    );
    assert_eq!(sessions[0]["count"], 1);
    assert_eq!(sessions[1]["id"], "s_demo_1234567890");
    assert_eq!(sessions[1]["title"], "冒烟会话", "标题来自 sessions 表");
    assert_eq!(sessions[1]["count"], 1);

    // 空串/空白等于不筛：仍是全部 5 条（fixture 3 条 + 这里 2 条）。
    for uri in [
        "/api/plugins/demo/logs?sessionId=",
        "/api/plugins/demo/logs?sessionId=%20",
    ] {
        let (status, body) = send(&app, "GET", uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} {body}");
        assert_eq!(body["total"], 5, "{uri} {body}");
        assert_eq!(body["sessions"].as_array().unwrap().len(), 2, "{body}");
    }

    // counts 也只数该会话；不存在的会话给空对象而不是 400。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/log-counts?sessionId=s_demo_1234567890",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["demo"], 1, "{body}");
    assert!(body["counts"].get("other").is_none(), "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins/log-counts?sessionId=nope").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"].as_object().unwrap().len(), 0, "{body}");
}

#[tokio::test]
async fn session_summaries_expose_counts_orphan_and_title_fallback() {
    let (_dir, store, app) = fixture_with_store().await;
    let mut session = Session::new("汇总会话");
    session.id = "s_summary_1234567890".into();
    store.create_session(session).await.unwrap();

    for (level, message, at) in [
        ("info", "这一轮开始", "2026-11-30T08:04:00.000Z"),
        ("warn", "这一轮警告", "2026-11-30T08:05:00.000Z"),
        ("error", "这一轮错误", "2026-11-30T08:06:00.000Z"),
    ] {
        store
            .insert_plugin_log(
                PluginLogEntry::new("demo", level, message)
                    .at(at)
                    .session("s_summary_1234567890"),
            )
            .await
            .unwrap();
    }
    // 会话不在 sessions 表里：标题回落 id 前 12 位。
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "没登记标题的回合")
                .at("2026-11-30T08:07:00.000Z")
                .session("s_orphan_abcdefghijk"),
        )
        .await
        .unwrap();

    let (status, body) = send(&app, "GET", "/api/plugins/demo/logs/sessions").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "demo", "{body}");
    let sessions = body["sessions"].as_array().expect("sessions 是数组");
    assert_eq!(sessions.len(), 2, "未归属不占会话位: {body}");
    // 最近活跃（08:07）的会话在前。
    assert_eq!(sessions[0]["sessionId"], "s_orphan_abcdefghijk", "{body}");
    assert_eq!(
        sessions[0]["title"], "s_orphan_abc",
        "无标题回落到 id 前 12 位"
    );
    assert_eq!(sessions[0]["total"], 1, "{body}");
    assert_eq!(sessions[0]["warn"], 0, "{body}");
    assert_eq!(sessions[0]["error"], 0, "{body}");
    assert_eq!(sessions[0]["firstAt"], "2026-11-30T08:07:00.000Z");
    assert_eq!(sessions[0]["lastAt"], "2026-11-30T08:07:00.000Z");

    assert_eq!(sessions[1]["sessionId"], "s_summary_1234567890", "{body}");
    assert_eq!(sessions[1]["title"], "汇总会话", "标题来自 sessions 表");
    assert_eq!(sessions[1]["total"], 3, "{body}");
    assert_eq!(sessions[1]["warn"], 1, "{body}");
    assert_eq!(sessions[1]["error"], 1, "{body}");
    assert_eq!(sessions[1]["firstAt"], "2026-11-30T08:04:00.000Z");
    assert_eq!(sessions[1]["lastAt"], "2026-11-30T08:06:00.000Z");

    // fixture 里 demo 还有 3 条没有 sessionId 的日志，全部归到 orphan。
    assert_eq!(body["orphan"]["total"], 3, "{body}");
    assert_eq!(body["orphan"]["warn"], 1, "{body}");
    assert_eq!(body["orphan"]["error"], 1, "{body}");

    // 插件不存在时 404，和 /logs 一致。
    let (status, body) = send(&app, "GET", "/api/plugins/nope/logs/sessions").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn unknown_plugin_is_404_for_list_and_clear() {
    let (_dir, app) = fixture().await;

    let (status, body) = send(&app, "GET", "/api/plugins/nope/logs").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.to_string().contains("nope"), "{body}");

    let (status, body) = send(&app, "DELETE", "/api/plugins/nope/logs").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn logs_since_param_filters_and_validates() {
    let (_dir, _store, app) = fixture_with_store().await;

    // 合法 since：只留 08:01 之后的两条，total 同步收窄。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/demo/logs?since=2026-11-30T08:01:00.000Z",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "{body}");
    let entries = body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{body}");
    assert_eq!(entries[0]["message"], "请求超时", "新的在前: {body}");
    assert_eq!(entries[1]["message"], "kv 写入被拒");

    // 带时区偏移的等价写法，归一成 UTC 后结果一样。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/demo/logs?since=2026-11-30T16:01:00%2B08:00",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "{body}");

    // 未来时间：空列表 + total=0，不是 400。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/demo/logs?since=2999-01-01T00:00:00.000Z",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "{body}");
    assert!(body["entries"].as_array().unwrap().is_empty());

    // log-counts 也吃 since：08:01:30 之后只有 08:02 那条 error。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/log-counts?since=2026-11-30T08:01:30.000Z",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["demo"], 1, "{body}");
    // `other` 那条没显式写时间戳，`at` 就是插入时刻（测试运行时间），
    // 必然晚于 08:01:30，所以它仍然在范围内——这里不该断言它消失。
    assert_eq!(body["counts"]["other"], 1, "{body}");

    // counts 与 sessionId 同时给：范围外/无会话的组合直接是空对象，不是 400。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/log-counts?since=2026-11-30T08:01:30.000Z&sessionId=s_demo",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"].as_object().unwrap().len(), 0, "{body}");

    // /logs/sessions：since 收窄范围，orphan 仍单独返回全量计数。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/demo/logs/sessions?since=2026-11-30T08:01:30.000Z",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["sessions"].as_array().unwrap().is_empty(), "{body}");
    assert_eq!(body["orphan"]["total"], 1, "{body}");
    assert_eq!(body["orphan"]["error"], 1, "{body}");

    // 非法 since 一律 400，错误体与 audit 的 since 一致（只收严格 RFC3339）。
    for uri in [
        "/api/plugins/demo/logs?since=yesterday",
        "/api/plugins/log-counts?since=2026-11-30",
        "/api/plugins/demo/logs/sessions?since=not-a-time",
    ] {
        let (status, body) = send(&app, "GET", uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {body}");
        assert_eq!(body["error"], "since 需要 RFC3339 时间", "{uri} {body}");
        assert_eq!(body["code"], "bad_request", "{uri} {body}");
    }
}
