//! 多仓库收藏的 HTTP 契约：
//!
//! - `PATCH /api/settings` 保存的地址按规范化结果回写（去重、丢弃非法值）；
//! - `GET /api/plugins/market/repos` 逐个探测：好仓库可达，坏路径只标红不拖垮整份响应。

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
use lumen_plugins::{registry::RegistryIndex, PluginHost};
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "plugin-market-repos-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能被索引扫描到的最小 wasm（本测试只关心索引，不实例化插件）。
fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

fn write_plugin(root: &Path, id: &str, version: &str) -> PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nwasm = \"plugin.wasm\"\n"
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
    dir
}

async fn fixture() -> (TempDir, Router, PathBuf) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-market-repos-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    let sources = dir.0.join("repo");
    std::fs::create_dir_all(&sources).unwrap();
    (dir, app, sources)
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
async fn market_repos_lists_reachable_and_broken_repos() {
    let (dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    // 等价于 `lumen plugin index <repo> --name 收藏测试仓库`。
    let index = RegistryIndex::build(&repo, Some("收藏测试仓库".into())).unwrap();
    index.write(&repo.join("index.json")).unwrap();

    let missing = dir.0.join("missing-repo");
    let repo_url = repo.display().to_string();
    let missing_url = missing.display().to_string();

    // 保存时顺带验证规范化：重复地址与相对路径都不该进入配置。
    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({
            "plugins": {
                "marketRepos": [repo_url, missing_url, repo_url, "relative/dir"],
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["plugins"]["marketRepos"],
        json!([repo_url, missing_url]),
        "{body}"
    );

    let (status, body) = send(&app, "GET", "/api/plugins/market/repos", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let repos = body["repos"].as_array().expect("repos 必须是数组");
    assert_eq!(repos.len(), 2, "{body}");

    assert_eq!(repos[0]["url"], repo_url, "{body}");
    assert_eq!(repos[0]["kind"], "local", "{body}");
    assert_eq!(repos[0]["name"], "收藏测试仓库", "{body}");
    assert_eq!(repos[0]["reachable"], true, "{body}");
    assert_eq!(repos[0]["plugins"], 1, "{body}");
    assert_eq!(repos[0]["error"], Value::Null, "{body}");

    assert_eq!(repos[1]["url"], missing_url, "{body}");
    assert_eq!(repos[1]["kind"], "local", "{body}");
    assert_eq!(repos[1]["reachable"], false, "{body}");
    assert_eq!(repos[1]["plugins"], 0, "{body}");
    let error = repos[1]["error"].as_str().expect("坏仓库必须带 error");
    assert!(error.contains("读取仓库索引失败"), "{error}");
}
