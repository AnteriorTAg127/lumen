//! 插件页面动作的 HTTP 契约：
//!
//! - `GET /plugins/{id}/pages` 的每项带 `actions` 与 `confirm`；
//! - 只读动作直接执行 → 200 + `{content, ok, isError}`，写一条 `allow` 审计；
//! - 非只读动作 → 202 + `approvalId`，**不执行**；确认后才执行，取消写 `deny` 审计；
//! - 令牌一次性，过期 410、归属不匹配 400、重放 410（裁决记录落库，重启后仍是 410）；
//! - 审计 `kind=tool`、`subject=<plugin>:<tool>`、`meta.source=page`。审计直接查临时库。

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

/// 每次调用都写一条插件日志的 wasm：日志是**可观察副作用**，用来证明 202 没有执行工具。
fn logging_wat() -> &'static str {
    r#"(module
  (import "lumen" "host_call"
    (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 1024) "log")
  (data (i32.const 1040) "{}")
  (data (i32.const 1100) "{\22ok\22:true}")
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 2048))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (drop (call $host_call
      (i32.const 1024) (i32.const 3)
      (i32.const 1040) (i32.const 2)
      (i32.const 3000) (i32.const 512)))
    (i64.or (i64.shl (i64.const 1100) (i64.const 32)) (i64.const 11))))"#
}

/// `demo` 插件：一个只读工具 `demo_greet`、一个可写工具 `demo_write`；
/// 页面 `main` 两个都声明，其中 `demo_write` 写进 `confirm`。
fn write_plugin(plugins_dir: &Path, id: &str) {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "{id}"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = ["log"]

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
actions = ["{id}_greet", "{id}_write"]
confirm = ["{id}_write"]
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), logging_wat()).unwrap();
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
    assert_eq!(page["actions"], json!(["demo_greet", "demo_write"]));
    assert_eq!(page["confirm"], json!(["demo_write"]));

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
        "/api/plugins/demo/pages/main/actions/demo_nope",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("没有声明动作 `demo_nope`"),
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

fn approval_id(body: &Value) -> String {
    body["approvalId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("202 响应必须带 approvalId：{body}"))
        .to_string()
}

async fn audit_rows(store: &Store, subject: &str) -> Vec<lumen_core::models::ApprovalEvent> {
    store
        .list_audit(AuditFilter {
            kind: Some("tool".into()),
            subject: Some(subject.into()),
            ..AuditFilter::new(50)
        })
        .await
        .expect("查审计")
}

// ---------------------------------------------------------------------------
// 非只读动作：先 202、不执行；确认后只执行一次
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mutating_action_requires_approval_then_executes() {
    let (_dir, app, store) = fixture().await;
    assert_eq!(
        store.count_plugin_logs("demo", None).await.unwrap(),
        0,
        "夹具起始没有插件日志"
    );

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write",
        json!({ "args": { "n": 1 }, "sessionId": "sess-approve" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["needsApproval"], true, "{body}");
    let id = approval_id(&body);
    assert_eq!(body["plugin"], "demo");
    assert_eq!(body["page"], "main");
    assert_eq!(body["tool"], "demo_write");
    assert_eq!(body["args"], json!({ "n": 1 }));
    assert_eq!(body["spec"]["name"], "demo_write");
    assert_eq!(body["expiresInSec"], 120);
    assert_eq!(
        store.count_plugin_logs("demo", None).await.unwrap(),
        0,
        "发令牌不能执行工具（副作用不该发生）"
    );

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"], "demo");
    assert_eq!(body["page"], "main");
    assert_eq!(body["tool"], "demo_write");
    assert_eq!(body["ok"], true, "{body}");
    assert!(
        body["content"]
            .as_str()
            .unwrap_or_default()
            .contains("\"ok\": true"),
        "{body}"
    );
    assert_eq!(
        store.count_plugin_logs("demo", None).await.unwrap(),
        1,
        "确认后工具只执行一次"
    );

    let rows = audit_rows(&store, "demo:demo_write").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.action, "allow");
    assert_eq!(row.session_id.as_deref(), Some("sess-approve"));
    assert_eq!(row.note.as_deref(), Some("插件页面动作：main（已确认）"));
    let meta: Value =
        serde_json::from_str(row.meta.as_deref().unwrap_or("{}")).expect("meta 是 JSON");
    assert_eq!(meta["source"], "page");
    assert_eq!(meta["pluginId"], "demo");
    assert_eq!(meta["page"], "main");
    assert_eq!(meta["approvalId"], id);

    // 令牌一次性：同一个 approvalId 再来一次是 410「已裁决」（库里的 resolved_at 是事实），
    // 且不会第二次执行。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("已经裁决过"),
        "410 的文案要说清楚「已裁决」：{body}"
    );
    assert_eq!(store.count_plugin_logs("demo", None).await.unwrap(), 1);
}

// ---------------------------------------------------------------------------
// 取消：写 deny 审计，副作用不发生
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancelled_mutating_action_writes_deny_audit() {
    let (_dir, app, store) = fixture().await;
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write",
        json!({ "args": {}, "sessionId": "sess-cancel" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = approval_id(&body);

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["cancelled"], true);
    assert_eq!(
        store.count_plugin_logs("demo", None).await.unwrap(),
        0,
        "取消后工具不能执行"
    );

    let rows = audit_rows(&store, "demo:demo_write").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.action, "deny");
    assert_eq!(row.session_id.as_deref(), Some("sess-cancel"));
    assert_eq!(row.note.as_deref(), Some("插件页面动作：main（用户取消）"));
    let meta: Value =
        serde_json::from_str(row.meta.as_deref().unwrap_or("{}")).expect("meta 是 JSON");
    assert_eq!(meta["source"], "page");
    assert_eq!(meta["approvalId"], id);

    // 取消也消耗令牌。
    let (status, _) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "取消也是「已裁决」，回 410");
}

// ---------------------------------------------------------------------------
// 过期 / 归属校验
// ---------------------------------------------------------------------------

#[tokio::test]
async fn expired_or_mismatched_approval_is_rejected() {
    let (_dir, app, store) = fixture().await;

    // 过期：410，文案要求重新触发。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write",
        json!({ "args": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = approval_id(&body);
    assert!(
        lumen_api::routes::plugins::expire_page_approval_for_test(&store, &id).await,
        "测试令牌必须存在"
    );
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("确认已过期，请重新触发"),
        "{body}"
    );
    assert_eq!(store.count_plugin_logs("demo", None).await.unwrap(), 0);

    // 归属不匹配：400，且令牌已被消耗，换回正确 URL 也不能再用。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write",
        json!({ "args": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let id = approval_id(&body);
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/other/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("确认令牌与插件/页面/工具不匹配"),
        "{body}"
    );
    let (status, _) = send(
        &app,
        "POST",
        "/api/plugins/demo/pages/main/actions/demo_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::GONE,
        "令牌一次性，错配也消耗（消耗 = 库里有 resolved_at，再见是 410）"
    );
    assert_eq!(store.count_plugin_logs("demo", None).await.unwrap(), 0);
}
