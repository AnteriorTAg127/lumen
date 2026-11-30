//! 市场一键升级（`POST /api/plugins/market/upgrade-all`）的 HTTP 契约：
//!
//! - `dryRun` 只算不装：清单算得对，磁盘上的版本一个都没动；
//! - 跳过理由要具体：需要更高的 Lumen / 本机版本更新不降级 / 仓库签名不可信；
//! - 单个插件失败不中断其它：坏摘要的那个进 `failed`，别的照常升上去。

use std::{
    collections::BTreeMap,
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

const TOKEN: &str = "plugin-market-upgrade-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能被索引扫描到的最小 wasm（本测试只关心安装/升级流程，不调用插件工具）。
fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

fn write_plugin(root: &Path, id: &str, version: &str) -> PathBuf {
    write_plugin_min(root, id, version, None)
}

fn write_plugin_min(root: &Path, id: &str, version: &str, min_lumen: Option<&str>) -> PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nwasm = \"plugin.wasm\"\n"
    );
    if let Some(min) = min_lumen {
        manifest.push_str(&format!("min_lumen = \"{min}\"\n"));
    }
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
    dir
}

/// 等价于 `lumen plugin index <repo>`：重建索引并落盘。
fn publish(root: &Path) {
    let index = RegistryIndex::build(root, Some("升级测试仓库".into())).unwrap();
    index.write(&root.join("index.json")).unwrap();
}

async fn fixture() -> (TempDir, Router, PathBuf) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-market-upgrade-api-{}", ids::new_id())));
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

/// 从仓库装一个插件（不升级），装完才能谈「升级」。
async fn install(app: &Router, repo: &Path, id: &str) {
    let (status, body) = send(
        app,
        "POST",
        "/api/plugins/market/install",
        json!({ "repo": repo.display().to_string(), "id": id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "装 `{id}` 失败：{body}");
}

/// 本机已装插件 → 版本，用来验证「装没装 / 升没升」。
async fn installed(app: &Router) -> BTreeMap<String, String> {
    let (status, body) = send(app, "GET", "/api/plugins", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = body.as_array().expect("插件列表必须是数组");
    list.iter()
        .map(|plugin| {
            (
                plugin["id"].as_str().unwrap_or_default().to_string(),
                plugin["version"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

#[tokio::test]
async fn upgrade_all_dry_run_counts_candidates_without_installing() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    publish(&repo);
    install(&app, &repo, "hello").await;
    assert_eq!(
        installed(&app).await.get("hello").map(String::as_str),
        Some("0.1.0")
    );

    // 仓库里出现 0.2.0，本机还停在 0.1.0
    write_plugin(&repo, "hello", "0.2.0");
    publish(&repo);

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/market/upgrade-all",
        json!({ "repo": repo.display().to_string(), "dryRun": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["dryRun"], true, "{body}");
    assert_eq!(
        body["summary"],
        json!({ "candidates": 1, "upgraded": 1, "skipped": 0, "failed": 0 }),
        "{body}"
    );
    let item = &body["upgraded"][0];
    assert_eq!(item["id"], "hello", "{body}");
    assert_eq!(item["ok"], true, "{body}");
    assert_eq!(item["fromVersion"], "0.1.0", "{body}");
    assert_eq!(item["toVersion"], "0.2.0", "{body}");
    assert_eq!(item["error"], Value::Null, "{body}");
    // 只算不装
    assert_eq!(
        installed(&app).await.get("hello").map(String::as_str),
        Some("0.1.0"),
        "dryRun 不该动磁盘"
    );
}

#[tokio::test]
async fn upgrade_all_skips_with_specific_reasons() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "needy", "0.1.0");
    write_plugin(&repo, "ahead", "2.0.0");
    publish(&repo);
    install(&app, &repo, "needy").await;
    install(&app, &repo, "ahead").await;

    // needy 的新版要求 Lumen ≥ 99.0.0；ahead 仓库里的版本反而比本机低
    write_plugin_min(&repo, "needy", "0.2.0", Some("99.0.0"));
    write_plugin(&repo, "ahead", "1.0.0");
    publish(&repo);

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/market/upgrade-all",
        json!({ "repo": repo.display().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["summary"],
        json!({ "candidates": 0, "upgraded": 0, "skipped": 2, "failed": 0 }),
        "{body}"
    );
    let skipped = body["skipped"].as_array().expect("skipped 必须是数组");
    let reason = |id: &str| {
        skipped
            .iter()
            .find(|item| item["id"] == id)
            .and_then(|item| item["reason"].as_str())
            .unwrap_or_else(|| panic!("`{id}` 没进 skipped：{body}"))
            .to_string()
    };
    let needy = reason("needy");
    assert!(needy.contains("需要 Lumen ≥ 99.0.0"), "{needy}");
    let ahead = reason("ahead");
    assert!(ahead.contains("不降级"), "{ahead}");
    assert!(body["upgraded"].as_array().unwrap().is_empty(), "{body}");
}

#[tokio::test]
async fn upgrade_all_refuses_untrusted_repo_signature() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    publish(&repo);
    install(&app, &repo, "hello").await;

    // 信任的是 A 的公钥，索引却用 B 签的：信任策略生效但验不过 → 不自动升级
    write_plugin(&repo, "hello", "0.2.0");
    let (_trusted_secret, trusted_public) = generate_signing_key();
    let (other_secret, _other_public) = generate_signing_key();
    let mut index = RegistryIndex::build(&repo, Some("未信任仓库".into())).unwrap();
    index.sign(&other_secret).unwrap();
    index.write(&repo.join("index.json")).unwrap();

    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({ "plugins": { "trustedKeys": [trusted_public] } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/market/upgrade-all",
        json!({ "repo": repo.display().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["summary"]["candidates"], 0, "{body}");
    assert_eq!(body["summary"]["upgraded"], 0, "{body}");
    assert_eq!(body["summary"]["failed"], 0, "{body}");
    assert!(body["upgraded"].as_array().unwrap().is_empty(), "{body}");
    let reason = body["skipped"][0]["reason"].as_str().expect("必须给理由");
    assert!(reason.contains("签名不可信"), "{reason}");
    // 跳过就是没动
    assert_eq!(
        installed(&app).await.get("hello").map(String::as_str),
        Some("0.1.0")
    );
}

#[tokio::test]
async fn upgrade_all_keeps_going_after_a_failed_entry() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "alpha", "0.1.0");
    write_plugin(&repo, "beta", "0.1.0");
    publish(&repo);
    install(&app, &repo, "alpha").await;
    install(&app, &repo, "beta").await;

    write_plugin(&repo, "alpha", "0.2.0");
    write_plugin(&repo, "beta", "0.2.0");
    publish(&repo);
    // 索引记的是 0.2.0 的摘要，磁盘上的 beta.wasm 被换掉 → 只该坏 beta 一个
    std::fs::write(repo.join("beta").join("plugin.wasm"), b"not a wasm").unwrap();

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/market/upgrade-all",
        json!({ "repo": repo.display().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["summary"],
        json!({ "candidates": 2, "upgraded": 1, "skipped": 0, "failed": 1 }),
        "{body}"
    );
    let items = body["upgraded"].as_array().expect("upgraded 必须是数组");
    assert_eq!(items.len(), 2, "{body}");
    let alpha = items.iter().find(|item| item["id"] == "alpha").unwrap();
    let beta = items.iter().find(|item| item["id"] == "beta").unwrap();
    assert_eq!(alpha["ok"], true, "{body}");
    assert_eq!(alpha["fromVersion"], "0.1.0", "{body}");
    assert_eq!(alpha["toVersion"], "0.2.0", "{body}");
    assert_eq!(beta["ok"], false, "{body}");
    let error = beta["error"].as_str().expect("失败必须带 error");
    assert!(error.contains("摘要不匹配"), "{error}");

    let now = installed(&app).await;
    assert_eq!(now.get("alpha").map(String::as_str), Some("0.2.0"));
    assert_eq!(
        now.get("beta").map(String::as_str),
        Some("0.1.0"),
        "beta 失败后应该保持原版本"
    );
}
