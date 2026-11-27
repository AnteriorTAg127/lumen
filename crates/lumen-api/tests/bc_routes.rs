use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    response::Response,
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids, models::ProviderKind};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const SOURCE: &str = "export default async function (input) { return input; }";
const TOKEN: &str = "bc+fixture";

struct Fixture {
    app: Router,
    dir: TempDir,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir = TempDir(std::env::temp_dir().join(format!("lumen-api-bc-{}", ids::new_id())));
        let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
        config.token = Some(TOKEN.into());
        let store = Store::open(config.db_path()).unwrap();
        let provider = store.get_provider("prov_mock").await.unwrap();
        assert_eq!(provider.kind, ProviderKind::Mock);
        let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
        let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
        let (events, _) = tokio::sync::broadcast::channel(8);
        let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
        let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
        Self { app, dir }
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        input: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        let body = if let Some(input) = input {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(input.to_string())
        } else {
            Body::empty()
        };
        decode(self.send(request.body(body).unwrap()).await).await
    }

    async fn ok(&self, method: Method, path: &str, input: Option<Value>) -> Value {
        let (status, body) = self.request(method, path, input).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    async fn root(&self) -> String {
        let root = self
            .ok(
                Method::POST,
                "/api/teams/roots",
                Some(json!({"title":"编排根会话","workspaceDir":self.dir.0})),
            )
            .await;
        id(&root).to_owned()
    }

    async fn workflow(&self, root: &str) -> Value {
        self.ok(
            Method::POST,
            "/api/workflows",
            Some(json!({"rootSessionId":root,"name":"测试工作流","source":SOURCE})),
        )
        .await
    }

    async fn run(&self, root: &str, workflow: &str, root_in_query: bool) -> Value {
        let mut body = json!({"workflowId":workflow,"input":{"x":1},"providerId":"prov_mock"});
        let path = if root_in_query {
            format!("/api/teams/runs?root={root}")
        } else {
            body["rootSessionId"] = json!(root);
            "/api/teams/runs".into()
        };
        self.ok(Method::POST, &path, Some(body)).await
    }

    async fn upload_text(&self, session: Option<&str>) -> Value {
        let mut body = String::new();
        for (name, content) in [
            ("title", "数据库回归笔记"),
            (
                "text",
                "Axolotl database recovery uses deterministic checkpoints.",
            ),
        ] {
            body.push_str(&format!("--lumen-fixture\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{content}\r\n"));
        }
        if let Some(session) = session {
            body.push_str(&format!("--lumen-fixture\r\nContent-Disposition: form-data; name=\"sessionId\"\r\n\r\n{session}\r\n"));
        }
        body.push_str("--lumen-fixture--\r\n");
        let (status, value) = decode(
            self.send(
                Request::post("/api/documents")
                    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                    .header(
                        header::CONTENT_TYPE,
                        "multipart/form-data; boundary=lumen-fixture",
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value
    }

    async fn memory(&self, input: Value) -> String {
        id(&self.ok(Method::POST, "/api/memory", Some(input)).await).to_owned()
    }
}

fn id(value: &Value) -> &str {
    value["id"].as_str().unwrap()
}

async fn decode(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("{status}: {}", String::from_utf8_lossy(&bytes)));
    (status, value)
}

#[tokio::test]
async fn workflow_creates_run_with_full_status() {
    let fixture = Fixture::new().await;
    let root = fixture.root().await;
    let workflow = fixture.workflow(&root).await;
    let run = fixture.run(&root, id(&workflow), true).await;
    let path = format!("/api/teams/runs/{}", id(&run));
    let result = fixture.ok(Method::GET, &path, None).await;
    assert_eq!(result["run"]["id"], run["id"]);
    assert_eq!(result["run"]["rootSessionId"], root);
    assert_eq!(result["run"]["workflowId"], workflow["id"]);
    assert_eq!(result["run"]["status"], "queued");
    assert_eq!(result["run"]["spec"]["source"], SOURCE);
    assert_eq!(result["run"]["spec"]["input"]["x"], 1);
    assert_eq!(result["tasks"]["total"], 0);
    assert_eq!(
        result["budget"]["budgetMicrousd"],
        result["run"]["budgetMicrousd"]
    );
    assert_eq!(result["events"], json!([]));
    assert_eq!(
        fixture
            .ok(Method::GET, &format!("{path}/events?after=0"), None)
            .await,
        json!({"events":[],"mailbox":[]})
    );
}

#[tokio::test]
async fn start_stream_uses_query_token_and_terminates() {
    let fixture = Fixture::new().await;
    let root = fixture.root().await;
    let workflow = fixture.workflow(&root).await;
    let run = fixture.run(&root, id(&workflow), false).await;
    let run_path = format!("/api/teams/runs/{}", id(&run));
    let response = fixture
        .send(
            Request::post(format!("{run_path}/start?token=bc%2Bfixture"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let bytes = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), 2 * 1024 * 1024),
    )
    .await
    .unwrap()
    .unwrap();
    let frames = std::str::from_utf8(&bytes).unwrap();
    let start = frames
        .find("event: run_started\n")
        .unwrap_or_else(|| panic!("{frames}"));
    let finish = frames
        .find("event: run_finished\n")
        .unwrap_or_else(|| panic!("{frames}"));
    let terminal = frames
        .find("event: turn_finished\n")
        .unwrap_or_else(|| panic!("{frames}"));
    assert!(start < finish && finish < terminal, "{frames}");
    assert!(frames.contains("\"type\":\"turnFinished\""));
    assert!(!frames.contains("run_configured"));
    let cancelled = fixture
        .send(
            Request::post(format!("{run_path}/cancel?token=bc%2Bfixture"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cancelled.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn dropping_start_body_cancels_queued_or_active_run() {
    let fixture = Fixture::new().await;
    let root = fixture.root().await;
    let workflow = fixture.workflow(&root).await;
    let run = fixture.run(&root, id(&workflow), false).await;
    let run_path = format!("/api/teams/runs/{}", id(&run));
    let response = fixture
        .send(
            Request::post(format!("{run_path}/start?token=bc%2Bfixture"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    // 在当前线程运行时中立即丢弃响应体，覆盖连接在首帧前断开的情况。
    drop(response);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = fixture.ok(Method::GET, &run_path, None).await;
            match state["run"]["status"].as_str().unwrap() {
                "cancelled" => break,
                "queued" | "running" => tokio::time::sleep(Duration::from_millis(10)).await,
                other => panic!("断流后出现非取消终态：{other}，{state}"),
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn short_text_ingests_inline_with_chunk_progress() {
    let fixture = Fixture::new().await;
    let document = fixture.upload_text(None).await;
    let path = format!("/api/documents/{}", id(&document));
    let read = fixture.ok(Method::GET, &path, None).await;
    assert_eq!(read["status"], "ready");
    assert_eq!(read["totalChunks"], 1);
    assert_eq!(read["indexedChunks"], 1);
    assert_eq!(read.get("errorMessage"), Some(&Value::Null));
    let page = fixture
        .ok(Method::GET, &format!("{path}/chunks?from=1&limit=1"), None)
        .await;
    assert_eq!(page["chunks"][0]["documentId"], document["id"]);
    assert_eq!(page["nextFrom"], Value::Null);
}

#[tokio::test]
async fn search_returns_document_id_and_respects_scope() {
    let fixture = Fixture::new().await;
    let root = fixture.root().await;
    let document = fixture.upload_text(Some(&root)).await;
    let document_id = id(&document);
    let query = "/api/knowledge/search?q=axolotl";
    let hits = fixture
        .ok(
            Method::GET,
            &format!("{query}&topK=3&sessionId={root}&documentIds={document_id}"),
            None,
        )
        .await;
    assert_eq!(hits[0]["chunk"]["documentId"], document_id);
    assert_eq!(fixture.ok(Method::GET, query, None).await, json!([]));
    let (status, _) = fixture
        .request(
            Method::GET,
            &format!("{query}&documentIds={document_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn memory_links_round_trip_and_traverse_two_hops() {
    let fixture = Fixture::new().await;
    let a = fixture.memory(json!({"content":"记忆甲"})).await;
    let b = fixture.memory(json!({"content":"记忆乙"})).await;
    let c = fixture.memory(json!({"content":"记忆丙"})).await;
    let edge = fixture
        .ok(
            Method::POST,
            "/api/memory/links",
            Some(json!({"fromMemoryId":a,"toMemoryId":b,"kind":"supports"})),
        )
        .await;
    fixture
        .ok(
            Method::POST,
            "/api/memory/links",
            Some(json!({"fromMemoryId":b,"toMemoryId":c,"kind":"related"})),
        )
        .await;
    let links = fixture
        .ok(Method::GET, &format!("/api/memory/{a}/links"), None)
        .await;
    assert_eq!(links[0], edge);
    let neighbors = fixture
        .ok(
            Method::GET,
            &format!("/api/memory/{a}/neighbors?depth=2"),
            None,
        )
        .await;
    assert_eq!(neighbors[0]["memory"]["id"], b);
    assert_eq!(neighbors[1]["memory"]["id"], c);
    assert_eq!(neighbors[1]["depth"], 2);
    let link_path = format!("/api/memory/links/{}", id(&edge));
    assert_eq!(
        fixture.ok(Method::DELETE, &link_path, None).await["ok"],
        true
    );
    assert_eq!(
        fixture.request(Method::DELETE, &link_path, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn errors_are_json_for_unknown_ids_and_bad_parameters() {
    let fixture = Fixture::new().await;
    for (method, path) in [
        (Method::GET, "/api/workflows/missing"),
        (Method::POST, "/api/teams/runs/missing/start"),
        (Method::GET, "/api/teams/tasks/missing"),
        (Method::GET, "/api/documents/missing"),
        (Method::DELETE, "/api/memory/links/missing"),
    ] {
        let (status, body) = fixture.request(method, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_eq!(body["code"], "not_found");
        assert_eq!(body["detail"], Value::Null);
        assert!(body["error"].as_str().is_some());
        assert_eq!(body.as_object().unwrap().len(), 3);
    }
    for (method, path) in [
        (Method::GET, "/api/knowledge/search?q=valid&topK=no"),
        (Method::GET, "/api/documents/%FF"),
        (Method::POST, "/api/documents"),
    ] {
        let (status, body) = fixture.request(method, path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body["code"], "bad_request");
    }
}

#[tokio::test]
async fn workflow_and_task_changes_enforce_cas() {
    let fixture = Fixture::new().await;
    let root = fixture.root().await;
    let workflow = fixture.workflow(&root).await;
    let workflow_path = format!("/api/workflows/{}", id(&workflow));
    let edit = json!({"expectedRevision":workflow["revision"],"name":"新名称"});
    assert_eq!(
        fixture
            .ok(Method::PATCH, &workflow_path, Some(edit.clone()))
            .await["name"],
        "新名称"
    );
    assert_eq!(
        fixture
            .request(Method::PATCH, &workflow_path, Some(edit))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let input = |title| Some(json!({"title":title,"rootSessionId":root}));
    let a = fixture
        .ok(Method::POST, "/api/teams/tasks", input("前置任务"))
        .await;
    let b = fixture
        .ok(Method::POST, "/api/teams/tasks", input("后置任务"))
        .await;
    let deps = format!("/api/teams/tasks/{}/dependencies", id(&b));
    let dep = json!({"blockedBy":id(&a),"expectedRevision":b["revision"]});
    let blocked = fixture.ok(Method::POST, &deps, Some(dep.clone())).await;
    assert_eq!(blocked["status"], "blocked");
    assert_eq!(
        fixture.ok(Method::GET, &deps, None).await[0]["blockedBy"],
        a["id"]
    );
    assert_eq!(
        fixture.request(Method::POST, &deps, Some(dep)).await.0,
        StatusCode::CONFLICT
    );
    fixture
        .ok(
            Method::PATCH,
            &format!("/api/teams/tasks/{}", id(&a)),
            Some(json!({"action":"complete","expectedRevision":a["revision"]})),
        )
        .await;
    let unblocked = fixture
        .ok(Method::GET, &format!("/api/teams/tasks/{}", id(&b)), None)
        .await;
    assert_eq!(unblocked["status"], "pending");
}
