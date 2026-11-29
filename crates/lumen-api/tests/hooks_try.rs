//! 插件钩子试跑接口的契约：
//!
//! - 未知钩子点 → 400；
//! - 插件没有声明这个钩子 → 400，文案含「没有声明」；
//! - 声明了的钩子真的执行一次 wasm，返回 allow/deny、耗时与原始 JSON。
//!
//! 夹具插件用 WAT 直接写，和 `crates/lumen-plugins/tests/hooks.rs` 同一套导出。

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "hooks-try-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 「`lumen_invoke` 一律返回同一段文本」的 WAT 插件。
fn reply_wat(reply: &str) -> String {
    let bytes = reply.as_bytes();
    let data: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 2048) "{data}")
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.extend_i32_u (i32.const {})))))"#,
        bytes.len()
    )
}

/// 起一个装了夹具插件的实例：`fixture` 只声明 `tool.before`，返回 deny。
async fn fixture_app() -> (TempDir, Router) {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-hooks-try-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    let plugin_dir = config.plugins_dir.join("fixture");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.wasm"),
        reply_wat(r#"{"action":"deny","reason":"夹具拒绝"}"#),
    )
    .unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "id = \"fixture\"\nname = \"夹具\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n\n[[hooks]]\nname = \"tool.before\"\n",
    )
    .unwrap();

    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app)
}

async fn send(app: &Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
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
async fn hook_try_reports_allow_deny_and_bad_requests() {
    let (_dir, app) = fixture_app().await;

    // 1) 未知钩子点：400，不落到插件。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.middle/try",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("未知钩子点"),
        "{body}"
    );

    // 2) 插件没有声明：400，文案要能直接告诉作者缺哪一行。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.after/try",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("没有声明"),
        "{body}"
    );

    // 3) 声明了的钩子：真的执行 wasm，deny 带理由、耗时与原始 JSON。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"], "fixture");
    assert_eq!(body["point"], "tool.before");
    assert_eq!(body["allowed"], false);
    assert_eq!(body["deniedBy"], "fixture");
    assert_eq!(body["reason"], "夹具拒绝");
    assert!(body["latencyMs"].as_u64().is_some(), "{body}");
    assert!(
        body["raw"]
            .as_str()
            .unwrap_or_default()
            .contains(r#""deny""#),
        "{body}"
    );

    // 4) 声明面：GET 返回 {id, hooks:[{name,label}]}。
    let (status, body) = send(&app, "GET", "/api/plugins/fixture/hooks", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "fixture");
    assert_eq!(body["hooks"][0]["name"], "tool.before");
    assert_eq!(body["hooks"][0]["label"], "工具调用前");
}
