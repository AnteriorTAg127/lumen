//! 信任轮换在 HTTP 层的契约：
//!
//! - 旧密钥从 active 挪进 retired 后，旧索引仍可安装，但响应带 `signatureWarning`；
//! - 同一份索引在 retired 之前是 400，市场条目 `trust=untrusted`；
//! - 市场条目逐条带 `trust` / `trustKeyPrefix`，前端据此画绿/灰/红胶囊。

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

const TOKEN: &str = "plugin-trust-rotation-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能加载、但什么都不做的 wasm：这里只关心信任门禁，不关心插件行为。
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
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-trust-api-{}", ids::new_id())));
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
async fn retired_key_install_succeeds_with_signature_warning() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "hello", "0.1.0");
    let mut index = RegistryIndex::build(&repo, Some("轮换测试".into())).unwrap();
    let (old_secret, old_public) = generate_signing_key();
    index.sign(&old_secret).unwrap();
    index.write(&repo.join("index.json")).unwrap();
    let (_new_secret, new_public) = generate_signing_key();
    let market_uri = format!("/api/plugins/market?repo={}", repo.display());

    // 1）当前密钥只认新钥匙：旧签名 = 未信任，市场标红，安装 400。
    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({ "plugins": { "trustedKeys": [new_public.clone()], "retiredKeys": [] } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugins"]["retiredKeys"], json!([]), "{body}");

    let (status, body) = send(&app, "GET", &market_uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = &body["plugins"][0];
    assert_eq!(entry["id"], "hello", "{body}");
    assert_eq!(entry["signed"], true, "{body}");
    assert_eq!(entry["trust"], "untrusted", "{body}");
    assert_eq!(body["signature"]["trust"], "untrusted", "{body}");

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/market/install",
        json!({ "repo": repo.to_string_lossy(), "id": "hello" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("签名校验失败"),
        "未信任必须挡住安装：{body}"
    );

    // 2）旧钥匙移进 retired：同一份索引照旧能装，但带重签提示。
    let (status, body) = send(
        &app,
        "PATCH",
        "/api/settings",
        json!({
            "plugins": {
                "trustedKeys": [new_public],
                "retiredKeys": [old_public.clone()],
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["plugins"]["retiredKeys"],
        json!([old_public.clone()]),
        "{body}"
    );

    let (status, body) = send(&app, "GET", &market_uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = &body["plugins"][0];
    assert_eq!(entry["trust"], "retired", "{body}");
    assert_eq!(
        entry["trustKeyPrefix"],
        json!(&old_public[..8]),
        "前缀取退役公钥前 8 位：{body}"
    );
    assert_eq!(body["signature"]["trust"], "retired", "{body}");

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/market/install",
        json!({ "repo": repo.to_string_lossy(), "id": "hello" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "hello", "{body}");
    assert_eq!(body["upgradedFrom"], Value::Null, "{body}");
    let warning = body["signatureWarning"]
        .as_str()
        .expect("退役密钥安装必须带 signatureWarning");
    assert!(warning.contains("旧密钥签名"), "{warning}");
    assert!(warning.contains("重新索引"), "{warning}");

    // 装进去之后市场条目变成已安装，但信任档位仍是 retired。
    let (status, body) = send(&app, "GET", &market_uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugins"][0]["installed"], true, "{body}");
    assert_eq!(body["plugins"][0]["trust"], "retired", "{body}");
}
