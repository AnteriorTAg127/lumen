//! 钩子调用记录的 HTTP 契约：
//!
//! - `GET /api/plugins/{id}/hook-log` 返回 `{plugin, items, capacity}`，没跑过就是空数组
//!   （这是「装了钩子但还没触发」的正常状态，不是 404）；
//! - `point` 非法 → 400，文案列出四个可用值；
//! - 真跑一次 `deny` 之后能查到那条记录（形状与结局都对得上），`DELETE` 之后又空，
//!   而且 `DELETE` 幂等（第二次 `cleared` 还是 0）。
//!
//! 夹具插件用 WAT 直接写，和 `crates/lumen-api/tests/hooks_try.rs` 同一套导出。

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
use lumen_plugins::hook_log::HOOK_LOG_CAP;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "plugin-hook-log-fixture";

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
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-hook-log-api-{}", ids::new_id())));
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
async fn empty_list_has_the_documented_shape() {
    let (_dir, app) = fixture_app().await;

    let (status, body) = send(&app, "GET", "/api/plugins/fixture/hook-log", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"], "fixture");
    assert_eq!(body["capacity"], HOOK_LOG_CAP);
    assert_eq!(body["items"], Value::Array(vec![]), "{body}");

    // 只会声明了 `tool.before`：按别的点过滤仍是空列表（不是 404、不是 400）。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/fixture/hook-log?point=turn.after&limit=5",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], Value::Array(vec![]), "{body}");

    // 清空幂等：一条都没有也回 200 与 0。
    let (status, body) = send(&app, "DELETE", "/api/plugins/fixture/hook-log", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "fixture");
    assert_eq!(body["cleared"], 0, "{body}");
}

#[tokio::test]
async fn unknown_point_is_400() {
    let (_dir, app) = fixture_app().await;

    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/fixture/hook-log?point=tool.mid",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("未知钩子点 `tool.mid`"), "{body}");
    for point in ["tool.before", "tool.after", "turn.before", "turn.after"] {
        assert!(error.contains(point), "文案要列出 {point}：{body}");
    }
}

#[tokio::test]
async fn deny_is_recorded_and_clear_is_idempotent() {
    let (_dir, app) = fixture_app().await;

    // 用现成的「试跑」入口真跑一次 wasm：它走的就是 `PluginHost::call_hook`。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deniedBy"], "fixture", "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins/fixture/hook-log?limit=5", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 1, "{body}");
    let call = &items[0];
    assert_eq!(call["plugin"], "fixture");
    assert_eq!(call["point"], "tool.before");
    assert_eq!(call["verdict"], "deny");
    assert_eq!(call["note"], "夹具拒绝");
    assert!(call["id"].as_u64().is_some(), "{body}");
    assert!(call["micros"].as_u64().is_some(), "{body}");
    assert!(call["payloadBytes"].as_u64().is_some(), "{body}");
    assert!(call["payloadKeys"].is_array(), "{body}");

    let (status, body) = send(&app, "DELETE", "/api/plugins/fixture/hook-log", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 1, "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins/fixture/hook-log", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], Value::Array(vec![]), "{body}");

    // 幂等：再清一次还是 200 / 0。
    let (status, body) = send(&app, "DELETE", "/api/plugins/fixture/hook-log", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 0, "{body}");
}
