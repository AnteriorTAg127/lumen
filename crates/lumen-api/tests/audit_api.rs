//! `GET /api/audit` 的过滤与只读语义。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::{NewAuditEvent, Store};
use lumen_tools::ToolRegistry;

const TOKEN: &str = "audit-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-audit-api-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn fixture() -> (TempDir, Router, Store) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.path().clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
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

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, serde_json::from_slice(&raw).unwrap_or(Value::Null))
}

fn rows(value: &Value) -> &Vec<Value> {
    value.as_array().expect("audit 返回数组")
}

#[tokio::test]
async fn audit_endpoint_filters_and_is_read_only() {
    let (_dir, app, store) = fixture().await;
    store
        .record_audit(
            NewAuditEvent::new("tool", "fs_write", "allow")
                .session("sess-a")
                .note("允许一次"),
        )
        .await
        .unwrap();
    store
        .record_audit(
            NewAuditEvent::new("tool", "shell", "deny")
                .session("sess-a")
                .note("拒绝"),
        )
        .await
        .unwrap();
    store
        .record_audit(
            NewAuditEvent::new("plugin", "demo:http", "grant")
                .note("页面授权")
                .meta(r#"{"pluginId":"demo","capability":"http","source":"api"}"#),
        )
        .await
        .unwrap();

    let (status, all) = get(&app, "/api/audit").await;
    assert_eq!(status, StatusCode::OK);
    let all = rows(&all);
    assert_eq!(all.len(), 3, "默认最多 100 条，三条全在");
    assert_eq!(all[0]["kind"], "plugin", "按 id 倒序，最新的 grant 在最前");
    assert_eq!(all[0]["subject"], "demo:http");
    assert!(all[0]["sessionId"].is_null());
    assert_eq!(all[0]["note"], "页面授权");

    let (status, tools) = get(&app, "/api/audit?kind=tool").await;
    assert_eq!(status, StatusCode::OK);
    let tools = rows(&tools);
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().all(|row| row["kind"] == "tool"));

    let (status, plugins) = get(&app, "/api/audit?kind=plugin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&plugins).len(), 1);

    let (status, session) = get(&app, "/api/audit?sessionId=sess-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&session).len(), 2, "按会话过滤");
    assert!(rows(&session)
        .iter()
        .all(|row| row["sessionId"] == "sess-a"));

    let (status, limited) = get(&app, "/api/audit?limit=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&limited).len(), 1);
    assert_eq!(rows(&limited)[0]["kind"], "plugin");

    let (status, _) = get(&app, "/api/audit?kind=user").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "kind 只接受 tool/plugin");

    // 只读：没有删除/修改端点（路由不存在，405 而不是 200）。
    let request = Request::builder()
        .method("DELETE")
        .uri("/api/audit")
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}
