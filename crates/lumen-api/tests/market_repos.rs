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
use lumen_plugins::{
    registry::{generate_signing_key, RegistryIndex},
    PluginHost,
};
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

/// 巡检报告：一个可达 + 一个不可达 → `total:2` / `reachable:1`。
///
/// 可达的那个索引是签过名的，但设置里没有信任公钥（默认不强制验签），
/// 所以档位落在 `unverified`——与市场列表 `signature.trust` 同一套语义。
#[tokio::test]
async fn market_health_summarizes_reachability_and_trust() {
    let (dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    let (secret, _public) = generate_signing_key();
    let mut index = RegistryIndex::build(&repo, Some("巡检仓库".into())).unwrap();
    index.sign(&secret).unwrap();
    index.write(&repo.join("index.json")).unwrap();

    let missing = dir.0.join("missing-repo");
    let repo_url = repo.display().to_string();
    let missing_url = missing.display().to_string();
    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({ "plugins": { "marketRepos": [repo_url, missing_url] } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins/market/health", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["checkedAt"].is_string(), "{body}");
    assert_eq!(body["repos"].as_array().map(Vec::len), Some(2), "{body}");
    // 签名但未强制验签：signed 为真、档位 unverified，不算进 unsigned，也不算 trusted。
    assert_eq!(
        body["summary"],
        json!({ "total": 2, "reachable": 1, "stale": 0, "unsigned": 0, "trusted": 0 }),
        "{body}"
    );

    let good = &body["repos"][0];
    assert_eq!(good["reachable"], true, "{body}");
    assert_eq!(good["plugins"], 1, "{body}");
    assert_eq!(good["signed"], true, "{body}");
    assert_eq!(good["trust"], "unverified", "{body}");
    assert_eq!(good["stale"], false, "{body}");
    assert_eq!(good["entryIssues"], 0, "{body}");
    assert_eq!(good["error"], Value::Null, "{body}");
    assert!(good["generatedAt"].is_string(), "{body}");

    let bad = &body["repos"][1];
    assert_eq!(bad["reachable"], false, "{body}");
    assert_eq!(bad["plugins"], 0, "{body}");
    assert_eq!(bad["signed"], false, "{body}");
    assert_eq!(bad["trust"], Value::Null, "{body}");
    assert_eq!(bad["stale"], false, "{body}");
    assert_eq!(bad["generatedAt"], Value::Null, "{body}");
    let error = bad["error"].as_str().expect("坏源必须带 error");
    assert!(error.contains("读取仓库索引失败"), "{error}");
}

/// 过期索引：`generatedAt` 写成 2020 年 → `stale:true`，并计进 `summary.stale`。
///
/// 未签名的索引同时给出 `trust:null`（没有签名就没有档位）与 `unsigned:1`。
#[tokio::test]
async fn market_health_flags_stale_index() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    let mut index = RegistryIndex::build(&repo, Some("过期仓库".into())).unwrap();
    index.generated_at = "2020-01-01T00:00:00Z".into();
    index.write(&repo.join("index.json")).unwrap();

    let repo_url = repo.display().to_string();
    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({ "plugins": { "marketRepos": [repo_url] } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins/market/health", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let probe = &body["repos"][0];
    assert_eq!(probe["stale"], true, "{body}");
    assert_eq!(probe["generatedAt"], "2020-01-01T00:00:00Z", "{body}");
    assert_eq!(probe["signed"], false, "{body}");
    assert_eq!(probe["trust"], Value::Null, "{body}");
    assert_eq!(probe["reachable"], true, "{body}");
    assert_eq!(
        body["summary"],
        json!({ "total": 1, "reachable": 1, "stale": 1, "unsigned": 1, "trusted": 0 }),
        "{body}"
    );
}
