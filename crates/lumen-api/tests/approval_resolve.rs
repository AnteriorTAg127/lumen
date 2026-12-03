//! 统一裁决端点 `POST /api/approvals/resolve`：工具审批与页面动作走同一条路径。
//!
//! 契约（0.53.0，前端已按此写）：
//! - 请求 `{id, decision: allow|deny, scope?: once|always}`；
//! - 成功 200 `{id, source, decision, state:"resolved"}`；
//! - 未知 id → 404 `{error, code:"not_found"}`；
//! - 已过期 → 410 `{error, code:"gone"}`；
//! - 非法 decision → 400。
//!
//! 页面动作的令牌表是进程内静态 map，所以用例之间用进程级互斥串行，事后再清表。

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::{approvals::ApprovalHub, AgentService};
use lumen_api::AppState;
use lumen_core::{
    config::AppConfig,
    ids,
    models::{ApprovalDecision, ApprovalRequest},
};
use lumen_mcp::McpManager;
use lumen_store::{AuditFilter, Store};
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tokio::sync::{Mutex, MutexGuard};
use tower::ServiceExt;

const TOKEN: &str = "approval-resolve-fixture";

/// 工具审批的 TTL 环境变量：过期用例靠它把 TTL 压到 1 秒。
const TTL_ENV: &str = "LUMEN_APPROVAL_TTL_SECS";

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
    approvals: Arc<ApprovalHub>,
}

/// 每个用例一套独立的 store / agent / 插件目录；`plugin_id` 用来把令牌隔开。
async fn fixture(plugin_id: &str) -> Fixture {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-approval-resolve-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let approvals = Arc::clone(&agent.approvals);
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
        approvals,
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
    let (status, view) = send(app, "GET", "/api/plugins/page-actions/pending", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    for item in view["items"].as_array().cloned().unwrap_or_default() {
        if let Some(id) = item["id"].as_str() {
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
}

/// 发一个页面动作令牌，返回 202 里的 `approvalId`（`pa_` 前缀）。
async fn issue(app: &Router, plugin: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("/api/plugins/{plugin}/pages/main/actions/{plugin}_write"),
        json!({ "args": {}, "sessionId": "sess-resolve" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    body["approvalId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("202 响应必须带 approvalId：{body}"))
        .to_string()
}

fn tool_approval(id: &str, tool: &str) -> ApprovalRequest {
    ApprovalRequest {
        id: id.into(),
        session_id: "sess-resolve".into(),
        call_id: "call-resolve".into(),
        tool: tool.into(),
        arguments: json!({ "path": "notes.md" }),
        reason: Some("需要写文件".into()),
        preview: None,
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }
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

async fn resolve(app: &Router, body: Value) -> (StatusCode, Value) {
    send(app, "POST", "/api/approvals/resolve", body).await
}

/// 环境变量守卫：用例结束（含 panic）时把 TTL 环境变量恢复原样。
struct TtlEnv(Option<std::ffi::OsString>);

impl TtlEnv {
    fn set(secs: &str) -> Self {
        let previous = std::env::var_os(TTL_ENV);
        std::env::set_var(TTL_ENV, secs);
        TtlEnv(previous)
    }
}

impl Drop for TtlEnv {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => std::env::set_var(TTL_ENV, value),
            None => std::env::remove_var(TTL_ENV),
        }
    }
}

// ---------------------------------------------------------------------------
// 页面动作 allow：令牌换成一次执行，审计记 allow，旧 confirm 再来一次 410
// ---------------------------------------------------------------------------

#[tokio::test]
async fn page_action_allow_resolves_and_consumes_token() {
    let _guard = locked().await;
    let fixture = fixture("resolvepage").await;
    clear_page_actions(&fixture.app).await;
    let id = issue(&fixture.app, "resolvepage").await;
    assert!(id.starts_with("pa_"), "页面动作 id 必须带 pa_ 前缀：{id}");

    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": id, "decision": "allow", "scope": "once" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "id": id,
            "source": "page",
            "decision": "allow",
            "state": "resolved",
        }),
        "{body}"
    );

    // 工具真的执行了一次，审计里是一条 allow，note 是「已确认」。
    assert_eq!(
        fixture
            .store
            .count_plugin_logs("resolvepage", None)
            .await
            .unwrap(),
        1,
        "allow 必须把令牌换成一次执行"
    );
    let rows = audit_rows(&fixture.store, "resolvepage:resolvepage_write").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].action, "allow");
    assert_eq!(
        rows[0].note.as_deref(),
        Some("插件页面动作：main（已确认）")
    );
    let meta: Value = serde_json::from_str(rows[0].meta.as_deref().unwrap_or("{}")).unwrap();
    assert_eq!(meta["source"], "page");
    assert_eq!(meta["approvalId"], json!(id));

    // 令牌已经换了：旧 confirm 端点再来一次是 410（这条待确认已经裁决过）。
    let (status, body) = send(
        &fixture.app,
        "POST",
        "/api/plugins/resolvepage/pages/main/actions/resolvepage_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");

    // 统一端点自己再来一次则是 404（这条审批已经不存在了）。
    let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "allow" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found", "{body}");
    assert_eq!(
        fixture
            .store
            .count_plugin_logs("resolvepage", None)
            .await
            .unwrap(),
        1,
        "令牌一次性：不能第二次执行"
    );
}

// ---------------------------------------------------------------------------
// 页面动作 deny：令牌作废 + 写 deny 审计，副作用不发生
// ---------------------------------------------------------------------------

#[tokio::test]
async fn page_action_deny_cancels_and_writes_deny_audit() {
    let _guard = locked().await;
    let fixture = fixture("resolvedeny").await;
    clear_page_actions(&fixture.app).await;
    let id = issue(&fixture.app, "resolvedeny").await;

    let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "deny" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "page", "{body}");
    assert_eq!(body["decision"], "deny", "{body}");
    assert_eq!(body["state"], "resolved", "{body}");

    assert_eq!(
        fixture
            .store
            .count_plugin_logs("resolvedeny", None)
            .await
            .unwrap(),
        0,
        "deny 之后工具不能执行"
    );
    let rows = audit_rows(&fixture.store, "resolvedeny:resolvedeny_write").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].action, "deny");
    assert_eq!(
        rows[0].note.as_deref(),
        Some("插件页面动作：main（用户取消）")
    );
    let meta: Value = serde_json::from_str(rows[0].meta.as_deref().unwrap_or("{}")).unwrap();
    assert_eq!(meta["approvalId"], json!(id));

    // 令牌作废：再裁决一次是 404；旧 confirm 端点则明确回 410「已经裁决过」。
    let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "allow" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = send(
        &fixture.app,
        "POST",
        "/api/plugins/resolvedeny/pages/main/actions/resolvedeny_write/confirm",
        json!({ "approvalId": id, "approve": true }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");
}

// ---------------------------------------------------------------------------
// 工具审批：allow + scope=always 唤醒等待方，并且记进会话白名单
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tool_approval_allow_with_always_scope_wakes_waiter() {
    let _guard = locked().await;
    let fixture = fixture("resolvetool").await;
    let rx = fixture
        .approvals
        .register(tool_approval("ap-resolve-tool", "write_file"));
    let id = "ap-resolve-tool";

    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": id, "decision": "allow", "scope": "always" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "id": "ap-resolve-tool",
            "source": "tool",
            "decision": "allow",
            "state": "resolved",
        }),
        "{body}"
    );
    assert_eq!(
        ApprovalHub::wait(rx, Duration::from_millis(500)).await,
        ApprovalDecision::AlwaysAllow,
        "scope=always 等价原来的 AlwaysAllow"
    );
    assert!(fixture
        .approvals
        .is_always_allowed("sess-resolve", "write_file"));

    // 二次裁决 404。
    let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "deny" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found", "{body}");
}

/// 缺省 `scope` 等于 `once`：等待方拿到的是普通的 Approve，不是 AlwaysAllow。
#[tokio::test]
async fn tool_approval_defaults_to_once_scope() {
    let _guard = locked().await;
    let fixture = fixture("resolveonce").await;
    let rx = fixture
        .approvals
        .register(tool_approval("ap-resolve-once", "shell"));

    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": "ap-resolve-once", "decision": "allow" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "tool", "{body}");
    assert_eq!(
        ApprovalHub::wait(rx, Duration::from_millis(500)).await,
        ApprovalDecision::Approve
    );
    assert!(!fixture.approvals.is_always_allowed("sess-resolve", "shell"));

    // 旧端点仍然能用（前端可能还有旧路径），内部走同一段逻辑。
    let rx = fixture
        .approvals
        .register(tool_approval("ap-legacy", "shell"));
    let (status, body) = send(
        &fixture.app,
        "POST",
        "/api/approvals/ap-legacy",
        json!({ "decision": "approve", "note": "旧路径" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["decision"], "allow", "{body}");
    assert_eq!(
        ApprovalHub::wait(rx, Duration::from_millis(500)).await,
        ApprovalDecision::Approve
    );
}

// ---------------------------------------------------------------------------
// 未知 id → 404、非法 decision → 400
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unknown_id_is_404_with_not_found_code() {
    let _guard = locked().await;
    let fixture = fixture("resolvenone").await;

    for id in ["ap-does-not-exist", "pa_does-not-exist"] {
        let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "allow" })).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {body}");
        assert_eq!(body["code"], "not_found", "{id}: {body}");
        assert!(
            body["error"].as_str().is_some_and(|text| !text.is_empty()),
            "{id}: {body}"
        );
    }
}

#[tokio::test]
async fn invalid_decision_or_scope_is_400() {
    let _guard = locked().await;
    let fixture = fixture("resolvebad").await;

    let (status, body) =
        resolve(&fixture.app, json!({ "id": "ap-any", "decision": "maybe" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = resolve(&fixture.app, json!({ "id": "ap-any" })).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "缺 decision 也是 400：{body}"
    );

    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": "ap-any", "decision": "allow", "scope": "sometimes" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// ---------------------------------------------------------------------------
// 过期 → 410 Gone
// ---------------------------------------------------------------------------

#[tokio::test]
async fn expired_tool_approval_is_410_gone() {
    let _guard = locked().await;
    // TTL 读到 1 秒，等 1.5 秒再裁决：必须回 410 而不是 404。
    let _ttl = TtlEnv::set("1");
    let fixture = fixture("resolveexpired").await;
    let _rx = fixture
        .approvals
        .register(tool_approval("ap-resolve-expired", "write_file"));

    tokio::time::sleep(Duration::from_millis(1_500)).await;

    let (status, body) = resolve(
        &fixture.app,
        json!({ "id": "ap-resolve-expired", "decision": "allow" }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|text| text.contains("过期")),
        "410 的文案要说清楚过期：{body}"
    );
}

/// 页面动作的令牌过期同样回 410（走 `expire_page_approval_for_test` 造过期）。
#[tokio::test]
async fn expired_page_action_is_410_gone() {
    let _guard = locked().await;
    let fixture = fixture("resolvepageexp").await;
    clear_page_actions(&fixture.app).await;
    let id = issue(&fixture.app, "resolvepageexp").await;
    assert!(
        lumen_api::routes::plugins::expire_page_approval_for_test(&fixture.store, &id).await,
        "测试辅助必须能找到刚发的令牌"
    );

    let (status, body) = resolve(&fixture.app, json!({ "id": id, "decision": "allow" })).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");
    assert_eq!(
        fixture
            .store
            .count_plugin_logs("resolvepageexp", None)
            .await
            .unwrap(),
        0,
        "过期令牌不能被执行"
    );
}
