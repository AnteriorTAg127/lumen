//! `GET /plugins/{id}/config/history/{file}/diff` 的 HTTP 契约：
//!
//! - 响应形状固定 `{plugin, diff: {file, other, changes, unchanged}}`；
//! - `?against` 缺省 `current`，也接受某份快照的文件名；别的值 → 400；
//! - 历史为空（或这份文件不在历史里）→ 404，与读单版一致；
//! - 密钥只在清单里 `secret = true` 的键上掩码，响应体里不能出现明文。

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

const TOKEN: &str = "plugin-config-diff-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

/// 两个配置项的插件：`api_key` 是密钥、`mode` 是好观察的枚举。
fn write_plugin(plugins_dir: &Path, id: &str) {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "Diff"
version = "0.1.0"
wasm = "plugin.wasm"

[[config]]
key = "api_key"
kind = "string"
secret = true

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
}

async fn fixture() -> (TempDir, Router) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-config-diff-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, "kinds");
    write_plugin(&config.plugins_dir, "blank");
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

fn change<'a>(diff: &'a Value, key: &str) -> &'a Value {
    diff["changes"]
        .as_array()
        .and_then(|changes| changes.iter().find(|change| change["key"] == json!(key)))
        .unwrap_or_else(|| panic!("差异里应有 `{key}`：{diff}"))
}

/// 落两次配置，返回 `(旧的快照文件名, 新的快照文件名)`。
async fn two_versions(app: &Router) -> (String, String) {
    let (status, body) = send(
        app,
        "PUT",
        "/api/plugins/kinds/config",
        json!({ "values": { "api_key": "sk-plain-1", "mode": "fast" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(
        app,
        "PUT",
        "/api/plugins/kinds/config",
        json!({ "values": { "api_key": "sk-plain-1", "mode": "thorough" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(app, "GET", "/api/plugins/kinds/config/history", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let versions = body["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "两次不同的保存应留两条快照：{body}");
    let newer = versions[0]["file"].as_str().unwrap().to_string();
    let older = versions[1]["file"].as_str().unwrap().to_string();
    (older, newer)
}

#[tokio::test]
async fn diff_against_current_reports_changed_keys() {
    let (_dir, app) = fixture().await;
    let (older, newer) = two_versions(&app).await;

    // 旧的那版 vs 当前：mode 从 fast 改成了 thorough。
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/kinds/config/history/{older}/diff"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"], json!("kinds"));
    let diff = &body["diff"];
    assert_eq!(diff["file"], json!(older), "file 是请求路径里那一版");
    assert_eq!(diff["other"], json!("current"), "缺省比当前配置");
    assert_eq!(change(diff, "mode")["before"], json!("fast"));
    assert_eq!(change(diff, "mode")["after"], json!("thorough"));
    assert_eq!(change(diff, "mode")["secret"], json!(false));
    assert_eq!(diff["unchanged"], json!(["api_key"]));

    // 最新那版 vs 当前：刚提交的值，没有变化。
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/kinds/config/history/{newer}/diff?against=current"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["diff"]["changes"], json!([]), "{body}");
    assert_eq!(body["diff"]["other"], json!("current"));

    // 报错里也不能带明文密钥。
    let text = serde_json::to_string(&body).unwrap();
    assert!(!text.contains("sk-plain-1"), "响应体泄露了密钥：{text}");
}

#[tokio::test]
async fn diff_between_two_snapshots_keeps_chronological_order() {
    let (_dir, app) = fixture().await;
    let (older, newer) = two_versions(&app).await;

    // 请求「较新那版」但对照方是较旧的：标签跟着请求走，before/after 按时间。
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/kinds/config/history/{newer}/diff?against={older}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let diff = &body["diff"];
    assert_eq!(diff["file"], json!(newer));
    assert_eq!(diff["other"], json!(older));
    assert_eq!(
        change(diff, "mode")["before"],
        json!("fast"),
        "before 恒取较旧"
    );
    assert_eq!(change(diff, "mode")["after"], json!("thorough"));
    // 密钥两侧都是同一个值，落进 unchanged（不带取值）。
    assert_eq!(diff["unchanged"], json!(["api_key"]));
    assert!(!serde_json::to_string(diff).unwrap().contains("sk-plain-1"));
}

#[tokio::test]
async fn diff_rejects_unknown_against_and_missing_versions() {
    let (_dir, app) = fixture().await;
    let (_older, newer) = two_versions(&app).await;

    // 名字合规但不存在 → 400（`against` 只能是 current 或某份快照）。
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/kinds/config/history/{newer}/diff?against=nope.json"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("没有历史版本"),
        "{body}"
    );

    // 带 `..` 的文件名：挡住路径穿越，同样是 400。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/kinds/config/history/a..json/diff",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("非法"),
        "应以「非法文件名」拒绝：{body}"
    );

    // 没有历史的插件：404，和读单版一致。
    let (status, body) = send(
        &app,
        "GET",
        "/api/plugins/blank/config/history/20200101T000000000Z-aaaaaa.json/diff",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // 插件不存在：也是 404。
    let (status, _) = send(
        &app,
        "GET",
        "/api/plugins/nobody/config/history/x.json/diff",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
