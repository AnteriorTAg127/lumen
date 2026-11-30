//! 插件页面动作的 HTTP 契约：
//!
//! - `GET /plugins/{id}/pages` 的每项带 `actions`（页面能调用的只读工具）；
//! - `POST /plugins/{id}/pages/{name}/actions/{tool}` 合法动作 → 200 + `{content, ok, isError}`；
//! - 页面没声明的动作 → 400（错误文案指名页面与动作），且**不写审计**；
//! - 成功动作写一条 `approval_events`：`kind=tool`、`action=allow`、`subject=<plugin>:<tool>`、
//!   `note=插件页面动作：<page>`、`meta.source=page`。审计直接查临时库，不走 HTTP。

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_store::{AuditFilter, Store};
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "plugin-page-actions-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 什么都不做的 wasm：返回固定的 `{"ok":true}`，不调 host 能力（不需要权限）。
fn greeting_wat() -> &'static str {
    r#"(module
  (memory (export "memory") 1)
  (data (i32.const 1024) "{\22ok\22:true}")
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 2048))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const 1024) (i64.const 32)) (i64.const 11))))"#
}

/// `demo` 插件：一个只读工具 `demo_greet`、一个可写工具 `demo_write`；
/// 页面 `main` 只声明了 `demo_greet`（`demo_write` 出现在 actions 里会让清单直接报错）。
fn write_plugin(plugins_dir: &Path, id: &str) {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "{id}"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = []

[[tools]]
name = "{id}_greet"
description = "打个招呼"
read_only = true
dangerous = false
parameters = {{ type = "object", properties = {{ name = {{ type = "string" }} }}, required = [] }}

[[tools]]
name = "{id}_write"
description = "会写东西"
read_only = false
dangerous = false
parameters = {{ type = "object", properties = {{}}, required = [] }}

[[pages]]
name = "main"
title = "首页"
entry = "index.html"
actions = ["{id}_greet"]
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), greeting_wat()).unwrap();
    std::fs::write(dir.join("index.html"), "<h1>page</h1>").unwrap();
}

async fn fixture() -> (TempDir, Router, Store) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-page-actions-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, "demo");
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(
        store.clone(),
        config,
        agent,
        plugins,
        mcp,
    )));
    (dir, app, store)
}

async fn send(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn page_action_http_contract_and_audit() {
    let (_dir, app, store) = fixture().await;

    // 1) 页面列表带上 actions。
    let (status, body) = send(&app, "GET", "/api/plugins/demo/pages", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page = &body["pages"][0];
    assert_eq!(page["name"], "main");
    assert_eq!(page["actions"], json!(["demo_greet"]));

    // 2) 合法动作：200 + 结果形状（content 是工具返回值的文本）。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_greet",
        json!({ "args": { "name": "页面" }, "sessionId": "sess-page" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"], "demo");
    assert_eq!(body["page"], "main");
    assert_eq!(body["tool"], "demo_greet");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["isError"], false, "{body}");
    let content = body["content"].as_str().unwrap_or_default();
    assert!(
        content.contains("\"ok\": true"),
        "content 应为工具返回值：{content}"
    );
    assert_eq!(body["display"], json!({ "ok": true }));

    // 3) 页面没声明的动作：400，文案能直接读懂。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("没有声明动作 `demo_write`"),
        "错误文案要指名动作：{body}"
    );

    // 4) 审计：只留一条 allow，subject / note / meta / session 都对得上。
    let rows = store
        .list_audit(AuditFilter {
            kind: Some("tool".into()),
            subject: Some("demo:demo_greet".into()),
            ..AuditFilter::new(50)
        })
        .await
        .expect("查审计");
    assert_eq!(rows.len(), 1, "被拒的动作不该写审计：{rows:?}");
    let row = &rows[0];
    assert_eq!(row.kind, "tool");
    assert_eq!(row.action, "allow");
    assert_eq!(row.subject, "demo:demo_greet");
    assert_eq!(row.session_id.as_deref(), Some("sess-page"));
    assert_eq!(row.note.as_deref(), Some("插件页面动作：main"));
    let meta: Value =
        serde_json::from_str(row.meta.as_deref().unwrap_or("{}")).expect("meta 是 JSON");
    assert_eq!(
        meta,
        json!({ "source": "page", "pluginId": "demo", "page": "main" })
    );
}
