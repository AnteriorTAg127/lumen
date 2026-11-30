//! 插件日志存储层（迁移 v10）的集成测试。
//!
//! 覆盖：写入/读取顺序、`limit` 夹取、每插件 2000 条上限的写入期裁剪、
//! 清空只影响自己、以及 `prune` / `counts` 的语义。

use std::path::PathBuf;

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

    let rows = store.list_plugin_logs("demo", 10).await.unwrap();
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
    assert_eq!(store.count_plugin_logs("demo").await.unwrap(), 3);
    assert_eq!(store.count_plugin_logs("other").await.unwrap(), 1);
    assert_eq!(store.count_plugin_logs("missing").await.unwrap(), 0);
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

    assert_eq!(store.list_plugin_logs("demo", 2).await.unwrap().len(), 2);
    // 0 与负数都夹到 1。
    assert_eq!(store.list_plugin_logs("demo", 0).await.unwrap().len(), 1);
    assert_eq!(store.list_plugin_logs("demo", -9).await.unwrap().len(), 1);

    // 超过 500 就夹到 500：这里的样本只有 505 条，够证明上限生效。
    seed(&store, "bulk", (PLUGIN_LOG_PAGE_MAX + 5) as usize).await;
    let rows = store.list_plugin_logs("bulk", 10_000).await.unwrap();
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
        store.count_plugin_logs("demo").await.unwrap(),
        PLUGIN_LOG_RETAIN,
        "写入后同事务裁到 2000 条"
    );
    assert_eq!(
        store.count_plugin_logs("other").await.unwrap(),
        3,
        "裁剪只针对写入的那个插件"
    );
    let rows = store
        .list_plugin_logs("demo", PLUGIN_LOG_PAGE_MAX)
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
    assert!(store.list_plugin_logs("demo", 10).await.unwrap().is_empty());
    assert_eq!(store.list_plugin_logs("other", 10).await.unwrap().len(), 2);
    // 再清一次是 0，不报错。
    assert_eq!(store.clear_plugin_logs("demo").await.unwrap(), 0);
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

    let counts = store.plugin_log_counts().await.unwrap();
    assert_eq!(counts.get("demo").copied(), Some(4));
    assert_eq!(counts.get("other").copied(), Some(2));
    assert_eq!(counts.len(), 2);

    // 每个插件各留 1 条：删掉 3 + 1 = 4 条。
    assert_eq!(store.prune_plugin_logs(1).await.unwrap(), 4);
    let demo = store.list_plugin_logs("demo", 10).await.unwrap();
    assert_eq!(demo.len(), 1);
    assert_eq!(demo[0].message, "demo-3");
    assert_eq!(store.list_plugin_logs("other", 10).await.unwrap().len(), 1);

    // keep <= 0 等于全清。
    assert_eq!(store.prune_plugin_logs(-5).await.unwrap(), 2);
    assert!(store.plugin_log_counts().await.unwrap().is_empty());
}
