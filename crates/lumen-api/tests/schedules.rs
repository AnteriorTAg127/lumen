//! 会话定时任务的 HTTP 面：`/api/session-schedules`。
//!
//! 五条契约（store 侧的规则这里只是「转发出去有没有变味」）：
//! 1. CRUD 往返：POST 201 → GET 列表/单条 → PATCH → DELETE 204 → GET 404；
//! 2. `?session=` 只过滤，不排序（store 恒定 `nextRunAt ASC, id ASC`）；
//! 3. 校验文案原样透出（`everySecs 必须在 60 到 2592000 之间（秒）`、`name 不能为空`、
//!    未知会话 404「会话 … 不存在」），API 层不重复实现、也不改写；
//! 4. `/run` 只把 `nextRunAt` 拉到 now，`runs` / `lastRunAt` 都不动——真正执行归
//!    调度器的下一轮 tick；
//! 5. `everySecs` 改了才重算时间表；禁用保留原值，重新启用才从 now 重算。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;

const TOKEN: &str = "session-schedules-fixture";
const PATH: &str = "/api/session-schedules";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-schedule-api-{}", ids::new_id()));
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

async fn seed_schedule(app: &Router, session_id: &str, name: &str, every: i64) -> Value {
    let (status, created) = send(
        app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": session_id,
            "name": name,
            "prompt": "把昨天的构建结论整理成三行",
            "everySecs": every,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "建定时任务失败：{created}");
    created
}

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .unwrap_or_else(|err| panic!("不是 RFC3339 时间戳：{raw}（{err}）"))
        .with_timezone(&Utc)
}

#[tokio::test]
async fn create_list_patch_delete_roundtrip() {
    let (_dir, app) = fixture().await;
    let session_id = seed_session(&app, "定时任务往返").await;
    let created = seed_schedule(&app, &session_id, "早上总结", 600).await;

    assert_eq!(created["sessionId"], json!(session_id));
    assert_eq!(created["name"], json!("早上总结"));
    assert_eq!(created["everySecs"], json!(600));
    assert_eq!(created["enabled"], json!(true));
    // 创建不立刻跑：nextRunAt 落在 now+600 附近，lastRunAt 还是 null，runs 为 0。
    assert_eq!(created["runs"], json!(0));
    assert!(created["lastRunAt"].is_null(), "{created}");
    assert!(created["lastError"].is_null(), "{created}");
    let next = ts(created["nextRunAt"].as_str().unwrap());
    let offset = (next - ts(created["createdAt"].as_str().unwrap())).num_seconds();
    assert!(
        (offset - 600).abs() <= 2,
        "nextRunAt 应该正好晚 600 秒，实际 {offset} 秒"
    );

    let id = created["id"].as_str().unwrap().to_string();

    let (status, listed) = send(&app, "GET", PATH, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["count"], json!(1));
    assert_eq!(listed["items"][0]["id"], json!(id));

    let (status, got) = send(&app, "GET", &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["id"], json!(id));

    // 改名字不动时间表。
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "name": "早上总结（改名）" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["name"], json!("早上总结（改名）"));
    assert_eq!(patched["nextRunAt"], created["nextRunAt"]);

    let (status, _) = send(&app, "DELETE", &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, missing) = send(&app, "GET", &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        missing["error"].as_str().unwrap().contains(&id),
        "404 文案应点名是哪一条：{missing}"
    );
}

#[tokio::test]
async fn list_filters_by_session() {
    let (_dir, app) = fixture().await;
    let first = seed_session(&app, "会话甲").await;
    let second = seed_session(&app, "会话乙").await;
    seed_schedule(&app, &first, "甲一", 60).await;
    seed_schedule(&app, &first, "甲二", 120).await;
    seed_schedule(&app, &second, "乙一", 90).await;

    let (status, all) = send(&app, "GET", PATH, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["count"], json!(3));

    let (status, only_first) = send(&app, "GET", &format!("{PATH}?session={first}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(only_first["count"], json!(2));
    for item in only_first["items"].as_array().unwrap() {
        assert_eq!(item["sessionId"], json!(first));
    }
    // 恒定 nextRunAt 升序：60 秒那条排在 120 秒那条前面。
    assert_eq!(only_first["items"][0]["everySecs"], json!(60));
    assert_eq!(only_first["items"][1]["everySecs"], json!(120));

    // 空串与「不过滤」等价（否则前端清空输入框就会得到 0 条）。
    let (status, blank) = send(&app, "GET", &format!("{PATH}?session="), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(blank["count"], json!(3));

    // 不认识的会话不是错误，是一条空列表。
    let (status, unknown) = send(&app, "GET", &format!("{PATH}?session=ses_nope"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unknown["count"], json!(0));
}

#[tokio::test]
async fn validation_errors_keep_their_wording() {
    let (_dir, app) = fixture().await;
    let session_id = seed_session(&app, "校验文案").await;

    let (status, body) = send(
        &app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": session_id,
            "name": "太短",
            "prompt": "x",
            "everySecs": 59,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        json!("everySecs 必须在 60 到 2592000 之间（秒）")
    );

    let (status, body) = send(
        &app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": session_id,
            "name": "   ",
            "prompt": "x",
            "everySecs": 60,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("name 不能为空"));

    let (status, body) = send(
        &app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": session_id,
            "name": "有名字",
            "prompt": "   ",
            "everySecs": 60,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("prompt 不能为空"));

    let (status, body) = send(
        &app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": "ses_does_not_exist",
            "name": "幽灵会话",
            "prompt": "x",
            "everySecs": 60,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], json!("会话 ses_does_not_exist 不存在"));

    let (status, body) = send(
        &app,
        "PATCH",
        &format!("{PATH}/sched_missing"),
        Some(json!({ "name": "改名" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body["error"].as_str().unwrap().contains("sched_missing"),
        "改不存在的任务应该 404：{body}"
    );

    let (status, _) = send(&app, "DELETE", &format!("{PATH}/sched_missing"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn run_pulls_deadline_to_now_without_touching_runs() {
    let (_dir, app) = fixture().await;
    let session_id = seed_session(&app, "手动触发").await;
    // 30 天：下一次本来要等一个月，手动触发必须立刻把它变成「现在就到期」。
    let created = seed_schedule(&app, &session_id, "月度对账", 2_592_000).await;
    let id = created["id"].as_str().unwrap().to_string();

    let (status, body) = send(&app, "POST", &format!("{PATH}/{id}/run"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["due"], json!(true));
    let schedule = &body["schedule"];
    assert_eq!(schedule["id"], json!(id));
    // 只置到期：runs 与 lastRunAt 一动不动，执行是下一轮 tick 的事。
    assert_eq!(schedule["runs"], json!(0));
    assert!(schedule["lastRunAt"].is_null(), "{schedule}");
    let deadline = ts(schedule["nextRunAt"].as_str().unwrap());
    let drift = (Utc::now() - deadline).num_seconds().abs();
    assert!(drift <= 5, "nextRunAt 应被拉到 now，实际差 {drift} 秒");

    // 落库了，不只是响应里改了。
    let (status, reread) = send(&app, "GET", &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reread["nextRunAt"], schedule["nextRunAt"]);
    assert_eq!(reread["runs"], json!(0));

    // 禁用中的任务手动触发是 400：置了 due 调度器也不会领，早点告诉用户。
    let disabled = seed_schedule(&app, &session_id, "暂停的对账", 3_600).await;
    let disabled_id = disabled["id"].as_str().unwrap().to_string();
    let (status, _) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{disabled_id}"),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(&app, "POST", &format!("{PATH}/{disabled_id}/run"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("已禁用"),
        "禁用文案应说明要先启用：{body}"
    );
}

#[tokio::test]
async fn patch_recomputes_deadline_only_when_asked() {
    let (_dir, app) = fixture().await;
    let session_id = seed_session(&app, "改间隔").await;
    let created = seed_schedule(&app, &session_id, "半小时巡检", 1_800).await;
    let id = created["id"].as_str().unwrap().to_string();

    // 只改提示词：时间表不动（用户只是改字，不该重置节奏）。
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "prompt": "只看失败项" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["prompt"], json!("只看失败项"));
    assert_eq!(patched["nextRunAt"], created["nextRunAt"]);

    // 改间隔：从 now 重算，所以 nextRunAt 会比原来更晚（1800 → 7200）。
    let (status, retimed) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "everySecs": 7_200 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retimed}");
    assert_eq!(retimed["everySecs"], json!(7_200));
    let next = ts(retimed["nextRunAt"].as_str().unwrap());
    let offset = (next - Utc::now()).num_seconds();
    assert!(
        (offset - 7_200).abs() <= 5,
        "改 everySecs 后 nextRunAt 应为 now+7200，实际 {offset} 秒"
    );

    // 禁用保留原值，重新启用才重算。
    let (_, disabled) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(disabled["enabled"], json!(false));
    assert_eq!(disabled["nextRunAt"], retimed["nextRunAt"]);

    let (_, enabled) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(enabled["enabled"], json!(true));
    let rearmed = ts(enabled["nextRunAt"].as_str().unwrap());
    assert!(
        rearmed >= next,
        "重新启用应从 now 重算（不该比禁用前更早）：{enabled}"
    );
}
