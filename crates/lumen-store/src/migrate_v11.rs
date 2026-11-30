//! 迁移 v11：插件运行时台账的**按天留存**表。
//!
//! 0.46.0 之前，`crates/lumen-plugins/src/stats.rs` 的台账只活在进程内存里：
//! `PluginHost` 一重启，`calls / failures / timeouts` 全归零，于是「昨天谁崩了多少次」
//! 在界面上根本看不回来。这里加一张 `plugin_stats_daily`，把宿主数出来的增量
//! **按 (插件, UTC 日期) 累加**落库，进程重启后仍然能画出趋势。
//!
//! 三条约定（详见 `docs/features/plugin-management.md` 的「四之十三」）：
//!
//! - 只存聚合，不存事件：一行就是「某插件某天跑了多少」，不保留每次调用的明细；
//! - 累加而不是覆盖：同一 (plugin_id, day) 反复 upsert 时计数相加，
//!   `max_micros` 取大，这样 60 秒一次的增量 flush 不会把前几次的增量冲掉；
//! - `last_error` 可空且保留：某天没出错就是 `NULL`，写入时用
//!   `COALESCE(excluded.last_error, last_error)`，别把已有的错误原文擦成空。
//!
//! 表上不建外键：插件被卸载后，它那几天的台账仍然是「那段时间它跑得怎么样」的证据。
//! `day` 是 `TEXT('YYYY-MM-DD')` 而不是 SQLite 的 `date`：字符串字典序就是时间序，
//! 区间查询和排序都不用转换函数。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS plugin_stats_daily (
    plugin_id    TEXT NOT NULL,
    day          TEXT NOT NULL,
    calls        INTEGER NOT NULL DEFAULT 0,
    failures     INTEGER NOT NULL DEFAULT 0,
    hook_runs    INTEGER NOT NULL DEFAULT 0,
    hook_denials INTEGER NOT NULL DEFAULT 0,
    timeouts     INTEGER NOT NULL DEFAULT 0,
    total_micros INTEGER NOT NULL DEFAULT 0,
    max_micros   INTEGER NOT NULL DEFAULT 0,
    last_error   TEXT,
    updated_at   TEXT NOT NULL,
    PRIMARY KEY (plugin_id, day)
);

CREATE INDEX IF NOT EXISTS idx_plugin_stats_daily_day
    ON plugin_stats_daily (day);
"#;
