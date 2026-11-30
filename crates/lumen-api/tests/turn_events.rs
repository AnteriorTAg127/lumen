//! SSE 事件契约快照。
//!
//! 这里测的不是"某段文字对不对"，而是**事件序列的形状**：种类、顺序、
//! 以及少数必须稳定的字段（角色序列、工具名、结束状态）。
//!
//! 变化内容（id、时间戳、token 数）在归一化阶段被替换成占位符，所以
//! 快照不会因为 Mock 文案改写就失效；但一旦事件顺序、种类或工具调用
//! 变了，测试会立刻红。
//!
//! 更新快照：
//! ```text
//! UPDATE_SNAPSHOTS=1 cargo test -p lumen-api --test turn_events
//! ```
//! 更新后务必 `git diff` 看一眼，确认改动是预期的。

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "events-fixture";
const SNAPSHOT_DIR: &str = "tests/snapshots";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    app: Router,
    _dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir =
            TempDir(std::env::temp_dir().join(format!("lumen-events-test-{}", ids::new_id())));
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
        Self { app, _dir: dir }
    }

    async fn json(&self, method: &str, path: &str, input: Option<Value>) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(input.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .unwrap();
        let response = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
        let raw = to_bytes(response.into_body(), 4_000_000).await.unwrap();
        serde_json::from_slice(&raw).unwrap()
    }

    /// 发一条消息并把整条 SSE 流读干净，返回解析后的事件列表。
    async fn turn(&self, session: &str, body: Value) -> Vec<Value> {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/sessions/{session}/messages"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let raw = to_bytes(response.into_body(), 8_000_000).await.unwrap();
        parse_sse(&String::from_utf8_lossy(&raw))
    }
}

fn parse_sse(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .collect()
}

/// 把一条事件压成"形状"字符串：只保留稳定的部分。
fn shape(event: &Value) -> Option<String> {
    let kind = event.get("type")?.as_str()?;
    match kind {
        "turnStarted" | "turnFinished" => {
            let status = event
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let steps = event.get("steps").and_then(Value::as_u64).unwrap_or(0);
            if kind == "turnFinished" {
                Some(format!("{kind} status={status} steps={steps}"))
            } else {
                Some(kind.to_string())
            }
        }
        "messageCreated" | "messageUpdated" => {
            let role = event
                .get("message")
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            let status = event
                .get("message")
                .and_then(|m| m.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            let blocks = event
                .get("message")
                .and_then(|m| m.get("parts"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Some(format!("{kind} role={role} status={status} parts={blocks}"))
        }
        "toolStarted" | "toolFinished" => {
            let name = event.get("name").and_then(Value::as_str).unwrap_or("?");
            let is_error = event
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(format!("{kind} name={name} isError={is_error}"))
        }
        "approvalRequired" | "approvalResolved" => {
            let decision = event.get("decision").and_then(Value::as_str).unwrap_or("-");
            Some(format!("{kind} decision={decision}"))
        }
        // 文本/推理/用量这类高频且有内容变化的帧不逐帧入快照，
        // 只保留"出现过"这一事实，避免 Mock 文案一改就红。
        "textDelta" | "reasoningDelta" | "usageDelta" => None,
        other => Some(other.to_string()),
    }
}

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(SNAPSHOT_DIR)
        .join(format!("{name}.json"))
}

/// 相邻重复帧折叠成一条。
///
/// `messageUpdated … streaming parts=1` 这类帧的数量取决于上游把一段文本切成
/// 几个增量（mock 的切分点、甚至同一平台在不同机器上的读取时序都会影响），
/// 但事件「形状」没变。折叠后再比快照，才不会因为少一条重复帧就红。
fn dedup_consecutive(events: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(events.len());
    for event in events {
        if out.last() != Some(event) {
            out.push(event.clone());
        }
    }
    out
}

fn assert_snapshot(name: &str, actual: &[String]) {
    let actual = dedup_consecutive(actual);
    let actual = actual.as_slice();
    let path = snapshot_path(name);
    if std::env::var("UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(actual).unwrap() + "\n").unwrap();
        return;
    }
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "缺少快照 {}，先跑 UPDATE_SNAPSHOTS=1 cargo test -p lumen-api --test turn_events",
            path.display()
        )
    });
    let expected: Vec<String> = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        expected,
        actual,
        "事件序列与快照不一致（{}）；确认是预期改动后跑 UPDATE_SNAPSHOTS=1 更新",
        path.display()
    );
}

#[tokio::test]
async fn plain_turn_event_shape_is_stable() {
    let fixture = Fixture::new();
    let session = fixture
        .json("POST", "/api/sessions", Some(json!({"title": "事件快照"})))
        .await;
    let session_id = session["id"].as_str().unwrap().to_string();

    let events = fixture
        .turn(&session_id, json!({"text": "你好，介绍一下你自己。"}))
        .await;
    let shapes: Vec<String> = events.iter().filter_map(shape).collect();

    assert!(
        shapes.iter().any(|s| s.starts_with("turnStarted")),
        "缺少 turnStarted：{shapes:?}"
    );
    assert!(
        shapes.iter().any(|s| s.starts_with("turnFinished")),
        "缺少 turnFinished：{shapes:?}"
    );
    assert_snapshot("mock_turn.events", &shapes);
}

#[tokio::test]
async fn tool_turn_event_shape_is_stable() {
    let fixture = Fixture::new();
    let session = fixture
        .json("POST", "/api/sessions", Some(json!({"title": "工具事件"})))
        .await;
    let session_id = session["id"].as_str().unwrap().to_string();

    // "现在几点了" 是 Mock 提供商内置的 time_now 触发词，能稳定走到工具分支。
    let events = fixture
        .turn(&session_id, json!({"text": "现在几点了？"}))
        .await;
    let shapes: Vec<String> = events.iter().filter_map(shape).collect();

    assert!(
        shapes
            .iter()
            .any(|s| s == "toolStarted name=time_now isError=false"),
        "工具事件缺失：{shapes:?}"
    );
    assert_snapshot("mock_tool_turn.events", &shapes);
}
