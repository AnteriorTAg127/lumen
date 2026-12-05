//! 会话定时任务存储层测试：时间表语义、到期挑选与四类校验。
//!
//! 时间断言一律走「落在 [now+every-2, now+every+2] 秒」，不比字符串：RFC3339
//! 的字典序虽然等于时间序，但测试要比的是**语义**（差了多久），不是格式。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat, Utc};
use lumen_core::models::Session;
use lumen_core::time;
use lumen_core::Error;
use lumen_store::{
    aggregate_insight_targets, aggregate_insights, NewScheduleRun, NewSessionSchedule, RunVerdict,
    ScheduleRunOutcome, SessionSchedulePatch, Store, CAPACITY_FIELD_MAX_TURN_STEPS,
    CAPACITY_VERDICT_NO_EFFECT, CAPACITY_VERDICT_PENDING, CAPACITY_VERDICT_WORKED,
    EMPTY_STREAK_WINDOW, INSIGHT_TARGET_MAX, SCHEDULE_RUNS_PER_TASK,
};

static NEXT_DB: AtomicU64 = AtomicU64::new(0);

fn temp_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let serial = NEXT_DB.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lumen-schedules-test-{}-{}-{}",
        std::process::id(),
        nanos,
        serial
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn temp_db() -> (PathBuf, Store) {
    let dir = temp_path();
    let db = dir.join("lumen.db");
    let store = Store::open(&db).expect("open store");
    (dir, store)
}

fn at(raw: &str) -> DateTime<Utc> {
    time::parse_iso(raw).unwrap_or_else(|| panic!("不是合法时间戳: {raw}"))
}

/// `next_run_at` 距离 `base` 多少秒（可为负）。
fn offset_secs(base: DateTime<Utc>, next: &str) -> i64 {
    at(next).signed_duration_since(base).num_seconds()
}

fn new_schedule(session_id: &str, name: &str, every_secs: i64) -> NewSessionSchedule {
    NewSessionSchedule {
        session_id: session_id.to_owned(),
        name: name.to_owned(),
        prompt: format!("{name}：看看有没有新进展"),
        every_secs,
        enabled: true,
    }
}

async fn seed_session(store: &Store, title: &str) -> String {
    store
        .create_session(Session::new(title))
        .await
        .expect("create session")
        .id
}

/// `next_run_at` 应等于 `base + every`，容差 5 秒。
///
/// 判定的是语义（「从这一刻起隔 every 秒」）而不是精度：`cargo test` 会并行跑几十个
/// 测试二进制，磁盘 fsync 偶尔能烧掉一两秒，2 秒窗口在满负载下会假失败。
fn assert_offset_within(base: DateTime<Utc>, next: &str, every: i64) {
    let delta = offset_secs(base, next);
    assert!(
        (delta - every).abs() <= 5,
        "next_run_at 应落在 now+{every}s 附近，实际 {delta}s（{next}）"
    );
}

#[tokio::test]
async fn create_schedules_first_run_one_interval_ahead() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "定时任务").await;

    let before = Utc::now();
    let schedule = store
        .create_session_schedule(new_schedule(&session, "  每十分钟  ", 600))
        .await
        .unwrap();
    let after = Utc::now();

    assert_eq!(schedule.name, "每十分钟", "名字要 trim 后保存");
    assert_eq!(schedule.every_secs, 600);
    assert!(schedule.enabled);
    assert_eq!(schedule.runs, 0);
    assert!(schedule.last_run_at.is_none());
    assert!(schedule.last_error.is_none());
    assert_eq!(schedule.created_at, schedule.updated_at);
    // 创建**不是**立刻到期：落在 now+600，而不是 now。
    assert_offset_within(before, &schedule.next_run_at, 600);
    assert_offset_within(after, &schedule.next_run_at, 600);
    assert!(
        offset_secs(after, &schedule.next_run_at) > 500,
        "新建绝不能立刻到期"
    );

    // 刚建完不该被 tick 领走。
    let due = store
        .due_session_schedules(&time::now_iso(), 8)
        .await
        .unwrap();
    assert!(due.is_empty(), "新建任务不在本轮到期集合里");
}

#[tokio::test]
async fn rename_keeps_timetable_but_every_recomputes() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "改字不重置").await;
    let created = store
        .create_session_schedule(new_schedule(&session, "原名字", 600))
        .await
        .unwrap();

    // 只改名字与提示词：时间表不动（用户只是改字，不该重置节奏）。
    let renamed = store
        .update_session_schedule(
            &created.id,
            SessionSchedulePatch {
                name: Some("新名字".into()),
                prompt: Some("换一段提示词".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "新名字");
    assert_eq!(renamed.prompt, "换一段提示词");
    assert_eq!(renamed.next_run_at, created.next_run_at, "改文案不动时间表");
    assert!(!renamed.updated_at.is_empty());
    assert_eq!(renamed.created_at, created.created_at);

    // 改 every_secs：从 now 重算。
    let before = Utc::now();
    let retimed = store
        .update_session_schedule(
            &created.id,
            SessionSchedulePatch {
                every_secs: Some(120),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(retimed.every_secs, 120);
    assert_ne!(retimed.next_run_at, created.next_run_at);
    assert_offset_within(before, &retimed.next_run_at, 120);

    // 未提供任何字段 = 其余字段原样返回（`updated_at` 每次写都会前进，不比）。
    let untouched = store
        .update_session_schedule(&created.id, SessionSchedulePatch::default())
        .await
        .unwrap();
    assert_eq!(untouched.name, retimed.name);
    assert_eq!(untouched.prompt, retimed.prompt);
    assert_eq!(untouched.every_secs, retimed.every_secs);
    assert_eq!(untouched.enabled, retimed.enabled);
    assert_eq!(untouched.next_run_at, retimed.next_run_at);
}

#[tokio::test]
async fn disable_keeps_deadline_and_reenable_recomputes() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "禁用与启用").await;
    let created = store
        .create_session_schedule(new_schedule(&session, "每小时", 3600))
        .await
        .unwrap();

    let disabled = store
        .update_session_schedule(
            &created.id,
            SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!disabled.enabled);
    assert_eq!(
        disabled.next_run_at, created.next_run_at,
        "禁用保留原 next_run_at（不重置成过去，也不推到未来）"
    );

    // 禁用期间即使到期也不会被领走。
    store
        .mark_session_schedule_due(&created.id)
        .await
        .expect_err("禁用任务不能手动置 due");

    // 时间戳只到毫秒：创建与「禁用再启用」可能落在同一毫秒里，`next_run_at` 会算出同一个值。
    // 这里先让时钟往前走一点，断言才有意义（判语义，不判精度）。
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let before = Utc::now();
    let reenabled = store
        .update_session_schedule(
            &created.id,
            SessionSchedulePatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(reenabled.enabled);
    assert_ne!(reenabled.next_run_at, created.next_run_at);
    assert_offset_within(before, &reenabled.next_run_at, 3600);
}

#[tokio::test]
async fn due_schedules_pick_only_due_ones_in_time_order() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "到期挑选").await;
    let other = seed_session(&store, "另一个会话").await;

    let early = store
        .create_session_schedule(new_schedule(&session, "最早", 60))
        .await
        .unwrap();
    let late = store
        .create_session_schedule(new_schedule(&session, "稍晚", 60))
        .await
        .unwrap();
    let future = store
        .create_session_schedule(new_schedule(&other, "还没到", 3600))
        .await
        .unwrap();

    // 直接把两条改成过去（不经过写接口：这里要测的是读取侧的挑选与排序）。
    let now = time::now_iso();
    let db = rusqlite::Connection::open(store.path()).unwrap();
    db.execute(
        "UPDATE session_schedules SET next_run_at = ?2 WHERE id = ?1",
        rusqlite::params![early.id, "2020-01-02T00:00:00.000Z"],
    )
    .unwrap();
    db.execute(
        "UPDATE session_schedules SET next_run_at = ?2 WHERE id = ?1",
        rusqlite::params![late.id, "2020-01-01T00:00:00.000Z"],
    )
    .unwrap();

    let due = store.due_session_schedules(&now, 8).await.unwrap();
    let ids: Vec<&str> = due.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec![late.id.as_str(), early.id.as_str()], "按时间升序");
    assert!(!ids.contains(&future.id.as_str()), "未到期的不能进来");

    // 只取一条：limit 生效。
    let one = store.due_session_schedules(&now, 1).await.unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].id, late.id);
}

#[tokio::test]
async fn due_schedules_clamp_limit_and_delete_is_strict() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "边界").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "夹住", 60))
        .await
        .unwrap();
    let db = rusqlite::Connection::open(store.path()).unwrap();
    db.execute(
        "UPDATE session_schedules SET next_run_at = ?2 WHERE id = ?1",
        rusqlite::params![schedule.id, "2020-01-01T00:00:00.000Z"],
    )
    .unwrap();

    let now = time::now_iso();
    // limit 传 0 与负数都要被夹到 1，而不是报错或返回空。
    for limit in [0, -3] {
        let due = store.due_session_schedules(&now, limit).await.unwrap();
        assert_eq!(due.len(), 1, "limit={limit} 应被夹到 1");
    }
    // 上限 32 夹住：传 999 不报错，只是领不到更多。
    let due = store.due_session_schedules(&now, 999).await.unwrap();
    assert_eq!(due.len(), 1);

    store.delete_session_schedule(&schedule.id).await.unwrap();
    assert!(store
        .list_session_schedules(Some(&session))
        .await
        .unwrap()
        .is_empty());
    match store.delete_session_schedule(&schedule.id).await {
        Err(Error::NotFound(message)) => {
            assert_eq!(message, format!("定时任务 {} 不存在", schedule.id))
        }
        other => panic!("重复删除应 404：{other:?}"),
    }
}

#[tokio::test]
async fn run_bookkeeping_updates_last_run_and_next() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "记账").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "记账", 60))
        .await
        .unwrap();

    let ran_at = "2026-01-01T00:00:00.000Z";
    let next = "2026-01-01T00:01:00.000Z";
    store
        .mark_session_schedule_run(&schedule.id, ran_at, next, Some("模型超时"))
        .await
        .unwrap();
    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(after.runs, 1);
    assert_eq!(after.last_run_at.as_deref(), Some(ran_at));
    assert_eq!(after.next_run_at, next);
    assert_eq!(after.last_error.as_deref(), Some("模型超时"));
    assert_eq!(after.updated_at, ran_at);

    // 成功的一轮把 last_error 清回 NULL。
    store
        .mark_session_schedule_run(
            &schedule.id,
            "2026-01-01T00:01:00.000Z",
            "2026-01-01T00:02:00.000Z",
            None,
        )
        .await
        .unwrap();
    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(after.runs, 2);
    assert!(after.last_error.is_none());

    // 执行途中被删掉：不报错（这一轮确实跑完了）。
    store.delete_session_schedule(&schedule.id).await.unwrap();
    store
        .mark_session_schedule_run(&schedule.id, ran_at, next, None)
        .await
        .expect("任务已删除时记账是 no-op");
}

#[tokio::test]
async fn mark_due_pulls_deadline_to_now_without_touching_runs() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "手动触发").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "手动", 3600))
        .await
        .unwrap();

    let before = Utc::now();
    let due = store.mark_session_schedule_due(&schedule.id).await.unwrap();
    assert_eq!(due.runs, 0, "/run 不执行，runs 不能变");
    assert!(due.last_run_at.is_none(), "/run 不写 last_run_at");
    assert_offset_within(before, &due.next_run_at, 0);

    let picked = store
        .due_session_schedules(&time::now_iso(), 8)
        .await
        .unwrap();
    assert_eq!(picked.len(), 1, "置 due 之后下一轮 tick 就能领到");
    assert_eq!(picked[0].id, schedule.id);
    // 真跑之前 runs 仍是 0，UI 上「已排队」与「跑过了」不会混淆。
    assert_eq!(picked[0].runs, 0);
}

#[tokio::test]
async fn list_filters_by_session_and_orders_by_deadline() {
    let (_dir, store) = temp_db();
    let a = seed_session(&store, "甲会话").await;
    let b = seed_session(&store, "乙会话").await;

    let a_late = store
        .create_session_schedule(new_schedule(&a, "甲-晚", 3600))
        .await
        .unwrap();
    let a_early = store
        .create_session_schedule(new_schedule(&a, "甲-早", 60))
        .await
        .unwrap();
    let b_only = store
        .create_session_schedule(new_schedule(&b, "乙-唯一", 120))
        .await
        .unwrap();

    let only_a = store.list_session_schedules(Some(&a)).await.unwrap();
    assert_eq!(only_a.len(), 2);
    assert_eq!(only_a[0].id, a_early.id, "next_run_at 升序");
    assert_eq!(only_a[1].id, a_late.id);

    // 空白 session 视同「不过滤」：CLI 的 `--session ""` 不该返回空列表。
    let all = store.list_session_schedules(Some("   ")).await.unwrap();
    assert_eq!(all.len(), 3);
    assert!(all.iter().any(|s| s.id == b_only.id));
    let all_none = store.list_session_schedules(None).await.unwrap();
    assert_eq!(all_none.len(), 3);
}

#[tokio::test]
async fn validation_rejects_out_of_range_and_unknown_session() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "校验").await;

    for bad in [0, 59, 2_592_001] {
        let mut input = new_schedule(&session, "间隔非法", bad);
        input.prompt = "看看".into();
        match store.create_session_schedule(input).await {
            Err(Error::BadRequest(message)) => {
                assert_eq!(message, "everySecs 必须在 60 到 2592000 之间（秒）")
            }
            other => panic!("every_secs={bad} 应 400：{other:?}"),
        }
    }

    let mut blank_name = new_schedule(&session, "   ", 60);
    blank_name.prompt = "看看".into();
    match store.create_session_schedule(blank_name).await {
        Err(Error::BadRequest(message)) => assert_eq!(message, "name 不能为空"),
        other => panic!("空 name 应 400：{other:?}"),
    }

    let mut blank_prompt = new_schedule(&session, "有名字", 60);
    blank_prompt.prompt = "  \n ".into();
    match store.create_session_schedule(blank_prompt).await {
        Err(Error::BadRequest(message)) => assert_eq!(message, "prompt 不能为空"),
        other => panic!("空 prompt 应 400：{other:?}"),
    }

    match store
        .create_session_schedule(new_schedule("s_missing", "悬空会话", 60))
        .await
    {
        Err(Error::NotFound(message)) => assert_eq!(message, "会话 s_missing 不存在"),
        other => panic!("不存在的会话应 404：{other:?}"),
    }

    // 上限是字符数不是字节数：80 个汉字合法，81 个不行。
    let long_ok = "汉".repeat(80);
    let ok = store
        .create_session_schedule(new_schedule(&session, &long_ok, 60))
        .await
        .unwrap();
    assert_eq!(ok.name.chars().count(), 80);
    match store
        .create_session_schedule(new_schedule(&session, &"汉".repeat(81), 60))
        .await
    {
        Err(Error::BadRequest(message)) => {
            assert!(
                message.starts_with("name 最多 80 个字符"),
                "实际：{message}"
            )
        }
        other => panic!("81 个字应 400：{other:?}"),
    }

    // patch 同样走校验。
    match store
        .update_session_schedule(
            &ok.id,
            SessionSchedulePatch {
                every_secs: Some(1),
                ..Default::default()
            },
        )
        .await
    {
        Err(Error::BadRequest(message)) => {
            assert_eq!(message, "everySecs 必须在 60 到 2592000 之间（秒）")
        }
        other => panic!("patch every_secs=1 应 400：{other:?}"),
    }
    match store.get_session_schedule("sched_missing").await {
        Err(Error::NotFound(message)) => assert_eq!(message, "定时任务 sched_missing 不存在"),
        other => panic!("不存在的任务应 404：{other:?}"),
    }
}

#[tokio::test]
async fn failing_lists_enabled_tasks_with_error_newest_first() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "在报错").await;

    let old = store
        .create_session_schedule(new_schedule(&session, "早一点的错", 60))
        .await
        .unwrap();
    let new = store
        .create_session_schedule(new_schedule(&session, "晚一点的错", 120))
        .await
        .unwrap();
    let fine = store
        .create_session_schedule(new_schedule(&session, "没出过错", 180))
        .await
        .unwrap();
    store
        .mark_session_schedule_run(
            &old.id,
            "2026-01-01T00:01:00.000Z",
            "2026-01-01T00:02:00.000Z",
            Some("provider 401"),
        )
        .await
        .unwrap();
    store
        .mark_session_schedule_run(
            &new.id,
            "2026-01-01T00:05:00.000Z",
            "2026-01-01T00:06:00.000Z",
            Some("模型超时"),
        )
        .await
        .unwrap();

    let failing = store.failing_session_schedules(10).await.unwrap();
    let ids: Vec<&str> = failing.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![new.id.as_str(), old.id.as_str()],
        "更新得晚的排前面"
    );
    assert!(
        !ids.contains(&fine.id.as_str()),
        "没出过错的不能出现：{}",
        fine.name
    );

    // limit 同样夹在 1..=200：0 只给一条，999 不报错。
    assert_eq!(store.failing_session_schedules(0).await.unwrap().len(), 1);
    assert_eq!(store.failing_session_schedules(999).await.unwrap().len(), 2);
}

#[tokio::test]
async fn failing_skips_disabled_and_cleared_tasks() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "停用与修好").await;

    let disabled = store
        .create_session_schedule(new_schedule(&session, "关了但有错", 60))
        .await
        .unwrap();
    store
        .update_session_schedule(
            &disabled.id,
            SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .mark_session_schedule_run(
            &disabled.id,
            "2026-01-01T00:01:00.000Z",
            "2026-01-01T00:02:00.000Z",
            Some("provider 401"),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get_session_schedule(&disabled.id)
            .await
            .unwrap()
            .last_error
            .as_deref(),
        Some("provider 401"),
        "错误确实写在库上"
    );
    assert!(
        store
            .failing_session_schedules(10)
            .await
            .unwrap()
            .is_empty(),
        "禁用的任务不算「一直在失败」，用户是自己关掉的"
    );

    // 启用但修好了（成功一轮把 last_error 清回 NULL）也不算。
    let fixed = store
        .create_session_schedule(new_schedule(&session, "修好了", 60))
        .await
        .unwrap();
    store
        .mark_session_schedule_run(
            &fixed.id,
            "2026-01-01T00:03:00.000Z",
            "2026-01-01T00:04:00.000Z",
            Some("模型超时"),
        )
        .await
        .unwrap();
    assert_eq!(store.failing_session_schedules(10).await.unwrap().len(), 1);
    store
        .mark_session_schedule_run(
            &fixed.id,
            "2026-01-01T00:05:00.000Z",
            "2026-01-01T00:06:00.000Z",
            None,
        )
        .await
        .unwrap();
    assert!(store
        .failing_session_schedules(10)
        .await
        .unwrap()
        .is_empty());
}

/// 0.97.0：成功的一轮把「跑出了什么」写回两列，`runs` 照旧加一。
#[tokio::test]
async fn record_result_writes_message_and_summary() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "产出记账").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "产出", 60))
        .await
        .unwrap();
    assert!(schedule.last_message_id.is_none(), "新建没有产出");
    assert!(schedule.last_summary.is_none());

    let ran_at = "2026-02-01T00:00:00.000Z";
    let next = "2026-02-01T00:01:00.000Z";
    store
        .record_session_schedule_result(
            &schedule.id,
            ran_at,
            next,
            None,
            Some("msg_0123456789abcdef"),
            Some("构建全绿，3 个队列已清空"),
        )
        .await
        .unwrap();

    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(after.runs, 1);
    assert_eq!(after.last_run_at.as_deref(), Some(ran_at));
    assert_eq!(after.next_run_at, next);
    assert!(after.last_error.is_none(), "成功一轮不写 last_error");
    assert_eq!(
        after.last_message_id.as_deref(),
        Some("msg_0123456789abcdef")
    );
    assert_eq!(
        after.last_summary.as_deref(),
        Some("构建全绿，3 个队列已清空")
    );
    assert_eq!(after.updated_at, ran_at);
}

/// 失败的一轮：`last_error` 有值、`runs` 仍加一，但**不动**上一次成功的产出。
///
/// 这是 v20 的核心语义：用户要能同时看到「上次跑出来的东西」和「这次为什么失败」。
#[tokio::test]
async fn failed_round_keeps_last_result_and_notes_error() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "失败不清空").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "会失败的", 60))
        .await
        .unwrap();

    store
        .record_session_schedule_result(
            &schedule.id,
            "2026-02-01T00:00:00.000Z",
            "2026-02-01T00:01:00.000Z",
            None,
            Some("msg_aaa"),
            Some("上次的成功摘要"),
        )
        .await
        .unwrap();

    // 失败一轮：没有 message_id / summary，传 None。
    store
        .record_session_schedule_result(
            &schedule.id,
            "2026-02-01T00:01:00.000Z",
            "2026-02-01T00:02:00.000Z",
            Some("boom"),
            None,
            None,
        )
        .await
        .unwrap();

    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(after.runs, 2, "失败也是跑过一轮，runs 照增");
    assert_eq!(after.last_error.as_deref(), Some("boom"));
    assert_eq!(
        after.last_message_id.as_deref(),
        Some("msg_aaa"),
        "失败轮传 None 不能把上次的 message id 写成 NULL"
    );
    assert_eq!(
        after.last_summary.as_deref(),
        Some("上次的成功摘要"),
        "失败轮保留上次的 summary——只留错误会让「产出过什么」丢失"
    );
    assert_eq!(after.next_run_at, "2026-02-01T00:02:00.000Z");
}

/// `COALESCE` 语义：先成功、再失败、再成功，两列换成第二次成功的那条。
#[tokio::test]
async fn coalesce_swaps_summary_on_next_success() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "覆盖顺序").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "三轮", 60))
        .await
        .unwrap();

    store
        .record_session_schedule_result(
            &schedule.id,
            "2026-02-01T00:00:00.000Z",
            "2026-02-01T00:01:00.000Z",
            None,
            Some("msg_first"),
            Some("第一条结论"),
        )
        .await
        .unwrap();
    store
        .record_session_schedule_result(
            &schedule.id,
            "2026-02-01T00:01:00.000Z",
            "2026-02-01T00:02:00.000Z",
            Some("provider 502"),
            None,
            None,
        )
        .await
        .unwrap();
    store
        .record_session_schedule_result(
            &schedule.id,
            "2026-02-01T00:02:00.000Z",
            "2026-02-01T00:03:00.000Z",
            None,
            Some("msg_second"),
            Some("第二条结论"),
        )
        .await
        .unwrap();

    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(after.runs, 3);
    assert_eq!(after.last_message_id.as_deref(), Some("msg_second"));
    assert_eq!(
        after.last_summary.as_deref(),
        Some("第二条结论"),
        "新的成功轮要覆盖旧的，COALESCE 只在参数为 NULL 时保留旧值"
    );
    assert!(
        after.last_error.is_none(),
        "最后一轮成功，上一轮的报错要清回 NULL"
    );
}

/// 新建的任务两列都是 `None`，序列化里是 `null` 而不是缺键。
///
/// serde 没有 `skip_serializing_if`，所以这两个键永远在：客户端可以按
/// 「`lastSummary === null` = 还没跑出过东西」判断，不必先 `in` 再取。
#[tokio::test]
async fn new_schedule_serializes_result_fields_as_null() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "空产出").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "还没跑", 60))
        .await
        .unwrap();

    assert!(schedule.last_message_id.is_none());
    assert!(schedule.last_summary.is_none());

    let value = serde_json::to_value(&schedule).expect("序列化");
    let object = value.as_object().expect("SessionSchedule 是对象");
    for key in ["lastMessageId", "lastSummary"] {
        assert!(
            object.contains_key(key),
            "序列化结果里要有 {key}（缺键会让客户端分叉）：{value}"
        );
        assert_eq!(value[key], serde_json::Value::Null, "{key} 应为 null");
    }
    // 和 `lastError` 一样是显式 null，不是被省掉的键。
    assert_eq!(value["lastError"], serde_json::Value::Null);
}

// ---------------------------------------------------------------------------
// 0.99.0：运行历史（`session_schedule_runs`，一行一轮）
// ---------------------------------------------------------------------------

/// 写进去的一轮要能原样读回来：`id` 形状、四个业务字段、两个可空列。
#[tokio::test]
async fn record_run_is_readable_back() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "运行历史").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "每轮记一条", 60))
        .await
        .unwrap();

    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule.id,
            ran_at: "2026-03-01T00:00:00.000Z",
            outcome: ScheduleRunOutcome::Ok,
            message_id: Some("msg_001"),
            error: None,
            steps: 1,
            stop_reason: Some("text"),
        })
        .await
        .unwrap();

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1, "写一条就该读到一条");
    let run = &runs[0];
    assert!(
        run.id.starts_with("srun_"),
        "id 应为 srun_ 前缀，实际 {}",
        run.id
    );
    assert_eq!(
        run.id.len(),
        "srun_".len() + 32,
        "srun_ 后接 32 个 hex 字符，实际 {}",
        run.id
    );
    assert!(
        run.id["srun_".len()..]
            .chars()
            .all(|c| c.is_ascii_hexdigit()),
        "后缀必须全是 hex：{}",
        run.id
    );
    assert_eq!(run.schedule_id, schedule.id);
    assert_eq!(run.ran_at, "2026-03-01T00:00:00.000Z");
    assert_eq!(run.outcome, ScheduleRunOutcome::Ok);
    assert_eq!(run.message_id.as_deref(), Some("msg_001"));
    assert!(run.error.is_none(), "成功轮没有报错");

    // 历史独立于汇总列：写历史不会替调度器涨 `runs`（那是 record_session_schedule_result 的事）。
    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(after.runs, 0, "历史行不碰任务汇总");
}

/// 最新在前：插入顺序打乱也按 `ran_at DESC` 读，不看插入先后。
#[tokio::test]
async fn list_runs_returns_newest_first() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "倒序").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "三轮", 60))
        .await
        .unwrap();

    for ran_at in [
        "2026-03-01T00:02:00.000Z",
        "2026-03-01T00:00:00.000Z",
        "2026-03-01T00:01:00.000Z",
    ] {
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: &schedule.id,
                ran_at,
                outcome: ScheduleRunOutcome::Empty,
                message_id: None,
                error: None,
                steps: 1,
                stop_reason: Some("tools"),
            })
            .await
            .unwrap();
    }

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    let times: Vec<&str> = runs.iter().map(|run| run.ran_at.as_str()).collect();
    assert_eq!(
        times,
        vec![
            "2026-03-01T00:02:00.000Z",
            "2026-03-01T00:01:00.000Z",
            "2026-03-01T00:00:00.000Z",
        ],
        "必须按 ran_at 降序，而不是插入顺序"
    );

    // limit 是「最多读几条」，从最新一侧切。
    let page = store.list_schedule_runs(&schedule.id, 2).await.unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].ran_at, "2026-03-01T00:02:00.000Z");
    assert_eq!(page[1].ran_at, "2026-03-01T00:01:00.000Z");
}

/// 超过 50 条只留最新 50 条：剪枝跟着写入走，不靠外部清理。
#[tokio::test]
async fn record_run_keeps_only_latest_fifty() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "剪枝").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "每分钟一轮", 60))
        .await
        .unwrap();

    let total = SCHEDULE_RUNS_PER_TASK + 5;
    for minute in 0..total {
        let ran_at = format!("2026-03-01T00:{minute:02}:00.000Z");
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: &schedule.id,
                ran_at: &ran_at,
                outcome: ScheduleRunOutcome::Ok,
                message_id: None,
                error: None,
                steps: 1,
                stop_reason: Some("text"),
            })
            .await
            .unwrap();
    }

    let runs = store.list_schedule_runs(&schedule.id, 200).await.unwrap();
    assert_eq!(
        runs.len() as i64,
        SCHEDULE_RUNS_PER_TASK,
        "读满 200 也只该有 {SCHEDULE_RUNS_PER_TASK} 条"
    );
    assert_eq!(runs[0].ran_at, "2026-03-01T00:54:00.000Z", "最新一条在最前");
    assert_eq!(
        runs.last().unwrap().ran_at,
        "2026-03-01T00:05:00.000Z",
        "最早的 5 条（00:00–00:04）应被剪掉"
    );

    // 直接数库里的行：剪枝是 DELETE，不是读的时候过滤。
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_schedule_runs WHERE schedule_id = ?1",
            rusqlite::params![schedule.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        rows, SCHEDULE_RUNS_PER_TASK,
        "库里也只能剩 {SCHEDULE_RUNS_PER_TASK} 行"
    );
}

/// 删任务连带清历史（表里没有外键，靠 `delete_session_schedule` 顺手删）。
#[tokio::test]
async fn delete_schedule_removes_run_history() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "删任务").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "删了就清", 60))
        .await
        .unwrap();
    let other = store
        .create_session_schedule(new_schedule(&session, "别人的历史", 60))
        .await
        .unwrap();

    for (id, ran_at) in [
        (&schedule.id, "2026-03-01T00:00:00.000Z"),
        (&schedule.id, "2026-03-01T00:01:00.000Z"),
        (&other.id, "2026-03-01T00:02:00.000Z"),
    ] {
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: id,
                ran_at,
                outcome: ScheduleRunOutcome::Failed,
                message_id: None,
                error: Some("provider 502"),
                steps: 1,
                stop_reason: Some("error"),
            })
            .await
            .unwrap();
    }

    store.delete_session_schedule(&schedule.id).await.unwrap();

    assert!(
        store
            .list_schedule_runs(&schedule.id, 20)
            .await
            .unwrap()
            .is_empty(),
        "任务删掉后历史一起清走"
    );
    assert_eq!(
        store.list_schedule_runs(&other.id, 20).await.unwrap().len(),
        1,
        "只清被删那一条的历史，不能误伤别的任务"
    );
    assert!(
        matches!(
            store.delete_session_schedule(&schedule.id).await,
            Err(Error::NotFound(_))
        ),
        "重复删除仍是 404"
    );
}

/// `outcome` 序列化是 `ok` / `empty` / `failed` 三个小写字面量，键名 camelCase。
#[tokio::test]
async fn run_outcome_serializes_lowercase() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "序列化").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "三种结果", 60))
        .await
        .unwrap();

    let inputs = [
        (ScheduleRunOutcome::Ok, Some("msg_ok"), None),
        (ScheduleRunOutcome::Empty, None, None),
        (ScheduleRunOutcome::Failed, None, Some("provider 502")),
    ];
    for (index, (outcome, message_id, error)) in inputs.into_iter().enumerate() {
        let ran_at = format!("2026-03-01T00:0{index}:00.000Z");
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: &schedule.id,
                ran_at: &ran_at,
                outcome,
                message_id,
                error,
                steps: 1,
                stop_reason: None,
            })
            .await
            .unwrap();
    }

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    let values: Vec<serde_json::Value> = runs
        .iter()
        .map(|run| serde_json::to_value(run).expect("序列化 ScheduleRun"))
        .collect();

    // 最新在前：failed / empty / ok。
    let outcomes: Vec<&str> = values
        .iter()
        .map(|value| value["outcome"].as_str().expect("outcome 是字符串"))
        .collect();
    assert_eq!(outcomes, vec!["failed", "empty", "ok"]);

    for value in &values {
        let object = value.as_object().expect("ScheduleRun 是对象");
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
                object.contains_key(key),
                "序列化结果里要有 {key}（缺键会让客户端分叉）：{value}"
            );
        }
        // 每一轮都写了 `steps: 1`；`stop_reason` 这一组全是 None → 显式 null。
        assert_eq!(value["steps"], serde_json::Value::from(1));
        assert_eq!(value["stopReason"], serde_json::Value::Null);
    }
    assert_eq!(values[0]["messageId"], serde_json::Value::Null);
    assert_eq!(
        values[0]["error"],
        serde_json::Value::String("provider 502".into())
    );
    assert_eq!(
        values[2]["messageId"],
        serde_json::Value::String("msg_ok".into()),
        "成功轮的 messageId 指回那条 assistant 消息"
    );
    assert_eq!(values[2]["error"], serde_json::Value::Null);
    // `empty` 既没有消息也没有报错——这正是「光看 lastError 看不出问题」的那种情况。
    assert_eq!(values[1]["messageId"], serde_json::Value::Null);
    assert_eq!(values[1]["error"], serde_json::Value::Null);
}

// ---------------------------------------------------------------------------
// 0.100.0：步数与停因（迁移 v22）
// ---------------------------------------------------------------------------

/// 写进去的 `steps` 与 `stop_reason` 要原样读回来：两者是「过程」证据，
/// 和 `outcome` 这个「结局」分开存。
#[tokio::test]
async fn run_records_steps_and_stop_reason() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "步数与停因").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "跑了三步", 60))
        .await
        .unwrap();

    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule.id,
            ran_at: "2026-03-01T00:00:00.000Z",
            outcome: ScheduleRunOutcome::Empty,
            message_id: None,
            error: None,
            steps: 3,
            stop_reason: Some("tools"),
        })
        .await
        .unwrap();

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.steps, 3, "steps 要按整数原样读回");
    assert_eq!(
        run.stop_reason.as_deref(),
        Some("tools"),
        "stop_reason 是字符串标签，store 不改写"
    );
}

/// 老调用方不传停因：落库是 NULL，读回 `None`，不是空串也不是 0。
#[tokio::test]
async fn run_without_stop_reason_reads_back_null() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "没有停因").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "老调用方", 60))
        .await
        .unwrap();

    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule.id,
            ran_at: "2026-03-01T00:00:00.000Z",
            outcome: ScheduleRunOutcome::Ok,
            message_id: Some("msg_001"),
            error: None,
            steps: 2,
            stop_reason: None,
        })
        .await
        .unwrap();

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].steps, 2);
    assert!(
        runs[0].stop_reason.is_none(),
        "NULL 要读成 None：空串会被前端当成一个真实标签"
    );
}

/// v22 之前的行：直接 `INSERT` 省略两列（旧调用方的写法），读回 `steps == 0`、
/// `stop_reason == None`。默认值让「没记录」不需要读侧兜底。
#[tokio::test]
async fn old_rows_default_to_zero_steps() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "旧行").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "升级前写的历史", 60))
        .await
        .unwrap();

    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute(
        "INSERT INTO session_schedule_runs (id, schedule_id, ran_at, outcome, message_id, error) \
         VALUES (?1, ?2, ?3, 'ok', ?4, NULL)",
        rusqlite::params![
            "srun_legacy0000000000000000000000000",
            schedule.id,
            "2026-03-01T00:00:00.000Z",
            "msg_legacy",
        ],
    )
    .unwrap();
    drop(conn);

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].steps, 0, "旧行的 steps 由 DEFAULT 0 兜住");
    assert!(
        runs[0].stop_reason.is_none(),
        "旧行的 stop_reason 是 NULL，读成「没记录」"
    );
}

// ---------------------------------------------------------------------------
// 0.101.0：连续空产出（`empty_streaks`）
// ---------------------------------------------------------------------------

/// 写一轮运行历史。`stop_reason` 单独给：它只解释成因，不参与判定。
async fn seed_run(
    store: &Store,
    schedule_id: &str,
    ran_at: &str,
    outcome: ScheduleRunOutcome,
    stop_reason: Option<&str>,
) {
    store
        .record_schedule_run(NewScheduleRun {
            schedule_id,
            ran_at,
            outcome,
            message_id: None,
            error: None,
            steps: 1,
            stop_reason,
        })
        .await
        .unwrap();
}

/// 两条 `empty` 还不够：样本太少，「刚建好还没跑出东西」不该被当成病。
/// 第三条进来才成立，`last_stop_reason` 取窗口内最新一条。
#[tokio::test]
async fn empty_streak_needs_three_runs() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "连续空产出").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "只调工具不总结", 60))
        .await
        .unwrap();

    for (index, at) in ["2026-03-01T00:01:00.000Z", "2026-03-01T00:02:00.000Z"]
        .into_iter()
        .enumerate()
    {
        let reason = if index == 0 { "tools" } else { "max_steps" };
        seed_run(
            &store,
            &schedule.id,
            at,
            ScheduleRunOutcome::Empty,
            Some(reason),
        )
        .await;
    }
    assert!(
        store.empty_streaks().await.unwrap().is_empty(),
        "只有 2 条记录：样本不够，不算连续空产出"
    );

    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:03:00.000Z",
        ScheduleRunOutcome::Empty,
        Some("max_steps"),
    )
    .await;

    let streaks = store.empty_streaks().await.unwrap();
    assert_eq!(streaks.len(), 1, "{streaks:?}");
    let streak = &streaks[0];
    assert_eq!(streak.schedule_id, schedule.id);
    assert_eq!(streak.name, "只调工具不总结");
    assert_eq!(streak.session_id, session);
    assert_eq!(streak.runs, 3, "窗口内实际 3 条");
    assert_eq!(
        streak.last_stop_reason.as_deref(),
        Some("max_steps"),
        "取窗口内最新一条的停因"
    );
    assert_eq!(
        streak.last_ran_at, None,
        "任务行自己的 last_run_at 由记账写，这里没写过"
    );
    assert_eq!(streak.last_error, None, "空产出不是失败");
}

/// 窗口里只要有一条 `ok`，就不再是「连续空产出」——哪怕其余四条都是 `empty`。
#[tokio::test]
async fn empty_streak_breaks_on_ok() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "中间成功过一次").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "偶尔能成", 60))
        .await
        .unwrap();

    for at in [
        "2026-03-01T00:01:00.000Z",
        "2026-03-01T00:02:00.000Z",
        "2026-03-01T00:04:00.000Z",
        "2026-03-01T00:05:00.000Z",
    ] {
        seed_run(
            &store,
            &schedule.id,
            at,
            ScheduleRunOutcome::Empty,
            Some("tools"),
        )
        .await;
    }
    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:03:00.000Z",
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;

    assert!(
        store.empty_streaks().await.unwrap().is_empty(),
        "4 条 empty + 1 条 ok 不算连续空产出"
    );
}

/// 只数最近 5 条：更早的 `ok` 救不了它；最近 5 条里有一条 `ok` 就能救。
#[tokio::test]
async fn empty_streak_only_counts_recent_window() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "窗口").await;
    let old_ok = store
        .create_session_schedule(new_schedule(&session, "旧的成功救不了", 60))
        .await
        .unwrap();
    let recent_ok = store
        .create_session_schedule(new_schedule(&session, "最近成功过一次", 60))
        .await
        .unwrap();

    // A：ok 在最旧的一条（第 6 条，窗口外），最近 5 条全是 empty → 仍然算。
    seed_run(
        &store,
        &old_ok.id,
        "2026-03-01T00:00:00.000Z",
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;
    for minute in 1..=5 {
        seed_run(
            &store,
            &old_ok.id,
            &format!("2026-03-01T00:0{minute}:00.000Z"),
            ScheduleRunOutcome::Empty,
            Some("tools"),
        )
        .await;
    }

    // B：一共 6 条，但 `ok` 落在最近 5 条里 → 不算。
    for minute in 0..=4 {
        seed_run(
            &store,
            &recent_ok.id,
            &format!("2026-03-01T00:1{minute}:00.000Z"),
            ScheduleRunOutcome::Empty,
            Some("tools"),
        )
        .await;
    }
    seed_run(
        &store,
        &recent_ok.id,
        "2026-03-01T00:15:00.000Z",
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;

    let streaks = store.empty_streaks().await.unwrap();
    assert_eq!(streaks.len(), 1, "只有旧成功那条还算：{streaks:?}");
    assert_eq!(streaks[0].schedule_id, old_ok.id);
    assert_eq!(
        streaks[0].runs, EMPTY_STREAK_WINDOW,
        "只数窗口内的 5 条，不是全部 6 条"
    );
}

/// 停用的任务不算：用户已经关了它，不该在体检里刷屏。
#[tokio::test]
async fn empty_streak_skips_disabled() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "停用").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "关掉就别报了", 60))
        .await
        .unwrap();

    for minute in 1..=3 {
        seed_run(
            &store,
            &schedule.id,
            &format!("2026-03-01T00:0{minute}:00.000Z"),
            ScheduleRunOutcome::Empty,
            Some("tools"),
        )
        .await;
    }
    store
        .update_session_schedule(
            &schedule.id,
            SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        store.empty_streaks().await.unwrap().is_empty(),
        "enabled = 0 的任务不看运行历史"
    );

    // 重新启用：历史还在，判定立刻回来。
    store
        .update_session_schedule(
            &schedule.id,
            SessionSchedulePatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let streaks = store.empty_streaks().await.unwrap();
    assert_eq!(streaks.len(), 1, "{streaks:?}");
    assert_eq!(streaks[0].runs, 3);
}

// ---------------------------------------------------------------------------
// 0.102.0：自动暂停与恢复（迁移 v23）
// ---------------------------------------------------------------------------

/// 自动暂停：`enabled` 变 false，原因原样落库。原因只是展示文案，store 不改写。
#[tokio::test]
async fn pause_sets_reason_and_disables() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "自动暂停").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "连续空转", 60))
        .await
        .unwrap();
    assert!(schedule.paused_reason.is_none(), "新建任务没有暂停原因");

    let paused = store
        .pause_session_schedule(&schedule.id, "连续 5 轮没有产出")
        .await
        .unwrap();
    assert!(!paused.enabled, "自动暂停必须同时停用");
    assert_eq!(
        paused.paused_reason.as_deref(),
        Some("连续 5 轮没有产出"),
        "原因原样落库，供 UI 解释「为什么停了」"
    );
    assert!(
        paused.updated_at >= schedule.updated_at,
        "写操作刷新 updated_at（毫秒精度，同一毫秒内可能相等）"
    );

    // 读回来是同一份事实（不是只在返回值里改了）。
    let stored = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(stored, paused);
    assert!(
        store
            .due_session_schedules(&time::now_iso(), 32)
            .await
            .unwrap()
            .iter()
            .all(|s| s.id != schedule.id),
        "停用之后不会再被 tick 领走"
    );

    let missing = store
        .pause_session_schedule("sched_missing", "无所谓")
        .await
        .unwrap_err();
    assert!(matches!(missing, Error::NotFound(_)), "{missing:?}");
}

/// 恢复走一条路径：启用 + 清原因，**不动** `next_run_at`。
#[tokio::test]
async fn resume_clears_reason_and_enables() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "恢复").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "停完再开", 60))
        .await
        .unwrap();
    let paused = store
        .pause_session_schedule(&schedule.id, "连续 5 轮没有产出")
        .await
        .unwrap();

    let resumed = store.resume_session_schedule(&schedule.id).await.unwrap();
    assert!(resumed.enabled, "恢复必须重新启用");
    assert!(
        resumed.paused_reason.is_none(),
        "恢复要清掉自动暂停的原因，否则 UI 会继续显示旧解释"
    );
    assert_eq!(
        resumed.next_run_at, paused.next_run_at,
        "恢复不改 next_run_at：到点就照常跑，没到点就保持原节奏"
    );

    let missing = store
        .resume_session_schedule("sched_missing")
        .await
        .unwrap_err();
    assert!(matches!(missing, Error::NotFound(_)), "{missing:?}");
}

/// 手工停用是「我主动关的」：不能留着上一次自动暂停的原因。
#[tokio::test]
async fn manual_disable_clears_paused_reason() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "手工停用").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "自己关掉", 60))
        .await
        .unwrap();
    store
        .pause_session_schedule(&schedule.id, "连续 5 轮没有产出")
        .await
        .unwrap();

    let manual = store
        .update_session_schedule(
            &schedule.id,
            SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!manual.enabled);
    assert!(
        manual.paused_reason.is_none(),
        "PATCH enabled=false 是人工动作，要清掉系统的旧原因"
    );

    // 反向同理：手工重新启用也不该留着旧原因。
    store
        .pause_session_schedule(&schedule.id, "连续 5 轮没有产出")
        .await
        .unwrap();
    let enabled = store
        .update_session_schedule(
            &schedule.id,
            SessionSchedulePatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(enabled.enabled);
    assert!(enabled.paused_reason.is_none());

    // 没传 enabled 的 PATCH 不动这个字段（例如只改名）。
    store
        .pause_session_schedule(&schedule.id, "连续 5 轮没有产出")
        .await
        .unwrap();
    let renamed = store
        .update_session_schedule(
            &schedule.id,
            SessionSchedulePatch {
                name: Some("只改名字".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        renamed.paused_reason.as_deref(),
        Some("连续 5 轮没有产出"),
        "只改 name / prompt 不应擦掉自动暂停的原因"
    );
}

/// 从最新一条往前数，遇到 `ok` 就停：3 条非 ok、1 条 ok、再 2 条非 ok → 2。
#[tokio::test]
async fn consecutive_counts_until_ok() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "连续非 ok").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "数一数", 60))
        .await
        .unwrap();

    // 时间递增写入：老的三条非 ok → ok → 新的两条非 ok。
    for (at, outcome) in [
        ("2026-03-01T00:01:00.000Z", ScheduleRunOutcome::Empty),
        ("2026-03-01T00:02:00.000Z", ScheduleRunOutcome::Failed),
        ("2026-03-01T00:03:00.000Z", ScheduleRunOutcome::Empty),
        ("2026-03-01T00:04:00.000Z", ScheduleRunOutcome::Ok),
        ("2026-03-01T00:05:00.000Z", ScheduleRunOutcome::Failed),
        ("2026-03-01T00:06:00.000Z", ScheduleRunOutcome::Empty),
    ] {
        seed_run(&store, &schedule.id, at, outcome, None).await;
    }

    assert_eq!(
        store.consecutive_non_ok_runs(&schedule.id).await.unwrap(),
        2,
        "最新两条非 ok 之后就遇到 ok：只数到 2"
    );

    // 补一条最新的 ok：连续非 ok 立刻归零。
    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:07:00.000Z",
        ScheduleRunOutcome::Ok,
        None,
    )
    .await;
    assert_eq!(
        store.consecutive_non_ok_runs(&schedule.id).await.unwrap(),
        0
    );
}

/// 没有历史就是 0：新任务不该被当成「已经在空转」。
#[tokio::test]
async fn consecutive_is_zero_without_history() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "没有历史").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "刚建好", 60))
        .await
        .unwrap();
    assert_eq!(
        store.consecutive_non_ok_runs(&schedule.id).await.unwrap(),
        0,
        "没有运行记录的任务连续非 ok 轮数是 0"
    );

    // 另一个任务的历史不影响这一条。
    let other = store
        .create_session_schedule(new_schedule(&session, "别人的历史", 60))
        .await
        .unwrap();
    seed_run(
        &store,
        &other.id,
        "2026-03-01T00:01:00.000Z",
        ScheduleRunOutcome::Failed,
        None,
    )
    .await;
    assert_eq!(
        store.consecutive_non_ok_runs(&schedule.id).await.unwrap(),
        0,
        "只数自己的运行历史"
    );
}

// ---------------------------------------------------------------------------
// 0.104.0（迁移 v24）：改完提示词恢复之后，到底有没有变好
// ---------------------------------------------------------------------------
//
// 四列一起回答一句话：「恢复」是个时刻，恢复后的第一轮和恢复之前的基线比一次，
// 之后就再也不比。所以这里既验「时刻被记下来、被用掉一次」（recovered_at），
// 也验「对比的结论和它的基线一起落库」（verdict / baseline_runs / baseline_ok）。

/// 恢复要留下**时刻**：`recovered_at` 从 null 变成 now，而 `next_run_at` 一动不动。
///
/// 这两件事必须同时成立才有意义：记了时刻才能把历史分成「改动前/改动后」，
/// 不动 `next_run_at` 才是「恢复不是重置周期」。
#[tokio::test]
async fn resume_stamps_recovered_at() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "恢复留时刻").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "被自动暂停过", 600))
        .await
        .unwrap();
    assert!(
        schedule.recovered_at.is_none(),
        "新建不是恢复：没有 recovered_at"
    );

    let paused = store
        .pause_session_schedule(&schedule.id, "连续 5 轮没有产出")
        .await
        .unwrap();
    assert!(paused.recovered_at.is_none(), "暂停也不写恢复时刻");

    let before = Utc::now();
    let resumed = store.resume_session_schedule(&schedule.id).await.unwrap();
    let after = Utc::now();
    let stamped = resumed
        .recovered_at
        .as_deref()
        .expect("恢复必须写下 recovered_at（这就是「恢复的时刻」）");
    let stamped = DateTime::parse_from_rfc3339(stamped)
        .expect("recovered_at 应是 RFC3339")
        .with_timezone(&Utc);
    assert!(
        stamped >= before - chrono::Duration::seconds(1)
            && stamped <= after + chrono::Duration::seconds(1),
        "recovered_at 应落在这次 resume 的时刻附近，实际 {stamped}"
    );

    // 时刻记了，节奏没动：恢复不是重置周期。
    assert_eq!(
        resumed.next_run_at, paused.next_run_at,
        "恢复不改 next_run_at"
    );
    assert!(resumed.enabled, "恢复要重新启用");
    assert!(resumed.paused_reason.is_none(), "恢复要清掉暂停原因");

    // 读回来还是同一个时刻（不是只在返回值里出现）。
    let reread = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(reread.recovered_at, resumed.recovered_at);

    // 序列化成 camelCase 的 recoveredAt，且显式 null 而不是省掉键。
    let value = serde_json::to_value(&reread).expect("序列化");
    assert!(
        value.as_object().unwrap().contains_key("recoveredAt"),
        "序列化结果里要有 recoveredAt：{value}"
    );
}

/// 记下「恢复后第一轮」之后，开关必须关掉——否则下一轮会被再标一次。
///
/// 这是「只可能被标一次」的正面验证：第一轮带 verdict，第二轮三列全 null。
#[tokio::test]
async fn record_clears_recovered_at() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "只标一次").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "恢复后跑一轮", 60))
        .await
        .unwrap();
    store.resume_session_schedule(&schedule.id).await.unwrap();

    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:00:00.000Z",
            ScheduleRunOutcome::Ok,
            Some("msg_after_resume"),
            None,
            2,
            Some("text"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert!(
        after.recovered_at.is_none(),
        "第一轮记完之后 recovered_at 要清成 NULL（开关关掉）"
    );

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].verdict.as_deref(),
        Some("better"),
        "恢复后第一轮就该有结论（此前一轮都没跑过 → 从无到有是 better）"
    );

    // 再跑一轮：历史照写，但三列全 null——对比只做一次，不做长期对比。
    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:01:00.000Z",
            ScheduleRunOutcome::Ok,
            Some("msg_second"),
            None,
            2,
            Some("text"),
            None,
            0,
            0,
        )
        .await
        .unwrap();
    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 2);
    let latest = &runs[0];
    assert_eq!(latest.ran_at, "2026-03-01T00:01:00.000Z");
    assert!(latest.verdict.is_none(), "第二轮不再写 verdict");
    assert!(latest.baseline_runs.is_none(), "第二轮没有基线");
    assert!(latest.baseline_ok.is_none());
}

/// 失败路径（`mark_session_schedule_run`）也要关掉开关。
///
/// 否则一次失败之后，「下一次成功」会被当成恢复后第一轮——用户看到的是一个
/// 记错了时间的对比，比没有对比更糟。
#[tokio::test]
async fn mark_run_also_clears_recovered_at() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "失败也关开关").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "跑起来就失败", 60))
        .await
        .unwrap();
    store.resume_session_schedule(&schedule.id).await.unwrap();

    // 调度器失败收尾的写法：先落历史（agent 不给 verdict），再 mark 聚合列。
    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule.id,
            ran_at: "2026-03-01T00:00:00.000Z",
            outcome: ScheduleRunOutcome::Failed,
            message_id: None,
            error: Some("会话已删除"),
            steps: 0,
            stop_reason: Some("error"),
        })
        .await
        .unwrap();
    store
        .mark_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:01:00.000Z",
            Some("会话已删除"),
        )
        .await
        .unwrap();

    let after = store.get_session_schedule(&schedule.id).await.unwrap();
    assert!(
        after.recovered_at.is_none(),
        "mark_session_schedule_run 也要清 recovered_at"
    );

    // 边界：恢复后第一轮就是 failed，verdict 照样要写（worse 或 same）——
    // 没有基线（0 轮）又不 ok → same；绝不能是 null，否则看起来像「没比过」。
    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].verdict.as_deref(),
        Some("same"),
        "失败轮也有结论：本来就一轮没成过 → same（不是「没有对比」）"
    );
    assert_eq!(runs[0].baseline_runs, Some(0));

    // 开关关掉之后再走成功路径：不会被误标成「恢复后第一次」。
    store
        .mark_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:01:00.000Z",
            "2026-03-01T00:02:00.000Z",
            None,
        )
        .await
        .unwrap();
    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:02:00.000Z",
            ScheduleRunOutcome::Ok,
            Some("msg_ok"),
            None,
            1,
            Some("text"),
            None,
            0,
            0,
        )
        .await
        .unwrap();
    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    let ok_run = runs
        .iter()
        .find(|run| run.outcome == ScheduleRunOutcome::Ok)
        .expect("应有成功轮");
    assert!(
        ok_run.verdict.is_none(),
        "失败轮已经用掉了开关：这次成功不该再被标成恢复后第一轮"
    );
}

/// 三个取值写进去读出来是同一套字面量；`as_str` 是唯一的写侧映射。
#[tokio::test]
async fn verdict_round_trips() {
    assert_eq!(RunVerdict::Better.as_str(), "better");
    assert_eq!(RunVerdict::Same.as_str(), "same");
    assert_eq!(RunVerdict::Worse.as_str(), "worse");

    let (_dir, store) = temp_db();
    let session = seed_session(&store, "结论往返").await;

    for (index, verdict) in [RunVerdict::Better, RunVerdict::Same, RunVerdict::Worse]
        .into_iter()
        .enumerate()
    {
        let schedule = store
            .create_session_schedule(new_schedule(&session, "显式结论", 60))
            .await
            .unwrap();
        store
            .record_session_schedule_run(
                &schedule.id,
                "2026-03-01T00:00:00.000Z",
                ScheduleRunOutcome::Ok,
                None,
                None,
                1,
                Some("text"),
                Some(verdict),
                7,
                3,
            )
            .await
            .unwrap();
        let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
        assert_eq!(
            runs[0].verdict.as_deref(),
            Some(verdict.as_str()),
            "第 {index} 个取值的字面量要原样往返"
        );
    }
}

/// 0.104.0 之前写下的行（以及所有「不在对比范围内」的轮次）三列都是 null。
///
/// 读侧不收成枚举就是为了这个：历史是只读证据，`null` 与 `'same'` 必须能分开，
/// 而且遇到不认识的标签也应当原样带出来。
#[tokio::test]
async fn old_runs_have_null_verdict() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "老行没结论").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "从来没过对比", 60))
        .await
        .unwrap();

    // 没有 recovered_at 时，两条写入路径都不写结论。
    store
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule.id,
            ran_at: "2026-03-01T00:00:00.000Z",
            outcome: ScheduleRunOutcome::Ok,
            message_id: None,
            error: None,
            steps: 1,
            stop_reason: Some("text"),
        })
        .await
        .unwrap();
    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:01:00.000Z",
            ScheduleRunOutcome::Empty,
            None,
            None,
            0,
            Some("empty"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 2);
    for run in &runs {
        assert!(run.verdict.is_none(), "{}: verdict 应为 null", run.id);
        assert!(
            run.baseline_runs.is_none(),
            "{}: baseline_runs 应为 null",
            run.id
        );
        assert!(
            run.baseline_ok.is_none(),
            "{}: baseline_ok 应为 null",
            run.id
        );
    }

    // 序列化里是显式 null（缺键会让客户端分叉）。
    let value = serde_json::to_value(&runs[0]).expect("序列化");
    for key in ["verdict", "baselineRuns", "baselineOk"] {
        assert!(
            value.as_object().unwrap().contains_key(key),
            "序列化结果里要有 {key}：{value}"
        );
        assert_eq!(value[key], serde_json::Value::Null, "{key} 应为 null");
    }
}

/// 结论必须带着它凭以对比的基线一起落库，否则「better」没法复核。
///
/// 场景就是这条特性要回答的那句话：恢复之前跑了 3 轮、成了 2 轮；改完提示词恢复，
/// 第一轮 failed → `worse`，基线 3/2 一并记下。
#[tokio::test]
async fn verdict_persists_baseline() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "基线一起存").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "改完提示词", 60))
        .await
        .unwrap();

    for (at, outcome) in [
        ("2026-03-01T00:00:00.000Z", ScheduleRunOutcome::Ok),
        ("2026-03-01T00:01:00.000Z", ScheduleRunOutcome::Empty),
        ("2026-03-01T00:02:00.000Z", ScheduleRunOutcome::Ok),
    ] {
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: &schedule.id,
                ran_at: at,
                outcome,
                message_id: None,
                error: None,
                steps: 1,
                stop_reason: None,
            })
            .await
            .unwrap();
    }

    store.resume_session_schedule(&schedule.id).await.unwrap();
    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:03:00.000Z",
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

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 4, "历史是追加：3 条基线 + 恢复后 1 条");
    let first_after_resume = &runs[0];
    assert_eq!(first_after_resume.ran_at, "2026-03-01T00:03:00.000Z");
    assert_eq!(
        first_after_resume.verdict.as_deref(),
        Some("worse"),
        "基线 3 轮成 2 轮，这一轮 failed → worse"
    );
    assert_eq!(
        first_after_resume.baseline_runs,
        Some(3),
        "基线轮数要一起存（否则 better 没法复核）"
    );
    assert_eq!(first_after_resume.baseline_ok, Some(2));

    // 基线只算**恢复之前**的行：把它自己算进去的话 Same 会永远成立。
    assert_eq!(
        first_after_resume.baseline_runs,
        Some(3),
        "基线不含这一轮自己"
    );

    let stale = store.get_session_schedule(&schedule.id).await.unwrap();
    assert!(stale.recovered_at.is_none(), "对比做完开关就关掉");
}

// ---------------------------------------------------------------------------
// 0.105.0：提示词历史（`session_schedule_prompts`）
// ---------------------------------------------------------------------------

/// 两次改写 → 两条历史，最新在前，内容是各自被替换掉的那一版。
///
/// 历史表里**只存旧文案**：当前那一版永远在 `session_schedules.prompt` 上，
/// 所以「历史里不含当前提示词」是结构性的，不是过滤出来的。
#[tokio::test]
async fn prompt_change_records_history() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "提示词历史").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "改文案", 60))
        .await
        .unwrap();
    let first = schedule.prompt.clone();

    let second = "第二版：只看失败用例";
    let third = "第三版：只看失败用例并给出复现步骤";
    for prompt in [second, third] {
        store
            .update_session_schedule(
                &schedule.id,
                SessionSchedulePatch {
                    prompt: Some(prompt.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // `replaced_at` 是毫秒精度：两次改写落在同一毫秒时，剪枝与排序都靠 `id`
        // 兜底，顺序就不再是「谁先谁后」。测试要断言顺序，就得让两次真的分开。
        std::thread::sleep(std::time::Duration::from_millis(3));
    }

    let history = store.list_schedule_prompts(&schedule.id, 20).await.unwrap();
    assert_eq!(history.len(), 2, "改两次留两条历史：{history:?}");
    assert_eq!(history[0].prompt, second, "倒序：最新被替换掉的在前");
    assert_eq!(history[1].prompt, first, "第二条才是首版原文");
    assert!(
        history[0].replaced_at >= history[1].replaced_at,
        "replaced_at 必须与顺序一致"
    );

    let current = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(current.prompt, third, "当前文案仍是最新那一版");
    assert!(
        history.iter().all(|entry| entry.prompt != current.prompt),
        "历史里不含当前提示词"
    );
}

/// 只是原样再保存一次（含前后空白）不算「换了一版」：历史必须是空的。
///
/// 否则前端每点一次保存都会塞进一条读起来一模一样的文案，「上一版」立刻失去意义。
#[tokio::test]
async fn prompt_same_is_not_recorded() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "原样保存").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "别记流水账", 60))
        .await
        .unwrap();
    let first = schedule.prompt.clone();

    for prompt in [first.clone(), format!("  {first}  ")] {
        store
            .update_session_schedule(
                &schedule.id,
                SessionSchedulePatch {
                    prompt: Some(prompt),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    let history = store.list_schedule_prompts(&schedule.id, 20).await.unwrap();
    assert!(history.is_empty(), "文案没变就不该有历史：{history:?}");
    let current = store.get_session_schedule(&schedule.id).await.unwrap();
    assert_eq!(current.prompt, first, "trim 后相同，当前文案也不变");
}

/// 每任务最多留 20 条：改 25 次，留下的是最新 20 版（P24..P5），首版已经剪掉。
#[tokio::test]
async fn prompt_history_capped_at_20() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "历史上限").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "改很多次", 60))
        .await
        .unwrap();

    for round in 1..=25 {
        store
            .update_session_schedule(
                &schedule.id,
                SessionSchedulePatch {
                    prompt: Some(format!("第{round}版：继续查")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
    }

    let history = store.list_schedule_prompts(&schedule.id, 20).await.unwrap();
    assert_eq!(history.len(), 20, "剪到 20 条：{history:?}");
    assert_eq!(
        history[0].prompt, "第24版：继续查",
        "最新一条是最后一次改写之前的版本（第 25 次改写留下的是第 24 版）"
    );
    assert_eq!(
        history[19].prompt, "第5版：继续查",
        "留下的最后一条是第 5 版；第 1–4 版已经被剪掉"
    );
    assert!(
        !history.iter().any(|entry| entry.prompt.contains("第4版")),
        "被剪掉的版本不该还在"
    );
}

/// 删任务连带删历史：留着就成了「没有任务归属的旧文案」。
#[tokio::test]
async fn delete_removes_prompts() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "删任务").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "连历史一起删", 60))
        .await
        .unwrap();
    store
        .update_session_schedule(
            &schedule.id,
            SessionSchedulePatch {
                prompt: Some("换一版".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    store.delete_session_schedule(&schedule.id).await.unwrap();

    // 读接口在任务不存在时返回空，所以「有没有删干净」必须直接数库里的行。
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    let left: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_schedule_prompts WHERE schedule_id = ?1",
            rusqlite::params![schedule.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0, "任务删了，提示词历史也要一起走");
}

// ---------------------------------------------------------------------------
// 0.105.0：恢复尝试时间线与趋势
// ---------------------------------------------------------------------------

/// 只有带 `verdict` 的行进时间线：普通轮次（没恢复过）不是「恢复尝试」。
#[tokio::test]
async fn attempts_only_verdict_rows() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "只认带结论的").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "恢复后对比", 60))
        .await
        .unwrap();

    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:00:00.000Z",
        ScheduleRunOutcome::Ok,
        None,
    )
    .await;
    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:01:00.000Z",
        ScheduleRunOutcome::Empty,
        Some("tools"),
    )
    .await;

    store.resume_session_schedule(&schedule.id).await.unwrap();
    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:02:00.000Z",
            ScheduleRunOutcome::Ok,
            Some("msg_attempt"),
            None,
            3,
            Some("text"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    let runs = store.list_schedule_runs(&schedule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 3, "历史照旧是三轮");

    let attempts = store.recovery_attempts(&schedule.id, 10).await.unwrap();
    assert_eq!(
        attempts.len(),
        1,
        "只有恢复后那一轮带 verdict：{attempts:?}"
    );
    let attempt = &attempts[0];
    assert_eq!(attempt.ran_at, "2026-03-01T00:02:00.000Z");
    assert_eq!(attempt.verdict, "better", "基线 2 轮成 1 轮，这一轮 ok");
    assert_eq!(attempt.baseline_runs, 2);
    assert_eq!(attempt.baseline_ok, 1);
    assert_eq!(attempt.steps, 3);
    assert_eq!(attempt.stop_reason.as_deref(), Some("text"));
    assert_eq!(attempt.outcome, "ok");
}

/// 连续两次更差 → 建议回退上一版提示词；计数字段是窗口内的**累计数**。
#[tokio::test]
async fn trend_regressing_after_two_worse() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "两次更差").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "越改越差", 60))
        .await
        .unwrap();

    // 基线：1 轮 ok（恢复前 1/1）。
    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:00:00.000Z",
        ScheduleRunOutcome::Ok,
        None,
    )
    .await;

    for at in ["2026-03-01T00:01:00.000Z", "2026-03-01T00:02:00.000Z"] {
        store.resume_session_schedule(&schedule.id).await.unwrap();
        store
            .record_session_schedule_run(
                &schedule.id,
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

    let trend = store.recovery_trend(&schedule.id).await.unwrap();
    assert_eq!(trend.attempts, 2, "两次恢复各一条带结论的轮次");
    assert_eq!(trend.regressing, 2, "两次都是 worse：累计数");
    assert_eq!(trend.improving, 0);
    assert_eq!(trend.stuck, 0);
    assert_eq!(
        trend.latest.as_ref().map(|attempt| attempt.ran_at.as_str()),
        Some("2026-03-01T00:02:00.000Z"),
        "latest 是最新那一条"
    );
    assert_eq!(
        trend.advice,
        lumen_store::ADVICE_REGRESSING,
        "连续两次更差就该建议回退上一版"
    );
}

/// 0 条不下结论；1 条也不算趋势——只有「最新两条」才谈得上「该不该再改」。
#[tokio::test]
async fn trend_needs_two_attempts() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "一条不算趋势").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "刚改完", 60))
        .await
        .unwrap();

    let empty = store.recovery_trend(&schedule.id).await.unwrap();
    assert_eq!(empty.attempts, 0);
    assert!(empty.latest.is_none(), "没有恢复尝试就没有 latest");
    assert_eq!(empty.advice, "", "没有数据时 advice 是空串，不是一句安慰");

    // 基线 2 轮成 1 轮 → 恢复后这一轮 ok 就是 better。
    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:00:00.000Z",
        ScheduleRunOutcome::Ok,
        None,
    )
    .await;
    seed_run(
        &store,
        &schedule.id,
        "2026-03-01T00:01:00.000Z",
        ScheduleRunOutcome::Failed,
        Some("error"),
    )
    .await;
    store.resume_session_schedule(&schedule.id).await.unwrap();
    store
        .record_session_schedule_run(
            &schedule.id,
            "2026-03-01T00:02:00.000Z",
            ScheduleRunOutcome::Ok,
            Some("msg_better"),
            None,
            2,
            Some("text"),
            None,
            0,
            0,
        )
        .await
        .unwrap();

    let single = store.recovery_trend(&schedule.id).await.unwrap();
    assert_eq!(single.attempts, 1);
    assert_eq!(single.improving, 1, "计数是事实：这一条就是 better");
    assert!(single.latest.is_some(), "latest 仍然给那一条");
    assert_eq!(
        single.advice, "",
        "一条只说明「改过一次」，谈不上趋势，不该给建议"
    );
}

// ---------------------------------------------------------------------------
// 0.106.0：每次恢复对到「当时用的是哪一版提示词」
// ---------------------------------------------------------------------------

/// 造一次「恢复后的第一轮」。
///
/// `verdict` 显式给：这一批测试断言的是**版本映射**与**版本战绩怎么归堆**，不是判定
/// 算法本身（`verdict_against` 有自己的测试）。显式给才能让断言不依赖「此刻跑过几轮」。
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

/// 换一版提示词（走真实路径：`update_session_schedule` 会把旧文案记进历史）。
async fn change_prompt(store: &Store, schedule_id: &str, prompt: &str) {
    store
        .update_session_schedule(
            schedule_id,
            SessionSchedulePatch {
                prompt: Some(prompt.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

/// 改两次 → 三次恢复分别落在 v0 / v1 / v2。
///
/// 这是 0.106.0 的核心语义：历史行是「**被替换掉的那一版**」+ 替换时刻，所以一次发生
/// 在 `R` 的恢复用的是「第一个 `replaced_at > R` 那一行的 prompt」；`R` 晚于所有替换
/// 就是当前那一版。
#[tokio::test]
async fn attempt_maps_to_prompt_version() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "版本映射").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "第几版", 60))
        .await
        .unwrap();
    let first = schedule.prompt.clone();

    // v0 任期里的一次恢复：远早于任何一次改写。
    seed_attempt(
        &store,
        &schedule.id,
        "2020-01-01T00:00:00.000Z",
        RunVerdict::Better,
    )
    .await;

    change_prompt(&store, &schedule.id, "第二版：只看失败用例").await;
    // `replaced_at` 是毫秒精度：睡一会儿，好让下一次恢复确实落在
    // 「v0 的 replaced_at 之后、v1 的 replaced_at 之前」，而不是同一毫秒里比大小。
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Same).await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    change_prompt(&store, &schedule.id, "第三版：只看失败用例并给出复现步骤").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Worse).await;

    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(report.items.len(), 3, "三次恢复各一条：{:?}", report.items);
    assert_eq!(
        report.items[0].prompt_index,
        Some(2),
        "最新那次晚于所有替换 → 当前那一版"
    );
    assert_eq!(report.items[1].prompt_index, Some(1));
    assert_eq!(report.items[2].prompt_index, Some(0), "最早那次用首版");

    assert_eq!(report.versions.len(), 3, "两行历史 + 当前一版");
    for (index, version) in report.versions.iter().enumerate() {
        assert_eq!(version.index, index as i64, "版本号从 0 起、由旧到新");
    }
    assert_eq!(report.versions[0].prompt, first);
    assert_eq!(report.versions[0].since, None, "最早那版不知道从哪开始的");
    assert!(
        report.versions[0].replaced_at.is_some(),
        "它被换掉过，就有 replaced_at"
    );
    assert_eq!(
        report.versions[2].prompt,
        "第三版：只看失败用例并给出复现步骤"
    );
    assert_eq!(report.versions[2].replaced_at, None, "当前那版还没被换掉");
    assert!(
        report.versions[2].since.is_some(),
        "它从上一版的替换时刻开始"
    );

    // 战绩跟着映射走：每版一次，各是各的结论。
    assert_eq!(
        (report.versions[0].attempts, report.versions[0].better),
        (1, 1)
    );
    assert_eq!(
        (report.versions[1].attempts, report.versions[1].same),
        (1, 1)
    );
    assert_eq!(
        (report.versions[2].attempts, report.versions[2].worse),
        (1, 1)
    );
}

/// `limit` 只砍 `items`：`versions` 与每版的战绩恒为全量。
///
/// 反过来说：拿被 `limit` 截断的那一批算战绩，同一版的 `better` 会随翻页在 2 和 0
/// 之间跳——那不是事实，是这一页显示了几条。
#[tokio::test]
async fn versions_cover_all_versions_with_totals() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "全量战绩").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "翻页不变成绩", 60))
        .await
        .unwrap();

    seed_attempt(
        &store,
        &schedule.id,
        "2020-01-01T00:00:00.000Z",
        RunVerdict::Better,
    )
    .await;
    change_prompt(&store, &schedule.id, "第二版").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Worse).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    change_prompt(&store, &schedule.id, "第三版").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Same).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Worse).await;

    let thin = store
        .recovery_report(&schedule.id, 1)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(thin.items.len(), 1, "limit=1 只看得见一条时间线");
    assert_eq!(thin.items[0].prompt_index, Some(2));
    assert_eq!(thin.versions.len(), 3, "版本数与 limit 无关");
    assert_eq!(
        thin.versions[2].attempts, 2,
        "当前这版两次恢复都在，哪怕 items 只给了 1 条"
    );
    assert_eq!((thin.versions[2].same, thin.versions[2].worse), (1, 1));
    assert_eq!(
        (thin.versions[0].attempts, thin.versions[0].better),
        (1, 1),
        "早到看不见的那一版照样有自己的战绩"
    );

    let wide = store
        .recovery_report(&schedule.id, 50)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(wide.items.len(), 4);
    assert_eq!(wide.versions, thin.versions, "翻页不该改动战绩一个字节");
}

/// 预览：取第一行、压平空白、按 **char** 截 60 再补 `…`。
#[tokio::test]
async fn preview_is_first_line_and_truncated() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "预览").await;
    let mut schedule = new_schedule(&session, "预览截断", 60);
    schedule.prompt = "第一行  有   多余空白\n第二行不该出现在预览里".to_owned();
    let schedule = store.create_session_schedule(schedule).await.unwrap();

    let long = format!("{}\n尾巴", "长".repeat(70));
    change_prompt(&store, &schedule.id, &long).await;

    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(
        report.versions[0].preview, "第一行 有 多余空白",
        "压平空白，且只要第一行"
    );
    assert_eq!(
        report.versions[1].preview,
        format!("{}…", "长".repeat(60)),
        "按 char 截到 60，多出的补省略号"
    );
    assert_eq!(
        report.versions[1].preview.chars().count(),
        61,
        "60 个字符 + 省略号；按字节截会把汉字劈成半个"
    );
    assert_eq!(
        report.versions[1].prompt, long,
        "prompt 原样保留：预览是压缩过的，回退不是"
    );
}

/// 当前这版两轮都没变好、而历史上某版真的变好过 → 建议指回那一版。
#[tokio::test]
async fn advice_points_back_to_version_that_worked() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "回退建议").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "第一版管用", 60))
        .await
        .unwrap();

    // 第一版真的把结果推好过一次。
    seed_attempt(
        &store,
        &schedule.id,
        "2020-01-01T00:00:00.000Z",
        RunVerdict::Better,
    )
    .await;

    change_prompt(&store, &schedule.id, "第二版：换个方向写").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Worse).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_attempt(&store, &schedule.id, &time::now_iso(), RunVerdict::Same).await;

    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(report.versions.len(), 2);
    assert_eq!(
        (report.versions[1].attempts, report.versions[1].better),
        (2, 0),
        "当前这版改了两轮，一次都没变好"
    );
    assert_eq!(
        report.trend.advice,
        "这一版改了 2 轮都没变好，但第 1 版曾经变好过：先回到那一版，再换个角度重写",
        "有回头路就别再劝「别改了」"
    );
    assert!(
        report.trend.advice.contains("第 1 版"),
        "序号从 1 起：{}",
        report.trend.advice
    );
    // 只改文案，不改计数口径：窗口是**全部**尝试（含第一版那一次），不是当前这版的。
    assert_eq!(
        (
            report.trend.attempts,
            report.trend.improving,
            report.trend.regressing,
            report.trend.stuck
        ),
        (3, 1, 1, 1)
    );

    // 没有「曾经变好过」的版本 → 沿用 0.105.0 的原文案。
    let other = seed_session(&store, "没回头路").await;
    let plain = store
        .create_session_schedule(new_schedule(&other, "一路没变好", 60))
        .await
        .unwrap();
    seed_attempt(
        &store,
        &plain.id,
        "2026-03-01T00:00:00.000Z",
        RunVerdict::Worse,
    )
    .await;
    seed_attempt(
        &store,
        &plain.id,
        "2026-03-01T00:01:00.000Z",
        RunVerdict::Same,
    )
    .await;
    let fallback = store
        .recovery_report(&plain.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(fallback.versions.len(), 1, "从没改过就只有当前这一版");
    assert_eq!(
        (fallback.versions[0].attempts, fallback.versions[0].better),
        (2, 0)
    );
    assert_eq!(
        fallback.trend.advice,
        lumen_store::ADVICE_STUCK,
        "没有可回的版本，还是「先看停因」"
    );
}

// ---------------------------------------------------------------------------
// 0.107.0：每一版相对上一版改了哪几句（`PromptVersion.diff`）
// ---------------------------------------------------------------------------

/// 改一句、加一行、删一行：只给变化行，且**先删后加**。
///
/// 断言直接比序列化结果（`kind` / `text` / 顺序一把抓）：前端与冒烟读到的就是这
/// 三个东西，比对 Rust 结构体更接近契约。没动的「第二行」不许出现——差异行回答的
/// 是「改了哪几句」，不是把整段文案再抄一遍。
#[tokio::test]
async fn diff_reports_added_and_removed_lines() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "差异行").await;
    let mut schedule = new_schedule(&session, "改一句加一行删一行", 60);
    schedule.prompt = "第一行\n第二行\n要删掉的一行".to_owned();
    let schedule = store.create_session_schedule(schedule).await.unwrap();

    change_prompt(&store, &schedule.id, "第一行改过\n第二行\n新加的一行").await;

    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(report.versions.len(), 2, "一版历史 + 当前一版");
    assert_eq!(
        serde_json::to_value(&report.versions[1].diff).expect("diff 可序列化"),
        serde_json::json!([
            { "kind": "removed", "text": "第一行" },
            { "kind": "removed", "text": "要删掉的一行" },
            { "kind": "added", "text": "第一行改过" },
            { "kind": "added", "text": "新加的一行" },
        ]),
        "只给变化行；「第二行」没动就不出现；删的排在加的前面"
    );
    assert!(
        !report.versions[1].diff_truncated,
        "四条远不到 40，不该说被截断"
    );
}

/// 最早那一版没有「上一版」→ 空 diff 且 `diffTruncated = false`。
///
/// 不编一段「全是新加的」：那会让人以为前面还删过一整版。只有一版时整张表就是这一行，
/// 界面靠 `diff.is_empty()` 决定「这是第一版，没什么可比的」。
#[tokio::test]
async fn diff_is_empty_for_first_version() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "首版无差异").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "从没改过", 60))
        .await
        .unwrap();

    let first = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert_eq!(first.versions.len(), 1);
    assert!(first.versions[0].diff.is_empty(), "没有上一版就不该有 diff");
    assert!(!first.versions[0].diff_truncated);

    // 改一次之后，最早那版照样是空：它没有上一版这件事不随历史变长而改变。
    change_prompt(&store, &schedule.id, "第二版：只看失败用例").await;
    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    assert!(
        report.versions[0].diff.is_empty(),
        "{:?}",
        report.versions[0]
    );
    assert_eq!(
        serde_json::to_value(&report.versions[1].diff).expect("diff 可序列化"),
        serde_json::json!([
            { "kind": "removed", "text": "从没改过：看看有没有新进展" },
            { "kind": "added", "text": "第二版：只看失败用例" },
        ]),
        "单行文案整句换掉：一条删、一条加"
    );
}

/// 60 行全变 → 120 条变化行，截到 40 条并置 `diffTruncated`。
#[tokio::test]
async fn diff_truncates_at_40_lines() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "差异截断").await;
    let before: Vec<String> = (0..60).map(|i| format!("旧行 {i:02}")).collect();
    let after: Vec<String> = (0..60).map(|i| format!("新行 {i:02}")).collect();
    let mut schedule = new_schedule(&session, "整段重写", 60);
    schedule.prompt = before.join("\n");
    let schedule = store.create_session_schedule(schedule).await.unwrap();

    change_prompt(&store, &schedule.id, &after.join("\n")).await;

    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    let version = &report.versions[1];
    assert_eq!(
        version.diff.len(),
        40,
        "60 删 + 60 加 = 120 条变化行，只给 40 条（PROMPT_DIFF_LINES_MAX）"
    );
    assert!(version.diff_truncated, "截了就要说截了");
    let diff = serde_json::to_value(&version.diff).expect("diff 可序列化");
    let lines = diff.as_array().expect("diff 是数组");
    assert_eq!(lines[0]["text"], "旧行 00", "从变化的第一条开始给");
    assert_eq!(lines[39]["text"], "旧行 39", "截断切掉的是尾部");
    assert!(
        lines.iter().all(|line| line["kind"] == "removed"),
        "先删后加：前 40 条全是删，加的那些被截掉了"
    );
}

/// 行尾多几个空格不算改稿：比较前每行 `trim_end`。
///
/// 但 `prompt` 原样保留——回退要能逐字退回，只是「差异」不把尾随空格当回事。
#[tokio::test]
async fn diff_ignores_trailing_spaces() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "尾随空格").await;
    let mut schedule = new_schedule(&session, "尾随空格不算改", 60);
    schedule.prompt = "第一行\n第二行".to_owned();
    let schedule = store.create_session_schedule(schedule).await.unwrap();

    change_prompt(&store, &schedule.id, "第一行   \n第二行").await;

    let report = store
        .recovery_report(&schedule.id, 10)
        .await
        .unwrap()
        .expect("任务存在");
    let version = &report.versions[1];
    assert!(
        version.diff.is_empty(),
        "只有尾随空格不同 → 没有变化行：{:?}",
        version.diff
    );
    assert!(!version.diff_truncated);
    assert_eq!(
        version.prompt, "第一行   \n第二行",
        "prompt 原样保留：差异忽略空格，回退不忽略"
    );
}

// ---------------------------------------------------------------------------
// 0.108.0：跨任务停因透视的纯函数（不碰库）
// ---------------------------------------------------------------------------

/// 一行聚合结果：`(stop_reason, outcome, verdict, 轮数)`。
///
/// 这就是 `SELECT stop_reason, outcome, verdict, COUNT(*) … GROUP BY …` 的形状。
/// 透视的判断全在 `aggregate_insights` 里，所以这些用例不需要起库、不需要造历史
/// ——「排序 / NULL 桶 / verdict 只算非空 / 建议规则」都是纯粹的数据变换。
fn agg(
    reason: Option<&str>,
    outcome: &str,
    verdict: Option<&str>,
    count: i64,
) -> (Option<String>, String, Option<String>, i64) {
    (
        reason.map(str::to_owned),
        outcome.to_owned(),
        verdict.map(str::to_owned),
        count,
    )
}

/// 排序：`runs` 降序，同轮数按 `reason` 升序；NULL 桶排最后。
#[test]
fn insights_sort_by_runs_desc_then_reason_asc() {
    let rows = [
        agg(Some("error"), "failed", None, 3),
        agg(None, "empty", None, 3),
        agg(Some("text"), "ok", None, 3),
        agg(Some("max_steps"), "failed", None, 9),
    ];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 4, &rows);
    let reasons: Vec<Option<&str>> = out
        .by_stop_reason
        .iter()
        .map(|bucket| bucket.reason.as_deref())
        .collect();
    assert_eq!(
        reasons,
        vec![Some("max_steps"), Some("error"), Some("text"), None],
        "9 轮的在最前；同为 3 轮时 error < text（升序），NULL 桶垫底"
    );
    assert_eq!(out.runs, 18, "runs 是各桶之和");
    assert_eq!(
        out.tasks, 4,
        "tasks 原样透传（SQL 里 COUNT(DISTINCT schedule_id)）"
    );
    assert_eq!(out.days, 30);
    assert_eq!(out.since, "2026-11-06T00:00:00Z");
}

/// NULL 桶必须出现，而且标签写清「没记录（0.100.0 之前）」；它仍然计入总数。
#[test]
fn insights_keep_unrecorded_bucket() {
    let rows = [
        agg(None, "ok", None, 2),
        agg(Some("max_steps"), "failed", None, 1),
    ];
    let out = aggregate_insights(7, "2026-12-01T00:00:00Z", 2, &rows);
    let bucket = out
        .by_stop_reason
        .iter()
        .find(|bucket| bucket.reason.is_none())
        .expect("reason=null 的桶不能被丢掉");
    assert_eq!(bucket.label, "没记录（0.100.0 之前）");
    assert_eq!(bucket.runs, 2);
    assert_eq!(bucket.ok, 2);
    assert_eq!(out.runs, 3, "NULL 桶的轮数也算进总数");
    // 2 轮 < 3 轮阈值：样本不够，不给针对性建议。
    assert!(bucket.advice.is_empty());
}

/// `better/same/worse` 只统计 `verdict` 非空的行；不认识的 verdict 不计数。
#[test]
fn insights_verdict_counts_skip_null_rows() {
    let rows = [
        agg(Some("tools"), "empty", None, 10),
        agg(Some("tools"), "ok", Some("better"), 2),
        agg(Some("tools"), "empty", Some("same"), 1),
        agg(Some("tools"), "empty", Some("worse"), 4),
        agg(Some("tools"), "empty", Some("sideways"), 2),
    ];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 1, &rows);
    let bucket = &out.by_stop_reason[0];
    assert_eq!(bucket.runs, 19);
    assert_eq!(bucket.better, 2);
    assert_eq!(bucket.same, 1);
    assert_eq!(bucket.worse, 4);
    assert_eq!(
        bucket.better + bucket.same + bucket.worse,
        7,
        "只有 verdict 非空且认识的 7 轮进了对比；10 轮 NULL 与 2 轮 sideways 都不算"
    );
    assert_eq!(
        bucket.empty, 17,
        "10 + 1 + 4 + 2：empty 是按 outcome 数的，与 verdict 无关"
    );
    assert_eq!(bucket.ok, 2);
}

/// 顶层四条规则各命中一次（用四个独立的窗口分别验证）。
#[test]
fn insights_global_advice_rules() {
    // 规则 1：某停因 worse > better 且 runs >= 3。outcome 用 `ok` 是为了让这条
    // 用例只命中规则 1——用 `empty` 会顺带把「空产出占 40%」也点着，断言就分不清
    // 是哪条规则给的句子。
    let rows = [agg(Some("tools"), "ok", Some("worse"), 3)];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 1, &rows);
    assert_eq!(out.advice.len(), 1, "{:?}", out.advice);
    assert!(
        out.advice[0].contains("「只调了工具」这类停因恢复后更容易变差"),
        "{}",
        out.advice[0]
    );
    assert!(
        out.by_stop_reason[0].advice.contains("先回退上一版提示词"),
        "桶级建议也要给：{}",
        out.by_stop_reason[0].advice
    );

    // 规则 2：max_steps 占 >= 40%。
    let rows = [
        agg(Some("max_steps"), "empty", None, 4),
        agg(Some("text"), "ok", None, 6),
    ];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 2, &rows);
    assert!(
        out.advice
            .iter()
            .any(|line| line.contains("这是容量问题，不是措辞问题")),
        "{:?}",
        out.advice
    );
    // 桶按轮数排序，`text` 有 6 轮排在前面，所以这里按 reason 找桶，不是取 [0]。
    let max_steps = out
        .by_stop_reason
        .iter()
        .find(|bucket| bucket.reason.as_deref() == Some("max_steps"))
        .expect("max_steps 桶存在");
    assert!(
        max_steps.advice.contains("先把 max_turn_steps 调高"),
        "{}",
        max_steps.advice
    );

    // 规则 3：empty 占 >= 40%。
    let rows = [
        agg(Some("tools"), "empty", None, 5),
        agg(Some("text"), "ok", None, 5),
    ];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 2, &rows);
    assert!(
        out.advice
            .iter()
            .any(|line| line.contains("空产出居多") && line.contains("收敛条件")),
        "{:?}",
        out.advice
    );

    // 规则 4：failed 占 >= 40%。
    let rows = [
        agg(Some("error"), "failed", None, 6),
        agg(Some("text"), "ok", None, 4),
    ];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 2, &rows);
    assert!(
        out.advice
            .iter()
            .any(|line| line.contains("失败居多") && line.contains("provider 鉴权")),
        "{:?}",
        out.advice
    );
    assert!(out.advice.len() <= 3, "全局结论最多 3 条：{:?}", out.advice);
}

/// 都不命中：一条兜底建议，桶级建议也留空（不硬凑）。
#[test]
fn insights_advice_fallback_when_nothing_clustered() {
    let rows = [
        agg(Some("text"), "ok", None, 5),
        agg(Some("tools"), "empty", None, 4),
        agg(Some("error"), "failed", None, 3),
    ];
    let out = aggregate_insights(30, "2026-11-06T00:00:00Z", 3, &rows);
    assert_eq!(
        out.advice,
        vec!["没有明显集中的停因：继续按单条任务的时间线看".to_string()]
    );
    // text 桶全是 ok、5 轮，但没有任何「像问题」的占比 → 空串，不是一句废话。
    let text = out
        .by_stop_reason
        .iter()
        .find(|bucket| bucket.reason.as_deref() == Some("text"))
        .expect("text 桶存在");
    assert!(text.advice.is_empty(), "{}", text.advice);

    // 空窗口同理：不 panic、给兜底句。
    let out = aggregate_insights(1, "2026-12-05T00:00:00Z", 0, &[]);
    assert_eq!(out.runs, 0);
    assert!(out.by_stop_reason.is_empty());
    assert_eq!(out.advice.len(), 1);
}

// ---------------------------------------------------------------------------
// 0.109.0：`targets`（只反查 max_steps、只列启用中的任务）的纯函数
// ---------------------------------------------------------------------------

/// 一行任务级聚合：`(schedule_id, name, enabled, stop_reason, outcome, 轮数, message_id)`。
///
/// 这就是第二条 `GROUP BY schedule_id, stop_reason, outcome` 的形状。四条选择规则
/// 全在 `aggregate_insight_targets` 里，所以这些用例同样不起库。
///
/// 最后一列（0.111.0）是「窗口内最近一轮 `max_steps` 的 message id」。绝大多数
/// 用例不关心它，`trow` 就传 `None`；要断言它的用例走 `trow_msg`。
fn trow(
    schedule_id: &str,
    name: &str,
    enabled: bool,
    reason: Option<&str>,
    outcome: &str,
    count: i64,
) -> lumen_store::InsightTargetRow {
    trow_msg(schedule_id, name, enabled, reason, outcome, count, None)
}

fn trow_msg(
    schedule_id: &str,
    name: &str,
    enabled: bool,
    reason: Option<&str>,
    outcome: &str,
    count: i64,
    message_id: Option<&str>,
) -> lumen_store::InsightTargetRow {
    (
        schedule_id.to_owned(),
        name.to_owned(),
        enabled,
        reason.map(str::to_owned),
        outcome.to_owned(),
        count,
        message_id.map(str::to_owned),
    )
}

/// 规则 1：只收 `max_steps`。`empty` 桶哪怕 5 轮也不进名单。
#[test]
fn insight_targets_only_max_steps() {
    let rows = [
        trow("s_a", "步数任务", true, Some("max_steps"), "failed", 2),
        trow("s_b", "空产出任务", true, Some("empty"), "empty", 5),
        trow("s_c", "出错任务", true, Some("error"), "failed", 4),
        trow("s_d", "没记录任务", true, None, "empty", 3),
        trow("s_e", "正常任务", true, Some("text"), "ok", 6),
    ];
    let targets = aggregate_insight_targets(&rows);
    assert_eq!(targets.len(), 1, "{targets:?}");
    assert_eq!(targets[0].schedule_id, "s_a");
    assert_eq!(targets[0].last_label, "撞到步数上限");
    assert_eq!(targets[0].failed, 2);
    assert_eq!(targets[0].empty, 0);
}

/// 规则 2：同一任务该停因 `< 2` 轮不产生 target（1 次是偶发）。
#[test]
fn insight_targets_skip_single_occurrence() {
    let rows = [
        trow("s_a", "偶发撞限", true, Some("max_steps"), "failed", 1),
        trow("s_b", "反复撞限", true, Some("max_steps"), "failed", 1),
        trow("s_b", "反复撞限", true, Some("max_steps"), "empty", 1),
    ];
    let targets = aggregate_insight_targets(&rows);
    assert_eq!(targets.len(), 1, "只有累计 2 轮的 s_b 进名单：{targets:?}");
    assert_eq!(targets[0].schedule_id, "s_b");
    assert_eq!(targets[0].runs, 2);
    assert_eq!(targets[0].failed, 1);
    assert_eq!(targets[0].empty, 1);
}

/// 规则 3：禁用的任务被排除，哪怕它撞了很多次。
#[test]
fn insight_targets_exclude_disabled() {
    let rows = [
        trow("s_a", "已停用", false, Some("max_steps"), "failed", 9),
        trow("s_b", "启用中", true, Some("max_steps"), "failed", 2),
    ];
    let targets = aggregate_insight_targets(&rows);
    assert_eq!(targets.len(), 1, "{targets:?}");
    assert_eq!(targets[0].schedule_id, "s_b");
    assert!(targets[0].enabled);
}

/// 规则 4：轮数降序、名字升序，最多 `INSIGHT_TARGET_MAX` 条。
#[test]
fn insight_targets_sorted_and_truncated() {
    // 7 条都 ≥2 轮；`s_5`/`s_6` 与 `s_2` 同为 2 轮，按名字升序（同名再看 id）。
    let rows = [
        trow("s_1", "A·5 轮", true, Some("max_steps"), "failed", 5),
        trow("s_2", "B·2 轮", true, Some("max_steps"), "empty", 2),
        trow("s_3", "C·4 轮", true, Some("max_steps"), "failed", 4),
        trow("s_4", "D·3 轮", true, Some("max_steps"), "failed", 3),
        trow("s_5", "B·2 轮", true, Some("max_steps"), "failed", 2),
        trow("s_6", "E·2 轮", true, Some("max_steps"), "failed", 2),
        trow("s_7", "F·2 轮", true, Some("max_steps"), "failed", 2),
    ];
    let targets = aggregate_insight_targets(&rows);
    assert_eq!(
        targets.len(),
        INSIGHT_TARGET_MAX,
        "最多 {INSIGHT_TARGET_MAX} 条：{targets:?}"
    );
    let runs: Vec<i64> = targets.iter().map(|target| target.runs).collect();
    assert_eq!(runs, vec![5, 4, 3, 2, 2], "轮数降序：{runs:?}");
    let names: Vec<&str> = targets.iter().map(|target| target.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["A·5 轮", "C·4 轮", "D·3 轮", "B·2 轮", "B·2 轮"],
        "同轮数按名字升序、同名再按 id 升序（s_2 在 s_5 前）：{names:?}"
    );
}

// ---------------------------------------------------------------------------
// 0.110.0：容量改动记录与「提高上限之后到底有没有用」
// ---------------------------------------------------------------------------

/// 定长毫秒 UTC，与库里 `at` / `ran_at` 的写法完全一致（字符串比较的前提）。
fn iso(when: DateTime<Utc>) -> String {
    when.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// 在 `ran_at` 记一轮，简化 `record_session_schedule_run` 的十个参数。
/// （名字带 `capacity` 前缀：本文件里已有一个造轮次的 `seed_run`。）
async fn seed_capacity_run(
    store: &Store,
    schedule_id: &str,
    ran_at: &str,
    outcome: ScheduleRunOutcome,
    stop_reason: Option<&str>,
) {
    store
        .record_session_schedule_run(
            schedule_id,
            ran_at,
            outcome,
            None,
            None,
            12,
            stop_reason,
            None,
            0,
            0,
        )
        .await
        .unwrap();
}

/// 一行任务的「撞线历史」+ 一次容量改动，构成一次回访。
///
/// 0.111.0 起回访窗口的上界是「下一次改动」（最新一次是 `now`），而
/// `record_capacity_change` 只会写当前时刻——用它造不出「两次改动之间夹着轮次」
/// 的历史。所以这里绕过写接口自己定 `at`；读侧走的仍是完整路径
/// （`schedule_insights` → `capacity_followup` → `capacity_history`）。
fn seed_capacity_change_at(
    store: &Store,
    when: DateTime<Utc>,
    from: Option<i64>,
    to: i64,
) -> DateTime<Utc> {
    static NEXT_CHANGE: AtomicU64 = AtomicU64::new(0);
    let when = at(&iso(when));
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute(
        "INSERT INTO capacity_changes (id, field, from_value, to_value, at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            format!(
                "cchg_test_{}_{}",
                std::process::id(),
                NEXT_CHANGE.fetch_add(1, Ordering::Relaxed)
            ),
            CAPACITY_FIELD_MAX_TURN_STEPS,
            from,
            to,
            iso(when)
        ],
    )
    .unwrap();
    when
}

/// 记录与读取：id 形状、`from_value` 可空、同一毫秒取后写的那条、按 field 隔离。
#[tokio::test]
async fn record_and_read_last_capacity_change() {
    let (_dir, store) = temp_db();
    assert!(
        store
            .last_capacity_change(CAPACITY_FIELD_MAX_TURN_STEPS)
            .await
            .unwrap()
            .is_none(),
        "空库没有任何容量改动"
    );
    assert!(
        store
            .schedule_insights(30)
            .await
            .unwrap()
            .capacity
            .is_none(),
        "没有变更记录 → capacity 为 None（不是 pending）"
    );

    let before = Utc::now();
    let first = store
        .record_capacity_change(CAPACITY_FIELD_MAX_TURN_STEPS, None, 14)
        .await
        .unwrap();
    assert!(first.id.starts_with("cchg_"), "{}", first.id);
    assert_eq!(
        first.id.len(),
        "cchg_".len() + 32,
        "cchg_ + 32 位十六进制（与 sched_ / srun_ 同一套）：{}",
        first.id
    );
    assert_eq!(first.field, CAPACITY_FIELD_MAX_TURN_STEPS);
    assert_eq!(first.from_value, None, "首次显式设置没有旧值");
    assert_eq!(first.to_value, 14);
    assert!(
        first.at >= before - chrono::Duration::seconds(1)
            && first.at <= Utc::now() + chrono::Duration::seconds(1),
        "at 应落在这次调用的时刻附近，实际 {}",
        first.at
    );

    // 紧接着再改一次：很可能落在同一毫秒里，读回来必须是后写的那条（rowid 兜底）。
    let second = store
        .record_capacity_change(CAPACITY_FIELD_MAX_TURN_STEPS, Some(14), 20)
        .await
        .unwrap();
    let last = store
        .last_capacity_change(CAPACITY_FIELD_MAX_TURN_STEPS)
        .await
        .unwrap()
        .expect("有记录");
    assert_eq!(last, second, "同一毫秒内也要拿后写的那条");
    assert_eq!(last.from_value, Some(14));
    assert_eq!(last.to_value, 20);

    // 别的字段互不干扰：`field` 是读侧唯一的筛选条件。
    let other = store
        .record_capacity_change("maxTurnStepsV2", Some(1), 2)
        .await
        .unwrap();
    assert_eq!(
        store
            .last_capacity_change(CAPACITY_FIELD_MAX_TURN_STEPS)
            .await
            .unwrap()
            .unwrap(),
        second,
        "别的字段的改动不该顶掉 maxTurnSteps 的最近一次"
    );
    assert_eq!(
        store
            .last_capacity_change("maxTurnStepsV2")
            .await
            .unwrap()
            .unwrap(),
        other
    );
}

/// 变更之后那批任务还没跑过 → `pending`（不知道，不是「没用」）。
#[tokio::test]
async fn capacity_followup_pending_without_runs() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "容量后续").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "老是撞上限", 60))
        .await
        .unwrap();

    // 改动落在 10 分钟前：0.111.0 起窗口上界是 now，「变更之后」的轮次必须真的
    // 在过去——未来时间戳不属于任何窗口（见 `capacity_verdict`）。
    let changed_at = seed_capacity_change_at(
        &store,
        Utc::now() - chrono::Duration::minutes(10),
        Some(12),
        20,
    );
    // 变更**之前**撞过一次：这条任务因此进入「原本撞线」的集合。
    seed_capacity_run(
        &store,
        &schedule.id,
        &iso(changed_at - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let insights = store.schedule_insights(30).await.unwrap();
    assert!(
        insights.runs >= 1,
        "那一轮在窗口里，因此全局轮数不为 0：{}",
        insights.runs
    );
    let capacity = insights.capacity.expect("有变更记录就有 capacity");
    assert_eq!(capacity.verdict, CAPACITY_VERDICT_PENDING);
    assert_eq!(capacity.runs, 0, "变更之后还没有轮次");
    assert_eq!(capacity.still_max_steps, 0);
    assert_eq!(capacity.changed_at, changed_at);
    assert_eq!(capacity.field, CAPACITY_FIELD_MAX_TURN_STEPS);
    assert_eq!(capacity.from_value, Some(12));
    assert_eq!(capacity.to_value, 20);
}

/// 变更之后那批任务不再撞线 → `worked`。
#[tokio::test]
async fn capacity_followup_worked_when_no_more_max_steps() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "容量后续").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "提高上限后跑通了", 60))
        .await
        .unwrap();

    // 改动落在 10 分钟前：0.111.0 起窗口上界是 now，「变更之后」的轮次必须真的
    // 在过去——未来时间戳不属于任何窗口（见 `capacity_verdict`）。
    let changed_at = seed_capacity_change_at(
        &store,
        Utc::now() - chrono::Duration::minutes(10),
        Some(12),
        20,
    );
    seed_capacity_run(
        &store,
        &schedule.id,
        &iso(changed_at - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &schedule.id,
        &iso(changed_at + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有变更记录");
    assert_eq!(capacity.runs, 1, "只数变更后的那一轮");
    assert_eq!(capacity.still_max_steps, 0);
    assert_eq!(
        capacity.verdict, CAPACITY_VERDICT_WORKED,
        "不再撞线就是有效"
    );
}

/// 变更之后仍然撞线 → `no-effect`（至少一轮，不因为有一轮成功就洗白）。
#[tokio::test]
async fn capacity_followup_no_effect_when_still_hitting() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "容量后续").await;
    let schedule = store
        .create_session_schedule(new_schedule(&session, "调高了还是撞", 60))
        .await
        .unwrap();

    // 改动落在 10 分钟前：0.111.0 起窗口上界是 now，「变更之后」的轮次必须真的
    // 在过去——未来时间戳不属于任何窗口（见 `capacity_verdict`）。
    let changed_at = seed_capacity_change_at(
        &store,
        Utc::now() - chrono::Duration::minutes(10),
        Some(12),
        20,
    );
    seed_capacity_run(
        &store,
        &schedule.id,
        &iso(changed_at - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    // 一轮成功、一轮又撞线：`still_max_steps` 只要非 0 就不能算好。
    seed_capacity_run(
        &store,
        &schedule.id,
        &iso(changed_at + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;
    seed_capacity_run(
        &store,
        &schedule.id,
        &iso(changed_at + chrono::Duration::seconds(120)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有变更记录");
    assert_eq!(capacity.runs, 2);
    assert_eq!(capacity.still_max_steps, 1);
    assert_eq!(capacity.verdict, CAPACITY_VERDICT_NO_EFFECT);
}

/// 只数「变更前曾经撞线」的任务：从没撞过线的那条，变更后撞了也不算。
///
/// 这是「不把 `worked` 稀释成必然」的正面验证：若把 B 也算进来，`still_max_steps`
/// 会变成 2，结论从 `worked` 变成 `no-effect`——而 B 从来没撞过线，它的新一轮说明
/// 不了这次改动有没有用。
#[tokio::test]
async fn capacity_ignores_tasks_that_never_hit_max_steps() {
    let (_dir, store) = temp_db();
    let session = seed_session(&store, "容量后续").await;
    let a = store
        .create_session_schedule(new_schedule(&session, "A·原本撞线", 60))
        .await
        .unwrap();
    let b = store
        .create_session_schedule(new_schedule(&session, "B·从没撞线", 60))
        .await
        .unwrap();

    // 改动落在 10 分钟前：0.111.0 起窗口上界是 now，「变更之后」的轮次必须真的
    // 在过去——未来时间戳不属于任何窗口（见 `capacity_verdict`）。
    let changed_at = seed_capacity_change_at(
        &store,
        Utc::now() - chrono::Duration::minutes(10),
        Some(12),
        20,
    );
    let before = iso(changed_at - chrono::Duration::seconds(60));
    seed_capacity_run(
        &store,
        &a.id,
        &before,
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    // B 在变更前只成功过。
    seed_capacity_run(&store, &b.id, &before, ScheduleRunOutcome::Ok, Some("text")).await;

    let after = iso(changed_at + chrono::Duration::seconds(60));
    seed_capacity_run(&store, &a.id, &after, ScheduleRunOutcome::Ok, Some("text")).await;
    seed_capacity_run(
        &store,
        &b.id,
        &after,
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &b.id,
        &iso(changed_at + chrono::Duration::seconds(120)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有变更记录");
    assert_eq!(capacity.runs, 1, "只数 A（变更前撞过线）的轮次");
    assert_eq!(
        capacity.still_max_steps, 0,
        "B 的那两轮 max_steps 不属于这个问题的样本"
    );
    assert_eq!(
        capacity.verdict, CAPACITY_VERDICT_WORKED,
        "A 不再撞线 → worked；把 B 算进来才会被稀释成 no-effect"
    );
}

// ---------------------------------------------------------------------------
// 0.111.0：连续两次调高都没用之后，承认「步数不是瓶颈」
// ---------------------------------------------------------------------------

/// 一条任务 + 它的 id。容量用例只关心「原本撞线的那批任务」，所以统一的摆放是：
/// 每次改动之前撞一次（进样本集合），改动之后按用例决定撞不撞。
async fn seed_capacity_task(store: &Store, name: &str) -> String {
    let session = seed_session(store, "容量连续").await;
    store
        .create_session_schedule(new_schedule(&session, name, 60))
        .await
        .unwrap()
        .id
}

/// 第一次调高就没用 → `no_effect_streak == 1`，还没有建议。
///
/// 1 次说明不了什么：长文件、临时加了个大任务，都会让一轮撞线。
#[tokio::test]
async fn capacity_streak_is_one_after_single_no_effect() {
    let (_dir, store) = temp_db();
    let id = seed_capacity_task(&store, "调高还是撞").await;
    let base = seed_capacity_change_at(
        &store,
        Utc::now() - chrono::Duration::minutes(30),
        Some(12),
        20,
    );
    seed_capacity_run(
        &store,
        &id,
        &iso(base - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &id,
        &iso(base + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(capacity.verdict, CAPACITY_VERDICT_NO_EFFECT);
    assert_eq!(capacity.runs, 1);
    assert_eq!(capacity.still_max_steps, 1);
    assert_eq!(capacity.no_effect_streak, 1, "只调过一次 → streak 为 1");
    assert_eq!(capacity.advice, None, "一次没用还不足以改口");
}

/// 连续两次都 `no-effect` → streak 2，并且给出「步数不是瓶颈」那句话。
///
/// 括号里必须是**那两次**改动（12 → 20，再 20 → 30）：只写「步数不是瓶颈」，
/// 读的人没法复核是哪两次白改了。
#[tokio::test]
async fn capacity_streak_is_two_and_advice_after_two_no_effects() {
    let (_dir, store) = temp_db();
    let id = seed_capacity_task(&store, "连改两次还是撞").await;
    let base = Utc::now() - chrono::Duration::minutes(40);
    let first = seed_capacity_change_at(&store, base, Some(12), 20);
    let second =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(600), Some(20), 30);
    seed_capacity_run(
        &store,
        &id,
        &iso(first - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &id,
        &iso(first + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &id,
        &iso(second + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(capacity.no_effect_streak, 2, "两次连续没用");
    assert_eq!(capacity.runs, 1, "最近一次的窗口只数第二次改动之后的轮次");
    let advice = capacity.advice.expect("连续两次没用就该给一句话");
    assert!(advice.contains("步数不是瓶颈"), "{advice}");
    assert!(advice.contains("12 → 20"), "第一次改动要写进括号：{advice}");
    assert!(advice.contains("20 → 30"), "第二次改动要写进括号：{advice}");
}

/// 中间夹一次 `worked` → streak 在它那里断掉，只数最近那次 `no-effect`。
#[tokio::test]
async fn capacity_streak_breaks_on_worked() {
    let (_dir, store) = temp_db();
    let id = seed_capacity_task(&store, "中间有一轮跑通").await;
    let base = Utc::now() - chrono::Duration::minutes(40);
    let first = seed_capacity_change_at(&store, base, Some(12), 20);
    let second =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(600), Some(20), 30);
    let third =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(1200), Some(30), 40);
    seed_capacity_run(
        &store,
        &id,
        &iso(first - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    // 第一次：还是撞线 → no-effect
    seed_capacity_run(
        &store,
        &id,
        &iso(first + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    // 第二次：跑通了 → worked，streak 在这里断
    seed_capacity_run(
        &store,
        &id,
        &iso(second + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;
    // 第三次：又撞线 → no-effect，但前面那次有效，所以只算 1 次
    seed_capacity_run(
        &store,
        &id,
        &iso(third + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(
        capacity.no_effect_streak, 1,
        "worked 之后重新计数：{capacity:?}"
    );
    assert_eq!(capacity.advice, None, "断过就不该说「连续两次」");
    assert_eq!(
        capacity.verdict, CAPACITY_VERDICT_NO_EFFECT,
        "最近一次仍然没用"
    );
}

/// 中间夹一次 `pending` → 同样断掉：没跑过既不能证明有用，也不能证明没用。
#[tokio::test]
async fn capacity_streak_breaks_on_pending() {
    let (_dir, store) = temp_db();
    let id = seed_capacity_task(&store, "中间还没跑").await;
    let base = Utc::now() - chrono::Duration::minutes(40);
    let first = seed_capacity_change_at(&store, base, Some(12), 20);
    // 第二次改动只为把第一次的窗口封在 `[first, second)`；它自己那条窗口
    // `[second, third)` 里一条轮次都没有，所以是 pending。
    let _second =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(600), Some(20), 30);
    let third =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(1200), Some(30), 40);
    seed_capacity_run(
        &store,
        &id,
        &iso(first - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &id,
        &iso(first + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    // 第二次改动的窗口 [second, third) 里一条轮次都没有 → pending
    seed_capacity_run(
        &store,
        &id,
        &iso(third + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(
        capacity.no_effect_streak, 1,
        "pending 也断：不能把「不知道」续成「又失败了一次」：{capacity:?}"
    );
    assert_eq!(capacity.advice, None);
}

/// 三次连续 `no-effect` → streak 3（不回绕、不截到 2）。
#[tokio::test]
async fn capacity_streak_counts_three_in_a_row() {
    let (_dir, store) = temp_db();
    let id = seed_capacity_task(&store, "连改三次还是撞").await;
    let base = Utc::now() - chrono::Duration::minutes(40);
    let first = seed_capacity_change_at(&store, base, Some(12), 20);
    let second =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(600), Some(20), 30);
    let third =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(1200), Some(30), 40);
    seed_capacity_run(
        &store,
        &id,
        &iso(first - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    for at in [first, second, third] {
        seed_capacity_run(
            &store,
            &id,
            &iso(at + chrono::Duration::seconds(60)),
            ScheduleRunOutcome::Failed,
            Some("max_steps"),
        )
        .await;
    }

    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(capacity.no_effect_streak, 3, "{capacity:?}");
    assert!(capacity.advice.is_some(), "≥2 就该给建议");
}

/// `advice` 只在 `no_effect_streak >= 2` 时有值：一次没用 → `None`；之后一次
/// `worked` 把 streak 打回 0 → 仍然是 `None`。
#[tokio::test]
async fn capacity_advice_only_from_two_no_effects() {
    let (_dir, store) = temp_db();
    let id = seed_capacity_task(&store, "一次没用再一次跑通").await;
    let base = Utc::now() - chrono::Duration::minutes(40);
    let first = seed_capacity_change_at(&store, base, Some(12), 20);
    seed_capacity_run(
        &store,
        &id,
        &iso(first - chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    seed_capacity_run(
        &store,
        &id,
        &iso(first + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Failed,
        Some("max_steps"),
    )
    .await;
    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(capacity.no_effect_streak, 1);
    assert_eq!(capacity.advice, None, "streak == 1 → 不给建议");

    let second =
        seed_capacity_change_at(&store, base + chrono::Duration::seconds(600), Some(20), 30);
    seed_capacity_run(
        &store,
        &id,
        &iso(second + chrono::Duration::seconds(60)),
        ScheduleRunOutcome::Ok,
        Some("text"),
    )
    .await;
    let capacity = store
        .schedule_insights(30)
        .await
        .unwrap()
        .capacity
        .expect("有改动记录");
    assert_eq!(capacity.no_effect_streak, 0, "最新一次有效 → streak 归零");
    assert_eq!(capacity.advice, None, "streak < 2 → 不给建议");
}
