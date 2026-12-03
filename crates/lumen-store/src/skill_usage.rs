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
//! # 复盘：被挑中却没读过
//!
//! `picked - read` 是漏斗里唯一「有损」的那一段：技能被写进了这一轮的候选清单，
//! 模型却没去取正文。每一行带一个派生列 `unread`（负数按 0 算），摘要里再多一份
//! `gaps`：只留 `gap > 0` 的技能，按 `gap` 降序、同分按 `skill` 升序，最多
//! [`SKILL_USAGE_GAPS_MAX`] 条。`totals.gaps` 数的是**全部**满足 `gap > 0` 的技能数，
//! 不受 20 条截断影响——「有几个技能被冷落了」和「先看哪 20 个」是两个问题。
//!
//! `gaps` 不另写 SQL、也不加列：它完全由已经聚合好的 `items` 在同一处纯函数里算出来，
//! 所以窗口口径只有一份（SQL 的 `WHERE day >= since` + `GROUP BY skill`），复盘不会
//! 和主表给出互相矛盾的数字。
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
/// 复盘名单的长度上限：20 条够填满一屏，再多就成了一份没人读的报表。
///
/// **只管数组长度**：`totals.gaps` 永远是全部 `gap > 0` 的技能数，截断不影响它。
pub const SKILL_USAGE_GAPS_MAX: usize = 20;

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
    /// 派生列：`picked - read`，负数按 0 算。
    ///
    /// 语义是「被挑中、但正文一次都没被取过」的次数。它不进库：任何一天的行数都可能
    /// 被单独改写（测试、修库），只有在这个读窗口里现算，才能保证 `picked/read` 与
    /// 它永远自洽。
    pub unread: i64,
    /// 窗口内这一行最后一次被更新的时刻（UTC RFC3339 毫秒）。
    pub last_at: String,
}

/// 复盘名单里的一条：被挑中过、却一次都没读过的技能。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageGap {
    pub skill: String,
    /// 窗口里被挑中的次数（原样带出，方便人读「挑中 3 读 0」）。
    pub picked: i64,
    /// 窗口里真正读过正文的次数。
    pub read: i64,
    /// `picked - read`，恒 `> 0`（等于 [`SkillUsageRow::unread`]）。
    pub gap: i64,
}

/// 窗口合计：三列之和 + 不同技能数 + 复盘技能数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageTotals {
    pub picked: i64,
    pub searched: i64,
    pub read: i64,
    /// 窗口里出现过的不同技能数（不是行数）。
    pub skills: i64,
    /// `unread > 0` 的技能总数（**不受** [`SKILL_USAGE_GAPS_MAX`] 截断影响）。
    pub gaps: i64,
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
    /// 复盘名单：`unread > 0` 的技能，按 `gap` 降序、同分按 `skill` 升序，
    /// 最多 [`SKILL_USAGE_GAPS_MAX`] 条（空窗口时是空数组，不是 `null`）。
    pub gaps: Vec<SkillUsageGap>,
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
    let picked: i64 = row.get("picked")?;
    let read: i64 = row.get("read")?;
    Ok(SkillUsageRow {
        skill: row.get("skill")?,
        picked,
        searched: row.get("searched")?,
        read,
        unread: unread_of(picked, read),
        last_at: row.get("last_at")?,
    })
}

/// 「被挑中却没读过」的次数：`picked - read`，负数按 0。
///
/// 负数只可能来自被直改过的库（读一条不存在于台账里的记录之类）。与其让它去抵掉别的
/// 技能的缺口、或者把总数算成负的，不如就地压成 0——这一列是给复盘看的信号，不是账本。
fn unread_of(picked: i64, read: i64) -> i64 {
    (picked - read).max(0)
}

/// 从已聚合的 `items` 算复盘名单与总数：`(gaps, totals.gaps)`。
///
/// 纯函数、不碰库：窗口口径（`day >= since` / `GROUP BY skill`）只由 [`LIST`] 定义一次，
/// 复盘跟着同一批行走，不会出现「主表说 read 了 3 次、复盘说没读」这种自相矛盾。
///
/// 排序：`gap` 降序、同分按 `skill` 升序（名字稳定，两天的报表能对着看）。
fn gaps_from(items: &[SkillUsageRow]) -> (Vec<SkillUsageGap>, i64) {
    let mut gaps: Vec<SkillUsageGap> = items
        .iter()
        .filter(|item| item.unread > 0)
        .map(|item| SkillUsageGap {
            skill: item.skill.clone(),
            picked: item.picked,
            read: item.read,
            gap: item.unread,
        })
        .collect();
    gaps.sort_by(|a, b| b.gap.cmp(&a.gap).then_with(|| a.skill.cmp(&b.skill)));
    // 先记住全量，再截断：`totals.gaps` 回答「有几个」，数组回答「先看哪几个」。
    let total = gaps.len() as i64;
    gaps.truncate(SKILL_USAGE_GAPS_MAX);
    (gaps, total)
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
            let (gaps, gap_count) = gaps_from(&items);
            let totals = SkillUsageTotals {
                picked: items.iter().map(|item| item.picked).sum(),
                searched: items.iter().map(|item| item.searched).sum(),
                read: items.iter().map(|item| item.read).sum(),
                skills: items.len() as i64,
                gaps: gap_count,
            };
            Ok(SkillUsageSummary {
                days,
                since,
                items,
                gaps,
                totals,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(skill: &str, picked: i64, read: i64) -> SkillUsageRow {
        SkillUsageRow {
            skill: skill.to_string(),
            picked,
            searched: 0,
            read,
            unread: unread_of(picked, read),
            last_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn unread_of_is_never_negative() {
        assert_eq!(unread_of(3, 0), 3);
        assert_eq!(unread_of(2, 2), 0);
        // 脏库：读的次数比挑中还多，压成 0 而不是负数。
        assert_eq!(unread_of(1, 4), 0);
    }

    #[test]
    fn gaps_from_sorts_and_counts_before_truncating() {
        // 21 条有缺口 + 1 条已读满 + 1 条脏行（read > picked）。
        let mut items: Vec<SkillUsageRow> = (0..21)
            .map(|index| row(&format!("gap-{index:02}"), 1, 0))
            .collect();
        items.push(row("read-all", 2, 2));
        items.push(row("over-read", 1, 4));
        // 让最后一条的缺口最大，验证排序不看插入顺序。
        items[20] = row("gap-20", 9, 0);

        let (gaps, total) = gaps_from(&items);
        // totals 数的是全部 gap>0 的技能，不受 20 条上限影响。
        assert_eq!(total, 21, "gap>0 的技能共 21 个");
        assert_eq!(gaps.len(), SKILL_USAGE_GAPS_MAX, "数组截到 20 条");
        assert_eq!(gaps[0].skill, "gap-20", "gap 最大的排最前");
        assert_eq!(gaps[0].gap, 9);
        assert!(
            gaps.iter().all(|gap| gap.gap > 0),
            "名单里不该有 gap<=0 的技能"
        );
        assert!(
            !gaps
                .iter()
                .any(|gap| gap.skill == "read-all" || gap.skill == "over-read"),
            "读满的和脏行都不进名单"
        );
        // 同分（都是 1）按名字升序：gap-00, gap-01, ...
        let tied: Vec<&str> = gaps[1..].iter().map(|gap| gap.skill.as_str()).collect();
        let mut sorted = tied.clone();
        sorted.sort_unstable();
        assert_eq!(tied, sorted);
    }
}
