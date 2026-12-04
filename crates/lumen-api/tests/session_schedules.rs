//! 运行历史的 HTTP 面：`GET /api/session-schedules/{id}/runs`（0.99.0）。
//!
//! 三条契约：
//! 1. 200 形状是 `{ "count": n, "items": [ ScheduleRun… ] }`，字段 camelCase、
//!    最新在前、`count` 是**本次返回条数**；
//! 2. 任务不存在 → 404（「定时任务 {id} 不存在」），不是空数组；
//! 3. `limit` 必须是 1–200 的整数：`0` / `201` / `-1` / `abc` / 空串一律 400，
//!    文案固定为「limit 必须是 1–200 的整数」，不静默 clamp。
//!
//! 历史行没有 HTTP 写入口——只有调度器会写（`record_schedule_run`），`/run` 只置
//! 到期。所以这里的 fixture 额外把 `Store` 交出来，测试直接往库里种历史。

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
use lumen_store::{NewScheduleRun, ScheduleRunOutcome, Store};
use lumen_tools::ToolRegistry;

const TOKEN: &str = "session-schedule-runs-fixture";
const PATH: &str = "/api/session-schedules";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-schedule-runs-api-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 与 `tests/schedules.rs::fixture` 同构，只是把 `Store` 也交出来种历史。
async fn fixture() -> (TempDir, Router, Store) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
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

async fn seed_session(app: &Router, title: &str) -> String {
    let (status, session) = send(
        app,
        "POST",
        "/api/sessions",
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建会话失败：{session}");
    session["id"].as_str().unwrap().to_string()
}

async fn seed_schedule(app: &Router, session_id: &str, name: &str) -> String {
    let (status, created) = send(
        app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": session_id,
            "name": name,
            "prompt": "把昨天的构建结论整理成三行",
            "everySecs": 600,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "建定时任务失败：{created}");
    created["id"].as_str().unwrap().to_string()
}

/// 三种结果各写一条，时间递增：`ok` → `empty` → `failed`。
async fn seed_runs(store: &Store, schedule_id: &str) {
    let rows = [
        (
            "2026-03-01T00:00:00.000Z",
            ScheduleRunOutcome::Ok,
            Some("msg_ok"),
            None,
            4,
            Some("text"),
        ),
        (
            "2026-03-01T00:01:00.000Z",
            ScheduleRunOutcome::Empty,
            None,
            None,
            3,
            Some("tools"),
        ),
        (
            "2026-03-01T00:02:00.000Z",
            ScheduleRunOutcome::Failed,
            None,
            Some("provider 502"),
            1,
            None,
        ),
    ];
    for (ran_at, outcome, message_id, error, steps, stop_reason) in rows {
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id,
                ran_at,
                outcome,
                message_id,
                error,
                steps,
                stop_reason,
            })
            .await
            .unwrap();
    }
}

/// 200 形状：`{ count, items }`，camelCase、最新在前、`count` 是本次条数。
#[tokio::test]
async fn runs_returns_count_and_items_shape() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "运行历史形状").await;
    let schedule_id = seed_schedule(&app, &session_id, "三种结果").await;
    seed_runs(&store, &schedule_id).await;

    let (status, body) = send(
        &app,
        "GET",
        &format!("{PATH}/{schedule_id}/runs?limit=20"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(3), "count 是本次返回条数：{body}");
    let items = body["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 3);

    // 最新在前：failed → empty → ok。
    let outcomes: Vec<&str> = items
        .iter()
        .map(|item| item["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(outcomes, vec!["failed", "empty", "ok"]);

    let newest = &items[0];
    for key in [
        "id",
        "scheduleId",
        "ranAt",
        "outcome",
        "messageId",
        "error",
        "steps",
        "stopReason",
    ] {
        assert!(
            newest.get(key).is_some(),
            "响应里要有 camelCase 键 {key}：{newest}"
        );
    }
    assert_eq!(newest["scheduleId"], json!(schedule_id));
    assert_eq!(newest["ranAt"], json!("2026-03-01T00:02:00.000Z"));
    assert_eq!(newest["error"], json!("provider 502"));
    assert!(newest["messageId"].is_null());
    assert!(
        newest["id"].as_str().unwrap().starts_with("srun_"),
        "id 应是 srun_ 前缀：{newest}"
    );

    let oldest = &items[2];
    assert_eq!(oldest["outcome"], json!("ok"));
    assert_eq!(oldest["messageId"], json!("msg_ok"));
    assert!(oldest["error"].is_null());

    // 不带 limit 也能读（缺省 20），形状一致。
    let (status, defaulted) = send(&app, "GET", &format!("{PATH}/{schedule_id}/runs"), None).await;
    assert_eq!(status, StatusCode::OK, "{defaulted}");
    assert_eq!(defaulted["count"], json!(3));

    // limit 是「最多读几条」，从最新一侧切。
    let (status, page) = send(
        &app,
        "GET",
        &format!("{PATH}/{schedule_id}/runs?limit=2"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["count"], json!(2));
    assert_eq!(page["items"][0]["outcome"], json!("failed"));
    assert_eq!(page["items"][1]["outcome"], json!("empty"));
}

/// 任务不存在 → 404，文案与其它单条接口同一套。
#[tokio::test]
async fn runs_unknown_schedule_is_404() {
    let (_dir, app, _store) = fixture().await;
    let missing = "sched_00000000000000000000000000000000";

    let (status, body) = send(&app, "GET", &format!("{PATH}/{missing}/runs"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        body["error"],
        json!(format!("定时任务 {missing} 不存在")),
        "404 文案要复用单条接口的写法"
    );

    // 删掉的任务同样 404：历史被 delete_session_schedule 一起清走，不会回空数组。
    let session_id = seed_session(&app, "删了就 404").await;
    let schedule_id = seed_schedule(&app, &session_id, "会被删").await;
    let (status, _) = send(&app, "DELETE", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/runs"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// `limit` 必须是 1–200 的整数，越界/非数字/空串一律 400 且不 clamp。
#[tokio::test]
async fn runs_rejects_bad_limit() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "limit 校验").await;
    let schedule_id = seed_schedule(&app, &session_id, "读几条").await;
    seed_runs(&store, &schedule_id).await;

    for bad in ["0", "201", "-1", "abc", "1.5", ""] {
        let (status, body) = send(
            &app,
            "GET",
            &format!("{PATH}/{schedule_id}/runs?limit={bad}"),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "limit={bad} 应 400：{body}"
        );
        assert_eq!(
            body["error"],
            json!("limit 必须是 1–200 的整数"),
            "limit={bad} 的文案要固定"
        );
        assert_eq!(body["code"], json!("bad_request"));
    }

    // 边界值是合法的。
    for good in ["1", "200"] {
        let (status, body) = send(
            &app,
            "GET",
            &format!("{PATH}/{schedule_id}/runs?limit={good}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "limit={good} 应可用：{body}");
    }
}

/// 0.100.0：每项多 `steps`（number）与 `stopReason`（string|null，键恒在）。
///
/// 键恒在比「有值才出现」重要：前端按 `item.stopReason === null` 判断「没记录」，
/// 缺键会让它落到 `undefined` 分支；而 `steps` 必须是 JSON number，不是字符串。
#[tokio::test]
async fn runs_expose_steps_and_stop_reason() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "步数与停因").await;
    let schedule_id = seed_schedule(&app, &session_id, "跑了三步").await;
    seed_runs(&store, &schedule_id).await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/runs"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 3);

    for item in items {
        assert!(
            item["steps"].is_number(),
            "steps 必须是 number（i64 落 JSON）：{item}"
        );
        assert!(
            item["steps"].as_i64().unwrap() >= 0,
            "steps 不应为负：{item}"
        );
        assert!(
            item.get("stopReason").is_some(),
            "stopReason 键必须恒在（可为 null）：{item}"
        );
    }

    // 最新在前：failed(steps=1, null) → empty(steps=3, tools) → ok(steps=4, text)。
    assert_eq!(items[0]["steps"], json!(1));
    assert!(items[0]["stopReason"].is_null(), "老调用方写 NULL");
    assert_eq!(items[1]["steps"], json!(3));
    assert_eq!(items[1]["stopReason"], json!("tools"));
    assert_eq!(items[2]["steps"], json!(4));
    assert_eq!(items[2]["stopReason"], json!("text"));
}
