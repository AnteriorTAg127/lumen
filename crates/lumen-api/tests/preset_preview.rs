//! 套用预设的「先看后套」：`GET /api/sessions/{id}/preset/{preset_id}/preview`。
//!
//! 三条契约：
//! 1. 预览只算不写——两次预览前后，GET 会话与人格列表逐字段相等（人格也不新建）；
//! 2. 预览的 notice 与真正套用的 notice 只差「将 / 已」前缀，冒号后逐字一致；
//! 3. 顺序与错误码：预设不存在 → 404（先于会话）；会话不存在 → 404。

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

const TOKEN: &str = "preset-preview-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-preset-preview-{}", ids::new_id()));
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

/// 建一条「模型 + 工具白名单 + 模板」都有的预设，方便预览产出多项 changes。
async fn seed_preset(app: &Router) -> String {
    let (status, created) = send(
        app,
        "POST",
        "/api/presets",
        Some(json!({
            "name": "深度研究",
            "modelId": "preset-demo-1",
            "allowedTools": ["read_file", "write_file"],
            "promptTemplate": "research-v3",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建预设失败：{created}");
    created["preset"]["id"].as_str().unwrap().to_string()
}

async fn seed_session(app: &Router) -> String {
    let (status, session) = send(
        app,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "预览不落库" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建会话失败：{session}");
    session["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn preview_twice_writes_neither_session_nor_persona() {
    let (_dir, app) = fixture().await;
    let preset_id = seed_preset(&app).await;
    let session_id = seed_session(&app).await;

    let before = send(&app, "GET", &format!("/api/sessions/{session_id}"), None)
        .await
        .1;
    let personas_before = send(&app, "GET", "/api/personas", None).await.1;
    assert!(
        !personas_before
            .as_array()
            .unwrap()
            .iter()
            .any(|persona| persona["id"] == json!(format!("preset:{preset_id}"))),
        "预览前人格行不该已经存在"
    );

    let uri = format!("/api/sessions/{session_id}/preset/{preset_id}/preview");
    let (status, first) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "预览失败：{first}");
    let (status, second) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "第二次预览失败：{second}");
    assert_eq!(first, second, "预览必须是纯函数：两次结果逐字段一致");

    // 预览不落库：会话（含 updatedAt / meta）与人格列表原样不动。
    let after = send(&app, "GET", &format!("/api/sessions/{session_id}"), None)
        .await
        .1;
    assert_eq!(before, after, "预览改动了会话（updatedAt / meta 必须不变）");
    let personas_after = send(&app, "GET", "/api/personas", None).await.1;
    assert_eq!(personas_before, personas_after, "预览创建了人格行");

    // 结构化变更：至少人设 / 模型 / 工具白名单，personaId 的 after 是待物化 id。
    let changes = first["changes"].as_array().expect("changes 应是数组");
    let fields: Vec<&str> = changes
        .iter()
        .map(|change| change["field"].as_str().unwrap_or_default())
        .collect();
    assert!(
        fields.contains(&"personaId"),
        "changes 缺 personaId：{first}"
    );
    assert!(fields.contains(&"modelId"), "changes 缺 modelId：{first}");
    assert!(
        fields.contains(&"allowedTools"),
        "changes 缺 allowedTools：{first}"
    );
    let persona_change = changes
        .iter()
        .find(|change| change["field"] == "personaId")
        .unwrap();
    // 新会话带默认人格，所以 before 是那条默认 id（不是 null）；after 恒为待物化 id。
    assert_eq!(persona_change["before"], before["personaId"]);
    assert_eq!(
        persona_change["after"],
        json!(format!("preset:{preset_id}"))
    );
    assert_ne!(persona_change["before"], persona_change["after"]);
    assert_eq!(first["personaCreated"], json!(true));
    assert_eq!(first["persona"]["id"], json!(format!("preset:{preset_id}")));
    assert_eq!(first["persona"]["name"], json!("预设 · 深度研究"));
    assert!(first["notice"]
        .as_str()
        .unwrap()
        .starts_with("将套用「深度研究」："));

    // 错误顺序：预设不存在 → 404；会话不存在 → 404。
    let (status, _) = send(
        &app,
        "GET",
        &format!("/api/sessions/{session_id}/preset/pres_nope/preview"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(
        &app,
        "GET",
        &format!("/api/sessions/s_nope/preset/{preset_id}/preview"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn preview_notice_matches_apply_notice_verbatim() {
    let (_dir, app) = fixture().await;
    let preset_id = seed_preset(&app).await;
    let session_id = seed_session(&app).await;
    let uri = format!("/api/sessions/{session_id}/preset/{preset_id}/preview");

    let (status, preview) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "预览失败：{preview}");

    let (status, applied) = send(
        &app,
        "POST",
        &format!("/api/sessions/{session_id}/preset"),
        Some(json!({ "presetId": preset_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "套用失败：{applied}");

    // 逐字一致：前缀「将」→「已」，冒号后必须完全相同。
    let preview_notice = preview["notice"].as_str().unwrap();
    let apply_notice = applied["notice"].as_str().unwrap();
    assert_eq!(
        preview_notice.replacen("将套用", "已套用", 1),
        apply_notice,
        "预览与套用的 notice 文案不一致"
    );
    let items = |notice: &str| -> String {
        notice
            .split_once('：')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default()
    };
    assert_eq!(
        items(preview_notice),
        items(apply_notice),
        "预览与套用的 applied 列表不一致"
    );

    // 套用后立刻再预览：没有可改的项，changes 为空、notice 是「配置无变化」。
    let (status, again) = send(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "套用后预览失败：{again}");
    assert_eq!(again["changes"], json!([]));
    assert_eq!(again["applied"], json!([]));
    assert_eq!(again["notice"], json!("将套用「深度研究」：配置无变化"));
    assert_eq!(again["personaCreated"], json!(false));
}
