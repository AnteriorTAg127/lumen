//! 页面动作令牌**落库**的契约：跨进程重启仍然有效。
//!
//! 这组用例只关心一件事——令牌的状态是数据库里的事实，不是进程内存：
//!
//! - 发令牌 → 同一进程确认：200（落库没有改变正常路径）；
//! - 发令牌 → **重启**（关掉 Store、用同一 data-dir 重建 AppState）→ 确认：仍 200；
//! - 发令牌 → 过期（直接改库里的 `expires_at`）→ 确认：410，文案点明过期；
//! - 从没发过的 `pa_…` → 确认：400（与「已裁决」区分开）；
//! - 同一令牌裁决两次（中间重启一次）→ 第二次 410：`resolved_at` 是持久事实。
//!
//! 「重启」在测试里的做法：丢掉路由与 Store，用同一个 data 目录重新 `Store::open`
//! 并重建 `AppState`。SQLite 的 WAL 允许前后两个连接短暂共存，所以顺序不是关键。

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
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "page-action-persistence-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 每次调用写一条插件日志的 wasm：确认成功后能看出工具**真的执行了**。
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

const PLUGIN: &str = "persist";

/// 用同一个 data 目录起一套新的 Store + AppState：等价于「进程重启」。
async fn boot(dir: &TempDir) -> (Store, Router) {
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    if !config.plugins_dir.join(PLUGIN).exists() {
        write_plugin(&config.plugins_dir, PLUGIN);
    }
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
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
    (store, app)
}

struct System {
    dir: TempDir,
    store: Store,
    app: Router,
}

impl System {
    async fn new() -> Self {
        let dir = TempDir(
            std::env::temp_dir().join(format!("lumen-page-action-persist-{}", ids::new_id())),
        );
        let (store, app) = boot(&dir).await;
        Self { dir, store, app }
    }

    /// 真正重启：换掉路由（旧 AppState 连带它的 Store 句柄一起丢）与测试手里那份 Store。
    async fn restart(&mut self) {
        let (store, app) = boot(&self.dir).await;
        self.store = store;
        self.app = app;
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

/// 发一条令牌，返回 `approvalId`。
async fn issue(app: &Router) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("/api/plugins/{PLUGIN}/pages/main/actions/{PLUGIN}_write"),
        json!({ "args": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    body["approvalId"].as_str().expect("approvalId").to_string()
}

async fn confirm(app: &Router, id: &str) -> (StatusCode, Value) {
    send(
        app,
        "POST",
        &format!("/api/plugins/{PLUGIN}/pages/main/actions/{PLUGIN}_write/confirm"),
        json!({ "approvalId": id, "approve": true }),
    )
    .await
}

async fn pending_ids(app: &Router) -> Vec<String> {
    let (status, body) = send(app, "GET", "/api/plugins/page-actions/pending", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"]
        .as_array()
        .expect("items 是数组")
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn issued_token_confirms_in_same_process() {
    let system = System::new().await;
    let id = issue(&system.app).await;
    assert!(id.starts_with("pa_"), "{id}");
    assert!(
        pending_ids(&system.app).await.contains(&id),
        "刚发的令牌要在账本里"
    );

    let (status, body) = confirm(&system.app, &id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        system.store.count_plugin_logs(PLUGIN, None).await.unwrap(),
        1,
        "确认后工具执行一次"
    );
    assert!(
        !pending_ids(&system.app).await.contains(&id),
        "裁决过的令牌从账本消失"
    );
}

#[tokio::test]
async fn token_survives_restart_and_still_confirms() {
    let mut system = System::new().await;
    let id = issue(&system.app).await;

    system.restart().await;

    // 令牌落库：重启后账本还看得见它，也还能确认。
    assert!(
        pending_ids(&system.app).await.contains(&id),
        "重启后未确认的令牌仍在账本里"
    );
    let (status, body) = confirm(&system.app, &id).await;
    assert_eq!(status, StatusCode::OK, "重启后仍应能确认：{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        system.store.count_plugin_logs(PLUGIN, None).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn expired_token_is_410_with_expiry_wording() {
    let system = System::new().await;
    let id = issue(&system.app).await;
    // 直接改库里的 expires_at：等 120 秒不现实，而过期判据就是这一列。
    assert!(
        lumen_api::routes::plugins::expire_page_approval_for_test(&system.store, &id).await,
        "测试辅助必须能找到刚发的令牌"
    );

    let (status, body) = confirm(&system.app, &id).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "gone", "{body}");
    let text = body["error"].as_str().unwrap_or_default();
    assert!(
        text.contains("过期") || text.contains("已失效"),
        "410 的文案要说清楚过期：{body}"
    );
    assert_eq!(
        system.store.count_plugin_logs(PLUGIN, None).await.unwrap(),
        0,
        "过期令牌不能执行"
    );
}

#[tokio::test]
async fn unknown_token_is_400() {
    let system = System::new().await;
    let (status, body) = confirm(&system.app, "pa_never_issued_0000").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("确认令牌不存在或已被使用"),
        "{body}"
    );
}

#[tokio::test]
async fn second_adjudication_is_410_even_after_restart() {
    let mut system = System::new().await;
    let id = issue(&system.app).await;

    let (status, body) = confirm(&system.app, &id).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 「已经裁决过」现在是库里的 resolved_at：重启之后依然是 410，不是 400。
    system.restart().await;
    let (status, body) = confirm(&system.app, &id).await;
    assert_eq!(status, StatusCode::GONE, "重启后重放仍是 410：{body}");
    assert_eq!(body["code"], "gone", "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("已经裁决过"),
        "{body}"
    );
    assert_eq!(
        system.store.count_plugin_logs(PLUGIN, None).await.unwrap(),
        1,
        "第二次裁决绝不能执行工具"
    );
}
