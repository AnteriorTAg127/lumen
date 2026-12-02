//! 会话自己设技能白名单：`PATCH /api/sessions/{id}` 的 `skills` 写 `meta.skills`。
//!
//! 三条断言对应契约：写 / 清（空数组移除键）/ 非法名 400。预设套用走的是
//! 同一个键，这里只钉 PATCH 这条入口。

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
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;

const TOKEN: &str = "session-skills-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-session-skills-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn fixture() -> (TempDir, Router) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app)
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn patch_session_skills_writes_clears_and_rejects_bad_names() {
    let (_dir, app) = fixture().await;

    let (status, created) = send(
        &app,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "技能白名单会话" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().expect("会话 id").to_string();
    // 新建会话的 meta 是 null：PATCH skills 必须先归一成对象，不能 500。
    assert!(created["meta"].is_null(), "{}", created);

    // 1) 写：非空白名单进 meta.skills，回读一致。
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("/api/sessions/{id}"),
        Some(json!({ "skills": ["alpha-one"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["meta"]["skills"], json!(["alpha-one"]), "{patched}");
    let (status, readback) = send(&app, "GET", &format!("/api/sessions/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        readback["meta"]["skills"],
        json!(["alpha-one"]),
        "{readback}"
    );

    // 2) 清：空数组 = 不限，必须真的移除键（不是写 []）。
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("/api/sessions/{id}"),
        Some(json!({ "skills": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert!(patched["meta"].get("skills").is_none(), "{patched}");
    let (_, readback) = send(&app, "GET", &format!("/api/sessions/{id}"), None).await;
    assert!(
        readback["meta"].get("skills").is_none(),
        "空数组必须移除 meta.skills：{readback}"
    );

    // 3) 非法名：400，文案与预设共用同一份校验。
    let (status, bad) = send(
        &app,
        "PATCH",
        &format!("/api/sessions/{id}"),
        Some(json!({ "skills": ["Bad-Name"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    assert_eq!(bad["code"], "bad_request", "{bad}");
    let message = bad["error"].as_str().unwrap_or_default();
    assert!(message.contains("技能名不合法"), "{bad}");

    // 非法请求不落库：白名单仍是不限。
    let (_, readback) = send(&app, "GET", &format!("/api/sessions/{id}"), None).await;
    assert!(readback["meta"].get("skills").is_none(), "{readback}");
}
