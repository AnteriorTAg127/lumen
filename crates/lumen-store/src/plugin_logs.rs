//! 插件日志（`plugin_logs`）。
//!
//! 语义见 `docs/features/plugin-logs.md`：插件通过 `host_call("log", {level, message})`
//! 输出的内容，除了照旧写 `tracing`，还会落进这张表，于是页面、CLI、HTTP 都能
//! 回头查「这个插件刚才说了什么」。
//!
//! 四条约定：
//!
//! - **等级归一**：只认 `debug` / `info` / `warn` / `error`，其它一律按 `info`
//!   （[`normalize_level`]）；插件写 `warning`、`WARN` 或干脆不写都能用；
//! - **每条都裁剪**：写入在同一个事务里把该插件裁到 [`PLUGIN_LOG_RETAIN`] 条，
//!   表长只跟插件数量有关，不跟运行时长有关；
//! - **写失败不影响插件**：本模块只返回 `Result`，调用方（宿主 `abi::dispatch`）
//!   自己 `tracing::warn!` 兜错——日志写不进去，插件调用照样成功；
//! - **删除是显式的**：除了保留策略裁剪，只有 [`Store::clear_plugin_logs`] 能删。

use std::collections::BTreeMap;

use lumen_core::{time, Result};
use rusqlite::{params, Row};
use serde::Serialize;

use crate::db::{db_err, Store};

/// 每个插件最多保留的条数。调大只会让 `GET /api/plugins/{id}/logs` 的首屏更慢，
/// 调小会更快丢掉「昨晚那次失败」的上下文，2000 条对本地单机够用。
pub const PLUGIN_LOG_RETAIN: i64 = 2000;

/// 单次查询允许返回的最大条数；请求超过就夹到这个值。
pub const PLUGIN_LOG_PAGE_MAX: i64 = 500;

/// 单条 `message` 的最大字符数。宿主在写库前按字符截断，保证一条日志不会因为
/// 插件打印了整个响应体而把表格撑爆；`Store` 不再二次截断（CLI 导入的历史数据
/// 应当保持原样）。
pub const PLUGIN_LOG_MESSAGE_MAX: usize = 2000;

/// [`Store::plugin_log_sessions`] 单次最多返回的会话数。
pub const PLUGIN_LOG_SESSION_LIMIT_MAX: i64 = 50;

/// [`Store::plugin_log_sessions`] 的默认会话数（页面下拉一屏够用）。
pub const PLUGIN_LOG_SESSION_LIMIT: i64 = 20;

/// 未归属回合的显示名。`session_id` 用空串表示，页面据此把这一组当成「没有回合」。
pub const PLUGIN_LOG_ORPHAN_TITLE: &str = "(未归属回合)";

/// 一条插件日志。`id` 是 [`lumen_core::new_id`] 生成的十六进制串，`at` 是
/// `time::now_iso()` 的 UTC 毫秒时间戳（按字符串排序即按时间排序）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogEntry {
    pub id: String,
    pub plugin_id: String,
    pub level: String,
    pub message: String,
    pub at: String,
    /// 日志来自哪次回合；加载期钩子的日志没有回合，就是 `None`。
    pub session_id: Option<String>,
}

impl PluginLogEntry {
    /// 新日志：`id` 与 `at` 在这里生成，`level` 归一，`session_id` 留空。
    pub fn new(
        plugin_id: impl Into<String>,
        level: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let level = level.into();
        Self {
            id: lumen_core::new_id(),
            plugin_id: plugin_id.into(),
            level: normalize_level(&level).to_string(),
            message: message.into(),
            at: time::now_iso(),
            session_id: None,
        }
    }

    pub fn session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// 指定落库时间（测试要构造「跨天 / 同一毫秒」的样本时才用得上）。
    pub fn at(mut self, at: impl Into<String>) -> Self {
        self.at = at.into();
        self
    }
}

/// 一个插件日志里出现过的会话（`GET /api/plugins/{id}/logs` 的 `sessions` 字段用）。
///
/// 由 [`Store::plugin_log_sessions`] 的汇总映射而来：`count` 就是该会话的 `total`。
/// `title` 取自 `sessions.title`；会话已被删除或标题为空时回落到 id 前 12 个字符，
/// 所以前端拿到的永远是可直接显示的非空字符串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogSession {
    pub id: String,
    pub title: String,
    pub count: i64,
}

/// 一个会话在当前插件日志里的**汇总**（页面的会话下拉与「只看异常」用它）。
///
/// 与 [`PluginLogSession`] 的区别：这里除了总数，还算好 `warn` / `error` 的条数
/// 和时间范围，页面不用再翻一遍明细就能标出「哪一轮出过事」。
/// `session_id` 为空串表示「未归属回合」（加载期钩子、`session_id IS NULL` 的历史
/// 日志），这一组永远排在最后。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogSessionSummary {
    pub session_id: String,
    pub title: String,
    pub total: i64,
    pub warn: i64,
    pub error: i64,
    pub first_at: String,
    pub last_at: String,
}

/// 「未归属回合」那一组：加载期钩子、`session_id IS NULL` 的历史日志，以及空串会话。
///
/// 它永远单独聚合、单独返回，不占 `sessions` 的 `limit` 名额，所以会话再多也不会把
/// 这一组截掉；`total` / `warn` / `error` 都是该插件（当前时间范围内）的全量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogOrphan {
    pub total: i64,
    pub warn: i64,
    pub error: i64,
}

/// [`Store::plugin_log_sessions`] 的返回值：会话汇总（受 `limit` 限制）+ 未归属回合。
///
/// 「未归属回合」不是一个会话，所以不参与 `sessions` 的排序和截断；页面把
/// `sessions` 填进下拉、把 `orphan` 单独画成一行提示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogSessions {
    pub sessions: Vec<PluginLogSessionSummary>,
    pub orphan: PluginLogOrphan,
}

/// 把插件给的等级收敛成四个之一：`debug` / `info` / `warn` / `error`。
///
/// 大小写不敏感、去掉首尾空白；**只认这四个词**，别的一律归 `info`（插件写
/// `warning`、`err`、`trace` 或干脆不写都能用，只是会被当成普通信息）。
pub fn normalize_level(level: &str) -> &'static str {
    match level.trim().to_ascii_lowercase().as_str() {
        "debug" => "debug",
        "warn" => "warn",
        "error" => "error",
        _ => "info",
    }
}

impl Store {
    /// 落一条日志，并在**同一个事务**里把该插件裁到 [`PLUGIN_LOG_RETAIN`] 条。
    ///
    /// `entry.id` 为空串时补一个新 id，`at` 为空串时补当前时间，`level` 归一。
    /// 裁剪用 `at DESC, id DESC`，和列表查询同一套排序，所以被裁掉的总是屏幕
    /// 最下面那几条。`session_id` 原样保存（可为 `None`）。
    pub async fn insert_plugin_log(&self, entry: PluginLogEntry) -> Result<PluginLogEntry> {
        let mut entry = entry;
        if entry.id.trim().is_empty() {
            entry.id = lumen_core::new_id();
        }
        if entry.at.trim().is_empty() {
            entry.at = time::now_iso();
        }
        entry.level = normalize_level(&entry.level).to_string();
        let saved = entry.clone();
        self.call_mut(move |conn| {
            let tx = conn.transaction().map_err(db_err)?;
            tx.execute(
                "INSERT INTO plugin_logs (id, plugin_id, level, message, at, session_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    saved.id,
                    saved.plugin_id,
                    saved.level,
                    saved.message,
                    saved.at,
                    saved.session_id,
                ],
            )
            .map_err(db_err)?;
            trim_plugin(&tx, &saved.plugin_id, PLUGIN_LOG_RETAIN).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(())
        })
        .await?;
        Ok(entry)
    }

    /// 某插件最近的日志，新的在前（`ORDER BY at DESC, id DESC`）。
    ///
    /// `limit` 夹到 `1..=`[`PLUGIN_LOG_PAGE_MAX`]：请求 0 或负数时给 1，
    /// 请求 10000 时给 500——上限是为了别让一次点击把整个插件历史塞进响应。
    /// `since` 给了就只取 `at >= since` 的行（[`normalize_log_since`] 归一成 UTC 毫秒）。
    pub async fn list_plugin_logs(
        &self,
        plugin_id: &str,
        limit: i64,
        since: Option<&str>,
    ) -> Result<Vec<PluginLogEntry>> {
        self.list_plugin_logs_by_session(plugin_id, None, limit, since)
            .await
    }

    /// 同 [`list_plugin_logs`](Self::list_plugin_logs)，但只取某个会话写的日志。
    ///
    /// `session_id` 为 `None` / 空白时等价于不筛（`(?2 IS NULL OR …)` 一个 SQL 覆盖
    /// 两种情形，不复制查询）。`limit` 同样夹到 `1..=`[`PLUGIN_LOG_PAGE_MAX`]；
    /// `since` 与不筛会话同时生效。
    pub async fn list_plugin_logs_by_session(
        &self,
        plugin_id: &str,
        session_id: Option<&str>,
        limit: i64,
        since: Option<&str>,
    ) -> Result<Vec<PluginLogEntry>> {
        let plugin_id = plugin_id.to_string();
        let session_id = normalize_session(session_id).map(str::to_string);
        let since = since.and_then(normalize_log_since);
        let limit = limit.clamp(1, PLUGIN_LOG_PAGE_MAX);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, plugin_id, level, message, at, session_id
                     FROM plugin_logs
                     WHERE plugin_id = ?1
                       AND (?2 IS NULL OR session_id = ?2)
                       AND (?3 IS NULL OR at >= ?3)
                     ORDER BY at DESC, id DESC LIMIT ?4",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![plugin_id, session_id, since, limit], row_to_entry)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 某插件一共有多少条日志（不受 `limit` 影响，给响应里的 `total` 用）。
    pub async fn count_plugin_logs(&self, plugin_id: &str, since: Option<&str>) -> Result<i64> {
        self.count_plugin_logs_by_session(plugin_id, None, since)
            .await
    }

    /// 同 [`count_plugin_logs`](Self::count_plugin_logs)，但只数某个会话。
    pub async fn count_plugin_logs_by_session(
        &self,
        plugin_id: &str,
        session_id: Option<&str>,
        since: Option<&str>,
    ) -> Result<i64> {
        let plugin_id = plugin_id.to_string();
        let session_id = normalize_session(session_id).map(str::to_string);
        let since = since.and_then(normalize_log_since);
        self.call(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM plugin_logs
                 WHERE plugin_id = ?1
                   AND (?2 IS NULL OR session_id = ?2)
                   AND (?3 IS NULL OR at >= ?3)",
                params![plugin_id, session_id, since],
                |row| row.get(0),
            )
            .map_err(db_err)
        })
        .await
    }

    /// 按会话汇总该插件的日志，并把「未归属回合」单独返回。
    ///
    /// 两条聚合，互不影响：
    /// - `sessions`：`GROUP BY l.session_id` + `LEFT JOIN sessions` 取标题，按最近一条
    ///   日志倒序，最多 `limit` 条（`<= 0` 用 [`PLUGIN_LOG_SESSION_LIMIT`]，夹到
    ///   [`PLUGIN_LOG_SESSION_LIMIT_MAX`]）；`session_id` 为 `NULL`/空串的行不参与。
    /// - `orphan`：`session_id` 为 `NULL` 或空串的一组，单独 `COUNT`/`SUM`，**不占
    ///   `sessions` 的名额**，所以会话再多也不会把它截掉，计数始终是全量。
    ///
    /// `since` 同时收窄两组（RFC3339，见 [`normalize_log_since`]）。
    pub async fn plugin_log_sessions(
        &self,
        plugin_id: &str,
        limit: i64,
        since: Option<&str>,
    ) -> Result<PluginLogSessions> {
        let plugin_id = plugin_id.to_string();
        let limit = if limit <= 0 {
            PLUGIN_LOG_SESSION_LIMIT
        } else {
            limit.min(PLUGIN_LOG_SESSION_LIMIT_MAX)
        };
        let since = since.and_then(normalize_log_since);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT l.session_id, s.title,
                            COUNT(*) AS total,
                            SUM(CASE WHEN l.level = 'warn' THEN 1 ELSE 0 END) AS warn,
                            SUM(CASE WHEN l.level = 'error' THEN 1 ELSE 0 END) AS error,
                            MIN(l.at) AS first_at,
                            MAX(l.at) AS last_at
                     FROM plugin_logs l
                     LEFT JOIN sessions s ON s.id = l.session_id
                     WHERE l.plugin_id = ?1
                       AND l.session_id IS NOT NULL AND l.session_id <> ''
                       AND (?2 IS NULL OR l.at >= ?2)
                     GROUP BY l.session_id
                     ORDER BY MAX(l.at) DESC, l.session_id ASC
                     LIMIT ?3",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![plugin_id, since, limit], |row| {
                    let session_id: String = row.get(0)?;
                    let title: Option<String> = row.get(1)?;
                    Ok(PluginLogSessionSummary {
                        title: session_title(title.as_deref(), &session_id),
                        session_id,
                        total: row.get(2)?,
                        warn: row.get(3)?,
                        error: row.get(4)?,
                        first_at: row.get(5)?,
                        last_at: row.get(6)?,
                    })
                })
                .map_err(db_err)?;
            let mut sessions = Vec::new();
            for row in rows {
                sessions.push(row.map_err(db_err)?);
            }

            // 未归属回合：单独 COUNT/SUM，不参与上面的 LIMIT。
            let (total, warn, error) = conn
                .query_row(
                    "SELECT COUNT(*),
                            COALESCE(SUM(CASE WHEN level = 'warn' THEN 1 ELSE 0 END), 0),
                            COALESCE(SUM(CASE WHEN level = 'error' THEN 1 ELSE 0 END), 0)
                     FROM plugin_logs
                     WHERE plugin_id = ?1
                       AND (session_id IS NULL OR session_id = '')
                       AND (?2 IS NULL OR at >= ?2)",
                    params![plugin_id, since],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )
                .map_err(db_err)?;

            Ok(PluginLogSessions {
                sessions,
                orphan: PluginLogOrphan { total, warn, error },
            })
        })
        .await
    }

    /// 每个插件只留最近 `keep_per_plugin` 条，返回删掉的总条数。
    ///
    /// 写入路径已经按 [`PLUGIN_LOG_RETAIN`] 裁剪过，这里是给「手工修库 / 以后想
    /// 收紧上限」用的显式入口；`keep <= 0` 等价于清空全部插件。
    pub async fn prune_plugin_logs(&self, keep_per_plugin: i64) -> Result<usize> {
        let keep = keep_per_plugin.max(0);
        self.call(move |conn| {
            if keep == 0 {
                return conn.execute("DELETE FROM plugin_logs", []).map_err(db_err);
            }
            // 先取插件清单再逐个裁剪：`NOT IN (... LIMIT N)` 表达不了「每个插件各留
            // N 条」，逐个插件跑一遍既直白又能吃到 `(plugin_id, at DESC)` 索引。
            let ids: Vec<String> = {
                let mut stmt = conn
                    .prepare("SELECT DISTINCT plugin_id FROM plugin_logs")
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(db_err)?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row.map_err(db_err)?);
                }
                ids
            };
            let mut removed = 0usize;
            for plugin_id in ids {
                removed += conn
                    .execute(
                        "DELETE FROM plugin_logs
                         WHERE plugin_id = ?1 AND id NOT IN (
                             SELECT id FROM plugin_logs
                             WHERE plugin_id = ?1
                             ORDER BY at DESC, id DESC LIMIT ?2
                         )",
                        params![plugin_id, keep],
                    )
                    .map_err(db_err)?;
            }
            Ok(removed)
        })
        .await
    }

    /// 清空某个插件的日志，返回删掉的条数（插件不存在也返回 0，不报错）。
    pub async fn clear_plugin_logs(&self, plugin_id: &str) -> Result<usize> {
        let plugin_id = plugin_id.to_string();
        self.call(move |conn| {
            conn.execute(
                "DELETE FROM plugin_logs WHERE plugin_id = ?1",
                params![plugin_id],
            )
            .map_err(db_err)
        })
        .await
    }

    /// 所有插件的日志条数（`plugin_id -> count`），没有日志的插件不出现。
    ///
    /// 给 `GET /api/plugins/log-counts` 用：页面只要一条汇总查询就能在每个插件卡
    /// 上标出「有 3 条警告」，不必逐个插件请求。
    pub async fn plugin_log_counts(&self, since: Option<&str>) -> Result<BTreeMap<String, usize>> {
        self.plugin_log_counts_by_session(None, since).await
    }

    /// 同 [`plugin_log_counts`](Self::plugin_log_counts)，但只数某个会话写的日志。
    pub async fn plugin_log_counts_by_session(
        &self,
        session_id: Option<&str>,
        since: Option<&str>,
    ) -> Result<BTreeMap<String, usize>> {
        let session_id = normalize_session(session_id).map(str::to_string);
        let since = since.and_then(normalize_log_since);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT plugin_id, COUNT(*) FROM plugin_logs
                     WHERE (?1 IS NULL OR session_id = ?1)
                       AND (?2 IS NULL OR at >= ?2)
                     GROUP BY plugin_id",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![session_id, since], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(db_err)?;
            let mut out = BTreeMap::new();
            for row in rows {
                let (plugin_id, count) = row.map_err(db_err)?;
                out.insert(
                    plugin_id,
                    usize::try_from(count.max(0)).unwrap_or(usize::MAX),
                );
            }
            Ok(out)
        })
        .await
    }
}

/// 时间范围参数归一：只接受严格 RFC3339（`time::parse_iso`），归一成
/// `2026-11-30T02:52:32.880Z` 这种定长 UTC 毫秒串，随后 SQL 里直接 `at >= ?` 做
/// 字符串比较就是正确的时间比较。空白/非法输入返回 `None`（由调用方决定是 400 还是
/// 当作「不筛」）。
pub fn normalize_log_since(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    time::parse_iso(value).map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// 会话筛选参数归一：`None` / 空白 → `None`（不筛），其余去掉首尾空白。
fn normalize_session(session_id: Option<&str>) -> Option<&str> {
    session_id.map(str::trim).filter(|id| !id.is_empty())
}

/// 会话显示名：标题优先；标题缺失/为空时用 id 前 12 个字符（按字符，不切坏中文）。
fn session_title(title: Option<&str>, id: &str) -> String {
    title
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.chars().take(12).collect())
}

fn row_to_entry(row: &Row<'_>) -> rusqlite::Result<PluginLogEntry> {
    Ok(PluginLogEntry {
        id: row.get(0)?,
        plugin_id: row.get(1)?,
        level: row.get(2)?,
        message: row.get(3)?,
        at: row.get(4)?,
        session_id: row.get(5)?,
    })
}

/// 把单个插件裁到最近 `keep` 条；`keep <= 0` 表示该插件一条不留。
fn trim_plugin(conn: &rusqlite::Connection, plugin_id: &str, keep: i64) -> rusqlite::Result<usize> {
    if keep <= 0 {
        return conn.execute(
            "DELETE FROM plugin_logs WHERE plugin_id = ?1",
            params![plugin_id],
        );
    }
    conn.execute(
        "DELETE FROM plugin_logs
         WHERE plugin_id = ?1 AND id NOT IN (
             SELECT id FROM plugin_logs
             WHERE plugin_id = ?1
             ORDER BY at DESC, id DESC LIMIT ?2
         )",
        params![plugin_id, keep],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_levels() {
        assert_eq!(normalize_level("DEBUG"), "debug");
        assert_eq!(normalize_level(" info "), "info");
        assert_eq!(normalize_level("Warn"), "warn");
        assert_eq!(normalize_level("warn"), "warn");
        assert_eq!(normalize_level("ERROR"), "error");
        // 只认四个词：常见别名也按 `info` 处理，等级集合始终可枚举。
        assert_eq!(normalize_level("warning"), "info");
        assert_eq!(normalize_level("fatal"), "info");
        assert_eq!(normalize_level("notice"), "info");
        assert_eq!(normalize_level(""), "info");
    }

    #[test]
    fn entry_constructor_normalizes_and_generates_id() {
        let entry = PluginLogEntry::new("demo", "WARN", "kv 写入被拒");
        assert!(!entry.id.is_empty());
        assert_eq!(entry.plugin_id, "demo");
        assert_eq!(entry.level, "warn");
        assert_eq!(entry.message, "kv 写入被拒");
        assert!(entry.session_id.is_none());
        assert!(entry.at.ends_with('Z'));
        let entry = entry.session("sess_1").at("2026-11-30T00:00:00.000Z");
        assert_eq!(entry.session_id.as_deref(), Some("sess_1"));
        assert_eq!(entry.at, "2026-11-30T00:00:00.000Z");
    }
}
