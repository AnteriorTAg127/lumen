//! 待确认收件箱（`GET /api/approvals/inbox`）：
//!
//! - 把工具审批与插件页面动作合成一张表，`counts` 分开数；
//! - 两个来源的 `resolve.allow` / `resolve.deny` 都指向统一的 `POST /api/approvals/resolve`，
//!   `body` 里直接带好 `id` 与 `decision`；
//! - 工具审批也有 `expiresAt` / `remainingMs`（0.53 起工具审批带 TTL）；
//! - 已过期的不进 `items`（对过期项发 resolve 只会拿到 410）；
//! - `detail` 先脱敏再截断：`apiKey` / `Authorization` 这类键与 `sk-` 前缀的值都不外露；
//! - 纯只读：连查两次不改令牌表，也不清过期项；
//! - 0.56.0 删掉了旧的 `GET /api/approvals`（0.55.0 的收口壳）：它现在回 404，
//!   收件箱是**唯一**读待确认的路径；
//! - `?include=request` 才带原始 `ApprovalRequest`（聊天页审批弹窗要 `preview`），
//!   默认响应仍然只有脱敏后的 `detail`。
//!
//! 页面动作的令牌表是进程内的静态 map，同一个测试二进制里的用例共享它；工具审批则挂在
//! 每个用例自己的 `AgentService` 上。所以这里用一个进程级互斥把用例串起来，并在需要
//! 空表的用例开头先清掉别人留下的令牌。

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::{approvals::ApprovalHub, AgentService};
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids, models::ApprovalRequest};
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tokio::sync::{Mutex, MutexGuard};
use tower::ServiceExt;

const TOKEN: &str = "approvals-inbox-fixture";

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

/// 每个用例一套独立的 store / agent / 插件目录；`plugin_id` 用来把令牌隔开。
async fn fixture(plugin_id: &str) -> (TempDir, Router, Arc<ApprovalHub>) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-approvals-inbox-{}", ids::new_id())));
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
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app, approvals)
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

async fn inbox(app: &Router) -> Value {
    let (status, body) = send(app, "GET", "/api/approvals/inbox", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// 用例之间串行：令牌表是进程级静态的，并行跑会互相看见。
fn gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

async fn locked() -> MutexGuard<'static, ()> {
    gate().lock().await
}

/// 清掉令牌表里所有残留（前面用例失败时留下的也算），让空收件箱断言可重复。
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
            // 过期项回 410，但同样已经从表里摘掉，这里只关心清空。
            assert!(
                status == StatusCode::OK || status == StatusCode::GONE,
                "{body}"
            );
        }
    }
}

/// 发一个页面动作令牌，返回 202 里的 `approvalId`。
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

fn tool_approval(id: &str, tool: &str, args: Value, created_at: &str) -> ApprovalRequest {
    ApprovalRequest {
        id: id.into(),
        session_id: "sess-inbox".into(),
        call_id: "call-inbox".into(),
        tool: tool.into(),
        arguments: args,
        reason: Some("需要写文件".into()),
        preview: None,
        created_at: created_at.into(),
    }
}

// ---------------------------------------------------------------------------
// 空收件箱：items 为空数组，两个计数都是 0
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_inbox_reports_zero_counts() {
    let _guard = locked().await;
    let (_dir, app, _approvals) = fixture("inboxempty").await;
    clear_page_actions(&app).await;

    let view = inbox(&app).await;
    assert_eq!(view["items"], json!([]), "{view}");
    assert_eq!(view["counts"], json!({ "tool": 0, "page": 0 }), "{view}");
}

// ---------------------------------------------------------------------------
// 只有页面动作：source=page、标题/对象正确，resolve 指向现有 confirm / cancel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn page_action_points_at_confirm_and_cancel() {
    let _guard = locked().await;
    let (_dir, app, _approvals) = fixture("inboxpage").await;
    clear_page_actions(&app).await;

    let id = issue(&app, "inboxpage", Some("sess-inbox")).await;
    let view = inbox(&app).await;
    assert_eq!(view["counts"], json!({ "tool": 0, "page": 1 }), "{view}");

    let items = view["items"].as_array().expect("items 必须是数组");
    assert_eq!(items.len(), 1, "{view}");
    let item = &items[0];
    assert_eq!(item["source"], "page", "{item}");
    assert_eq!(item["id"], json!(id), "{item}");
    assert_eq!(item["title"], "插件页面动作：main", "{item}");
    assert_eq!(item["subject"], "inboxpage:inboxpage_write", "{item}");
    assert_eq!(item["sessionId"], "sess-inbox", "{item}");
    // 会话不存在时如实回 null，不 500。
    assert_eq!(item["sessionTitle"], Value::Null, "{item}");
    assert_eq!(item["resolve"]["allow"]["method"], "POST", "{item}");
    assert_eq!(
        item["resolve"]["allow"]["path"], "/api/approvals/resolve",
        "{item}"
    );
    assert_eq!(
        item["resolve"]["allow"]["body"],
        json!({ "id": id, "decision": "allow" }),
        "{item}"
    );
    assert_eq!(item["resolve"]["deny"]["method"], "POST", "{item}");
    assert_eq!(
        item["resolve"]["deny"]["path"], "/api/approvals/resolve",
        "{item}"
    );
    assert_eq!(
        item["resolve"]["deny"]["body"],
        json!({ "id": id, "decision": "deny" }),
        "{item}"
    );
    assert!(
        item["remainingMs"].as_u64().unwrap() > 0,
        "刚发的令牌剩余时间必须为正：{item}"
    );
    assert!(item["expiresAt"].is_string(), "{item}");
    assert!(item["createdAt"].is_string(), "{item}");

    // 纯只读：再查一次，令牌还在账本里（GET 没有顺手清掉或消耗它）。
    let again = inbox(&app).await;
    assert_eq!(again["counts"], json!({ "tool": 0, "page": 1 }), "{again}");
    let (status, ledger) = send(
        &app,
        "GET",
        "/api/plugins/page-actions/pending",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ledger}");
    assert!(
        ledger["items"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == json!(id))),
        "GET 收件箱不能改动令牌表：{ledger}"
    );
    clear_page_actions(&app).await;
}

// ---------------------------------------------------------------------------
// 工具审批：detail 脱敏后再截断，响应体里不得出现密钥原文
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tool_detail_is_redacted() {
    let _guard = locked().await;
    let (_dir, app, approvals) = fixture("inboxtool").await;

    let request = tool_approval(
        "ap-inbox-secret",
        "write_file",
        json!({
            "path": "notes.md",
            "apiKey": "sk-live-abcdef",
            "Authorization": "Bearer top-secret",
            "nested": { "token": "tok-1", "safe": "ok" },
            "list": ["ghp_123456", "plain"],
        }),
        "2026-12-01T00:00:00.000Z",
    );
    let _rx = approvals.register(request);

    let view = inbox(&app).await;
    assert_eq!(view["counts"], json!({ "tool": 1, "page": 0 }), "{view}");
    let item = &view["items"][0];
    assert_eq!(item["source"], "tool", "{item}");
    assert_eq!(item["id"], "ap-inbox-secret", "{item}");
    assert_eq!(item["subject"], "write_file", "{item}");
    assert_eq!(item["title"], "write_file · 需要写文件", "{item}");
    assert_eq!(item["resolve"]["allow"]["method"], "POST", "{item}");
    assert_eq!(
        item["resolve"]["allow"]["path"], "/api/approvals/resolve",
        "{item}"
    );
    assert_eq!(
        item["resolve"]["allow"]["body"],
        json!({ "id": "ap-inbox-secret", "decision": "allow" }),
        "{item}"
    );
    assert_eq!(
        item["resolve"]["deny"]["body"],
        json!({ "id": "ap-inbox-secret", "decision": "deny" }),
        "{item}"
    );

    let detail = item["detail"].as_str().expect("detail 是字符串");
    assert!(detail.contains("••••"), "命中的键必须被遮掉：{detail}");
    assert!(
        !detail.contains("sk-live"),
        "密钥原文不能出现在 detail：{detail}"
    );
    assert!(!detail.contains("top-secret"), "{detail}");
    assert!(!detail.contains("tok-1"), "{detail}");
    assert!(!detail.contains("ghp_123456"), "{detail}");
    assert!(detail.contains("notes.md"), "非敏感值要保留：{detail}");

    let raw = view.to_string();
    assert!(!raw.contains("sk-live"), "响应体里不能出现密钥：{raw}");
    assert!(!raw.contains("top-secret"), "{raw}");
    assert!(!raw.contains("ghp_"), "{raw}");
}

// ---------------------------------------------------------------------------
// 排序：两个来源混在一起也按 createdAt 升序
// ---------------------------------------------------------------------------

#[tokio::test]
async fn items_are_sorted_by_created_at() {
    let _guard = locked().await;
    let (_dir, app, approvals) = fixture("inboxsort").await;
    clear_page_actions(&app).await;

    let newer = tool_approval("ap-newer", "shell", json!({}), "2026-12-01T00:00:20.000Z");
    let older = tool_approval("ap-older", "shell", json!({}), "2026-12-01T00:00:10.000Z");
    let _newer_rx = approvals.register(newer);
    let _older_rx = approvals.register(older);

    let view = inbox(&app).await;
    let ids: Vec<&str> = view["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["source"] == "tool")
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(ids, ["ap-older", "ap-newer"], "最老的在前：{view}");
    assert_eq!(view["counts"], json!({ "tool": 2, "page": 0 }), "{view}");
}

// ---------------------------------------------------------------------------
// 工具审批的到期时间与 resolve 载荷（0.53 契约）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tool_item_exposes_expiry_and_resolve_payload() {
    let _guard = locked().await;
    let (_dir, app, approvals) = fixture("inboxexpiry").await;
    clear_page_actions(&app).await;

    let _rx = approvals.register(tool_approval(
        "ap-inbox-expiry",
        "write_file",
        json!({ "path": "notes.md" }),
        "2026-12-01T00:00:00.000Z",
    ));

    let view = inbox(&app).await;
    let items = view["items"].as_array().expect("items 必须是数组");
    let item = items
        .iter()
        .find(|item| item["id"] == json!("ap-inbox-expiry"))
        .unwrap_or_else(|| panic!("工具审批必须出现在收件箱里：{view}"));

    let expires_at = item["expiresAt"]
        .as_str()
        .unwrap_or_else(|| panic!("source=tool 的 expiresAt 必须有值：{item}"));
    assert!(
        chrono::DateTime::parse_from_rfc3339(expires_at).is_ok(),
        "expiresAt 必须是 RFC3339：{expires_at}"
    );
    let remaining = item["remainingMs"]
        .as_u64()
        .unwrap_or_else(|| panic!("source=tool 的 remainingMs 必须有值：{item}"));
    assert!(
        remaining > 0 && remaining <= 600_000,
        "默认 TTL 600 秒内的剩余毫秒应当在 (0, 600000]：{remaining}"
    );

    assert_eq!(item["resolve"]["allow"]["method"], "POST", "{item}");
    assert_eq!(
        item["resolve"]["allow"]["path"], "/api/approvals/resolve",
        "{item}"
    );
    assert_eq!(
        item["resolve"]["allow"]["body"]["decision"], "allow",
        "{item}"
    );
    assert_eq!(
        item["resolve"]["allow"]["body"]["id"], "ap-inbox-expiry",
        "{item}"
    );
    assert_eq!(
        item["resolve"]["deny"]["body"]["decision"], "deny",
        "{item}"
    );
}

#[tokio::test]
async fn resolved_tool_approval_disappears_from_inbox() {
    let _guard = locked().await;
    let (_dir, app, approvals) = fixture("inboxgone").await;
    clear_page_actions(&app).await;

    let rx = approvals.register(tool_approval(
        "ap-inbox-gone",
        "write_file",
        json!({}),
        "2026-12-01T00:00:00.000Z",
    ));
    assert_eq!(inbox(&app).await["counts"], json!({ "tool": 1, "page": 0 }));

    // 裁决掉之后就该从收件箱消失（过期项同理：`pending()` 不返回，这里再按 expiresAt 挡一次）。
    assert!(approvals.resolve("ap-inbox-gone", lumen_core::models::ApprovalDecision::Deny));
    assert_eq!(
        lumen_agent::approvals::ApprovalHub::wait(rx, std::time::Duration::from_millis(50)).await,
        lumen_core::models::ApprovalDecision::Deny
    );
    let view = inbox(&app).await;
    assert_eq!(view["counts"], json!({ "tool": 0, "page": 0 }), "{view}");
}

#[tokio::test]
async fn inbox_filters_by_source_and_rejects_unknown() {
    let _guard = locked().await;
    let (dir, app, _hub) = fixture("filtdemo").await;
    clear_page_actions(&app).await;

    // 播种一条页面动作待确认
    let _id = issue(&app, "filtdemo", None).await;

    let only_tool = send(&app, "GET", "/api/approvals/inbox?source=tool", Value::Null).await;
    assert_eq!(only_tool.0, StatusCode::OK);
    assert_eq!(only_tool.1["counts"]["page"], 0);
    assert_eq!(only_tool.1["items"].as_array().unwrap().len(), 0);
    assert_eq!(only_tool.1["source"], "tool");

    let only_page = send(&app, "GET", "/api/approvals/inbox?source=page", Value::Null).await;
    assert_eq!(only_page.0, StatusCode::OK);
    assert_eq!(only_page.1["counts"]["page"], 1);
    assert_eq!(only_page.1["items"].as_array().unwrap().len(), 1);
    assert_eq!(only_page.1["items"][0]["source"], "page");

    let all = send(&app, "GET", "/api/approvals/inbox", Value::Null).await;
    assert_eq!(all.1["source"], "all");
    assert_eq!(all.1["counts"]["page"], 1);

    let bad = send(
        &app,
        "GET",
        "/api/approvals/inbox?source=weird",
        Value::Null,
    )
    .await;
    assert_eq!(bad.0, StatusCode::BAD_REQUEST);
    assert!(bad.1["error"]
        .as_str()
        .unwrap_or_default()
        .contains("source"));

    clear_page_actions(&app).await;
    drop(dir);
}

// ---------------------------------------------------------------------------
// 0.56.0：`GET /api/approvals` 已删除，读待确认只剩收件箱
// ---------------------------------------------------------------------------

/// 打旧读端点并断言它**真的没了**：404（不是 405 的「方法不对」）、body 是统一
/// 错误对象 `code: "not_found"`；既不是收件箱信封，也不是空数组，更不再带
/// `deprecated` / `replacement` 迁移信号。
async fn assert_legacy_get_is_gone(app: &Router) {
    let (status, body) = send(app, "GET", "/api/approvals", Value::Null).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "旧端点必须 404（不是 405，也不是空数组）：{body}"
    );
    assert_eq!(body["code"], "not_found", "404 走统一错误口径：{body}");
    assert!(body.get("items").is_none(), "不能回退成收件箱信封：{body}");
    assert!(
        body.get("deprecated").is_none() && body.get("replacement").is_none(),
        "迁移信号随端点一起删除：{body}"
    );
}

/// 有挂起审批时旧端点也是 404：删的是读路径，不是「没数据才 404」。
/// 同一批数据必须还能从收件箱读到——收件箱才是唯一读路径。
#[tokio::test]
async fn legacy_get_is_404_while_pending_items_exist() {
    let _guard = locked().await;
    let (dir, app, approvals) = fixture("legacy404").await;
    clear_page_actions(&app).await;
    let page = issue(&app, "legacy404", None).await;
    let _rx = approvals.register(tool_approval(
        "ap-legacy-404",
        "write_file",
        json!({ "path": "notes.md" }),
        "2026-12-01T00:00:00.000Z",
    ));

    assert_legacy_get_is_gone(&app).await;

    // 工具审批：旧的 GET 原本只给这一类，现在只有收件箱给。
    let (status, tool_only) =
        send(&app, "GET", "/api/approvals/inbox?source=tool", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{tool_only}");
    assert_eq!(
        tool_only["counts"],
        json!({ "tool": 1, "page": 0 }),
        "{tool_only}"
    );
    assert_eq!(tool_only["source"], "tool", "{tool_only}");
    let items = tool_only["items"].as_array().expect("items 必须是数组");
    assert_eq!(items.len(), 1, "{tool_only}");
    assert_eq!(items[0]["id"], "ap-legacy-404", "{tool_only}");
    assert_eq!(items[0]["source"], "tool", "{tool_only}");
    assert_eq!(items[0]["subject"], "write_file", "{tool_only}");

    // 全量收件箱：页面动作也在里面，那是旧端点从来没有的一类。
    let all = inbox(&app).await;
    assert_eq!(all["counts"], json!({ "tool": 1, "page": 1 }), "{all}");
    assert_eq!(all["source"], "all", "{all}");
    let ids: Vec<&str> = all["items"]
        .as_array()
        .expect("items 必须是数组")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.contains(&"ap-legacy-404"), "{all}");
    assert!(
        ids.contains(&page.as_str()),
        "页面动作 {page} 也要在收件箱里：{all}"
    );

    clear_page_actions(&app).await;
    drop(dir);
}

/// 空表时同样是 404：不是「回一个空信封」。
#[tokio::test]
async fn legacy_get_is_404_when_nothing_pending() {
    let _guard = locked().await;
    let (dir, app, _hub) = fixture("legacy404empty").await;
    clear_page_actions(&app).await;

    assert_legacy_get_is_gone(&app).await;

    // 收件箱照旧 200 + 空表。
    let (status, body) = send(&app, "GET", "/api/approvals/inbox?source=tool", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], json!([]), "{body}");
    assert_eq!(body["counts"], json!({ "tool": 0, "page": 0 }), "{body}");

    drop(dir);
}

#[tokio::test]
async fn include_request_is_opt_in_and_detail_stays_redacted() {
    let _guard = locked().await;
    let (dir, app, approvals) = fixture("includerequest").await;
    clear_page_actions(&app).await;
    let _rx = approvals.register(tool_approval(
        "ap-include-request",
        "write_file",
        json!({ "path": "notes.md", "apiKey": "sk-live-abcdef" }),
        "2026-12-01T00:00:00.000Z",
    ));

    // 默认：收件箱只给脱敏摘要，不带原始请求。
    let plain = inbox(&app).await;
    let item = &plain["items"][0];
    assert!(item.get("request").is_none(), "默认不带原文：{item}");
    assert!(!plain.to_string().contains("sk-live"), "{plain}");

    // 显式要：工具项多一份 ApprovalRequest，聊天页审批弹窗靠它拿 preview / arguments。
    let (status, body) = send(
        &app,
        "GET",
        "/api/approvals/inbox?source=tool&include=request",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = &body["items"][0];
    assert_eq!(item["request"]["id"], "ap-include-request", "{item}");
    assert_eq!(item["request"]["tool"], "write_file", "{item}");
    assert_eq!(item["request"]["arguments"]["path"], "notes.md", "{item}");
    assert_eq!(item["request"]["callId"], "call-inbox", "{item}");
    assert!(
        !item["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("sk-live"),
        "detail 仍然脱敏：{item}"
    );

    let bad = send(
        &app,
        "GET",
        "/api/approvals/inbox?include=everything",
        Value::Null,
    )
    .await;
    assert_eq!(bad.0, StatusCode::BAD_REQUEST, "{:?}", bad.1);
    assert!(bad.1["error"]
        .as_str()
        .unwrap_or_default()
        .contains("include"));

    drop(dir);
}
