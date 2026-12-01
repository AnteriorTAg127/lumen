//! 自动升级策略（`GET /api/plugins/market/upgrade-plan` + `POST …/upgrade-plan/apply`）的契约：
//!
//! - 通道说话算话：`patch` 只挑补丁号，`minor` 把次版本算进来，major 一律「超出通道」；
//! - 策略要求可信签名时，未签名的源整片 blocked；
//! - 依赖不满足 blocked 且 reason 指到具体依赖 id，被挡住的依赖再往下游传；
//! - `apply --dryRun` 只算不装：磁盘上的 `plugin.toml` 版本一个都没动。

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
use lumen_plugins::{registry::RegistryIndex, PluginHost};
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "plugin-market-upgrade-plan-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能被索引扫描到的最小 wasm（本测试只关心计划与安装流程，不调用插件工具）。
fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

fn write_plugin(root: &Path, id: &str, version: &str) -> PathBuf {
    write_plugin_with_deps(root, id, version, &[])
}

/// 写一份 `plugin.toml` + `plugin.wasm`；`deps` 是 `(依赖 id, 约束)`。
fn write_plugin_with_deps(root: &Path, id: &str, version: &str, deps: &[(&str, &str)]) -> PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nwasm = \"plugin.wasm\"\n"
    );
    if !deps.is_empty() {
        manifest.push_str("\n[dependencies]\n");
        for (dep, constraint) in deps {
            manifest.push_str(&format!("{dep} = \"{constraint}\"\n"));
        }
    }
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
    dir
}

/// 等价于 `lumen plugin index <repo>`：重建索引并落盘。
fn publish(root: &Path) {
    let index = RegistryIndex::build(root, Some("自动升级测试仓库".into())).unwrap();
    index.write(&root.join("index.json")).unwrap();
}

async fn fixture() -> (TempDir, Router, PathBuf) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-market-upgrade-plan-{}", ids::new_id())));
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

/// 本机已装插件 → 版本。
async fn installed(app: &Router) -> BTreeMap<String, String> {
    let (status, body) = send(app, "GET", "/api/plugins", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array()
        .expect("插件列表必须是数组")
        .iter()
        .map(|plugin| {
            (
                plugin["id"].as_str().unwrap_or_default().to_string(),
                plugin["version"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// 写自动升级策略（走真实的 `PATCH /api/settings`，顺带校验通道归一化）。
async fn set_policy(app: &Router, channel: &str, trust_required: bool, enabled: bool) {
    let (status, body) = send(
        app,
        "PATCH",
        "/api/settings",
        json!({ "plugins": { "autoUpgrade": {
            "enabled": enabled,
            "channel": channel,
            "trustRequired": trust_required,
        } } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "写策略失败：{body}");
    assert_eq!(body["plugins"]["autoUpgrade"]["channel"], channel, "{body}");
}

async fn plan(app: &Router, repo: &Path) -> Value {
    let uri = format!("/api/plugins/market/upgrade-plan?repo={}", repo.display());
    let (status, body) = send(app, "GET", &uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "取计划失败：{body}");
    body
}

async fn apply(app: &Router, repo: &Path, dry_run: bool) -> Value {
    let (status, body) = send(
        app,
        "POST",
        "/api/plugins/market/upgrade-plan/apply",
        json!({ "repo": repo.display().to_string(), "dryRun": dry_run }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "执行计划失败：{body}");
    body
}

fn item<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items 必须是数组：{body}"))
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("计划里没有 `{id}`：{body}"))
}

fn action<'a>(body: &'a Value, id: &str) -> &'a str {
    item(body, id)["action"]
        .as_str()
        .expect("action 必须是字符串")
}

fn reason(body: &Value, id: &str) -> String {
    item(body, id)["reason"]
        .as_str()
        .expect("reason 必须是字符串")
        .to_string()
}

/// `/tmp` 里一个仓库：三个插件各停在不同档位。
async fn three_tracks() -> (TempDir, Router, PathBuf) {
    let (dir, app, repo) = fixture().await;
    write_plugin(&repo, "patchy", "0.1.0");
    write_plugin(&repo, "minory", "0.1.0");
    write_plugin(&repo, "same", "0.1.0");
    publish(&repo);
    for id in ["patchy", "minory", "same"] {
        install(&app, &repo, id).await;
    }
    // 仓库里：补丁号 +1、次版本 +1、纹丝不动
    write_plugin(&repo, "patchy", "0.1.2");
    write_plugin(&repo, "minory", "0.2.0");
    write_plugin(&repo, "same", "0.1.0");
    publish(&repo);
    (dir, app, repo)
}

#[tokio::test]
async fn patch_channel_only_picks_patch_bumps() {
    let (_dir, app, repo) = three_tracks().await;
    set_policy(&app, "patch", false, true).await;

    let body = plan(&app, &repo).await;
    assert_eq!(body["channel"], "patch", "{body}");
    assert_eq!(body["enabled"], true, "{body}");
    assert_eq!(body["upgradable"], 1, "{body}");
    assert_eq!(body["blocked"], 0, "{body}");

    assert_eq!(action(&body, "patchy"), "upgrade", "{body}");
    assert_eq!(reason(&body, "patchy"), "补丁版本", "{body}");
    assert_eq!(item(&body, "patchy")["installedVersion"], "0.1.0", "{body}");
    assert_eq!(item(&body, "patchy")["availableVersion"], "0.1.2", "{body}");

    assert_eq!(action(&body, "minory"), "skip", "{body}");
    assert_eq!(reason(&body, "minory"), "超出通道（minor）", "{body}");

    assert_eq!(action(&body, "same"), "skip", "{body}");
    assert_eq!(reason(&body, "same"), "已是最新", "{body}");
}

#[tokio::test]
async fn minor_channel_includes_minor_bumps() {
    let (_dir, app, repo) = three_tracks().await;
    set_policy(&app, "minor", false, true).await;

    let body = plan(&app, &repo).await;
    assert_eq!(body["channel"], "minor", "{body}");
    assert_eq!(body["upgradable"], 2, "{body}");
    assert_eq!(action(&body, "patchy"), "upgrade", "{body}");
    assert_eq!(reason(&body, "patchy"), "补丁版本", "{body}");
    assert_eq!(action(&body, "minory"), "upgrade", "{body}");
    assert_eq!(reason(&body, "minory"), "次版本", "{body}");
}

#[tokio::test]
async fn major_bump_is_always_out_of_channel() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "boss", "1.0.0");
    publish(&repo);
    install(&app, &repo, "boss").await;
    write_plugin(&repo, "boss", "2.0.0");
    publish(&repo);
    // 就算通道给到 minor，major 也不在范围内
    set_policy(&app, "minor", false, true).await;

    let body = plan(&app, &repo).await;
    assert_eq!(action(&body, "boss"), "skip", "{body}");
    assert_eq!(reason(&body, "boss"), "超出通道（major）", "{body}");
    assert_eq!(body["upgradable"], 0, "{body}");
}

#[tokio::test]
async fn trust_required_blocks_untrusted_repo() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    publish(&repo);
    install(&app, &repo, "hello").await;
    write_plugin(&repo, "hello", "0.2.0");
    publish(&repo);

    // 索引没签名，策略却要求可信 → 整片 blocked
    set_policy(&app, "minor", true, true).await;
    let body = plan(&app, &repo).await;
    assert_eq!(action(&body, "hello"), "blocked", "{body}");
    let text = reason(&body, "hello");
    assert!(text.contains("未签名"), "{text}");
    assert!(text.contains("策略要求可信"), "{text}");
    assert_eq!(body["upgradable"], 0, "{body}");
    assert_eq!(body["blocked"], 1, "{body}");

    // 关掉「只装可信签名」同一份仓库立刻变绿
    set_policy(&app, "minor", false, true).await;
    let body = plan(&app, &repo).await;
    assert_eq!(action(&body, "hello"), "upgrade", "{body}");
    assert_eq!(body["upgradable"], 1, "{body}");
}

#[tokio::test]
async fn missing_dependency_blocks_with_the_dependency_id() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "needy", "0.1.0");
    publish(&repo);
    install(&app, &repo, "needy").await;
    // 新版声明了一个本机没有的依赖
    write_plugin_with_deps(&repo, "needy", "0.2.1", &[("base-tools", ">=0.2.0")]);
    publish(&repo);
    set_policy(&app, "minor", false, true).await;

    let body = plan(&app, &repo).await;
    assert_eq!(action(&body, "needy"), "blocked", "{body}");
    let text = reason(&body, "needy");
    assert!(text.contains("依赖缺失"), "{text}");
    assert!(text.contains("base-tools"), "理由要点名依赖：{text}");
    assert_eq!(body["blocked"], 1, "{body}");
    assert_eq!(body["upgradable"], 0, "{body}");
}

#[tokio::test]
async fn blocked_dependency_cascades_to_downstream() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "base", "0.1.0");
    write_plugin_with_deps(&repo, "down", "0.1.0", &[("base", ">=0.1.0")]);
    publish(&repo);
    install(&app, &repo, "base").await;
    install(&app, &repo, "down").await;
    // base 的新版依赖一个不存在的插件 → blocked；down 依赖的 base 版本已被满足，
    // 但它要升就得先把 base 升上去，所以跟着 blocked。
    write_plugin_with_deps(&repo, "base", "0.1.1", &[("ghost", ">=0.1.0")]);
    write_plugin_with_deps(&repo, "down", "0.1.1", &[("base", ">=0.1.0")]);
    publish(&repo);
    set_policy(&app, "patch", false, true).await;

    let body = plan(&app, &repo).await;
    let base_reason = reason(&body, "base");
    assert!(base_reason.contains("ghost"), "{base_reason}");
    assert_eq!(action(&body, "base"), "blocked", "{body}");
    assert_eq!(action(&body, "down"), "blocked", "{body}");
    assert_eq!(
        reason(&body, "down"),
        "需要先升依赖 base",
        "下游理由要指到具体依赖：{body}"
    );
    assert_eq!(body["blocked"], 2, "{body}");
    assert_eq!(body["upgradable"], 0, "{body}");
}

#[tokio::test]
async fn apply_dry_run_keeps_disk_untouched() {
    let (dir, app, repo) = three_tracks().await;
    set_policy(&app, "patch", false, true).await;

    let body = apply(&app, &repo, true).await;
    assert_eq!(
        body,
        json!({
            "applied": [{ "id": "patchy", "from": "0.1.0", "to": "0.1.2" }],
            "failed": [],
            "skipped": 2,
        }),
        "{body}"
    );

    // 内存里的版本没变
    assert_eq!(
        installed(&app).await.get("patchy").map(String::as_str),
        Some("0.1.0"),
        "dryRun 不该动宿主记录"
    );
    // 磁盘上的清单也没变
    let manifest = dir.0.join("plugins").join("patchy").join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).expect("装完后应该留有 plugin.toml");
    assert!(text.contains("version = \"0.1.0\""), "{text}");
}

#[tokio::test]
async fn apply_installs_only_the_planned_upgrades() {
    let (_dir, app, repo) = three_tracks().await;
    set_policy(&app, "patch", false, true).await;

    let body = apply(&app, &repo, false).await;
    assert_eq!(
        body["applied"],
        json!([{ "id": "patchy", "from": "0.1.0", "to": "0.1.2" }]),
        "{body}"
    );
    assert!(
        body["failed"]
            .as_array()
            .expect("failed 必须是数组")
            .is_empty(),
        "{body}"
    );
    // 计划里 skip 的两条（minory 超出通道 + same 已是最新）算「没动」
    assert_eq!(body["skipped"], 2, "{body}");

    let now = installed(&app).await;
    assert_eq!(now.get("patchy").map(String::as_str), Some("0.1.2"));
    assert_eq!(
        now.get("minory").map(String::as_str),
        Some("0.1.0"),
        "超出通道的条目一个字节都不该动"
    );
    assert_eq!(now.get("same").map(String::as_str), Some("0.1.0"));
}

#[tokio::test]
async fn apply_reports_failure_without_stopping_others() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "alpha", "0.1.0");
    write_plugin(&repo, "beta", "0.1.0");
    publish(&repo);
    install(&app, &repo, "alpha").await;
    install(&app, &repo, "beta").await;
    write_plugin(&repo, "alpha", "0.1.1");
    write_plugin(&repo, "beta", "0.1.1");
    publish(&repo);
    // 索引记的是新摘要，磁盘上的 wasm 被换掉 → 只该坏 beta 一个
    std::fs::write(repo.join("beta").join("plugin.wasm"), b"not a wasm").unwrap();
    set_policy(&app, "patch", false, true).await;

    let body = apply(&app, &repo, false).await;
    let applied = body["applied"].as_array().expect("applied 必须是数组");
    assert_eq!(applied.len(), 1, "{body}");
    assert_eq!(applied[0]["id"], "alpha", "{body}");
    let failed = body["failed"].as_array().expect("failed 必须是数组");
    assert_eq!(failed.len(), 1, "{body}");
    assert_eq!(failed[0]["id"], "beta", "{body}");
    assert!(
        failed[0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("摘要不匹配"),
        "{body}"
    );
    assert_eq!(body["skipped"], 0, "{body}");

    let now = installed(&app).await;
    assert_eq!(now.get("alpha").map(String::as_str), Some("0.1.1"));
    assert_eq!(now.get("beta").map(String::as_str), Some("0.1.0"));
}

#[tokio::test]
async fn channel_value_is_rejected_by_settings_patch() {
    let (_dir, app, _repo) = fixture().await;
    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({ "plugins": { "autoUpgrade": { "channel": "major" } } }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("patch / minor"),
        "{body}"
    );
}

#[tokio::test]
async fn settings_keep_auto_upgrade_defaults_and_survive_disable() {
    let (_dir, app, _repo) = fixture().await;
    let (status, body) = send(&app, "GET", "/api/settings", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["plugins"]["autoUpgrade"],
        json!({ "enabled": false, "channel": "patch", "trustRequired": true }),
        "默认必须是「关着、只升补丁、要可信签名」：{body}"
    );

    // 关掉开关后其它字段照旧保留
    set_policy(&app, "minor", true, false).await;
    let (status, body) = send(&app, "GET", "/api/settings", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["plugins"]["autoUpgrade"],
        json!({ "enabled": false, "channel": "minor", "trustRequired": true }),
        "{body}"
    );
}
