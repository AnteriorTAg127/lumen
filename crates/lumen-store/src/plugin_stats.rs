//! 插件运行时台账的按天留存（`plugin_stats_daily`，迁移 v11）。
//!
//! # 两份台账的分工
//!
//! - **内存台账**（`lumen_plugins::stats::StatsRegistry`）回答「**现在**这个进程里
//!   插件跑得怎么样」，精度是「本次运行」，重启清零；
//! - **按天表**（这里）回答「**过去几天**谁跑得多、谁老失败」，精度是「天」，
//!   重启后仍然在。宿主每 60 秒把内存里的增量 flush 进来一次
//!   （见 `crates/lumen-server/src/main.rs`），所以最多丢最后一分钟。
//!
//! # 写入语义
//!
//! - 同一 `(plugin_id, day)` 反复 upsert 是**累加**：`calls = calls + excluded.calls`；
//!   60 秒一次的 flush 每次只带增量，不能把同一天前几次的增量覆盖掉；
//! - `max_micros` 取大（`MAX(max_micros, excluded.max_micros)`）：一天里最慢的那次
//!   不会因为后面又来了一次快的就变小；
//! - `last_error` 用 `COALESCE(excluded.last_error, last_error)`：某次 flush 没有错误
//!   就保留这一天里更早记下的原文，不擦成 `NULL`；
//! - `updated_at` 总是取本次写入的时间（「这行最后一次被更新是什么时候」）。
//!
//! 时间统一走 [`chrono`]：`day` 是 `YYYY-MM-DD`（UTC），`updated_at` 是 RFC3339。
//! 不手拼日期字符串——跨月、闰年、时区都交给库算。

use chrono::{Duration, Utc};
use lumen_core::Result;
use rusqlite::{params, Row};
use serde::Serialize;

use crate::db::{db_err, Store};

/// 默认保留天数（宿主每 24 小时按这个值修剪一次）。
pub const PLUGIN_STATS_RETAIN_DAYS: i64 = 90;

/// 修剪时 `keep_days` 的上限：再多也没人看，还会把整张表留在库里。
pub const PLUGIN_STATS_KEEP_DAYS_MAX: i64 = 365;

/// 查询时 `days` 的上限：一天一行，365 行已经足够画趋势。
pub const PLUGIN_STATS_QUERY_DAYS_MAX: i64 = 365;

/// 一天（UTC）的插件台账。
///
/// 字段名与表列一一对应；`Serialize` 用 camelCase，API 层可以直接摊出去。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyStats {
    pub plugin_id: String,
    /// UTC 日期 `YYYY-MM-DD`。
    pub day: String,
    pub calls: i64,
    pub failures: i64,
    pub hook_runs: i64,
    pub hook_denials: i64,
    pub timeouts: i64,
    pub total_micros: i64,
    pub max_micros: i64,
    pub last_error: Option<String>,
    pub updated_at: String,
}

/// 今天（UTC）的 `YYYY-MM-DD`。
pub fn utc_today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

/// 往前 `days` 天的 UTC 日期（`0` 就是今天）。
pub fn utc_day_before(days: i64) -> String {
    let date = Utc::now().date_naive() - Duration::days(days.max(0));
    date.format("%Y-%m-%d").to_string()
}

/// 落库用的时间戳（RFC3339，UTC）。
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// `day` 为空时补今天：调用方漏传日期不应该写进一列空字符串。
fn normalize_day(day: &str) -> String {
    let day = day.trim();
    if day.is_empty() {
        utc_today()
    } else {
        day.to_string()
    }
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<DailyStats> {
    Ok(DailyStats {
        plugin_id: row.get("plugin_id")?,
        day: row.get("day")?,
        calls: row.get("calls")?,
        failures: row.get("failures")?,
        hook_runs: row.get("hook_runs")?,
        hook_denials: row.get("hook_denials")?,
        timeouts: row.get("timeouts")?,
        total_micros: row.get("total_micros")?,
        max_micros: row.get("max_micros")?,
        last_error: row.get("last_error")?,
        updated_at: row.get("updated_at")?,
    })
}

const UPSERT: &str = r#"
INSERT INTO plugin_stats_daily (
    plugin_id, day, calls, failures, hook_runs, hook_denials,
    timeouts, total_micros, max_micros, last_error, updated_at
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
ON CONFLICT(plugin_id, day) DO UPDATE SET
    calls        = calls + excluded.calls,
    failures     = failures + excluded.failures,
    hook_runs    = hook_runs + excluded.hook_runs,
    hook_denials = hook_denials + excluded.hook_denials,
    timeouts     = timeouts + excluded.timeouts,
    total_micros = total_micros + excluded.total_micros,
    max_micros   = MAX(max_micros, excluded.max_micros),
    last_error   = COALESCE(excluded.last_error, last_error),
    updated_at   = excluded.updated_at
"#;

const LIST: &str = r#"
SELECT plugin_id, day, calls, failures, hook_runs, hook_denials,
       timeouts, total_micros, max_micros, last_error, updated_at
FROM plugin_stats_daily
WHERE day >= ?1
  AND (?2 IS NULL OR plugin_id = ?2)
ORDER BY day ASC, plugin_id ASC
"#;

impl Store {
    /// 把一份增量累加进 `(plugin_id, day)` 那一行。
    ///
    /// `updated_at` 为空时用当前时间；`day` 为空时用今天（UTC）。
    /// 重放同一份增量会**重复计数**——调用方负责「只提交自己取走的增量」。
    pub async fn upsert_plugin_stats_daily(&self, row: &DailyStats) -> Result<()> {
        let row = row.clone();
        self.call(move |conn| {
            let day = normalize_day(&row.day);
            let updated_at = if row.updated_at.trim().is_empty() {
                now_rfc3339()
            } else {
                row.updated_at
            };
            conn.execute(
                UPSERT,
                params![
                    row.plugin_id,
                    day,
                    row.calls,
                    row.failures,
                    row.hook_runs,
                    row.hook_denials,
                    row.timeouts,
                    row.total_micros,
                    row.max_micros,
                    row.last_error,
                    updated_at,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 最近 `days` 天的按天台账，`day` 升序、同天按 `plugin_id` 升序。
    ///
    /// `plugin_id` 为空表示全部插件。`days` 夹在 `1..=365`：0 天没有意义，
    /// 传更大也只返回一年。
    pub async fn list_plugin_stats_daily(
        &self,
        days: i64,
        plugin_id: Option<&str>,
    ) -> Result<Vec<DailyStats>> {
        let days = days.clamp(1, PLUGIN_STATS_QUERY_DAYS_MAX);
        let plugin_id = plugin_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        // 含今天在内共 `days` 天。
        let cutoff = utc_day_before(days - 1);
        self.call(move |conn| {
            let mut stmt = conn.prepare(LIST).map_err(db_err)?;
            let rows = stmt
                .query_map(params![cutoff, plugin_id], from_row)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 删掉比「最近 `keep_days` 天」更早的台账，返回删掉的行数。
    ///
    /// `keep_days` 夹在 `1..=365`：至少留今天，最多留一年。
    pub async fn prune_plugin_stats_daily(&self, keep_days: i64) -> Result<u64> {
        let keep_days = keep_days.clamp(1, PLUGIN_STATS_KEEP_DAYS_MAX);
        let cutoff = utc_day_before(keep_days - 1);
        self.call(move |conn| {
            let removed = conn
                .execute(
                    "DELETE FROM plugin_stats_daily WHERE day < ?1",
                    params![cutoff],
                )
                .map_err(db_err)?;
            Ok(removed as u64)
        })
        .await
    }
}
