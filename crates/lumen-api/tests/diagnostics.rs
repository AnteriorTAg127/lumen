//! 诊断包的 HTTP 契约：形状、脱敏、以及 `baseUrl` 的口令参数。
//!
//! 三件事都只靠**响应正文**断言（不看内部结构）：用户拿到的就是这个 JSON，
//! 只要正文里搜不到密钥，包就安全。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_core::models::{Provider, ProviderKind};
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;

const TOKEN: &str = "diagnostics-fixture";
/// 假密钥：既不真、又足够独特，正文里出现就是泄漏。
const FAKE_KEY: &str = "sk-live-abcdef123456";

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

/// 一个声明了 `secret = true` 字段的插件（配置值由 `seed_secret_config` 写进数据目录）。
fn write_plugin(plugins_dir: &std::path::Path, id: &str) {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "Diag Demo"
version = "0.1.0"
wasm = "plugin.wasm"

[[config]]
key = "api_key"
kind = "string"
secret = true

[[config]]
key = "endpoint"
kind = "string"
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
}

/// 插件的配置值落在 `<dataDir>/plugin-config/<id>.json`：
/// 一个声明为 secret 的键，一个没声明但值本身像密钥的键。
fn seed_secret_config(data_dir: &std::path::Path, id: &str) {
    let dir = lumen_plugins::manifest::config_dir(data_dir);
    std::fs::create_dir_all(&dir).unwrap();
    let values = json!({
        "api_key": FAKE_KEY,
        "endpoint": FAKE_KEY,
    });
    std::fs::write(dir.join(format!("{id}.json")), values.to_string()).unwrap();
}

async fn fixture() -> (TempDir, Router, Store) {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-diagnostics-{}", ids::new_id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, "diagd");
    seed_secret_config(&config.data_dir, "diagd");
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
    (dir, app, store)
}

/// 一个带密钥的提供商：`apiKey` 是密钥，`baseUrl` 的 query 里也塞了一个 token，
/// `headers` 里再放一条 `Authorization`（这一条根本不进包）。
async fn seed_provider(store: &Store) {
    store
        .upsert_provider(Provider {
            id: "leaky".into(),
            name: "Leaky".into(),
            kind: ProviderKind::OpenAi,
            base_url: format!("https://api.example.com/v1?token={FAKE_KEY}&api-version=2024-10"),
            api_key: Some(FAKE_KEY.into()),
            headers: BTreeMap::from([("Authorization".to_string(), format!("Bearer {FAKE_KEY}"))]),
            enabled: true,
            models: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
        })
        .await
        .unwrap();
}

async fn raw_get(app: &Router, uri: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    (status, String::from_utf8(raw.to_vec()).unwrap())
}

async fn get(app: &Router, uri: &str) -> Value {
    let (status, body) = raw_get(app, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap_or_else(|err| panic!("不是 JSON：{err}\n{body}"))
}

/// 按 id 找一行提供商（迁移会先播一个 `prov_mock`，下标不可靠）。
fn provider<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["providers"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == json!(id)))
        .unwrap_or_else(|| panic!("providers 里没有 `{id}`：{}", body["providers"]))
}

#[tokio::test]
async fn bundle_has_every_top_level_key() {
    let (_dir, app, _store) = fixture().await;
    let body = get(&app, "/api/diagnostics").await;

    for key in [
        "generatedAt",
        "lumen",
        "counts",
        "settings",
        "providers",
        "plugins",
        "grants",
        "audit",
        "stats",
        "limits",
    ] {
        assert!(body.get(key).is_some(), "缺顶层键 `{key}`：{body}");
    }

    // 时间戳是 RFC3339（`…Z`），前端直接 a 标签当文件名用。
    let generated = body["generatedAt"].as_str().unwrap();
    assert!(
        generated.ends_with('Z') && generated.contains('T'),
        "generatedAt 不是 RFC3339：{generated}"
    );

    // `lumen.dataDir` 只留最后一段路径（临时目录的第一段是 `lumen-diagnostics-…`）。
    let data_dir = body["lumen"]["dataDir"].as_str().unwrap();
    assert!(
        !data_dir.contains('/'),
        "dataDir 应该是最后一段：{data_dir}"
    );
    assert!(data_dir.starts_with("lumen-diagnostics-"), "{data_dir}");
    assert_eq!(body["lumen"]["version"], json!(env!("CARGO_PKG_VERSION")));
    assert!(
        ["linux", "windows", "macos"].contains(&body["lumen"]["platform"].as_str().unwrap()),
        "platform：{}",
        body["lumen"]["platform"]
    );
    assert!(body["lumen"]["uptimeSecs"].is_number());

    // 计数与列表都得在，且全是数字。
    for key in [
        "sessions",
        "messages",
        "memory",
        "documents",
        "plugins",
        "skills",
        "providers",
    ] {
        assert!(
            body["counts"][key].is_number(),
            "counts.{key} 不是数字：{body}"
        );
    }
    // 迁移会播一个 Mock 提供商，所以这里断言「列表长度 == 计数」，不写死 0。
    assert_eq!(
        body["counts"]["providers"],
        json!(body["providers"].as_array().unwrap().len())
    );
    assert_eq!(body["counts"]["plugins"], json!(1));

    // 插件行：只给数量与布尔，不给路径与错误原文。
    let plugin = &body["plugins"][0];
    assert_eq!(plugin["id"], json!("diagd"));
    assert_eq!(plugin["tools"], json!(0));
    assert!(plugin["lastError"].is_boolean(), "{plugin}");
    assert!(plugin["hooks"].is_array(), "{plugin}");
    assert!(plugin["warnings"].is_number(), "{plugin}");

    // 台账窗口固定 7 天；`rows` 一定是数组（没有记录时为空）。
    assert_eq!(body["stats"]["days"], json!(7));
    assert!(body["stats"]["rows"].is_array());
    assert!(body["audit"]["total"].is_number());
    assert!(body["audit"]["byAction"].is_object());
    assert_eq!(body["limits"]["maxBundleBytes"], json!(2_097_152));
    assert_eq!(body["limits"]["truncated"], json!(false));
}

#[tokio::test]
async fn bundle_never_leaks_secret_values() {
    let (_dir, app, store) = fixture().await;
    seed_provider(&store).await;
    let (status, body) = raw_get(&app, "/api/diagnostics").await;
    assert_eq!(status, StatusCode::OK);

    // 硬要求：正文里一个字节都不能有假密钥。
    assert!(
        !body.contains("sk-live-"),
        "正文里出现了密钥：{}",
        &body[..body.len().min(1200)]
    );
    assert!(!body.contains(FAKE_KEY));
    // `headers` 里那条 `Authorization` 也不该出现。
    assert!(
        !body.contains("Bearer "),
        "正文里出现了 Authorization：{}",
        &body[..body.len().min(1200)]
    );

    let value: Value = serde_json::from_str(&body).unwrap();
    // 供应商仍在列表里（排查要用），密钥位置换成占位符。
    let provider = provider(&value, "leaky");
    assert_eq!(provider["id"], json!("leaky"));
    assert!(
        provider.get("apiKey").is_none(),
        "providers 里不该有 apiKey 字段：{provider}"
    );
    // 插件配置的 secret 字段：键在、值被抹。
    assert_eq!(value["plugins"][0]["config"]["api_key"], json!("••••"));
    // 没声明 secret、但值本身像密钥的字段也要抹（值形状兜底）。
    assert_eq!(value["plugins"][0]["config"]["endpoint"], json!("••••"));
}

#[tokio::test]
async fn bundle_strips_token_from_base_url() {
    let (_dir, app, store) = fixture().await;
    seed_provider(&store).await;
    let body = get(&app, "/api/diagnostics").await;

    let base_url = provider(&body, "leaky")["baseUrl"].as_str().unwrap();
    assert_eq!(
        base_url, "https://api.example.com/v1?api-version=2024-10",
        "{base_url}"
    );
    assert!(
        !base_url.contains("token"),
        "token 参数没被摘掉：{base_url}"
    );
    assert!(
        !base_url.contains(FAKE_KEY),
        "baseUrl 里带出了密钥：{base_url}"
    );
}

#[tokio::test]
async fn bundle_requires_token() {
    let (_dir, app, _store) = fixture().await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/diagnostics")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
