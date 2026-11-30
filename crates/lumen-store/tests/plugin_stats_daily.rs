//! 插件运行时台账按天留存（迁移 v11）的存储层集成测试。
//!
//! 覆盖：同一天多次 upsert 的**累加语义**、`max_micros` 取大、`last_error` 的保留
//! 与覆盖、按天 / 按插件过滤与排序、以及 `prune` 的保留窗口（含 `keep_days` 夹取）。

use std::path::PathBuf;

use lumen_core::new_id;
use lumen_store::plugin_stats::{utc_day_before, utc_today};
use lumen_store::{DailyStats, Store};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-plugin-stats-{}", new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("stats.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open() -> (TempDir, Store) {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    (dir, store)
}

/// 一行空台账：用例只改自己关心的字段。
fn row(plugin: &str, day: &str) -> DailyStats {
    DailyStats {
        plugin_id: plugin.to_string(),
        day: day.to_string(),
        calls: 0,
        failures: 0,
        hook_runs: 0,
        hook_denials: 0,
        timeouts: 0,
        total_micros: 0,
        max_micros: 0,
        last_error: None,
        updated_at: "2026-11-30T00:00:00+00:00".to_string(),
    }
}

#[tokio::test]
async fn upsert_accumulates_within_the_same_day() {
    let (_dir, store) = open();
    let day = utc_today();

    let mut first = row("hello", &day);
    first.calls = 2;
    first.failures = 1;
    first.hook_runs = 3;
    first.hook_denials = 1;
    first.timeouts = 1;
    first.total_micros = 1_000;
    first.max_micros = 600;
    first.last_error = Some("插件 `hello` 炸了".to_string());
    store.upsert_plugin_stats_daily(&first).await.unwrap();

    let mut second = row("hello", &day);
    second.calls = 1;
    second.hook_runs = 1;
    second.total_micros = 500;
    second.max_micros = 300;
    second.updated_at = "2026-11-30T00:01:00+00:00".to_string();
    store.upsert_plugin_stats_daily(&second).await.unwrap();

    let rows = store
        .list_plugin_stats_daily(1, Some("hello"))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "同一天只该有一行");
    let merged = &rows[0];
    assert_eq!(merged.calls, 3, "calls 是累加，不是覆盖");
    assert_eq!(merged.failures, 1);
    assert_eq!(merged.hook_runs, 4);
    assert_eq!(merged.hook_denials, 1);
    assert_eq!(merged.timeouts, 1);
    assert_eq!(merged.total_micros, 1_500);
    assert_eq!(merged.max_micros, 600, "600 比 300 大，取大");
    assert_eq!(
        merged.last_error.as_deref(),
        Some("插件 `hello` 炸了"),
        "第二次没带错误，不能把第一次的错误擦掉"
    );
    assert_eq!(
        merged.updated_at, "2026-11-30T00:01:00+00:00",
        "updated_at 取本次写入"
    );
}

#[tokio::test]
async fn max_micros_keeps_the_slowest_and_last_error_can_be_replaced() {
    let (_dir, store) = open();
    let day = utc_today();

    let mut slow = row("hello", &day);
    slow.calls = 1;
    slow.total_micros = 5_000_000;
    slow.max_micros = 5_000_000;
    slow.last_error = Some("第一次失败".to_string());
    store.upsert_plugin_stats_daily(&slow).await.unwrap();

    // 后面几次都比 5s 快：max 不能被拉低。
    let mut fast = row("hello", &day);
    fast.calls = 2;
    fast.total_micros = 30;
    fast.max_micros = 20;
    fast.last_error = Some("第二次失败".to_string());
    store.upsert_plugin_stats_daily(&fast).await.unwrap();

    let rows = store
        .list_plugin_stats_daily(1, Some("hello"))
        .await
        .unwrap();
    assert_eq!(rows[0].max_micros, 5_000_000, "max_micros 只增不减");
    assert_eq!(rows[0].total_micros, 5_000_030);
    assert_eq!(
        rows[0].last_error.as_deref(),
        Some("第二次失败"),
        "有新错误时覆盖成新的"
    );

    // 再过一次不带错误的 flush：保留上一次的错误原文。
    let mut quiet = row("hello", &day);
    quiet.calls = 1;
    quiet.total_micros = 10;
    store.upsert_plugin_stats_daily(&quiet).await.unwrap();
    let rows = store
        .list_plugin_stats_daily(1, Some("hello"))
        .await
        .unwrap();
    assert_eq!(rows[0].last_error.as_deref(), Some("第二次失败"));
    assert_eq!(rows[0].calls, 4);
}

#[tokio::test]
async fn list_orders_by_day_then_plugin_and_filters() {
    let (_dir, store) = open();
    let yesterday = utc_day_before(1);
    let today = utc_today();

    for (plugin, day, calls) in [
        ("hello", yesterday.as_str(), 1_i64),
        ("other", yesterday.as_str(), 2),
        ("hello", today.as_str(), 3),
    ] {
        let mut entry = row(plugin, day);
        entry.calls = calls;
        store.upsert_plugin_stats_daily(&entry).await.unwrap();
    }

    let all = store.list_plugin_stats_daily(2, None).await.unwrap();
    let order: Vec<(String, String)> = all
        .iter()
        .map(|row| (row.day.clone(), row.plugin_id.clone()))
        .collect();
    assert_eq!(
        order,
        vec![
            (yesterday.clone(), "hello".to_string()),
            (yesterday.clone(), "other".to_string()),
            (today.clone(), "hello".to_string()),
        ],
        "按 day 升序、同天按 plugin_id 升序"
    );

    let only_today = store.list_plugin_stats_daily(1, None).await.unwrap();
    assert_eq!(only_today.len(), 1, "days=1 只看今天");
    assert_eq!(only_today[0].day, today);
    assert_eq!(only_today[0].calls, 3);

    let only_hello = store
        .list_plugin_stats_daily(2, Some(" hello "))
        .await
        .unwrap();
    assert_eq!(only_hello.len(), 2, "插件 id 两边的空格要去掉");
    assert!(only_hello.iter().all(|row| row.plugin_id == "hello"));

    let empty = store
        .list_plugin_stats_daily(2, Some("nope"))
        .await
        .unwrap();
    assert!(empty.is_empty(), "没跑过的插件没有行");
}

#[tokio::test]
async fn list_clamps_the_day_window() {
    let (_dir, store) = open();
    let today = utc_today();
    let mut entry = row("hello", &today);
    entry.calls = 7;
    store.upsert_plugin_stats_daily(&entry).await.unwrap();

    let zero = store.list_plugin_stats_daily(0, None).await.unwrap();
    assert_eq!(zero.len(), 1, "days=0 夹到 1，不是空结果");
    assert_eq!(zero[0].calls, 7);

    let huge = store.list_plugin_stats_daily(999, None).await.unwrap();
    assert_eq!(huge.len(), 1, "days 超上限也照常返回，不报错");

    let negative = store
        .list_plugin_stats_daily(-5, Some("hello"))
        .await
        .unwrap();
    assert_eq!(negative.len(), 1, "负数同样夹到 1");
}

#[tokio::test]
async fn prune_keeps_only_the_recent_window() {
    let (_dir, store) = open();
    let today = utc_today();
    for (day, calls) in [
        (utc_day_before(200), 1_i64),
        (utc_day_before(10), 2),
        (utc_day_before(2), 3),
        (today.clone(), 4),
    ] {
        let mut entry = row("hello", &day);
        entry.calls = calls;
        store.upsert_plugin_stats_daily(&entry).await.unwrap();
    }

    // 留最近 5 天：200 天前与 10 天前各删一行。
    let removed = store.prune_plugin_stats_daily(5).await.unwrap();
    assert_eq!(removed, 2);

    let left = store.list_plugin_stats_daily(365, None).await.unwrap();
    let days: Vec<String> = left.iter().map(|row| row.day.clone()).collect();
    assert_eq!(
        days,
        vec![utc_day_before(2), today],
        "窗口内的行要留着，且顺序不变"
    );

    // 0 天夹到 1：只留今天。
    let removed = store.prune_plugin_stats_daily(0).await.unwrap();
    assert_eq!(removed, 1);
    let left = store.list_plugin_stats_daily(365, None).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].day, utc_today());

    // 已经干净了：再修剪不会报错，也不删东西。
    assert_eq!(store.prune_plugin_stats_daily(365).await.unwrap(), 0);
}

#[tokio::test]
async fn empty_day_and_timestamp_fall_back_to_now() {
    let (_dir, store) = open();
    let mut entry = row("hello", "");
    entry.calls = 1;
    entry.updated_at = String::new();
    store.upsert_plugin_stats_daily(&entry).await.unwrap();

    let rows = store.list_plugin_stats_daily(1, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].day, utc_today(), "空 day 补今天");
    assert!(
        rows[0].updated_at.contains('T'),
        "空 updated_at 补 RFC3339：{}",
        rows[0].updated_at
    );
}
