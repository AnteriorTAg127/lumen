//! `GET /api/session-schedules/{id}/rescue`（0.103.0）的契约测试。
//!
//! 这个端点是「看建议」，不是「恢复」：它只读、不改库、也不调用模型。六条测试
//! 钉住六件事：
//!
//! 1. 被暂停的任务能拿到「连续几轮没产出 + 最近一次停在哪」，`runs` 固定最近 5 条；
//! 2. `stopReasons` 按 `stop_reason` 分组计数，count 降序、同 count 按 label 升序；
//! 3. `outcome = failed` 优先归「出错」——`stop_reason` 为 NULL 也不算「没记录停因」；
//! 4. `draftPrompt` 只在末尾追加一次收敛条件；写回任务后再取，`alreadyHasClause`
//!    变 true 且正文不再变长；
//! 5. 没被暂停的任务也是 200（不是 409），`headline` 明说没被自动暂停；
//! 6. 未知 id → 404，文案与其它单条接口一致。
//!
//! 提示词原文一个字都不覆盖：`draftPrompt` 是「原文 + 一行」，写回与否是用户的动作。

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

const TOKEN: &str = "schedule-rescue-fixture";
const PATH: &str = "/api/session-schedules";

/// 与 `routes/schedule_rescue.rs::CONVERGENCE_CLAUSE` 逐字一致：草稿测试要拿它拼期望值。
const CLAUSE: &str =
    "收敛条件：如果这次没有新内容可总结，只回复一句「这次没有新内容」，不要重复执行工具。";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("lumen-schedule-rescue-api-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 与 `tests/session_schedules.rs::fixture` 同构，额外把 `Store` 交出来种历史。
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

async fn seed_schedule(app: &Router, session_id: &str, name: &str, prompt: &str) -> String {
    let (status, created) = send(
        app,
        "POST",
        PATH,
        Some(json!({
            "sessionId": session_id,
            "name": name,
            "prompt": prompt,
            "everySecs": 600,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "建定时任务失败：{created}");
    created["id"].as_str().unwrap().to_string()
}

/// 写一轮历史。`ran_at` 递增，`list_schedule_runs` 按 `ran_at DESC` 读，最新在前。
async fn seed_run(
    store: &Store,
    schedule_id: &str,
    ran_at: &str,
    outcome: ScheduleRunOutcome,
    steps: i64,
    stop_reason: Option<&str>,
    error: Option<&str>,
) {
    store
        .record_schedule_run(NewScheduleRun {
            schedule_id,
            ran_at,
            outcome,
            message_id: None,
            error,
            steps,
            stop_reason,
        })
        .await
        .unwrap();
}

/// 连续 5 轮 empty / max_steps，再把任务停掉——「调度器刚刚替用户按了暂停」的状态。
async fn seed_paused_streak(store: &Store, schedule_id: &str) {
    for ran_at in [
        "2026-03-01T00:00:00.000Z",
        "2026-03-01T00:01:00.000Z",
        "2026-03-01T00:02:00.000Z",
        "2026-03-01T00:03:00.000Z",
        "2026-03-01T00:04:00.000Z",
    ] {
        seed_run(
            store,
            schedule_id,
            ran_at,
            ScheduleRunOutcome::Empty,
            8,
            Some("max_steps"),
            None,
        )
        .await;
    }
    store
        .pause_session_schedule(
            schedule_id,
            "连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停",
        )
        .await
        .unwrap();
}

/// 被暂停的任务：headline 说出「几轮 + 最近一次停因」，runs 恰好 5 条，建议含调上限。
#[tokio::test]
async fn rescue_reports_streak_and_last_stop() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "抢救建议·连续空产出").await;
    let schedule_id = seed_schedule(
        &app,
        &session_id,
        "每十分钟看一眼构建队列",
        "把昨天的构建结论整理成三条",
    )
    .await;
    seed_paused_streak(&store, &schedule_id).await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(body["schedule"]["id"], json!(schedule_id), "{body}");
    assert_eq!(
        body["pausedReason"],
        json!("连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停")
    );
    let runs = body["runs"].as_array().expect("runs 是数组");
    assert_eq!(runs.len(), 5, "固定取最近 5 条：{body}");
    // 最新在前：第 5 条的时间戳。
    assert_eq!(runs[0]["ranAt"], json!("2026-03-01T00:04:00.000Z"));
    for key in [
        "ranAt",
        "outcome",
        "steps",
        "stopReason",
        "summary",
        "error",
    ] {
        assert!(runs[0].get(key).is_some(), "每行要有键 {key}：{}", runs[0]);
    }
    assert_eq!(runs[0]["outcome"], json!("empty"));
    assert_eq!(runs[0]["steps"], json!(8));
    assert_eq!(runs[0]["stopReason"], json!("max_steps"));
    assert!(runs[0]["summary"].is_null(), "历史表没有逐轮摘要：{body}");

    assert_eq!(
        body["diagnosis"]["headline"],
        json!("最近 5 轮都没有产出，最近一次停在撞到步数上限"),
        "{body}"
    );
    assert_eq!(
        body["diagnosis"]["stopReasons"],
        json!([{ "reason": "max_steps", "label": "撞到步数上限", "count": 5 }]),
        "{body}"
    );
    assert!(
        body["diagnosis"]["detail"]
            .as_str()
            .unwrap()
            .contains("5 轮里有 5 轮停在撞到步数上限"),
        "detail 要复述分组结论：{body}"
    );

    let suggestions = body["suggestions"].as_array().expect("suggestions 是数组");
    assert!(
        suggestions.len() >= 2,
        "按停因一条 + 恒定的间隔一条：{body}"
    );
    let max_turn_steps = store.app_settings().await.unwrap().max_turn_steps;
    let expected = format!("从 {max_turn_steps} 调到 {}", max_turn_steps + 4);
    assert!(
        suggestions[0].as_str().unwrap().contains(&expected),
        "max_steps 建议要给出「{expected}」：{body}"
    );
    let last = suggestions.last().unwrap().as_str().unwrap();
    assert!(
        last.contains("把触发间隔调大") && last.contains("600 秒"),
        "恒定一条要带上当前间隔：{body}"
    );
    assert_eq!(body["alreadyHasClause"], json!(false));
}

/// 分组：count 降序；同 count 按中文 label 升序（「没记录停因」<「只调了工具」）。
#[tokio::test]
async fn stop_reasons_grouped_and_sorted() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "抢救建议·分组").await;
    let schedule_id = seed_schedule(&app, &session_id, "分组计数", "把进度摘成三条").await;

    let rows = [
        ("2026-03-01T00:00:00.000Z", Some("tools")),
        ("2026-03-01T00:01:00.000Z", Some("max_steps")),
        ("2026-03-01T00:02:00.000Z", Some("max_steps")),
        ("2026-03-01T00:03:00.000Z", Some("max_steps")),
        ("2026-03-01T00:04:00.000Z", Some("tools")),
    ];
    for (ran_at, stop_reason) in rows {
        seed_run(
            &store,
            &schedule_id,
            ran_at,
            ScheduleRunOutcome::Empty,
            3,
            stop_reason,
            None,
        )
        .await;
    }
    store
        .pause_session_schedule(&schedule_id, "连续 5 轮没有产出")
        .await
        .unwrap();

    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["diagnosis"]["stopReasons"],
        json!([
            { "reason": "max_steps", "label": "撞到步数上限", "count": 3 },
            { "reason": "tools", "label": "只调了工具", "count": 2 },
        ]),
        "count 降序、同 count 按 label 升序：{body}"
    );
    // 建议也跟着分组走：先 max_steps（调上限），再 tools（先判断有没有新内容）。
    let suggestions = body["suggestions"].as_array().unwrap();
    assert!(
        suggestions[0].as_str().unwrap().contains("max_turn_steps"),
        "{body}"
    );
    assert!(
        suggestions[1].as_str().unwrap().contains("有没有新内容"),
        "{body}"
    );
}

/// `failed` 优先归「出错」：`stop_reason` 为 NULL 也不算「没记录停因」。
#[tokio::test]
async fn failed_outcome_counts_as_error() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "抢救建议·失败轮").await;
    let schedule_id = seed_schedule(&app, &session_id, "失败也算停因", "把报错摘成三行").await;

    seed_run(
        &store,
        &schedule_id,
        "2026-03-01T00:00:00.000Z",
        ScheduleRunOutcome::Failed,
        1,
        None,
        Some("provider 502：upstream timeout"),
    )
    .await;
    seed_run(
        &store,
        &schedule_id,
        "2026-03-01T00:01:00.000Z",
        ScheduleRunOutcome::Failed,
        2,
        Some("canceled"),
        Some("provider 401：invalid api key"),
    )
    .await;
    seed_run(
        &store,
        &schedule_id,
        "2026-03-01T00:02:00.000Z",
        ScheduleRunOutcome::Empty,
        2,
        None,
        None,
    )
    .await;
    store
        .pause_session_schedule(&schedule_id, "连续 3 轮没有产出")
        .await
        .unwrap();

    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["diagnosis"]["stopReasons"],
        json!([
            { "reason": "error", "label": "出错", "count": 2 },
            { "reason": "unknown", "label": "没记录停因", "count": 1 },
        ]),
        "failed 优先归出错，不因 stopReason=null 变 unknown：{body}"
    );
    let suggestions = body["suggestions"].as_array().unwrap();
    assert!(
        suggestions[0]
            .as_str()
            .unwrap()
            .contains("schedules.failing"),
        "出错优先给「先修那条错误」：{body}"
    );
    assert_eq!(
        body["diagnosis"]["headline"],
        json!("最近 3 轮都没有产出，最近一次停在没记录停因"),
        "最近一条是 empty 且没记停因：{body}"
    );
}

/// 草稿只追加一次收敛条件；写回任务后再取，`alreadyHasClause` 变 true 且正文不再变长。
#[tokio::test]
async fn draft_appends_clause_once() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "抢救建议·草稿").await;
    let prompt = "看一眼构建队列，有失败就摘成三行";
    let schedule_id = seed_schedule(&app, &session_id, "草稿", prompt).await;
    seed_paused_streak(&store, &schedule_id).await;

    let (status, first) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["alreadyHasClause"], json!(false));
    let expected = format!("{prompt}\n\n{CLAUSE}");
    assert_eq!(
        first["draftPrompt"],
        json!(expected),
        "原文后面追加一行，不覆盖原文：{first}"
    );

    // 用户把草稿写回任务（前端「用这份草稿」按钮 = PATCH prompt）。
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("{PATH}/{schedule_id}"),
        Some(json!({ "prompt": expected })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["prompt"], json!(expected));

    let (status, second) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(
        second["alreadyHasClause"],
        json!(true),
        "第二次要认出来已经有了：{second}"
    );
    assert_eq!(
        second["draftPrompt"],
        json!(expected),
        "不重复追加，正文与写回的那份逐字相同：{second}"
    );
    assert_eq!(
        second["draftPrompt"].as_str().unwrap().len(),
        first["draftPrompt"].as_str().unwrap().len(),
        "长度不再变长"
    );
}

/// 没被暂停的任务：200，不是 409；headline 明说没有自动暂停，草稿原样。
#[tokio::test]
async fn paused_reason_null_still_returns_200() {
    let (_dir, app, store) = fixture().await;
    let session_id = seed_session(&app, "抢救建议·没被暂停").await;
    let prompt = "把今天的进度整理成三条";
    let schedule_id = seed_schedule(&app, &session_id, "好好跑着", prompt).await;
    // 一条 ok 的历史：它确实在产出。
    seed_run(
        &store,
        &schedule_id,
        "2026-03-01T00:00:00.000Z",
        ScheduleRunOutcome::Ok,
        4,
        Some("text"),
        None,
    )
    .await;

    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "「看建议」不是「恢复」，没被暂停也要给建议：{body}"
    );
    assert!(body["pausedReason"].is_null(), "{body}");
    assert_eq!(
        body["diagnosis"]["headline"],
        json!("这个任务没有被自动暂停"),
        "{body}"
    );
    let suggestions = body["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1, "只给恒定那一条：{body}");
    assert!(
        suggestions[0].as_str().unwrap().contains("把触发间隔调大"),
        "{body}"
    );
    assert_eq!(body["draftPrompt"], json!(prompt), "原样返回，不塞东西");
    assert_eq!(body["alreadyHasClause"], json!(false));
}

/// 未知 id → 404，文案与其它单条接口同一句。
#[tokio::test]
async fn unknown_schedule_is_404() {
    let (_dir, app, _store) = fixture().await;
    let missing = "sched_00000000000000000000000000000000";

    let (status, body) = send(&app, "GET", &format!("{PATH}/{missing}/rescue"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        body["error"],
        json!(format!("定时任务 {missing} 不存在")),
        "404 文案要复用单条接口的写法"
    );

    // 删掉的任务同样 404：历史被 delete_session_schedule 一起清走，不会回一份空诊断。
    let session_id = seed_session(&app, "删了就 404").await;
    let schedule_id = seed_schedule(&app, &session_id, "会被删", "看一眼构建队列").await;
    let (status, _) = send(&app, "DELETE", &format!("{PATH}/{schedule_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = send(&app, "GET", &format!("{PATH}/{schedule_id}/rescue"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}
