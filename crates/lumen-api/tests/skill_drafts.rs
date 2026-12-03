//! 候选技能（draft）的五条路由：列表 / 写入 / 详情 / 采纳 / 丢弃。
//!
//! 契约重点：候选不进技能清单，只有 `/promote`（由人触发）之后才出现在
//! `GET /api/skills` 里，并且同名技能已存在时默认 409 而不是悄悄覆盖。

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

const TOKEN: &str = "skill-drafts-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-skill-drafts-api-{}", ids::new_id()));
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
async fn create_list_read_and_delete_draft() {
    let (_dir, app) = fixture().await;

    // 空库：count 0，不是错误。
    let (status, empty) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["count"], 0);
    assert!(empty["items"].as_array().unwrap().is_empty());

    let (status, created) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "release-notes",
            "description": "整理发版说明：按提交历史",
            "body": "## 步骤\n\n1. 拉提交\n2. 归类\n",
            "sourceSession": "s_test",
            "proposedBy": "session:s_test",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["name"], "release-notes");
    assert_eq!(created["description"], "整理发版说明：按提交历史");
    assert_eq!(created["proposedBy"], "session:s_test");
    assert_eq!(created["sourceSession"], "s_test");
    assert!(created["bytes"].as_u64().unwrap() > 0);
    assert!(created["proposedAt"].as_str().unwrap().ends_with('Z'));

    // 候选还在候选目录里，技能清单里没有。
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 1);
    assert_eq!(drafts["items"][0]["name"], "release-notes");
    let (_, skills) = send(&app, "GET", "/api/skills", None).await;
    assert!(
        skills["items"].as_array().unwrap().is_empty(),
        "候选不该出现在技能清单里：{skills}"
    );

    // 详情是 `{...summary, body}`，path 不在里面（候选是单文件）。
    let (status, detail) = send(&app, "GET", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["name"], "release-notes");
    assert_eq!(detail["proposedBy"], "session:s_test");
    assert!(
        detail["body"].as_str().unwrap().contains("## 步骤"),
        "{detail}"
    );

    // 覆盖同名候选：仍是 200，count 不变。
    let (status, updated) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "release-notes",
            "description": "改过的说明",
            "body": "改过的正文",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["description"], "改过的说明");
    assert_eq!(updated["proposedBy"], "api", "缺省提议者记为 api");
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 1);

    // 丢弃。
    let (status, deleted) = send(&app, "DELETE", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["name"], "release-notes");
    let (status, _) = send(&app, "DELETE", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, "GET", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn promote_puts_draft_into_skill_list() {
    let (_dir, app) = fixture().await;
    send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "tidy-up",
            "description": "收拾工作区",
            "body": "先看 git status，再删临时文件。",
            "proposedBy": "agent",
        })),
    )
    .await;

    let (status, promoted) = send(
        &app,
        "POST",
        "/api/skills/drafts/tidy-up/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    assert_eq!(promoted["promoted"], true);
    // skill 的形状与 GET /api/skills/{name} 一致：summary/frontmatter/body。
    assert_eq!(promoted["skill"]["summary"]["name"], "tidy-up");
    assert_eq!(promoted["skill"]["summary"]["description"], "收拾工作区");
    assert_eq!(promoted["skill"]["frontmatter"]["enabled"], "true");
    assert!(promoted["skill"]["body"]
        .as_str()
        .unwrap()
        .contains("先看 git status"));

    // 采纳后：技能清单里有、候选列表里没有、候选文件也被删掉。
    let (_, skills) = send(&app, "GET", "/api/skills", None).await;
    let names: Vec<&str> = skills["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["tidy-up"]);
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 0);

    // 技能详情可读，正文与候选一致。
    let (status, skill) = send(&app, "GET", "/api/skills/tidy-up", None).await;
    assert_eq!(status, StatusCode::OK, "{skill}");
    assert!(skill["body"].as_str().unwrap().contains("临时文件"));
}

#[tokio::test]
async fn draft_name_taken_by_skill_is_conflict() {
    let (_dir, app) = fixture().await;
    let (status, _) = send(
        &app,
        "PUT",
        "/api/skills/already-there",
        Some(json!({ "description": "真技能", "body": "正文" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({ "name": "already-there", "body": "候选正文" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict");
    assert!(
        body["error"].as_str().unwrap().contains("skill_write"),
        "{body}"
    );
}

#[tokio::test]
async fn promote_conflict_then_overwrite() {
    let (_dir, app) = fixture().await;
    // 先提候选，再让真技能用同一名字出现（模型另写了同名技能）。
    send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({ "name": "same-name", "description": "候选说明", "body": "候选正文" })),
    )
    .await;
    let (status, _) = send(
        &app,
        "PUT",
        "/api/skills/same-name",
        Some(json!({ "description": "旧技能", "body": "旧正文" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 不带 overwrite：409，且技能与候选都没被动过。
    let (status, body) = send(
        &app,
        "POST",
        "/api/skills/drafts/same-name/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("overwrite"));
    let (_, skill) = send(&app, "GET", "/api/skills/same-name", None).await;
    assert_eq!(skill["summary"]["description"], "旧技能");

    // 带 overwrite：覆盖，候选消失。
    let (status, promoted) = send(
        &app,
        "POST",
        "/api/skills/drafts/same-name/promote",
        Some(json!({ "overwrite": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    let (_, skill) = send(&app, "GET", "/api/skills/same-name", None).await;
    assert_eq!(skill["summary"]["description"], "候选说明");
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 0);
}

#[tokio::test]
async fn invalid_name_is_bad_request_and_missing_is_not_found() {
    let (_dir, app) = fixture().await;

    let (status, body) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({ "name": "Bad Name", "body": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "bad_request");

    let (status, _) = send(&app, "GET", "/api/skills/drafts/Bad%20Name", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, "DELETE", "/api/skills/drafts/Bad%20Name", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &app,
        "POST",
        "/api/skills/drafts/Bad%20Name/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = send(&app, "GET", "/api/skills/drafts/missing-one", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
    let (status, _) = send(
        &app,
        "POST",
        "/api/skills/drafts/missing-one/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
