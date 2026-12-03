//! 技能使用台账（`skill_usage_daily`，迁移 v16）：把「技能有没有被用上」变成数字。
//!
//! # 为什么是「按天 + 累加」
//!
//! 技能库本身在磁盘上（`<data_dir>/skills/<name>/SKILL.md`），从文件看不出使用情况。
//! 三种信号分别回答三个不同的问题：
//!
//! | kind | 触发点 | 回答的问题 |
//! | --- | --- | --- |
//! | [`SkillUsageKind::Picked`] | 这一轮把技能写进 `<runtime_state>` 的候选 | 模型**有机会**看到它吗 |
//! | [`SkillUsageKind::Searched`] | `skill_search` 的命中结果里出现它 | 模型主动找过、并且找到了吗 |
//! | [`SkillUsageKind::Read`] | `skill_read` 成功返回正文 | 正文**真的**进了上下文吗 |
//!
//! 三者是漏斗不是重复：被挑中但没读 = 「模型没觉得需要」；搜到但没读 = 「看了摘要就
//! 够」；读了 = 真正用上。按天聚合而不是逐次打点，是因为这张表只服务「最近 N 天的
//! 趋势」——逐次事件会让行数变成「轮数 × 技能数」，而 365 天 × 技能数的上界是可控的。
//!
//! # 写入语义
//!
//! - 同一天同一技能的重复 bump 是**累加**（`picked = picked + excluded.picked`），
//!   不是覆盖：一次写入只带增量，不能把这一天早先的计数抹掉；
//! - **没有 HTTP 写入口**，这是刻意的：台账由程序（提示词装配、检索、`skill_read`）
//!   写，不是用户写。用户能改的只有技能文件本身，计数是观察结果；
//! - 非法技能名（空、含空白、超长、大写）**跳过而不报错**：台账是旁路观测，不该
//!   因为某个调用点传了个脏名字就让整轮对话失败；
//! - 空切片直接返回 `Ok`，一次库都不碰——「这一轮没有任何技能信号」是最常见的情况。
//!
//! # 读语义
//!
//! `days` 夹到 `1..=365`，`since = 今天 - (days - 1)`（UTC 日期，含当天），
//! 按 `skill` 聚合后按「三列之和」降序、同分按 `skill` 升序。`totals.skills` 是
//! 窗口里出现过的**不同技能数**，不是行数（一个技能在窗口里最多 365 行）。
//!
//! 时间一律走 [`chrono`]，日期字符串交给库算，不手拼——跨月、闰年都归它管。

use chrono::{Duration, Utc};
use lumen_core::{time, Result};
use rusqlite::{params, Row};
use serde::{Deserialize, Serialize};

use crate::db::{db_err, Store};
use crate::SkillStore;

/// 读窗口的下限：至少看今天。
pub const SKILL_USAGE_DAYS_MIN: i64 = 1;
/// 读窗口的上限：一天一行，365 天足够画趋势。
pub const SKILL_USAGE_DAYS_MAX: i64 = 365;

/// 一次 bump 记哪种信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillUsageKind {
    /// 被提示词挑中（进了 `<runtime_state>` 的技能清单）。
    Picked,
    /// 出现在检索结果里。
    Searched,
    /// 被 `skill_read` 真正读过。
    Read,
}

impl SkillUsageKind {
    /// 这一种 kind 对应 `(picked, searched, read)` 的增量：一次只加一列。
    fn counts(self) -> (i64, i64, i64) {
        match self {
            Self::Picked => (1, 0, 0),
            Self::Searched => (0, 1, 0),
            Self::Read => (0, 0, 1),
        }
    }
}

/// 窗口里的一条技能台账（已按 `skill` 跨天聚合）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageRow {
    pub skill: String,
    pub picked: i64,
    pub searched: i64,
    pub read: i64,
    /// 窗口内这一行最后一次被更新的时刻（UTC RFC3339 毫秒）。
    pub last_at: String,
}

/// 窗口合计：三列之和 + 不同技能数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageTotals {
    pub picked: i64,
    pub searched: i64,
    pub read: i64,
    /// 窗口里出现过的不同技能数（不是行数）。
    pub skills: i64,
}

/// 一次窗口读的完整结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageSummary {
    /// 实际生效的窗口天数（已夹到 1–365）。
    pub days: i64,
    /// 窗口起点日期（UTC `YYYY-MM-DD`，含当天）。
    pub since: String,
    /// 按 `picked + searched + read` 降序、再按 `skill` 升序。
    pub items: Vec<SkillUsageRow>,
    pub totals: SkillUsageTotals,
}

const UPSERT: &str = r#"
INSERT INTO skill_usage_daily(day, skill, picked, searched, read, last_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6)
ON CONFLICT(day, skill) DO UPDATE SET
    picked   = picked + excluded.picked,
    searched = searched + excluded.searched,
    read     = read + excluded.read,
    last_at  = excluded.last_at
"#;

const LIST: &str = r#"
SELECT skill,
       COALESCE(SUM(picked), 0)   AS picked,
       COALESCE(SUM(searched), 0) AS searched,
       COALESCE(SUM(read), 0)     AS read,
       MAX(last_at)               AS last_at
FROM skill_usage_daily
WHERE day >= ?1
GROUP BY skill
ORDER BY (COALESCE(SUM(picked), 0) + COALESCE(SUM(searched), 0) + COALESCE(SUM(read), 0)) DESC,
         skill ASC
"#;

/// 今天（UTC）的 `YYYY-MM-DD`。
fn utc_today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

/// 往前 `days` 天的 UTC 日期（`0` 就是今天）。
fn utc_day_before(days: i64) -> String {
    let date = Utc::now().date_naive() - Duration::days(days.max(0));
    date.format("%Y-%m-%d").to_string()
}

fn row_to_usage(row: &Row<'_>) -> rusqlite::Result<SkillUsageRow> {
    Ok(SkillUsageRow {
        skill: row.get("skill")?,
        picked: row.get("picked")?,
        searched: row.get("searched")?,
        read: row.get("read")?,
        last_at: row.get("last_at")?,
    })
}

impl Store {
    /// 台账写入：一个写事务里对每 (skill, kind) 做 upsert（同一天累加）。
    ///
    /// 空切片直接返回 `Ok`（不碰库）。技能名不合规（空、含空白、超长、大写等，
    /// 与 [`SkillStore::is_valid_name`] 同一口径）的条目**跳过**，不报错。
    pub async fn bump_skill_usage(&self, entries: &[(&str, SkillUsageKind)]) -> Result<()> {
        let rows: Vec<(String, SkillUsageKind)> = entries
            .iter()
            .filter(|(name, _)| SkillStore::is_valid_name(name))
            .map(|(name, kind)| ((*name).to_string(), *kind))
            .collect();
        if rows.is_empty() {
            return Ok(());
        }
        let day = utc_today();
        let last_at = time::now_iso();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            {
                let mut stmt = tx.prepare_cached(UPSERT).map_err(db_err)?;
                for (skill, kind) in &rows {
                    let (picked, searched, read) = kind.counts();
                    stmt.execute(params![&day, skill, picked, searched, read, &last_at])
                        .map_err(db_err)?;
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 读窗口台账：`days` 夹到 1–365，`since = 今天 - (days - 1)`（UTC）。
    ///
    /// 窗口按 `day >= since` 过滤，所以 `days = 1` 只看今天这一行；跨天聚合在 SQL 里
    /// 做，`last_at` 取窗口内最大值（同一格式的 RFC3339 字符串，字典序即时间序）。
    pub async fn skill_usage(&self, days: i64) -> Result<SkillUsageSummary> {
        let days = days.clamp(SKILL_USAGE_DAYS_MIN, SKILL_USAGE_DAYS_MAX);
        let since = utc_day_before(days - 1);
        let since_for_query = since.clone();
        self.call(move |conn| {
            let mut stmt = conn.prepare(LIST).map_err(db_err)?;
            let items = stmt
                .query_map(params![since_for_query], row_to_usage)
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            let totals = SkillUsageTotals {
                picked: items.iter().map(|item| item.picked).sum(),
                searched: items.iter().map(|item| item.searched).sum(),
                read: items.iter().map(|item| item.read).sum(),
                skills: items.len() as i64,
            };
            Ok(SkillUsageSummary {
                days,
                since,
                items,
                totals,
            })
        })
        .await
    }
}
