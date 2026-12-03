//! 待确认页面动作的宿主侧账本：
//!
//! - `GET /api/plugins/page-actions/pending` 列出所有还能裁决的令牌（最老的在前、`remainingMs >= 0`），
//!   过期与已裁决的不在列表里（SQL 就筛掉了），GET 也不改任何状态；
//! - `POST /api/plugins/page-actions/{id}/cancel` 撤回一条：`{ok,id,cancelled}` + 一条 `deny` 审计；
//! - 不存在 → 404「确认号不存在或已处理」，已过期 → 410「确认号已过期」。
//!
//! 令牌表是进程内的静态 map，同一个测试二进制里的用例共享它。所以每个用例都用**自己的插件 id**
//! 建夹具，断言只在「本插件那几条」上做，谁也看不见别人的令牌。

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
use lumen_core::{config::AppConfig, ids, models::ApprovalEvent};
use lumen_mcp::McpManager;
use lumen_store::{AuditFilter, Store};
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "page-action-pending-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 一个只会 `host_call("log")` 的 wasm：可写工具跑没跑过，看插件日志条数就知道。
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

/// `{id}_write` 是需要宿主确认的非只读工具，页面 `main` 把它写进 `confirm`。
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
name = "{id}_write"
description = "会写东西"
read_only = false
dangerous = false
parameters = {{ type = "object", properties = {{}}, required = [] }}

[[pages]]
name = "main"
title = "首页"
entry = "index.html"
actions = ["{id}_write"]
confirm = ["{id}_write"]
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), logging_wat()).unwrap();
    std::fs::write(dir.join("index.html"), "<h1>page</h1>").unwrap();
}

/// 每个用例一个插件 id：令牌表是进程级静态的，靠 id 把断言隔开。
async fn fixture(plugin_id: &str) -> (TempDir, Router, Store) {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-page-pending-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, plugin_id);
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

/// 发一个令牌，返回 202 里的 `approvalId`。
async fn issue(app: &Router, plugin: &str, session: Option<&str>) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("/api/plugins/{plugin}/pages/main/actions/{plugin}_write"),
        json!({ "args": {}, "sessionId": session }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    body["approvalId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("202 响应必须带 approvalId：{body}"))
        .to_string()
}

async fn pending(app: &Router) -> Value {
    let (status, body) = send(app, "GET", "/api/plugins/page-actions/pending", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// 只看本插件那几条：同进程里别的用例也在往同一张表里放令牌。
fn rows_of(view: &Value, plugin: &str) -> Vec<Value> {
    view["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items 必须是数组：{view}"))
        .iter()
        .filter(|row| row["plugin"] == json!(plugin))
        .cloned()
        .collect()
}

fn has_id(view: &Value, id: &str) -> bool {
    view["items"]
        .as_array()
        .map(|rows| rows.iter().any(|row| row["id"] == json!(id)))
        .unwrap_or(false)
}

async fn audit_rows(store: &Store, subject: &str) -> Vec<ApprovalEvent> {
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
// 列表：202 之后看得见，字段齐、最老的在前、剩余时间 > 0
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pending_list_shows_issued_token() {
    let (_dir, app, _store) = fixture("pend").await;

    let older = issue(&app, "pend", Some("sess-pending")).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let newer = issue(&app, "pend", None).await;

    let view = pending(&app).await;
    assert_eq!(view["ttlMs"], 120_000, "{view}");
    assert_eq!(view["max"], 50, "{view}");
    assert!(
        view["items"].as_array().is_some(),
        "pending 必须是对象且含 items 数组：{view}"
    );

    let rows = rows_of(&view, "pend");
    assert_eq!(rows.len(), 2, "两条令牌都该在账本里：{view}");
    // 最老的在前：先发的 `older` 拍在 `newer` 前面。
    assert_eq!(rows[0]["id"], json!(older), "{view}");
    assert_eq!(rows[1]["id"], json!(newer), "{view}");
    assert!(
        rows[0]["ageMs"].as_u64().unwrap() >= rows[1]["ageMs"].as_u64().unwrap(),
        "items 必须按 created 升序（最老的在前）：{view}"
    );

    let row = &rows[0];
    assert_eq!(row["plugin"], "pend");
    assert_eq!(row["page"], "main");
    assert_eq!(row["tool"], "pend_write");
    assert_eq!(row["sessionId"], "sess-pending");
    let remaining = row["remainingMs"].as_u64().expect("remainingMs 是数字");
    assert!(remaining > 0, "刚发的令牌剩余时间必须为正：{row}");
    assert!(remaining <= 120_000, "剩余时间不能超过 TTL：{row}");
    // 没带 sessionId 的那条如实回 null，别伪造成空串。
    assert_eq!(rows[1]["sessionId"], Value::Null, "{view}");

    // 列表只读：连查两次，条目数与 id 都不变（GET 不清过期项、也不动 created）。
    let again = pending(&app).await;
    assert_eq!(rows_of(&again, "pend").len(), 2, "{again}");
    assert!(has_id(&again, &older) && has_id(&again, &newer), "{again}");

    // 令牌在库里：确认一次就写 resolved_at，账本里立刻少一条。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/pend/pages/main/actions/pend_write/confirm",
        json!({ "approvalId": older, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = pending(&app).await;
    assert_eq!(rows_of(&after, "pend").len(), 1, "{after}");
    assert!(!has_id(&after, &older), "{after}");
}

// ---------------------------------------------------------------------------
// 撤回：列表里消失，审计多一条 deny（带自定义 note）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_removes_token_and_writes_deny_audit() {
    let (_dir, app, store) = fixture("canc").await;
    let id = issue(&app, "canc", Some("sess-cancel")).await;
    assert!(has_id(&pending(&app).await, &id), "刚发的令牌必须在账本里");

    let (status, body) = send(
        &app,
        "POST",
        &format!("/api/plugins/page-actions/{id}/cancel"),
        json!({ "note": "换了参数重发" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["id"], json!(id), "{body}");
    assert_eq!(body["cancelled"], true, "{body}");

    let view = pending(&app).await;
    assert!(
        rows_of(&view, "canc").is_empty(),
        "撤回之后本插件的账本必须清空：{view}"
    );
    assert!(!has_id(&view, &id), "{view}");

    let rows = audit_rows(&store, "canc:canc_write").await;
    assert_eq!(rows.len(), 1, "撤回只写一条审计：{rows:?}");
    let row = &rows[0];
    assert_eq!(row.kind, "tool");
    assert_eq!(row.action, "deny");
    assert_eq!(row.subject, "canc:canc_write");
    assert_eq!(row.session_id.as_deref(), Some("sess-cancel"));
    assert_eq!(
        row.note.as_deref(),
        Some("插件页面动作：main（已取消） · 换了参数重发")
    );
    let meta: Value =
        serde_json::from_str(row.meta.as_deref().unwrap_or("{}")).expect("meta 是 JSON");
    assert_eq!(
        meta,
        json!({ "source": "page", "approvalId": id, "plugin": "canc", "page": "main" })
    );

    // 撤回消耗令牌：再来一次 confirm 是 410「已裁决」，工具也没执行。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/canc/pages/main/actions/canc_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");
    assert_eq!(store.count_plugin_logs("canc", None).await.unwrap(), 0);

    // 再撤一次：已经处理过 → 404，不会重复写审计。
    let (status, body) = send(
        &app,
        "POST",
        &format!("/api/plugins/page-actions/{id}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(audit_rows(&store, "canc:canc_write").await.len(), 1);
}

// ---------------------------------------------------------------------------
// 不存在的 404 / 过期的 410
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_unknown_is_404_and_expired_is_410() {
    let (_dir, app, store) = fixture("expd").await;

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/page-actions/pa_does_not_exist/cancel",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        body["error"].as_str().unwrap_or_default(),
        "确认号不存在或已处理",
        "{body}"
    );
    assert_eq!(body["code"], "not_found", "{body}");
    assert!(
        audit_rows(&store, "expd:expd_write").await.is_empty(),
        "撤回一个不存在的号不该写审计"
    );

    // 过期：410 且文案点明「过期」，和 404 的「不存在」区分开。
    let id = issue(&app, "expd", None).await;
    assert!(
        lumen_api::routes::plugins::expire_page_approval_for_test(&store, &id).await,
        "测试令牌必须存在"
    );
    let (status, body) = send(
        &app,
        "POST",
        &format!("/api/plugins/page-actions/{id}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(
        body["error"].as_str().unwrap_or_default(),
        "确认号已过期",
        "{body}"
    );
    assert_eq!(body["code"], "gone", "{body}");
    assert!(!has_id(&pending(&app).await, &id), "过期令牌同样被摘掉");
    assert_eq!(store.count_plugin_logs("expd", None).await.unwrap(), 0);

    // 过期撤回也不写 deny：这条从来没被执行过，但也没人「撤回」它——
    // 410 只说明它作废了，账本上留一行 allow/deny 反而会误导。
    assert!(audit_rows(&store, "expd:expd_write").await.is_empty());
}
