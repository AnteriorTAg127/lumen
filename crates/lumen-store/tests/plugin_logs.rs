//! 插件日志存储层（迁移 v10）的集成测试。
//!
//! 覆盖：写入/读取顺序、`limit` 夹取、每插件 2000 条上限的写入期裁剪、
//! 清空只影响自己、以及 `prune` / `counts` 的语义。

use std::path::PathBuf;

use lumen_core::models::Session;
use lumen_core::{new_id, Error};
use lumen_store::{PluginLogEntry, Store, PLUGIN_LOG_PAGE_MAX, PLUGIN_LOG_RETAIN};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-plugin-logs-{}", new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("logs.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn store() -> (TempDir, Store) {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    (dir, store)
}

/// 批量直插：绕开 `insert_plugin_log` 的逐条事务，用来快速造出「已经很多条」的
/// 现场，再由一次真实写入触发裁剪。`at` 按 `seq` 递增，便于断言裁剪掉的是最旧的。
async fn seed(store: &Store, plugin_id: &str, count: usize) {
    let plugin_id = plugin_id.to_string();
    store
        .call(move |conn| {
            conn.execute_batch("BEGIN").map_err(db_err)?;
            for index in 0..count {
                conn.execute(
                    "INSERT INTO plugin_logs (id, plugin_id, level, message, at, session_id)
                     VALUES (?1, ?2, 'info', ?3, ?4, NULL)",
                    rusqlite::params![
                        format!("seed-{plugin_id}-{index:04}"),
                        plugin_id,
                        format!("第 {index} 条"),
                        format!("2026-11-30T00:00:{:02}.000Z", index % 60),
                    ],
                )
                .map_err(db_err)?;
            }
            conn.execute_batch("COMMIT").map_err(db_err)?;
            Ok(())
        })
        .await
        .unwrap();
}

fn db_err(err: rusqlite::Error) -> Error {
    Error::internal(err.to_string())
}

#[tokio::test]
async fn insert_and_list_newest_first() {
    let (_dir, store) = store();

    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "启动完成")
                .at("2026-11-30T08:00:00.000Z")
                .session("sess_1"),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "WARN", "kv 写入被拒").at("2026-11-30T08:01:02.123Z"),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "error", "请求超时").at("2026-11-30T08:02:00.000Z"),
        )
        .await
        .unwrap();
    // 另一个插件的日志不该混进来。
    store
        .insert_plugin_log(PluginLogEntry::new("other", "info", "别家的日志"))
        .await
        .unwrap();

    let rows = store.list_plugin_logs("demo", 10, None).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .map(|row| row.message.as_str())
            .collect::<Vec<_>>(),
        vec!["请求超时", "kv 写入被拒", "启动完成"],
        "新的在前：ORDER BY at DESC"
    );
    assert_eq!(rows[1].level, "warn", "等级写入时归一");
    assert_eq!(rows[2].session_id.as_deref(), Some("sess_1"));
    assert!(rows.iter().all(|row| row.plugin_id == "demo"));
    assert_eq!(store.count_plugin_logs("demo", None).await.unwrap(), 3);
    assert_eq!(store.count_plugin_logs("other", None).await.unwrap(), 1);
    assert_eq!(store.count_plugin_logs("missing", None).await.unwrap(), 0);
}

#[tokio::test]
async fn list_clamps_limit() {
    let (_dir, store) = store();
    for index in 0..5 {
        store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "info", format!("第 {index} 条"))
                    .at(format!("2026-11-30T08:0{index}:00.000Z")),
            )
            .await
            .unwrap();
    }

    assert_eq!(
        store.list_plugin_logs("demo", 2, None).await.unwrap().len(),
        2
    );
    // 0 与负数都夹到 1。
    assert_eq!(
        store.list_plugin_logs("demo", 0, None).await.unwrap().len(),
        1
    );
    assert_eq!(
        store
            .list_plugin_logs("demo", -9, None)
            .await
            .unwrap()
            .len(),
        1
    );

    // 超过 500 就夹到 500：这里的样本只有 505 条，够证明上限生效。
    seed(&store, "bulk", (PLUGIN_LOG_PAGE_MAX + 5) as usize).await;
    let rows = store.list_plugin_logs("bulk", 10_000, None).await.unwrap();
    assert_eq!(rows.len() as i64, PLUGIN_LOG_PAGE_MAX);
}

#[tokio::test]
async fn write_prunes_to_retain_per_plugin() {
    let (_dir, store) = store();
    // 已经攒了 2005 条（比上限多 5 条），再写一条真实日志触发裁剪。
    seed(&store, "demo", (PLUGIN_LOG_RETAIN + 5) as usize).await;
    seed(&store, "other", 3).await;
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "最新一条").at("2026-11-30T09:00:00.000Z"),
        )
        .await
        .unwrap();

    assert_eq!(
        store.count_plugin_logs("demo", None).await.unwrap(),
        PLUGIN_LOG_RETAIN,
        "写入后同事务裁到 2000 条"
    );
    assert_eq!(
        store.count_plugin_logs("other", None).await.unwrap(),
        3,
        "裁剪只针对写入的那个插件"
    );
    let rows = store
        .list_plugin_logs("demo", PLUGIN_LOG_PAGE_MAX, None)
        .await
        .unwrap();
    assert_eq!(rows[0].message, "最新一条", "新写的排最前");
    assert!(
        rows.iter().all(|row| row.message != "第 0 条"),
        "最先写的 6 条中最早的已被裁掉"
    );
}

#[tokio::test]
async fn clear_only_touches_its_own_plugin() {
    let (_dir, store) = store();
    for (plugin, count) in [("demo", 3), ("other", 2)] {
        for index in 0..count {
            store
                .insert_plugin_log(PluginLogEntry::new(
                    plugin,
                    "info",
                    format!("{plugin}-{index}"),
                ))
                .await
                .unwrap();
        }
    }

    assert_eq!(store.clear_plugin_logs("demo").await.unwrap(), 3);
    assert!(store
        .list_plugin_logs("demo", 10, None)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .list_plugin_logs("other", 10, None)
            .await
            .unwrap()
            .len(),
        2
    );
    // 再清一次是 0，不报错。
    assert_eq!(store.clear_plugin_logs("demo").await.unwrap(), 0);
}

#[tokio::test]
async fn filters_logs_and_counts_by_session() {
    let (_dir, store) = store();
    for (index, session) in [(0, "s_alpha"), (1, "s_alpha"), (2, "s_beta"), (3, "")] {
        let mut entry = PluginLogEntry::new("demo", "info", format!("第 {index} 条"))
            .at(format!("2026-11-30T08:0{index}:00.000Z"));
        if !session.is_empty() {
            entry = entry.session(session);
        }
        store.insert_plugin_log(entry).await.unwrap();
    }
    // 另一个插件同一会话的日志不该混进来。
    store
        .insert_plugin_log(PluginLogEntry::new("other", "warn", "别家").session("s_alpha"))
        .await
        .unwrap();

    let alpha = store
        .list_plugin_logs_by_session("demo", Some("s_alpha"), 10, None)
        .await
        .unwrap();
    assert_eq!(alpha.len(), 2);
    assert!(alpha
        .iter()
        .all(|row| row.session_id.as_deref() == Some("s_alpha")));
    assert_eq!(
        alpha
            .iter()
            .map(|row| row.message.as_str())
            .collect::<Vec<_>>(),
        vec!["第 1 条", "第 0 条"],
        "新的在前"
    );
    assert_eq!(
        store
            .count_plugin_logs_by_session("demo", Some("s_alpha"), None)
            .await
            .unwrap(),
        2
    );
    // 空白等同于不筛：两条会话日志 + 一条 NULL 日志都在。
    assert_eq!(
        store
            .list_plugin_logs_by_session("demo", Some("  "), 10, None)
            .await
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        store
            .count_plugin_logs_by_session("demo", Some(""), None)
            .await
            .unwrap(),
        4
    );
    // 不存在的会话是 0，不是全量。
    assert_eq!(
        store
            .count_plugin_logs_by_session("demo", Some("s_missing"), None)
            .await
            .unwrap(),
        0
    );

    let counts = store
        .plugin_log_counts_by_session(Some("s_alpha"), None)
        .await
        .unwrap();
    assert_eq!(counts.get("demo").copied(), Some(2));
    assert_eq!(counts.get("other").copied(), Some(1));
    assert!(store
        .plugin_log_counts_by_session(Some("s_missing"), None)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn summarizes_sessions_with_title_join_and_fallback() {
    let (_dir, store) = store();
    let mut titled = Session::new("探索 Lumen");
    titled.id = "s_titled_1234567890".to_string();
    store.create_session(titled.clone()).await.unwrap();

    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "带标题的会话")
                .at("2026-11-30T08:00:00.000Z")
                .session(titled.id.clone()),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "warn", "同一个会话第二条")
                .at("2026-11-30T08:05:00.000Z")
                .session(titled.id.clone()),
        )
        .await
        .unwrap();
    // 会话已删除（或从未存在于 sessions 表）：标题回落 id 前 12 位。
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "error", "孤儿会话")
                .at("2026-11-30T08:09:00.000Z")
                .session("s_orphan_1234567890"),
        )
        .await
        .unwrap();
    // 加载期日志没有会话，不进汇总。
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "加载期").at("2026-11-30T08:10:00.000Z"),
        )
        .await
        .unwrap();
    // 别的插件的会话不出现。
    store
        .insert_plugin_log(
            PluginLogEntry::new("other", "info", "别家").session("s_other_1234567890"),
        )
        .await
        .unwrap();

    let view = store.plugin_log_sessions("demo", 20, None).await.unwrap();
    let sessions = &view.sessions;
    assert_eq!(
        sessions.len(),
        2,
        "只算该插件、且 session_id 非空: {sessions:?}"
    );
    // 最近一条日志（孤儿会话 08:09）排在前面。
    assert_eq!(sessions[0].session_id, "s_orphan_1234567890");
    assert_eq!(
        sessions[0].title, "s_orphan_123",
        "无标题会话回落 id 前 12 位"
    );
    assert_eq!(sessions[0].total, 1);
    assert_eq!(sessions[1].session_id, titled.id);
    assert_eq!(sessions[1].title, "探索 Lumen", "标题来自 sessions 表");
    assert_eq!(sessions[1].total, 2);
    assert!(sessions.iter().all(|session| !session.title.is_empty()));
    assert_eq!(
        (view.orphan.total, view.orphan.warn, view.orphan.error),
        (1, 0, 0),
        "加载期日志不进 sessions，单独进 orphan"
    );
}

#[tokio::test]
async fn summarizes_session_totals_and_recency() {
    let (_dir, store) = store();
    let mut alpha = Session::new("甲会话");
    alpha.id = "s_alpha_1234567890".to_string();
    store.create_session(alpha.clone()).await.unwrap();
    let mut beta = Session::new("乙会话");
    beta.id = "s_beta_1234567890".to_string();
    store.create_session(beta.clone()).await.unwrap();

    // 甲：4 条，最近 08:40；乙：1 条，08:30。甲更新，所以排前面。
    for (level, message, at) in [
        ("info", "甲一开始", "2026-11-30T08:00:00.000Z"),
        ("warn", "甲警告", "2026-11-30T08:10:00.000Z"),
        ("error", "甲错误", "2026-11-30T08:20:00.000Z"),
        ("info", "甲收尾", "2026-11-30T08:40:00.000Z"),
    ] {
        store
            .insert_plugin_log(
                PluginLogEntry::new("demo", level, message)
                    .at(at)
                    .session(alpha.id.clone()),
            )
            .await
            .unwrap();
    }
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "乙的唯一一条")
                .at("2026-11-30T08:30:00.000Z")
                .session(beta.id.clone()),
        )
        .await
        .unwrap();
    // 别的插件的同一个会话不算进 demo 的汇总。
    store
        .insert_plugin_log(
            PluginLogEntry::new("other", "error", "别家")
                .at("2026-11-30T08:50:00.000Z")
                .session(alpha.id.clone()),
        )
        .await
        .unwrap();

    let rows = store
        .plugin_log_sessions("demo", 20, None)
        .await
        .unwrap()
        .sessions;
    assert_eq!(rows.len(), 2, "只算 demo 的两个会话: {rows:?}");
    assert_eq!(rows[0].session_id, alpha.id);
    assert_eq!(rows[0].title, "甲会话", "标题来自 sessions 表");
    assert_eq!(
        (rows[0].total, rows[0].warn, rows[0].error),
        (4, 1, 1),
        "总数与 warn/error 分别计数"
    );
    assert_eq!(rows[0].first_at, "2026-11-30T08:00:00.000Z");
    assert_eq!(rows[0].last_at, "2026-11-30T08:40:00.000Z");
    assert_eq!(rows[1].session_id, beta.id);
    assert_eq!((rows[1].total, rows[1].warn, rows[1].error), (1, 0, 0));

    // limit 生效，且优先保留最近的会话。
    let rows = store
        .plugin_log_sessions("demo", 1, None)
        .await
        .unwrap()
        .sessions;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, alpha.id);

    // plugin_id 过滤独立生效。
    let other = store
        .plugin_log_sessions("other", 20, None)
        .await
        .unwrap()
        .sessions;
    assert_eq!(other.len(), 1);
    assert_eq!((other[0].total, other[0].warn, other[0].error), (1, 0, 1));
}

#[tokio::test]
async fn summarizes_null_sessions_into_separate_orphan() {
    let (_dir, store) = store();
    let mut titled = Session::new("有归属的回合");
    titled.id = "s_titled_1234567890".to_string();
    store.create_session(titled.clone()).await.unwrap();

    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "info", "带回合")
                .at("2026-11-30T08:00:00.000Z")
                .session(titled.id.clone()),
        )
        .await
        .unwrap();
    // 加载期钩子没有回合：None 与空串都归到同一组「未归属回合」。
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "warn", "加载期警告").at("2026-11-30T08:10:00.000Z"),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "error", "加载期错误").at("2026-11-30T08:20:00.000Z"),
        )
        .await
        .unwrap();
    store
        .insert_plugin_log(
            PluginLogEntry::new("demo", "debug", "空串回合")
                .at("2026-11-30T08:30:00.000Z")
                .session(""),
        )
        .await
        .unwrap();
    // 别的插件的未归属日志不算进 demo。
    store
        .insert_plugin_log(
            PluginLogEntry::new("other", "error", "别家").at("2026-11-30T08:40:00.000Z"),
        )
        .await
        .unwrap();

    let view = store.plugin_log_sessions("demo", 20, None).await.unwrap();
    assert_eq!(
        view.sessions.len(),
        1,
        "未归属回合不进 sessions: {:?}",
        view.sessions
    );
    assert_eq!(view.sessions[0].session_id, titled.id);
    assert_eq!(
        (view.orphan.total, view.orphan.warn, view.orphan.error),
        (3, 1, 1),
        "NULL 与空串合成一组，计数是全量"
    );
}

#[tokio::test]
async fn prune_and_counts_per_plugin() {
    let (_dir, store) = store();
    for index in 0..4 {
        store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "info", format!("demo-{index}"))
                    .at(format!("2026-11-30T08:0{index}:00.000Z")),
            )
            .await
            .unwrap();
    }
    for index in 0..2 {
        store
            .insert_plugin_log(
                PluginLogEntry::new("other", "warn", format!("other-{index}"))
                    .at(format!("2026-11-30T08:0{index}:00.000Z")),
            )
            .await
            .unwrap();
    }

    let counts = store.plugin_log_counts(None).await.unwrap();
    assert_eq!(counts.get("demo").copied(), Some(4));
    assert_eq!(counts.get("other").copied(), Some(2));
    assert_eq!(counts.len(), 2);

    // 每个插件各留 1 条：删掉 3 + 1 = 4 条。
    assert_eq!(store.prune_plugin_logs(1).await.unwrap(), 4);
    let demo = store.list_plugin_logs("demo", 10, None).await.unwrap();
    assert_eq!(demo.len(), 1);
    assert_eq!(demo[0].message, "demo-3");
    assert_eq!(
        store
            .list_plugin_logs("other", 10, None)
            .await
            .unwrap()
            .len(),
        1
    );

    // keep <= 0 等于全清。
    assert_eq!(store.prune_plugin_logs(-5).await.unwrap(), 2);
    assert!(store.plugin_log_counts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn orphan_is_not_truncated_by_session_limit() {
    let (_dir, store) = store();
    // 25 个会话，最近的在最后；limit=20 只能留下最新的 20 个会话。
    for index in 0..25 {
        store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "info", format!("会话 {index}"))
                    .at(format!("2026-11-30T08:{index:02}:00.000Z"))
                    .session(format!("s_{index:02}")),
            )
            .await
            .unwrap();
    }
    // 3 条未归属日志（加载期钩子，没有 session_id），时间比所有会话都新。
    for (level, message, at) in [
        ("info", "加载期 info", "2026-11-30T09:00:00.000Z"),
        ("warn", "加载期 warn", "2026-11-30T09:01:00.000Z"),
        ("error", "加载期 error", "2026-11-30T09:02:00.000Z"),
    ] {
        store
            .insert_plugin_log(PluginLogEntry::new("demo", level, message).at(at))
            .await
            .unwrap();
    }

    let view = store.plugin_log_sessions("demo", 20, None).await.unwrap();
    assert_eq!(view.sessions.len(), 20, "sessions 最多 limit 条");
    assert_eq!(
        view.sessions[0].session_id, "s_24",
        "按最近一条日志倒序，新的在前"
    );
    assert_eq!(view.sessions[19].session_id, "s_05");
    assert_eq!(
        (view.orphan.total, view.orphan.warn, view.orphan.error),
        (3, 1, 1),
        "orphan 是全量，不参与 sessions 的 LIMIT，也不会被截掉"
    );

    // limit 再小，orphan 依然完整；它不占 sessions 的名额。
    let view = store.plugin_log_sessions("demo", 1, None).await.unwrap();
    assert_eq!(view.sessions.len(), 1);
    assert_eq!(view.sessions[0].session_id, "s_24");
    assert_eq!(view.orphan.total, 3);
}

#[tokio::test]
async fn since_filters_logs_and_counts() {
    let (_dir, store) = store();
    for (level, message, at) in [
        ("info", "最早", "2026-11-30T08:00:00.000Z"),
        ("warn", "中间", "2026-11-30T08:10:00.000Z"),
        ("error", "最新", "2026-11-30T08:20:00.000Z"),
    ] {
        store
            .insert_plugin_log(PluginLogEntry::new("demo", level, message).at(at))
            .await
            .unwrap();
    }
    // 别的插件在窗口内，但不该出现在 demo 的结果里。
    store
        .insert_plugin_log(
            PluginLogEntry::new("other", "warn", "别家").at("2026-11-30T08:20:00.000Z"),
        )
        .await
        .unwrap();

    let since = Some("2026-11-30T08:10:00.000Z");
    let rows = store.list_plugin_logs("demo", 10, since).await.unwrap();
    assert_eq!(rows.len(), 2, "08:10 与 08:20 两条: {rows:?}");
    assert_eq!(
        rows.iter()
            .map(|row| row.message.as_str())
            .collect::<Vec<_>>(),
        vec!["最新", "中间"],
        "新的在前"
    );
    assert_eq!(store.count_plugin_logs("demo", since).await.unwrap(), 2);
    assert_eq!(
        store.count_plugin_logs("demo", Some("  ")).await.unwrap(),
        3,
        "空白 since 等同于不筛"
    );
    // 带时区偏移的等价写法归一后一样生效。
    assert_eq!(
        store
            .count_plugin_logs("demo", Some("2026-11-30T16:10:00+08:00"))
            .await
            .unwrap(),
        2
    );
    // 非法 since 在存储层当作不筛；400 由 API/CLI 那一层负责。
    assert_eq!(
        store
            .count_plugin_logs("demo", Some("yesterday"))
            .await
            .unwrap(),
        3
    );

    let counts = store
        .plugin_log_counts(Some("2026-11-30T08:15:00.000Z"))
        .await
        .unwrap();
    assert_eq!(counts.get("demo").copied(), Some(1), "只剩 08:20 一条");
    assert_eq!(counts.get("other").copied(), Some(1), "别的插件单独计数");
}

#[tokio::test]
async fn session_summaries_respect_since() {
    let (_dir, store) = store();
    // alpha：08:00 + 08:20；beta：08:05；orphan：08:10 + 08:30。
    for (session, level, at) in [
        (Some("s_alpha"), "info", "2026-11-30T08:00:00.000Z"),
        (Some("s_alpha"), "error", "2026-11-30T08:20:00.000Z"),
        (Some("s_beta"), "warn", "2026-11-30T08:05:00.000Z"),
        (None, "info", "2026-11-30T08:10:00.000Z"),
        (None, "warn", "2026-11-30T08:30:00.000Z"),
    ] {
        let mut entry = PluginLogEntry::new("demo", level, "测试").at(at);
        if let Some(session) = session {
            entry = entry.session(session);
        }
        store.insert_plugin_log(entry).await.unwrap();
    }

    let view = store.plugin_log_sessions("demo", 20, None).await.unwrap();
    assert_eq!(view.sessions.len(), 2);
    assert_eq!((view.orphan.total, view.orphan.warn), (2, 1));

    // 08:15 之后：alpha 只剩 08:20 一条，beta 整个消失，orphan 只剩 08:30。
    let view = store
        .plugin_log_sessions("demo", 20, Some("2026-11-30T08:15:00.000Z"))
        .await
        .unwrap();
    assert_eq!(
        view.sessions.len(),
        1,
        "beta 不在窗口内: {:?}",
        view.sessions
    );
    assert_eq!(view.sessions[0].session_id, "s_alpha");
    assert_eq!((view.sessions[0].total, view.sessions[0].error), (1, 1));
    assert_eq!(view.sessions[0].first_at, "2026-11-30T08:20:00.000Z");
    assert_eq!((view.orphan.total, view.orphan.warn), (1, 1));

    // 08:25 之后：没有任何会话，但 orphan 仍单独返回。
    let view = store
        .plugin_log_sessions("demo", 20, Some("2026-11-30T08:25:00.000Z"))
        .await
        .unwrap();
    assert!(view.sessions.is_empty());
    assert_eq!((view.orphan.total, view.orphan.warn), (1, 1));
}
