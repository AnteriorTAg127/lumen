//! 页面动作的 `scope` 语义：`always` 是**强校验 400**，且被拒的请求**不消费**令牌。
//!
//! 为什么单独一个文件：`approval_resolve.rs` 钉的是裁决成功/失败的正常路径，这里钉的是
//! 「被拒绝的请求不能有副作用」。页面动作令牌是进程内静态 `HashMap` 且一次性
//! （`resolve_page_action` 先摘掉再校验），校验位置一错就会把用户待确认的动作吃掉——
//! 一次 `always` 误请求不该让用户白点一次「允许」。
//!
//! 令牌表是进程级静态的，所以用例之间用互斥锁串行，事后再清表。

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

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
use tokio::sync::{Mutex, MutexGuard};
use tower::ServiceExt;

const TOKEN: &str = "page-action-scope-fixture";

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

struct Fixture {
    _dir: TempDir,
    app: Router,
    store: Store,
}

/// 每个用例一套独立的 store / agent / 插件目录；`plugin_id` 用来把令牌隔开。
async fn fixture(plugin_id: &str) -> Fixture {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-page-scope-{}", ids::new_id())));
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
    Fixture {
        _dir: dir,
        app,
        store,
    }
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

/// 用例之间串行：令牌表是进程级静态的，并行跑会互相看见。
fn gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

async fn locked() -> MutexGuard<'static, ()> {
    gate().lock().await
}

async fn clear_page_actions(app: &Router) {
    for id in pending_ids(app).await {
        let (status, body) = send(
            app,
            "POST",
            &format!("/api/plugins/page-actions/{id}/cancel"),
            json!({}),
        )
        .await;
        assert!(
            status == StatusCode::OK || status == StatusCode::GONE,
            "{body}"
        );
    }
}

/// 账本里当前挂着的令牌 id（`GET /pages-actions/pending` 是纯只读，调用它不会消费令牌）。
async fn pending_ids(app: &Router) -> Vec<String> {
    let (status, view) = send(app, "GET", "/api/plugins/page-actions/pending", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// 发一个页面动作令牌，返回 202 里的 `approvalId`（`pa_` 前缀）。
async fn issue(app: &Router, plugin: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("/api/plugins/{plugin}/pages/main/actions/{plugin}_write"),
        json!({ "args": {}, "sessionId": "sess-scope" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    body["approvalId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("202 响应必须带 approvalId：{body}"))
        .to_string()
}

async fn resolve(app: &Router, body: Value) -> (StatusCode, Value) {
    send(app, "POST", "/api/approvals/resolve", body).await
}

async fn executed(app: &Fixture, plugin: &str) -> i64 {
    app.store.count_plugin_logs(plugin, None).await.unwrap()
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
// 单条 always：400 文案说清「一次性 / 改用 once」，令牌一个字节都不动
// ---------------------------------------------------------------------------

#[tokio::test]
async fn page_action_always_is_400_and_keeps_the_token_usable() {
    let _guard = locked().await;
    let fixture = fixture("scopekeep").await;
    clear_page_actions(&fixture.app).await;
    let id = issue(&fixture.app, "scopekeep").await;

    // 1) 单条统一入口：always 一律 400，文案同时点明「一次性」与「改用 once」。
    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": id, "decision": "allow", "scope": "always" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "bad_request", "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("一次性"), "文案要说清令牌一次性：{error}");
    assert!(error.contains("once"), "文案要给出替代 scope：{error}");

    // 2) 拒绝不消费令牌：账本里还在、没有任何副作用、也没有写审计。
    assert!(
        pending_ids(&fixture.app).await.contains(&id),
        "被拒的 always 不能把令牌摘掉"
    );
    assert_eq!(executed(&fixture, "scopekeep").await, 0, "被拒就不能执行");
    assert!(
        audit_rows(&fixture.store, "scopekeep:scopekeep_write")
            .await
            .is_empty(),
        "被拒的请求不写审计"
    );

    // 3) deny 也带 always 一样 400——页面动作根本没有「批量/持续拒绝」这种授权形态。
    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": id, "decision": "deny", "scope": "always" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "bad_request", "{body}");

    // 4) 旧端点 `always_allow` 映射成同一个 Scope::Always：同样 400，同样不消费。
    let (status, body) = send(
        &fixture.app,
        "POST",
        &format!("/api/approvals/{id}"),
        json!({ "decision": "always_allow" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(pending_ids(&fixture.app).await.contains(&id), "{body}");

    // 5) 同一个令牌随后用 once 必须能用——这正是「校验在取令牌之前」的证据。
    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": id, "decision": "allow", "scope": "once" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "page", "{body}");
    assert_eq!(body["state"], "resolved", "{body}");
    assert_eq!(executed(&fixture, "scopekeep").await, 1, "once 执行一次");
    let rows = audit_rows(&fixture.store, "scopekeep:scopekeep_write").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].action, "allow");
}

// ---------------------------------------------------------------------------
// 收件箱：页面动作条目靠既有 `source="page"` 说明「只有 once」，不新增冗余布尔
// ---------------------------------------------------------------------------

#[tokio::test]
async fn inbox_page_item_marks_source_page_and_offers_once_only() {
    let _guard = locked().await;
    let fixture = fixture("scopeinbox").await;
    clear_page_actions(&fixture.app).await;
    let id = issue(&fixture.app, "scopeinbox").await;

    let (status, view) = send(
        &fixture.app,
        "GET",
        "/api/approvals/inbox?source=page",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let items = view["items"].as_array().expect("items 必须是数组");
    let item = items
        .iter()
        .find(|item| item["id"] == json!(id))
        .unwrap_or_else(|| panic!("收件箱必须列出刚发的令牌：{view}"));

    // `source` 是既有字段，也是「别画『始终允许』」的唯一信号：不新增 canAlways。
    assert_eq!(item["source"], "page", "{item}");
    assert!(
        item.get("canAlways").is_none(),
        "不新增冗余布尔：page 已经隐含 always 不可用：{item}"
    );
    // 现成的 resolve 调用只带 `{id, decision}`，不带 scope —— 缺省就是 once。
    assert_eq!(
        item["resolve"]["allow"]["body"],
        json!({ "id": id, "decision": "allow" }),
        "{item}"
    );
    assert!(
        item["resolve"]["allow"]["body"].get("scope").is_none(),
        "{item}"
    );

    // 通用前端若自作聪明往这份 body 里加 `scope: "always"`，拿到的是 400 而不是执行。
    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": id, "decision": "allow", "scope": "always" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        pending_ids(&fixture.app).await.contains(&id),
        "收件箱那条还在：被拒的 always 不消费令牌"
    );

    // 照抄收件箱给的 body（不带 scope）则成功。
    let (status, body) = resolve(&fixture.app, item["resolve"]["allow"]["body"].clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(executed(&fixture, "scopeinbox").await, 1);
}

// ---------------------------------------------------------------------------
// 批量 always：整批 400（语义与单条一致），且一条都不执行、令牌仍可用
// ---------------------------------------------------------------------------

#[tokio::test]
async fn batch_always_with_page_action_is_400_and_keeps_token() {
    let _guard = locked().await;
    let fixture = fixture("scopebatch").await;
    clear_page_actions(&fixture.app).await;
    let id = issue(&fixture.app, "scopebatch").await;

    let (status, body) = send(
        &fixture.app,
        "POST",
        "/api/approvals/resolve-batch",
        json!({ "ids": [id, "pa_scopebatch_missing"], "decision": "allow", "scope": "always" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "bad_request", "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|text| text.contains("一次性")),
        "批量文案同样要说清令牌一次性：{body}"
    );

    // 整批在进循环前就被拒：两条都没执行，令牌还在。
    assert_eq!(executed(&fixture, "scopebatch").await, 0);
    assert!(pending_ids(&fixture.app).await.contains(&id));

    // 改成 once 的单条裁决立刻能用（批量被拒没有吃掉令牌）。
    let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "allow" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(executed(&fixture, "scopebatch").await, 1);
}
