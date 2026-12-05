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
//!
//! 0.104.0：历史多了 `verdict` / `baselineRuns` / `baselineOk`（恢复后的第一次对比），
//! 任务多了 `recoveredAt`（恢复的时刻）。三列只在「恢复后第一轮」有值，其余是 `null`。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::{NewScheduleRun, RunVerdict, ScheduleRunOutcome, Store};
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

/// 让真实时钟前进几毫秒。
///
/// 0.111.0 起 `capacity` 的回访窗口上界是「下一次改动」（最新一次是 `now`），
/// 未来时间戳不再属于任何窗口。而这些用例走的是真 HTTP + 真时钟：`PATCH` 写入
/// 的 `changedAt` 就是此刻，所以「变更之后」的轮次只能靠真的等一会儿才能落在
/// `changedAt` 与 `now` 之间。5ms 足够压过毫秒精度，又不至于拖慢用例。
async fn sleep_ms(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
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

// ---------------------------------------------------------------------------
// 0.102.0：自动暂停的原因与恢复端点
// ---------------------------------------------------------------------------

/// `pausedReason` 在列表 / 详情里都有；没被系统停过就是 `null`。
#[tokio::test]
async fn paused_reason_appears_in_list_and_detail() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "暂停原因").await;
    let schedule_id = seed_schedule(&app, &session_id, "会空转的任务").await;

    let (status, detail) = send(&app, "GET", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        detail.get("pausedReason").is_some(),
        "详情必须带 pausedReason 键（值可为 null）：{detail}"
    );
    assert_eq!(
        detail["pausedReason"],
        Value::Null,
        "新建任务不是自动暂停的"
    );

    store
        .pause_session_schedule(&schedule_id, "连续 5 轮没有产出")
        .await
        .unwrap();

    let (_, listed) = send(&app, "GET", &format!("{PATH}?session={session_id}"), None).await;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["items"][0]["enabled"], false);
    assert_eq!(
        listed["items"][0]["pausedReason"], "连续 5 轮没有产出",
        "列表也要能解释「为什么停了」"
    );
}

/// `POST …/resume`：启用 + 清原因，返回更新后的整行；不动 `nextRunAt`。
#[tokio::test]
async fn resume_enables_and_clears_paused_reason() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "恢复任务").await;
    let schedule_id = seed_schedule(&app, &session_id, "暂停后恢复").await;
    let paused = store
        .pause_session_schedule(&schedule_id, "连续 5 轮没有产出")
        .await
        .unwrap();

    let (status, resumed) = send(&app, "POST", &format!("{PATH}/{schedule_id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK, "恢复失败：{resumed}");
    assert_eq!(resumed["enabled"], true, "恢复后 enabled=true");
    assert_eq!(
        resumed["pausedReason"],
        Value::Null,
        "恢复要清掉自动暂停的原因"
    );
    assert_eq!(
        resumed["nextRunAt"], paused.next_run_at,
        "恢复不改 nextRunAt：到点就照常跑，没到点就保持原节奏"
    );

    let (_, stored) = send(&app, "GET", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(stored["enabled"], true);
    assert_eq!(stored["pausedReason"], Value::Null);
}

/// 未知 id 的恢复 → 404，不是幂等的 200。
#[tokio::test]
async fn resume_unknown_schedule_is_404() {
    let (_dir, app, _store) = fixture().await;
    let missing = "sched_00000000000000000000000000000000";
    let (status, body) = send(&app, "POST", &format!("{PATH}/{missing}/resume"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains(missing),
        "404 文案要带 id：{body}"
    );
}

/// 没有 `/pause` 路由：暂停是调度器的判断，人想停用走 PATCH。
#[tokio::test]
async fn pause_route_does_not_exist() {
    let (_dir, app, _store) = fixture().await;
    let session_id = seed_session(&app, "没有暂停路由").await;
    let schedule_id = seed_schedule(&app, &session_id, "只能停用").await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("{PATH}/{schedule_id}/pause"))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "POST /pause 不应存在：人想停就是 PATCH enabled=false"
    );
}

// ---------------------------------------------------------------------------
// 0.104.0（迁移 v24）：改完提示词恢复之后，到底有没有变好
// ---------------------------------------------------------------------------

/// 历史里的三列要真的到得了客户端：`verdict` / `baselineRuns` / `baselineOk`。
///
/// 走完整链路：种 2 条基线 → POST …/resume 留下恢复时刻 → 再记一轮 `ok`
/// （手动触发、CLI、调度器都是这条写入路径，都不带 verdict）→ store 自己算出
/// `better` 并把基线 2/1 一起落库 → GET 出来。
#[tokio::test]
async fn runs_expose_verdict_fields() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "恢复后的结论").await;
    let schedule_id = seed_schedule(&app, &session_id, "改完提示词看看").await;

    // 恢复之前跑过两轮：一轮 ok、一轮 empty。这就是基线。
    for (ran_at, outcome) in [
        ("2026-03-01T00:00:00.000Z", ScheduleRunOutcome::Ok),
        ("2026-03-01T00:01:00.000Z", ScheduleRunOutcome::Empty),
    ] {
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: &schedule_id,
                ran_at,
                outcome,
                message_id: None,
                error: None,
                steps: 1,
                stop_reason: Some("text"),
            })
            .await
            .unwrap();
    }

    let (status, resumed) = send(&app, "POST", &format!("{PATH}/{schedule_id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert!(
        resumed["recoveredAt"].is_string(),
        "resume 要把 recoveredAt 写成 now：{resumed}"
    );

    // 恢复后的第一轮。调度器写历史时不带 verdict，结论由 store 算。
    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule_id,
            ran_at: "2026-03-01T00:02:00.000Z",
            outcome: ScheduleRunOutcome::Ok,
            message_id: Some("msg_after_resume"),
            error: None,
            steps: 2,
            stop_reason: Some("text"),
        })
        .await
        .unwrap();

    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/runs"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["ranAt"], json!("2026-03-01T00:02:00.000Z"));

    assert_eq!(items[0]["verdict"], json!("better"), "{:?}", items[0]);
    assert_eq!(items[0]["baselineRuns"], json!(2), "基线轮数要能读出来");
    assert_eq!(items[0]["baselineOk"], json!(1), "基线里的 ok 数要能读出来");

    // 基线那两轮不带结论：三列恒在，值为 null——「不在对比范围内」不是「比平了」。
    for item in &items[1..] {
        for key in ["verdict", "baselineRuns", "baselineOk"] {
            assert!(
                item.get(key).is_some(),
                "{key} 键必须恒在（可为 null）：{item}"
            );
            assert!(item[key].is_null(), "旧轮次的 {key} 应为 null：{item}");
        }
    }

    // 恢复时刻被这一轮用掉了：开关关掉，下一轮不会再被标一次。
    let (status, schedule) = send(&app, "GET", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{schedule}");
    assert!(
        schedule["recoveredAt"].is_null(),
        "恢复后第一轮记完，recoveredAt 应回到 null：{schedule}"
    );
}

/// `recoveredAt` 在详情 / 列表里都有；没恢复过是 `null`，恢复后是那个时刻。
#[tokio::test]
async fn schedule_exposes_recovered_at() {
    let (_dir, app, _store) = fixture().await;
    let session_id = seed_session(&app, "恢复时刻对外").await;
    let schedule_id = seed_schedule(&app, &session_id, "看得到恢复时刻").await;

    let (status, before) = send(&app, "GET", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert!(
        before.get("recoveredAt").is_some(),
        "recoveredAt 必须是显式键（缺键会让客户端分叉）：{before}"
    );
    assert!(before["recoveredAt"].is_null(), "没恢复过是 null：{before}");

    let (status, resumed) = send(&app, "POST", &format!("{PATH}/{schedule_id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    let stamped = resumed["recoveredAt"]
        .as_str()
        .expect("恢复后 recoveredAt 必须是字符串")
        .to_string();
    assert!(
        chrono::DateTime::parse_from_rfc3339(&stamped).is_ok(),
        "recoveredAt 应是 RFC3339，实际 {stamped}"
    );
    assert_eq!(
        resumed["nextRunAt"], before["nextRunAt"],
        "恢复不改 nextRunAt（恢复不是重置周期）"
    );

    // 列表与详情都要带同一个值：客户端靠它判断「这个任务刚被恢复过」。
    let (status, detail) = send(&app, "GET", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["recoveredAt"], json!(stamped));

    let (status, list) = send(&app, "GET", &format!("{PATH}?session={session_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let row = list["items"]
        .as_array()
        .expect("列表是 {items, count}")
        .iter()
        .find(|row| row["id"] == json!(schedule_id))
        .expect("列表里应有这条任务");
    assert_eq!(row["recoveredAt"], json!(stamped));
}

// ---------------------------------------------------------------------------
// 0.105.0：恢复尝试时间线与提示词历史
// ---------------------------------------------------------------------------

/// `/attempts` 一次给出时间线和趋势判读：两条 worse 之后 `advice` 不该是空串。
#[tokio::test]
async fn attempts_exposes_trend() {
    let (_dir, app, store) = fixture().await;
    let session = seed_session(&app, "尝试时间线").await;
    let id = seed_schedule(&app, &session, "越改越差").await;

    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &id,
            ran_at: "2026-03-01T00:00:00.000Z",
            outcome: ScheduleRunOutcome::Ok,
            message_id: None,
            error: None,
            steps: 1,
            stop_reason: None,
        })
        .await
        .unwrap();
    for at in ["2026-03-01T00:01:00.000Z", "2026-03-01T00:02:00.000Z"] {
        store.resume_session_schedule(&id).await.unwrap();
        store
            .record_session_schedule_run(
                &id,
                at,
                ScheduleRunOutcome::Failed,
                None,
                Some("模型超时"),
                0,
                Some("error"),
                None,
                0,
                0,
            )
            .await
            .unwrap();
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}/attempts"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 2, "只有带 verdict 的轮次进时间线：{body}");
    assert_eq!(items[0]["ranAt"], "2026-03-01T00:02:00.000Z");
    assert_eq!(items[0]["verdict"], "worse");
    assert_eq!(items[0]["outcome"], "failed");
    assert_eq!(items[0]["stopReason"], "error");

    let trend = &body["trend"];
    assert_eq!(trend["attempts"], 2);
    assert_eq!(trend["regressing"], 2, "两次都 worse：累计数");
    assert_eq!(trend["improving"], 0);
    assert_eq!(trend["stuck"], 0);
    assert_eq!(
        trend["latest"]["ranAt"], "2026-03-01T00:02:00.000Z",
        "latest 与 items[0] 同一条"
    );
    assert_eq!(
        trend["advice"],
        "连续两次更差：改的方向可能错了，先回退上一版提示词再试"
    );
}

/// `limit` 的 400 排在 404 之前：请求本身写错了，先去修请求。
#[tokio::test]
async fn attempts_limit_validation_before_404() {
    let (_dir, app, _store) = fixture().await;
    let missing = "sched_00000000000000000000000000000000";

    for limit in ["0", "51", "-1", "abc", "1.5", ""] {
        let (status, body) = send(
            &app,
            "GET",
            &format!("{PATH}/{missing}/attempts?limit={limit}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "limit={limit} → {body}");
        assert_eq!(body["error"], "limit 必须是 1–50 的整数");
        assert_eq!(body["code"], "bad_request");
    }

    // 合法 limit 但任务不存在 → 404。
    let (status, body) = send(&app, "GET", &format!("{PATH}/{missing}/attempts"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], format!("定时任务 {missing} 不存在"));

    for limit in ["1", "50"] {
        let session = seed_session(&app, "合法 limit").await;
        let id = seed_schedule(&app, &session, "没有恢复过").await;
        let (status, body) = send(
            &app,
            "GET",
            &format!("{PATH}/{id}/attempts?limit={limit}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "limit={limit} → {body}");
        assert_eq!(body["items"].as_array().unwrap().len(), 0, "从没恢复过");
        assert_eq!(body["trend"]["attempts"], 0);
        assert!(body["trend"]["latest"].is_null());
        assert_eq!(body["trend"]["advice"], "");
    }
}

/// `/rescue` 的 `previousPrompts`：改两次 → 两条旧文案、最新在前、不含当前这一版。
#[tokio::test]
async fn rescue_exposes_previous_prompts() {
    let (_dir, app, _store) = fixture().await;
    let session = seed_session(&app, "上一版").await;
    let id = seed_schedule(&app, &session, "改两次").await;

    // 一个从没改过的任务：字段在、是空数组（不是 null、不是缺字段）。
    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["previousPrompts"], json!([]), "没有历史就是空数组");
    let first_prompt = body["schedule"]["prompt"]
        .as_str()
        .expect("当前提示词")
        .to_string();

    for prompt in ["第二版：只看失败用例", "第三版：只看失败用例并给出复现步骤"]
    {
        let (status, body) = send(
            &app,
            "PATCH",
            &format!("{PATH}/{id}"),
            Some(json!({ "prompt": prompt })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let previous = body["previousPrompts"].as_array().expect("previousPrompts");
    assert_eq!(previous.len(), 2, "改两次留两版：{body}");
    assert_eq!(previous[0]["prompt"], "第二版：只看失败用例", "最新在前");
    assert_eq!(
        previous[1]["prompt"],
        first_prompt.as_str(),
        "最后一条是首版原文"
    );
    assert!(
        previous[0]["replacedAt"].as_str().is_some(),
        "每条都带 replacedAt"
    );
    assert!(
        previous
            .iter()
            .all(|entry| entry["prompt"] != body["schedule"]["prompt"]),
        "历史里不含当前这一版"
    );
}

// ---------------------------------------------------------------------------
// 0.106.0：每次恢复对到「当时用的是哪一版提示词」
// ---------------------------------------------------------------------------

/// 造一次「恢复后的第一轮」：显式给 verdict，好让断言不依赖「此刻跑过几轮」。
async fn seed_attempt(store: &Store, schedule_id: &str, ran_at: &str, verdict: RunVerdict) {
    store.resume_session_schedule(schedule_id).await.unwrap();
    store
        .record_session_schedule_run(
            schedule_id,
            ran_at,
            ScheduleRunOutcome::Empty,
            None,
            None,
            1,
            Some("tools"),
            Some(verdict),
            0,
            0,
        )
        .await
        .unwrap();
}

/// `/attempts` 多了 `versions[]`，`items[]` 多了 `promptIndex`：改两次 → v0 / v1 / v2。
#[tokio::test]
async fn attempts_expose_prompt_versions() {
    let (_dir, app, store) = fixture().await;
    let session = seed_session(&app, "版本回执").await;
    let id = seed_schedule(&app, &session, "改两次看版本").await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first_prompt = body["prompt"].as_str().expect("首版文案").to_string();

    // v0 任期里的一次恢复：远早于任何一次改写。
    seed_attempt(&store, &id, "2020-01-01T00:00:00.000Z", RunVerdict::Better).await;

    let (status, body) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "prompt": "第二版：只看失败用例" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // `replaced_at` 是毫秒精度：睡一会儿才排得出「v0 之后、v1 之前」。
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    seed_attempt(&store, &id, &lumen_core::time::now_iso(), RunVerdict::Same).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    let (status, body) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "prompt": "第三版：只看失败用例并给出复现步骤" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    seed_attempt(&store, &id, &lumen_core::time::now_iso(), RunVerdict::Worse).await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}/attempts"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let items = body["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 3, "{body}");
    assert_eq!(
        items[0]["promptIndex"],
        json!(2),
        "晚于所有替换 → 当前那一版"
    );
    assert_eq!(items[1]["promptIndex"], json!(1));
    assert_eq!(items[2]["promptIndex"], json!(0), "最早那次用首版");

    let versions = body["versions"].as_array().expect("versions 是数组");
    assert_eq!(versions.len(), 3, "两行历史 + 当前一版：{body}");
    assert_eq!(versions[0]["index"], json!(0));
    assert_eq!(versions[0]["prompt"], json!(first_prompt));
    assert_eq!(
        versions[0]["preview"],
        json!(first_prompt),
        "首行短，不截断"
    );
    assert!(versions[0]["since"].is_null(), "最早那版不知道从哪开始");
    assert!(
        versions[0]["replacedAt"].is_string(),
        "被换掉过就有 replacedAt：{}",
        versions[0]
    );
    assert_eq!(versions[2]["index"], json!(2));
    assert_eq!(
        versions[2]["prompt"],
        json!("第三版：只看失败用例并给出复现步骤")
    );
    assert!(versions[2]["replacedAt"].is_null(), "当前那版还没被换掉");
    assert!(versions[2]["since"].is_string(), "它从上一版的替换时刻开始");

    // 四个计数恒在（键在、值是数字），且按版本归堆。
    for version in versions {
        for key in ["attempts", "better", "same", "worse"] {
            assert!(
                version[key].is_i64() || version[key].is_u64(),
                "versions[].{key} 必须是数字：{version}"
            );
        }
        assert_eq!(version["attempts"], json!(1), "{version}");
    }
    assert_eq!(versions[0]["better"], json!(1));
    assert_eq!(versions[1]["same"], json!(1));
    assert_eq!(versions[2]["worse"], json!(1));

    // trend 与 items 仍然同源：latest 就是 items[0]，版本号也一起带出来。
    assert_eq!(body["trend"]["latest"]["ranAt"], items[0]["ranAt"]);
    assert_eq!(body["trend"]["latest"]["promptIndex"], json!(2));
}

/// 每版都带「相对上一版改了哪几句」（0.107.0）。
///
/// 走 HTTP 看的是**对外形状**：`diff[].kind` 是小写 `removed` / `added`、`diffTruncated`
/// 是布尔、最早那版是 `[]`。文案整句换掉的场景下顺序固定为「先删后加」，所以首条
/// `removed`、末条 `added`——这条顺序就是界面上红色行排在绿色行前面的依据。
#[tokio::test]
async fn attempts_expose_version_diff() {
    let (_dir, app, _store) = fixture().await;
    let session = seed_session(&app, "版本差异").await;
    let id = seed_schedule(&app, &session, "改一次看差异").await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first_prompt = body["prompt"].as_str().expect("首版文案").to_string();

    let (status, body) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{id}"),
        Some(json!({ "prompt": "第二版：只看失败用例" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(&app, "GET", &format!("{PATH}/{id}/attempts"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let versions = body["versions"].as_array().expect("versions 是数组");
    assert_eq!(versions.len(), 2, "一版历史 + 当前一版：{body}");

    assert_eq!(
        versions[0]["diff"],
        json!([]),
        "最早那版没有上一版，diff 必须是空数组：{}",
        versions[0]
    );
    assert_eq!(versions[0]["diffTruncated"], json!(false));

    let diff = versions[1]["diff"].as_array().expect("diff 是数组");
    assert!(!diff.is_empty(), "改过文案就该有差异行：{body}");
    assert!(
        diff.iter().any(|line| line["kind"] == json!("added")),
        "换了句子至少要有一条 added：{diff:?}"
    );
    assert!(
        diff.iter().any(|line| line["kind"] == json!("removed")),
        "上一版那句要作为 removed 出现：{diff:?}"
    );
    assert_eq!(
        diff.first().expect("非空")["kind"],
        json!("removed"),
        "先删后加：界面上红色行在前"
    );
    assert_eq!(diff.last().expect("非空")["kind"], json!("added"));
    assert_eq!(
        diff[0]["text"],
        json!(first_prompt),
        "删掉的那行就是上一版的原文"
    );
    assert_eq!(diff[1]["text"], json!("第二版：只看失败用例"));
    assert_eq!(
        versions[1]["diffTruncated"],
        json!(false),
        "两条变化远不到 40，不该说被截断"
    );
}

/// 未知 id 的 `/attempts` 是 404（不是空报告）：空报告会被读成「从没改过提示词」。
///
/// `limit` 的 400 排在它前面，见 `attempts_limit_validation_before_404`。
#[tokio::test]
async fn attempts_unknown_schedule_is_404() {
    let (_dir, app, _store) = fixture().await;
    let missing = "sched_00000000000000000000000000000000";

    let (status, body) = send(&app, "GET", &format!("{PATH}/{missing}/attempts"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], format!("定时任务 {missing} 不存在"));
    assert_eq!(body["code"], "not_found");
    assert!(body.get("versions").is_none(), "404 不带半截回执：{body}");
}

// ---------------------------------------------------------------------------
// 0.108.0：跨任务停因透视
// ---------------------------------------------------------------------------

/// `days` 的 400：文案固定、`code=bad_request`，而且**不看库**（没有 id 可查）。
#[tokio::test]
async fn insights_reject_bad_days() {
    let (_dir, app, _store) = fixture().await;
    for days in ["0", "366", "-1", "abc", "1.5", ""] {
        let (status, body) = send(&app, "GET", &format!("{PATH}/insights?days={days}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "days={days:?}：{body}");
        assert_eq!(body["error"], "days 必须是 1–365 的整数", "days={days:?}");
        assert_eq!(body["code"], "bad_request", "days={days:?}");
    }
    // 缺省 30：不带参数必须是 200（`days` 不是必填项）。
    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 30);
}

/// 200 形状与计数：按停因归堆、NULL 桶在、verdict 只算非空行、跨任务合计。
#[tokio::test]
async fn insights_group_by_stop_reason() {
    let (_dir, app, store) = fixture().await;
    let session_a = seed_session(&app, "跨任务透视 A").await;
    let alpha = seed_schedule(&app, &session_a, "任务 A").await;
    let session_b = seed_session(&app, "跨任务透视 B").await;
    let beta = seed_schedule(&app, &session_b, "任务 B").await;

    // 时间必须落在窗口内：`insights` 按「最近 30 天」聚合，写死的老日期会被窗口
    // 挡在外面，测试就变成「什么都没统计到」而不是「统计对了」。
    let now = lumen_core::time::now_iso();
    let rows: [(&str, ScheduleRunOutcome, Option<&str>, Option<RunVerdict>); 5] = [
        // max_steps ×3，其中两条带 verdict=worse（恢复后更容易变差的典型）。
        (
            &alpha,
            ScheduleRunOutcome::Failed,
            Some("max_steps"),
            Some(RunVerdict::Worse),
        ),
        (
            &alpha,
            ScheduleRunOutcome::Failed,
            Some("max_steps"),
            Some(RunVerdict::Worse),
        ),
        (&alpha, ScheduleRunOutcome::Empty, Some("max_steps"), None),
        (&beta, ScheduleRunOutcome::Empty, Some("empty"), None),
        // 0.100.0 之前的行：没有 stop_reason。它必须自成一杯 `reason: null`。
        (&beta, ScheduleRunOutcome::Empty, None, None),
    ];
    for (schedule_id, outcome, stop_reason, verdict) in rows {
        store
            .record_session_schedule_run(
                schedule_id,
                &now,
                outcome,
                None,
                None,
                2,
                stop_reason,
                verdict,
                0,
                0,
            )
            .await
            .unwrap();
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], 30);
    assert_eq!(body["runs"], 5, "{body}");
    assert_eq!(body["tasks"], 2, "{body}");
    assert!(
        body["since"].as_str().unwrap().ends_with("T00:00:00Z"),
        "since 是窗口起点的 UTC 时刻：{}",
        body["since"]
    );

    let buckets = body["byStopReason"]
        .as_array()
        .expect("byStopReason 是数组");
    assert_eq!(buckets.len(), 3, "max_steps / empty / null 三桶：{body}");
    assert_eq!(buckets[0]["reason"], "max_steps", "3 轮的在最前：{body}");
    assert_eq!(buckets[0]["label"], "撞到步数上限");
    assert_eq!(buckets[0]["runs"], 3);
    assert_eq!(buckets[0]["failed"], 2);
    assert_eq!(buckets[0]["empty"], 1);
    assert_eq!(buckets[0]["better"], 0);
    assert_eq!(buckets[0]["worse"], 2, "只有 2 条带 verdict 的算进对比");
    assert!(buckets[0]["advice"]
        .as_str()
        .unwrap()
        .contains("max_turn_steps"));

    // NULL 桶：reason 是 JSON null，label 写明「没记录（0.100.0 之前）」。
    let unrecorded = buckets
        .iter()
        .find(|bucket| bucket["reason"].is_null())
        .expect("reason:null 的桶必须出现");
    assert_eq!(unrecorded["label"], "没记录（0.100.0 之前）");
    assert_eq!(unrecorded["runs"], 1);
    assert_eq!(unrecorded["empty"], 1);

    let advice = body["advice"].as_array().expect("advice 是数组");
    assert!(!advice.is_empty(), "有集中的停因就必须给结论：{body}");
    assert!(advice.len() <= 3, "{body}");
}

// ---------------------------------------------------------------------------
// 0.109.0：targets（只反查 max_steps 的具体任务）
// ---------------------------------------------------------------------------

/// 没有容量型停因时：`targets` 是空数组（不是 null、不是缺字段）。
#[tokio::test]
async fn insights_targets_empty_without_capacity_runs() {
    let (_dir, app, store) = fixture().await;
    let session = seed_session(&app, "没有容量问题").await;
    let schedule = seed_schedule(&app, &session, "只空产出").await;
    let now = lumen_core::time::now_iso();
    // 3 轮 empty：这是提示词/收敛条件问题，不该进「该动手」名单。
    for _ in 0..3 {
        store
            .record_session_schedule_run(
                &schedule,
                &now,
                ScheduleRunOutcome::Empty,
                None,
                None,
                3,
                Some("empty"),
                None,
                0,
                0,
            )
            .await
            .unwrap();
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let targets = body["targets"]
        .as_array()
        .expect("targets 必须是数组：{body}");
    assert!(targets.is_empty(), "empty 桶不进名单：{body}");
}

/// 有容量型停因时：形状对（camelCase 全字段）、至少 2 轮、按轮数降序。
#[tokio::test]
async fn insights_targets_list_max_steps_tasks() {
    let (_dir, app, store) = fixture().await;
    let session_a = seed_session(&app, "容量任务 A").await;
    let alpha = seed_schedule(&app, &session_a, "任务 A").await;
    let session_b = seed_session(&app, "容量任务 B").await;
    let beta = seed_schedule(&app, &session_b, "任务 B").await;
    let now = lumen_core::time::now_iso();
    let rows: [(&str, ScheduleRunOutcome, &str); 5] = [
        (&alpha, ScheduleRunOutcome::Failed, "max_steps"),
        (&alpha, ScheduleRunOutcome::Failed, "max_steps"),
        (&alpha, ScheduleRunOutcome::Empty, "max_steps"),
        (&beta, ScheduleRunOutcome::Failed, "max_steps"),
        (&beta, ScheduleRunOutcome::Empty, "max_steps"),
    ];
    for (schedule_id, outcome, stop_reason) in rows {
        store
            .record_session_schedule_run(
                schedule_id,
                &now,
                outcome,
                None,
                None,
                12,
                Some(stop_reason),
                None,
                0,
                0,
            )
            .await
            .unwrap();
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let targets = body["targets"].as_array().expect("targets 必须是数组");
    assert_eq!(targets.len(), 2, "两条任务都撞过 max_steps：{body}");

    let first = &targets[0];
    assert_eq!(first["scheduleId"], alpha, "轮数多的在前：{body}");
    assert_eq!(first["name"], "任务 A");
    assert_eq!(first["runs"], 3);
    assert_eq!(first["failed"], 2);
    assert_eq!(first["empty"], 1);
    assert_eq!(first["lastLabel"], "撞到步数上限");
    assert_eq!(first["enabled"], true);
    assert!(
        first["runs"].as_i64().unwrap() >= 2,
        "名单里的任务至少撞过 2 轮：{body}"
    );

    let second = &targets[1];
    assert_eq!(second["scheduleId"], beta);
    assert_eq!(second["runs"], 2);
    assert!(second["runs"].as_i64().unwrap() <= first["runs"].as_i64().unwrap());
}

// ---------------------------------------------------------------------------
// 0.110.0：`capacity`（改完步数上限之后到底有没有用）
// ---------------------------------------------------------------------------

/// 从没记录过容量变更时，`capacity` 是显式的 `null`（键在、值为 null）。
///
/// 不能省掉这个键：前端 `insights.capacity === null` 与「字段不存在」是两件事，
/// 后者会让人以为是旧服务端。
#[tokio::test]
async fn insights_capacity_is_null_without_changes() {
    let (_dir, app, _store) = fixture().await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let capacity = body
        .get("capacity")
        .unwrap_or_else(|| panic!("capacity 键必须存在（没有记录时是 null）：{body}"));
    assert!(capacity.is_null(), "没有变更记录 → null：{capacity}");
}

/// `PATCH /api/settings` 提高上限之后，`capacity` 跟着出现，并给出三态结论。
///
/// 走的是真 HTTP PATCH：这条用例同时验证「设置接口会做记录」这件旁路写入，而不
/// 只是验证 store 的读数。
#[tokio::test]
async fn insights_capacity_follows_settings_patch() {
    let (_dir, app, store) = fixture().await;
    let session = seed_session(&app, "容量后续").await;
    let schedule = seed_schedule(&app, &session, "老是撞上限").await;

    // 变更**之前**撞过一次：这条任务因此算「原本撞线」的样本。
    let before = (Utc::now() - Duration::seconds(60)).to_rfc3339_opts(SecondsFormat::Millis, true);
    store
        .record_session_schedule_run(
            &schedule,
            &before,
            ScheduleRunOutcome::Failed,
            None,
            None,
            12,
            Some("max_steps"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    // 默认 12 → 20：这一步必须落下一条容量改动。
    let (status, settings) = send(
        &app,
        "PATCH",
        "/api/settings",
        Some(json!({ "maxTurnSteps": 20 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["maxTurnSteps"], 20);

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let capacity = body["capacity"].clone();
    assert!(!capacity.is_null(), "改过就要有 capacity：{body}");
    assert_eq!(capacity["field"], "maxTurnSteps");
    assert_eq!(capacity["fromValue"], 12, "改之前是默认的 12");
    assert_eq!(capacity["toValue"], 20);
    assert_eq!(
        capacity["verdict"], "pending",
        "变更之后还没有轮次 → pending（不知道，不是没用）：{body}"
    );
    assert_eq!(capacity["runs"], 0);
    assert_eq!(capacity["stillMaxSteps"], 0);
    assert!(
        capacity["changedAt"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')),
        "changedAt 是 UTC RFC3339：{body}"
    );

    // 变更之后又撞了一次：上限调高了也没解决 → no-effect。
    //
    // 0.111.0 起窗口上界是 `now`（或下一次改动），未来时间戳不属于任何窗口，所以
    // 这里必须真的等过一毫秒，让 `ran_at` 落在 `changedAt` 与 `now` 之间。
    sleep_ms(5).await;
    let after = lumen_core::time::now_iso();
    store
        .record_session_schedule_run(
            &schedule,
            &after,
            ScheduleRunOutcome::Failed,
            None,
            None,
            20,
            Some("max_steps"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let capacity = &body["capacity"];
    assert_eq!(capacity["runs"], 1, "只数变更之后的那一轮：{body}");
    assert_eq!(capacity["stillMaxSteps"], 1);
    assert_eq!(capacity["verdict"], "no-effect", "{body}");

    // 再跑一轮成功：`runs` 增加、`stillMaxSteps` 不增，仍然 no-effect（一次没撞
    // 不能洗白上一次）。
    sleep_ms(5).await;
    let later = lumen_core::time::now_iso();
    store
        .record_session_schedule_run(
            &schedule,
            &later,
            ScheduleRunOutcome::Ok,
            Some("msg_capacity_ok"),
            None,
            8,
            Some("text"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["capacity"]["runs"], 2, "{body}");
    assert_eq!(body["capacity"]["stillMaxSteps"], 1, "{body}");
    assert_eq!(body["capacity"]["verdict"], "no-effect", "{body}");
}

// ---------------------------------------------------------------------------
// 0.111.0：连续两次调高都没用 → 承认「步数不是瓶颈」；targets 带上那一轮的 id
// ---------------------------------------------------------------------------

/// 两次 `PATCH /api/settings` 之后都仍然撞线 → `capacity.advice` 不再为 null。
///
/// 「两次」不是数「改了几次」而是数「连续几次没用」：中间若有一轮没再撞线，这句
/// 话就不该出现。所以这里每次改动之后都真的跑一轮撞线的任务。
#[tokio::test]
async fn insights_capacity_advice_after_two_no_effects() {
    let (_dir, app, store) = fixture().await;
    let session = seed_session(&app, "容量连续").await;
    let schedule = seed_schedule(&app, &session, "连改两次还是撞").await;
    let before = (Utc::now() - Duration::seconds(60)).to_rfc3339_opts(SecondsFormat::Millis, true);
    store
        .record_session_schedule_run(
            &schedule,
            &before,
            ScheduleRunOutcome::Failed,
            None,
            None,
            12,
            Some("max_steps"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    for (steps, from) in [(20, 12), (30, 20)] {
        let (status, settings) = send(
            &app,
            "PATCH",
            "/api/settings",
            Some(json!({ "maxTurnSteps": steps })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{settings}");
        assert_eq!(settings["maxTurnSteps"], steps, "{settings}");
        // 改动之后跑一轮：仍然撞线 → 这次改动 no-effect。
        sleep_ms(5).await;
        let ran_at = lumen_core::time::now_iso();
        store
            .record_session_schedule_run(
                &schedule,
                &ran_at,
                ScheduleRunOutcome::Failed,
                None,
                None,
                steps,
                Some("max_steps"),
                None,
                0,
                0,
            )
            .await
            .unwrap();
        let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["capacity"]["fromValue"], from,
            "第 {steps} 次改动的旧值：{body}"
        );
        assert_eq!(body["capacity"]["verdict"], "no-effect", "{body}");
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let capacity = &body["capacity"];
    assert_eq!(capacity["noEffectStreak"], 2, "两次连续没用：{body}");
    let advice = capacity["advice"].as_str().expect("两次之后必须给建议");
    assert!(advice.contains("步数不是瓶颈"), "{advice}");
    assert!(advice.contains("12 → 20"), "第一次改动要写进括号：{advice}");
    assert!(advice.contains("20 → 30"), "第二次改动要写进括号：{advice}");
}

/// `targets[].lastMessageId` 指向窗口内最近一轮 `max_steps` 的消息。
///
/// 这是「点进去看那一轮」的入口：界面拿这个 id 打开会话里最上面那条撞线的助手
/// 消息。所以它必须是**那几轮里最新的一条**，不是最早的一条，也不能是别的轮次。
#[tokio::test]
async fn insights_targets_carry_last_max_steps_message_id() {
    let (_dir, app, store) = fixture().await;
    let session = seed_session(&app, "容量任务").await;
    let schedule = seed_schedule(&app, &session, "撞线上限").await;
    let now = Utc::now();
    let rows = [
        ("msg_cap_old", now - Duration::seconds(120)),
        ("msg_cap_new", now - Duration::seconds(60)),
        ("msg_cap_ok", now - Duration::seconds(30)),
    ];
    for (message_id, at) in rows {
        let ran_at = at.to_rfc3339_opts(SecondsFormat::Millis, true);
        let stop_reason = if message_id == "msg_cap_ok" {
            "text"
        } else {
            "max_steps"
        };
        store
            .record_session_schedule_run(
                &schedule,
                &ran_at,
                ScheduleRunOutcome::Failed,
                Some(message_id),
                None,
                12,
                Some(stop_reason),
                None,
                0,
                0,
            )
            .await
            .unwrap();
    }

    let (status, body) = send(&app, "GET", &format!("{PATH}/insights"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let targets = body["targets"].as_array().expect("targets 必须是数组");
    assert_eq!(targets.len(), 1, "只有一条任务撞过线：{body}");
    assert_eq!(
        targets[0]["lastMessageId"], "msg_cap_new",
        "取最近一条 max_steps 轮，而不是更早那条、也不是成功那轮：{body}"
    );
    assert_eq!(targets[0]["runs"], 2, "{body}");
}
