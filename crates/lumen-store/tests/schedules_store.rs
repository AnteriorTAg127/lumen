//! 会话定时任务存储层测试：时间表语义、到期挑选与四类校验。
//!
//! 时间断言一律走「落在 [now+every-2, now+every+2] 秒」，不比字符串：RFC3339
//! 的字典序虽然等于时间序，但测试要比的是**语义**（差了多久），不是格式。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use lumen_core::models::Session;
use lumen_core::time;
use lumen_core::Error;
use lumen_store::{NewSessionSchedule, SessionSchedulePatch, Store};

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
