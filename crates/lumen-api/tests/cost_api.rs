use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::{ApiError, AppState};
use lumen_core::{config::AppConfig, ids, models::TraceStatus, Error};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "cost-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    app: Router,
    store: Store,
    _dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir(std::env::temp_dir().join(format!("lumen-cost-test-{}", ids::new_id())));
        let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
        config.token = Some(TOKEN.into());
        let store = Store::open(config.db_path()).unwrap();
        let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
        let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
        let (events, _) = tokio::sync::broadcast::channel(8);
        let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
        let app = lumen_api::router(Arc::new(AppState::new(
            store.clone(),
            config,
            agent,
            plugins,
            mcp,
        )));
        Self {
            app,
            store,
            _dir: dir,
        }
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        input: Option<Value>,
        status: StatusCode,
    ) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(input.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .unwrap();
        let response = self.app.clone().oneshot(req).await.unwrap();
        let actual = response.status();
        let raw = to_bytes(response.into_body(), 2_000_000).await.unwrap();
        assert_eq!(
            actual,
            status,
            "{method} {path}: {}",
            String::from_utf8_lossy(&raw)
        );
        let value: Value = serde_json::from_slice(&raw).unwrap();
        if status.is_client_error() {
            assert!(value["error"].is_string() && value["code"].is_string());
            assert!(value.get("detail").is_some());
        }
        value
    }

    async fn ok(&self, method: &str, path: &str, input: Option<Value>) -> Value {
        self.send(method, path, input, StatusCode::OK).await
    }

    async fn session(&self) -> String {
        self.ok(
            "POST",
            "/api/sessions",
            Some(json!({"title":"HTTP fixture"})),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
async fn rules_crud_and_resolution() {
    let f = Fixture::new();
    let mock = f.store.get_provider("prov_mock").await.unwrap();
    let target = json!({"providerId": mock.id, "modelId": mock.default_model().unwrap().id});
    let created = f.ok("POST", "/api/routing-rules", Some(json!({
        "name":"Fast rule", "enabled":true, "priority":10, "taskTags":["fast"], "maxInputTokens":100,
        "strategy":{"primary":target,"fallbacks":[]}
    }))).await;
    let id = created["id"].as_str().unwrap();
    let path = format!("/api/routing-rules/{id}");
    assert_eq!(
        f.ok("GET", "/api/routing-rules?limit=1", None).await[0]["id"],
        id
    );
    assert_eq!(f.ok("GET", &path, None).await, created);
    assert_eq!(
        f.ok(
            "PATCH",
            &path,
            Some(json!({"priority":11,"maxInputTokens":null}))
        )
        .await["maxInputTokens"],
        Value::Null
    );
    let resolved = f
        .ok(
            "POST",
            "/api/routing-rules/resolve",
            Some(json!({"taskTags":["fast"],"inputTokens":300})),
        )
        .await;
    assert_eq!(resolved["rule"]["id"], id);
    assert_eq!(resolved["candidates"], json!([target]));
    assert_eq!(f.ok("DELETE", &path, None).await["deleted"], id);
    let missing = f.send("GET", &path, None, StatusCode::NOT_FOUND).await;
    assert!(missing["error"].as_str().unwrap().contains(id));
}

#[tokio::test]
async fn budget_upsert_waterline_and_bad_enum() {
    let f = Fixture::new();
    let id = f.session().await;
    let path = "/api/budgets/session";
    let body = json!({"sessionId":id,"limitUsd":0.000001,"limitTokens":250,"action":"warn"});
    let first = f.ok("PUT", path, Some(body.clone())).await;
    assert_eq!(first["limitMicrousd"], 1);
    let mut updated = body;
    updated["limitUsd"] = json!(1.25);
    let current = f.ok("PUT", path, Some(updated)).await;
    assert_eq!(current["id"], first["id"]);
    assert_eq!(current["limitMicrousd"], 1_250_000);
    assert_eq!(current["spentTokens"], 0);
    assert!(f
        .ok("GET", &format!("/api/budgets?sessionId={id}"), None)
        .await["items"]
        .as_array()
        .unwrap()
        .contains(&current));
    assert_eq!(
        f.send(
            "PUT",
            path,
            Some(json!({"action":"other"})),
            StatusCode::BAD_REQUEST
        )
        .await["code"],
        "bad_request"
    );
    f.send(
        "PUT",
        path,
        Some(json!({"action":"warn"})),
        StatusCode::BAD_REQUEST,
    )
    .await;
}

#[tokio::test]
async fn prompt_versions_diff_release_preview_and_binding() {
    let f = Fixture::new();
    let root = "/api/prompt-templates";
    let invalid = f
        .send(
            "POST",
            root,
            Some(json!({"name":"fixture","content":"{{unknown}}"})),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert_eq!(invalid["code"], "prompt_invalid");
    let create = |word| json!({"name":"fixture","content":format!("{word} {{{{who}}}}"),"variables":[{"name":"who","kind":"string","required":true}]});
    let v1 = f.ok("POST", root, Some(create("Hi"))).await;
    assert_eq!(v1["version"], 1);
    let v2 = f.ok("POST", root, Some(create("Hello"))).await;
    assert_eq!(v2["version"], 2);
    let diff = f
        .ok(
            "GET",
            "/api/prompt-templates/fixture/diff?from=1&to=2",
            None,
        )
        .await;
    assert_eq!(diff["hunks"][0]["lines"][0]["kind"], "removed");
    assert_eq!(
        f.ok(
            "PATCH",
            "/api/prompt-templates/fixture/2",
            Some(json!({"enabled":true}))
        )
        .await["enabled"],
        true
    );
    let release = "/api/prompt-templates/fixture/release";
    let data = json!({"stableVersion":2,"expectedRevision":0});
    assert_eq!(
        f.ok("PUT", release, Some(data.clone())).await["revision"],
        1
    );
    assert_eq!(
        f.send("PUT", release, Some(data), StatusCode::CONFLICT)
            .await["code"],
        "conflict"
    );
    let preview = f
        .ok(
            "POST",
            "/api/prompt-templates/preview",
            Some(json!({"name":"fixture","version":2,"vars":{"who":"世界"}})),
        )
        .await;
    assert_eq!(preview["rendered"], "Hello 世界");
    let id = f.session().await;
    let bind = format!("/api/prompt-bindings/sessions/{id}");
    let binding = f
        .ok(
            "PUT",
            &bind,
            Some(json!({"templateName":"fixture","vars":{"who":"世界"}})),
        )
        .await;
    assert_eq!(
        f.ok(
            "GET",
            &format!("/api/prompt-bindings?scope=sessions&id={id}"),
            None
        )
        .await[0],
        binding
    );
    assert_eq!(f.ok("DELETE", &bind, None).await["deleted"], binding["id"]);
}

#[tokio::test]
async fn trace_cursor_filters_detail_and_recovery() {
    let f = Fixture::new();
    let session = f.session().await;
    for id in ["turn_a", "turn_b", "turn_c"] {
        f.store
            .create_trace(id, &session, TraceStatus::Queued)
            .await
            .unwrap();
    }
    let path = format!("/api/traces?sessionId={session}&status=queued&limit=2");
    let first = f.ok("GET", &path, None).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    let cursor = first["nextCursor"].as_str().unwrap();
    let next = f.ok("GET", &format!("{path}&cursor={cursor}"), None).await;
    assert_eq!(next["items"][0]["id"], "turn_a");
    assert_eq!(next["nextCursor"], Value::Null);
    let detail = f.ok("GET", "/api/traces/turn_a", None).await;
    assert_eq!(detail["trace"]["id"], "turn_a");
    assert_eq!(detail["spans"], json!([]));
    assert_eq!(detail["attempts"], json!([]));
    assert_eq!(
        f.send("GET", "/api/traces?cursor=!", None, StatusCode::BAD_REQUEST)
            .await["error"],
        "无效的游标"
    );
    f.send(
        "GET",
        "/api/traces?status=absent",
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        f.ok("POST", "/api/maintenance/recover", None).await["traces"],
        3
    );
}

#[test]
fn prompt_error_prefix_maps_without_changing_generic_bad_request() {
    let prompt = ApiError::from(Error::bad_request("prompt_invalid: 变量必填"));
    assert_eq!(prompt.code(), "prompt_invalid");
    assert_eq!(prompt.message(), "变量必填");
    let generic = ApiError::bad_request("坏请求");
    assert_eq!(generic.code(), "bad_request");
    assert_eq!(generic.message(), "坏请求");
}
