//! 能力授权在 HTTP 层的契约：
//!
//! - 装了声明 `http` 的插件但没授权 → 列表里 `status = "blocked"`，`grants.pending` 含 `http`，
//!   页面 409（工具也注册不上，这条由 `lumen-plugins` 的集成测试钉住）；
//! - `POST /plugins/{id}/grants` 一次成功，返回的 `plugin.status` 立刻变 `loaded`——
//!   「授权 = 生效」，不需要重启进程，也不需要再调一次重载；
//! - 撤销之后回到 `blocked`；给没声明的能力授权 400。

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

const TOKEN: &str = "plugin-grants-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能加载、什么都不做的 wasm：这里测的是闸门与路由，不是 wasm 行为。
fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

/// 在 `<data>/plugins/<id>/` 写一个声明了 permissions / 工具 / 页面的插件。
fn write_plugin(plugins_dir: &Path, id: &str, permissions: &[&str]) -> PathBuf {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let perms = permissions
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = format!(
        r#"id = "{id}"
name = "{id}"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = [{perms}]

[[tools]]
name = "{id}_ping"
description = "探针"
read_only = true
dangerous = false
parameters = {{ type = "object", properties = {{}}, required = [] }}

[[pages]]
name = "main"
title = "首页"
entry = "index.html"
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
    std::fs::write(dir.join("index.html"), "<h1>netdemo</h1>").unwrap();
    dir
}

async fn fixture() -> (TempDir, Router) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-grants-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    // 走真实接线：`plugins_bridge::new` 就是服务端用的那条路（store + 200ms 缓存）。
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, "netdemo", &["http", "kv"]);
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app)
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

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// 授权 → loaded，撤销 → blocked，事件留痕。
#[tokio::test]
async fn granting_http_flips_the_plugin_to_loaded() {
    let (_dir, app) = fixture().await;

    // 1) 未授权：扫描得出来，但 blocked，pending 里点名 http。
    let (status, body) = send(&app, "GET", "/api/plugins/grants", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "netdemo")
        .expect("netdemo 应该在授权视图里");
    assert_eq!(item["status"], "blocked");
    assert_eq!(strings(&item["pending"]), vec!["http".to_string()]);
    assert_eq!(strings(&item["granted"]), vec!["kv".to_string()]);
    assert_eq!(
        strings(&item["declared"]),
        vec!["http".to_string(), "kv".to_string()]
    );

    // 页面也不给看：409 而不是 404（插件在，只是没授权）。
    let (status, body) = send(&app, "GET", "/api/plugins/netdemo/pages", Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // 2) 授权 http：返回的 plugin.status 立刻是 loaded。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/netdemo/grants",
        json!({ "capability": "http", "grant": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"]["status"], "loaded");
    assert_eq!(body["plugin"]["lastError"], Value::Null);
    assert!(strings(&body["grants"]["pending"]).is_empty());
    assert_eq!(
        strings(&body["grants"]["granted"]),
        vec!["http".to_string(), "kv".to_string()]
    );

    // 授权后页面可访问。
    let (status, _body) = send(&app, "GET", "/api/plugins/netdemo/pages", Value::Null).await;
    assert_eq!(status, StatusCode::OK);

    // 3) 审计：kv 是 auto（默认授予的首次落库），http 是 grant（谁做的记在 note 里）。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/netdemo/grants/events",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = body["events"].as_array().unwrap();
    let actions = events
        .iter()
        .map(|event| {
            (
                event["capability"].as_str().unwrap_or_default().to_string(),
                event["action"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        actions.contains(&("kv".to_string(), "auto".to_string())),
        "{actions:?}"
    );
    assert!(
        actions.contains(&("http".to_string(), "grant".to_string())),
        "{actions:?}"
    );
    assert_eq!(events[0]["note"], "api");

    // 4) 撤销：又回到 blocked。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/netdemo/grants",
        json!({ "capability": "http", "grant": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"]["status"], "blocked");
    assert_eq!(
        strings(&body["grants"]["pending"]),
        vec!["http".to_string()]
    );
}

/// 只授予「清单里声明过的能力」：给没声明的 / 不认识的能力授权都是 400。
#[tokio::test]
async fn granting_an_undeclared_capability_is_a_bad_request() {
    let (_dir, app) = fixture().await;

    // kv 已声明——但这里测 http 之外的：给一个没声明的 log。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/netdemo/grants",
        json!({ "capability": "log", "grant": true }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("没有声明能力"),
        "错误里应说明清单没声明：{body}"
    );

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/netdemo/grants",
        json!({ "capability": "fs", "grant": true }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // 空 capability 也不该当成「授权全部」。
    let (status, _body) = send(
        &app,
        "POST",
        "/api/plugins/netdemo/grants",
        json!({ "capability": "", "grant": true }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
