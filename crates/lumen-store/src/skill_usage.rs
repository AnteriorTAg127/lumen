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
//! | [`SkillUsageKind::Blocked`] | 能被话题挑中、却被白名单挡在候选清单之外 | 白名单是不是紧得过分 |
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
//! # 描述太短：复盘里的一个已知原因
//!
//! 0.84.0 起 `gaps[]` 每条多一个 `thinDescription`：这个技能的说明是不是短于
//! `THIN_DESCRIPTION_CHARS`（与 `GET /api/skills` 的 `SkillSummary.thinDescription`
//! 同一把尺子，见 `crate::skills::thin_description`）。判据由 `SkillStore::list()`
//! **一次性**读出：`list()` 只解析 frontmatter，0.83.0 起顺手算好这个布尔，不需要
//! 为了它逐行回读正文——`gaps` 最多 20 条，可 `items` 能上千行。
//!
//! 读不到技能库（目录不存在、`list()` 失败）按「未知 = 不薄」处理并 `warn`：这个布尔
//! 是**加分项**（多一条已知原因），判不出来时不该反过来断言技能说明有问题，更不该让
//! 一个低频的复盘接口 500。
//!
//! 同一个 `gap` 数字，描述薄的排前面——它比不薄的多一个**已知原因**。所以排序是
//! `gap` 降序 → 薄在前 → `skill` 升序；`totals.thinGaps` 是全部 `gap > 0` 的技能里
//! 描述薄的条数，与 `totals.gaps` / `totals.newcomers` 一样在截断**之前**算。
//!
//! `gaps` 不另写 SQL、也不加列：它完全由已经聚合好的 `items` 在同一处纯函数里算出来，
//! 所以窗口口径只有一份（SQL 的 `WHERE day >= since` + `GROUP BY skill`），复盘不会
//! 和主表给出互相矛盾的数字。
//!
//! # 只看薄缺口：[`Store::skill_usage_filtered`]（0.85.0）
//!
//! `gaps` 最多 [`SKILL_USAGE_GAPS_MAX`] 条，而排序先看 `gap` 大小、再看薄不薄——于是
//! 「薄、但缺口小」的技能会整批排在 20 条之外。页面每组只画 3 颗 chip，被截掉的缺口
//! 在页面上就是不存在：用户看到的是「薄缺口只有 3 个」，而实际上有 12 个。所以读窗口
//! 多一个开关：`thin_only = true` 时 `gaps` **只保留** `thin_description == true` 的
//! 条目，仍按同一顺序取前 [`SKILL_USAGE_GAPS_MAX`] 条。
//!
//! **`totals` 不受筛选影响**——这是刻意的，不是遗漏：
//!
//! - `totals.gaps` / `newcomers` / `thin_gaps` 在**筛选与截断之前**按全量算。它们是
//!   「一共有几个」这种健康度/分母，不是「这次列表里有几条」。一旦跟着筛选跳变，页面
//!   上「一共 37 个缺口」会在点一下开关之后变成「一共 4 个」，用户的第一个解释是数据
//!   丢了（或者被删了），而不是「这是筛选后的数字」——分母绝不能跟着视图走。
//! - `items` 也不筛：它是台账本体，筛了就和 `totals.picked/searched/read`、和 CLI 的
//!   表格对不上；「哪些技能这次被挑中过」和「先看哪几个薄缺口」是两个问题。
//!
//! 换句话说：开关只换**名单**（`gaps[]`），不换**账**（`items` + `totals`）。调用方
//! 想确认服务端理解了自己的入参，看响应回显的 `thinOnly` 即可（由 API 层补，见
//! `crates/lumen-api/src/routes/skills.rs`）。
//!
//! # 名单分页：[`Store::skill_usage_page`]（0.86.0）
//!
//! 50 条仍是有界的天花板：薄缺口真到 60、120 个时，`thinOnly=1` 也只给得出前 50 条，
//! 「一共 120 个」只体现在 `totals.thinGaps` 里——数字在，名单不在。所以读窗口多一对
//! 分页参数：`limit`（页长）与 `offset`（起点），切的是**同一份排好序的名单**。
//!
//! - `limit` 缺省跟着视图走：全量 20、薄 50，正好等于 0.85.0 之前 `gaps[]` 的长度上限
//!   （[`gap_limit`]）。所以不带分页参数的调用一个字节都不变——缺省不是新语义，是把旧
//!   上限换了个名字。显式值只接受 1–200（[`SKILL_USAGE_PAGE_LIMIT_MAX`]），由 API 层
//!   校验并 400；库层不 clamp：静默截断会让 `has_more` 和客户端的翻页进度对不上。
//! - `offset` 缺省 0；`offset > matched` **不是错误**，回空数组 + `has_more = false`。
//!   翻页是幂等读：两次请求之间数据变少（窗口滑动、库被清）太正常，把「翻到末尾之后」
//!   判成 400 只会让客户端在最后一页弹一个没人看得懂的错误。
//! - `matched` 是**该视图**下名单的总条数（`thin_only` 时 = `totals.thin_gaps`），
//!   `has_more = offset + gaps.len() < matched`。客户端据此算总页数，不用拿 `totals`
//!   再推一遍——`totals` 回答「一共有几个缺口」，`matched` 回答「这次翻的是几张单子」。
//!
//! `totals` 依旧全量：分页只决定「这次看第几条到第几条」，`items` 与 `totals` 一次都不少。
//! 两个旧入口都走同一个窗口实现（[`Store::skill_usage_window`]）：`skill_usage_filtered`
//! 拿摘要（`gaps` 截到缺省页长、`offset = 0`），`skill_usage_page` 拿那一页，
//! 所以「未分页的旧数组」与「翻页的第一页」不可能给出两套排序。
//!
//! # 首见：新来的 vs 一直被跳过
//!
//! 「挑中 3 次、读 0 次」有两种完全不同的解释：这个技能是这几天才进库的（12 个槽位还
//! 没轮到它），还是它一直在清单里、模型每次绕开？前者只要等，后者说明说明写坏了。
//! 台账本身回答不了，得有一个「第一次被看见」的时刻——那就是 `skill_registry`
//! （迁移 v17）：
//!
//! - 写入只有一处（`render_skills`，与 `bump_skill_usage(Picked)` 同一批名字）；
//! - `first_seen_at` **只写一次**，之后只刷新 `last_seen_at`；
//! - 复盘名单每行因此多一个 `kind`：`first_seen_at` 的日期前缀落在窗口内（`>= since`）
//!   **或根本没有登记** → `newcomer`，其余 → `stale`；
//! - 没登记按 `newcomer` 算：v17 之前就在库里的技能没有首见记录，把它们当成「老技能」
//!   会让升级后的第一个窗口把所有缺口都判成 stale（那是猜测，不是观测）。判成
//!   newcomer 只会在升级后多报几条「新来的」——一次性偏差，方向已知（偏保守），
//!   等它们第一次被挑中登记后就自然收敛。
//! - 窗口边界按字符串前缀比（`YYYY-MM-DD`），不解析时间、不换算时区：`since` 与
//!   `first_seen_at` 都是 UTC，字典序即时间序，跨时区/夏令时都不该影响「哪天」。
//!
//! 时间一律走 [`chrono`]，日期字符串交给库算，不手拼——跨月、闰年都归它管。
//!
//! # 冷技能：[`idle_skills`]（0.92.0）
//!
//! 「技能库里有、但最近 N 天一次都没露面」的名单。判据原先只长在体检里
//! （`crates/lumen-api/src/routes/doctor.rs` 的 `skills_idle_check`），0.92.0 把它下沉到
//! 库层的一个**纯函数**：`lumen doctor` 与 `lumen skill idle` 从此不可能给出两份名单。
//!
//! **不能按「`items` 里四列全 0」筛。** `bump_skill_usage` 一次只加一列、从不写 0 增量，
//! 所以「四列全 0」的行在数据里结构上不可能产生：没有事件就没有行，冷技能在 `items`
//! 里连一行都不占。按它筛会永远得到空集，然后恒报「都看过」。所以分母取技能库全量
//! （[`crate::SkillStore::list()`]），台账只用来**减掉**露过面的名字。
//!
//! 之所以收两份现成数据而不是 `&Store`：判据是 `库 − 出现过` 这个集合运算，和
//! async、SQLite、文件系统都无关。收 `&Store` 会把它绑成一个 async 调用，单测就得起
//! 运行时 + 建库 + 造事件才能验证排序和「库外名字不影响结果」——那测的是管道，
//! 不是判据。

use std::collections::{HashMap, HashSet};
use std::path::Path;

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

/// 「只看薄缺口」时的上限：比全量视图宽一倍多。
///
/// 20 条管的是「混着各种缺口时先看几个」；筛选之后名单本身就窄，再卡 20 条会让
/// 「薄缺口有 30 个」的新库永远看不全——那正是这个开关要解决的问题。50 条仍然有界，
/// 页面按组分页渲染。
pub const SKILL_USAGE_THIN_GAPS_MAX: usize = 50;

/// 显式 `limit` 的硬上限：只接受 1–200（0.86.0）。
///
/// 200 不是「一屏放得下多少」，而是「再大就别走这个接口」：两个视图的缺省页长（20 / 50）
/// 都远小于它，但「薄缺口有 120 个」的库必须能翻完，所以上限要比缺省宽；又不能宽到把
/// 接口变回「一次导出整张表」——那正是 20 条上限当初要挡的东西。
///
/// 越界由 API 层 400，**不在库层 clamp**：静默截到 200 会让客户端按下发的 `limit` 算
/// 页数、却拿到比它少的条数，`has_more` 与实际进度就对不上了。
pub const SKILL_USAGE_PAGE_LIMIT_MAX: usize = 200;

/// 当前视图的缺省页长——也正是未分页调用里 `gaps[]` 的长度上限。
///
/// 缺省值跟着视图走不是巧合：0.85.0 之前 `gaps[]` 就是「最多 20 条 / 薄视图最多 50 条」，
/// 0.86.0 把同一把尺子换名叫 `limit`。于是不带分页参数的调用一个字节都不变，
/// `limit` 显式给值时也不用猜「另一个视图的缺省是多少」。
pub const fn gap_limit(thin_only: bool) -> usize {
    if thin_only {
        SKILL_USAGE_THIN_GAPS_MAX
    } else {
        SKILL_USAGE_GAPS_MAX
    }
}

/// `gaps[].kind`：首见落在窗口内（或根本没有登记）——「还没轮到它」。
pub const SKILL_USAGE_KIND_NEWCOMER: &str = "newcomer";
/// `gaps[].kind`：首见在窗口之前——「一直在清单里、一直被跳过」。
pub const SKILL_USAGE_KIND_STALE: &str = "stale";

/// 冷技能：技能库里有、但最近 `days` 天在台账里一次都没出现。
///
/// 两份输入都是**现成的数据**，不是库句柄：`library` 是 `SkillStore::list()` 里的名字，
/// `seen` 是窗口台账里露过面的名字（四列之和 `> 0`，由调用方过滤好）。所以它是纯函数，
/// 单测不用 async、不用建库、不用造事件——排序与「多出来的名字不影响结果」都能直接断言。
///
/// 语义是 `库全量 − 出现过`，**不是**「`items` 里四列全 0 的行」：写侧一次只加一列、
/// 从不写 0 增量，那种行结构上不可能产生；按它筛恒得空集，然后永远报「都看过」。
/// 详见模块文档「冷技能」一节。
///
/// 三条约定：
/// - **`seen` 里出现库里没有的名字是正常的**（技能被删了、台账还留着行）：减法只从
///   `library` 出发，多出来的名字既不会凭空造出一条冷技能，也不会把谁从名单里挤掉。
/// - **只出现在 `seen` 的边角也算「露过面」**：哪怕只是被白名单挡掉一次（`blocked`），
///   模型至少知道这个话题存在——那是白名单的问题，不是「废条目」的问题。
/// - **结果按名字升序**（并对重复名字去重）：同一份库每次给出的名单、以及前 N 个，
///   逐字相同；体检的前 5 个与终端的整份名单顺序一致，不依赖 `list()` 的排序。
pub fn idle_skills(library: &[String], seen: &[&str]) -> Vec<String> {
    let seen: HashSet<&str> = seen.iter().copied().collect();
    let mut idle: Vec<String> = library
        .iter()
        .filter(|name| !seen.contains(name.as_str()))
        .cloned()
        .collect();
    idle.sort_unstable();
    idle.dedup();
    idle
}

/// 一次 bump 记哪种信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillUsageKind {
    /// 被提示词挑中（进了 `<runtime_state>` 的技能清单）。
    Picked,
    /// 出现在检索结果里。
    Searched,
    /// 被 `skill_read` 真正读过。
    Read,
    /// 本该凭话题进候选清单、却被白名单挡掉（0.89.0）。
    ///
    /// 它**不算**被挑中：模型根本没看见这些名字，记进 `picked` 会把「没读过」的
    /// 缺口算到白名单头上。单独一列才能回答「这轮白名单卡掉了几个」。
    Blocked,
}

impl SkillUsageKind {
    /// 这一种 kind 对应 `(picked, searched, read, blocked)` 的增量：一次只加一列。
    fn counts(self) -> (i64, i64, i64, i64) {
        match self {
            Self::Picked => (1, 0, 0, 0),
            Self::Searched => (0, 1, 0, 0),
            Self::Read => (0, 0, 1, 0),
            Self::Blocked => (0, 0, 0, 1),
        }
    }
}

/// 窗口里的一条技能台账（已按 `skill` 跨天聚合）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageRow {
    pub skill: String,
    pub picked: i64,
    pub searched: i64,
    pub read: i64,
    /// 窗口里被白名单挡掉的次数（0.89.0，迁移 v18）：能被话题挑中、却没进清单。
    ///
    /// 它**不参与** `unread`：被挡掉的技能模型根本没看见，不该算成「挑中没读」。
    pub blocked: i64,
    /// 派生列：`picked - read`，负数按 0 算。
    ///
    /// 语义是「被挑中、但正文一次都没被取过」的次数。它不进库：任何一天的行数都可能
    /// 被单独改写（测试、修库），只有在这个读窗口里现算，才能保证 `picked/read` 与
    /// 它永远自洽。
    pub unread: i64,
    /// 窗口内这一行最后一次被更新的时刻（UTC RFC3339 毫秒）。
    pub last_at: String,
    /// 首次被提示词装配看见的时刻（UTC RFC3339 毫秒，来自 `skill_registry`）。
    ///
    /// `None` = 这个技能从来没有被挑进过候选清单（老库升级上来的技能、或只在检索/
    /// 读取里出现过）。序列化成 `null`，不是空串——前端可以据此区分「没有登记」与
    /// 「登记了但是空」。
    pub first_seen_at: Option<String>,
}

/// 复盘名单里的一条：被挑中过、却一次都没读过的技能。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageGap {
    pub skill: String,
    /// 窗口里被挑中的次数（原样带出，方便人读「挑中 3 读 0」）。
    pub picked: i64,
    /// 窗口里真正读过正文的次数。
    pub read: i64,
    /// `picked - read`，恒 `> 0`（等于 [`SkillUsageRow::unread`]）。
    pub gap: i64,
    /// 新旧判定：`"newcomer"`（首见在窗口内，或没有登记）或 `"stale"`（首见在窗口之前）。
    ///
    /// 同一个 `gap` 数字，两种处置：newcomer 再等几轮，stale 该改说明或换掉。
    pub kind: String,
    /// 描述是否短于 `THIN_DESCRIPTION_CHARS`（与 `SkillSummary::thin_description` 同口径）。
    ///
    /// 这是同一个缺口数字的**已知原因**：清单里只有「起草文档」四个字，模型没足够信息
    /// 判断该不该用它，漏读就不奇怪。技能库里查不到这个技能（只有台账、没有目录）时为
    /// `false`——「不知道」不等于「描述有问题」。
    pub thin_description: bool,
}

/// 窗口合计：三列之和 + 不同技能数 + 复盘技能数 + 其中新来的个数 + 其中描述薄的个数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageTotals {
    pub picked: i64,
    pub searched: i64,
    pub read: i64,
    /// 窗口里被白名单挡掉的次数合计（全量，与 `items` 同一次扫描算出）。
    pub blocked: i64,
    /// 窗口里出现过的不同技能数（不是行数）。
    pub skills: i64,
    /// `unread > 0` 的技能总数（**不受** [`SKILL_USAGE_GAPS_MAX`] 截断影响）。
    pub gaps: i64,
    /// `gaps` 里 `kind == "newcomer"` 的个数（同样是全量，不受 20 条截断影响）。
    pub newcomers: i64,
    /// `gaps` 里 `thin_description` 为真的个数（同样是全量，不受 20 条截断影响）。
    pub thin_gaps: i64,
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
    /// 复盘名单：`unread > 0` 的技能，按 `gap` 降序、同 `gap` 时描述薄的在前、
    /// 再按 `skill` 升序，最多 [`SKILL_USAGE_GAPS_MAX`] 条（空窗口时是空数组，不是 `null`）。
    pub gaps: Vec<SkillUsageGap>,
    pub totals: SkillUsageTotals,
}

/// 复盘名单的一页（0.86.0）。
///
/// 只描述**名单**这一块：`items` 与 `totals` 仍在 [`SkillUsageSummary`] 里，且永远是
/// 全量——分页只决定「这次看第几条到第几条」，不动账。所以 `matched` 不是
/// `totals.gaps` 的别名：`thin_only = true` 时名单被筛过，只有 `matched` 跟着筛。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsagePage {
    /// 排序后的第 `offset..offset + limit` 条；`offset` 越界时是空数组（不是错误）。
    pub gaps: Vec<SkillUsageGap>,
    /// 该视图下名单的总条数（`thin_only = true` 时等于 `totals.thin_gaps`）。
    ///
    /// 分页不改变它：客户端拿它算总页数，而不是拿 `totals` 再推一遍。
    pub matched: i64,
    /// `offset + gaps.len() < matched`：还有下一页。
    pub has_more: bool,
    /// 本次生效的页长（API 层保证 1–200；缺省见 [`gap_limit`]）。
    pub limit: usize,
    /// 本次生效的起点（回显入参，越界时也原样回显）。
    pub offset: usize,
}

const UPSERT: &str = r#"
INSERT INTO skill_usage_daily(day, skill, picked, searched, read, blocked, last_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
ON CONFLICT(day, skill) DO UPDATE SET
    picked   = picked + excluded.picked,
    searched = searched + excluded.searched,
    read     = read + excluded.read,
    blocked  = blocked + excluded.blocked,
    last_at  = excluded.last_at
"#;

const LIST: &str = r#"
SELECT skill,
       COALESCE(SUM(picked), 0)   AS picked,
       COALESCE(SUM(searched), 0) AS searched,
       COALESCE(SUM(read), 0)     AS read,
       COALESCE(SUM(blocked), 0)  AS blocked,
       MAX(last_at)               AS last_at
FROM skill_usage_daily
WHERE day >= ?1
GROUP BY skill
ORDER BY (COALESCE(SUM(picked), 0) + COALESCE(SUM(searched), 0) + COALESCE(SUM(read), 0)) DESC,
         skill ASC
"#;

/// 首见登记：只在没有行时写入 `first_seen_at`，有行时**只**刷新 `last_seen_at`。
///
/// `?2` 用了两次（`first_seen_at` 与 `last_seen_at` 首次同值），SQLite 允许编号参数
/// 重复引用，不用把时间戳绑两遍。
const TOUCH_SEEN: &str = r#"
INSERT INTO skill_registry(skill, first_seen_at, last_seen_at)
VALUES (?1, ?2, ?2)
ON CONFLICT(skill) DO UPDATE SET last_seen_at = excluded.last_seen_at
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

/// 窗口起点（UTC `YYYY-MM-DD`，含当天）：`days` 夹到 1–365 后往前数 `days - 1` 天。
///
/// 这是「`since` 与台账同口径」的唯一出处：[`Store::skill_usage_window`] 用它算查询下界，
/// CLI 在没有台账文件时也用它——只报一个日期，不值得为了它开一次库。两处共用，
/// 才不会出现「CLI 说 7 天、台账按 6 天算」这种只有跨月才暴露的偏差。
pub fn since_day(days: i64) -> String {
    utc_day_before(days.clamp(SKILL_USAGE_DAYS_MIN, SKILL_USAGE_DAYS_MAX) - 1)
}

fn row_to_usage(row: &Row<'_>) -> rusqlite::Result<SkillUsageRow> {
    let picked: i64 = row.get("picked")?;
    let read: i64 = row.get("read")?;
    Ok(SkillUsageRow {
        skill: row.get("skill")?,
        picked,
        searched: row.get("searched")?,
        read,
        blocked: row.get("blocked")?,
        unread: unread_of(picked, read),
        last_at: row.get("last_at")?,
        // 首见不在台账里，聚合完再回查一次 `skill_registry` 补上。
        first_seen_at: None,
    })
}

/// 一次回查窗口内所有技能的首见时间：`skill -> first_seen_at`。
///
/// 只有一次查询（`WHERE skill IN (...)`，走主键），不是每个技能一次——`items` 里最多
/// 是「窗口天数 × 技能数」行，逐个查会把读接口变成 N+1。
/// 空 `skills` 直接返回空表，连 SQL 都不拼。
fn first_seen_map(conn: &rusqlite::Connection, skills: &[&str]) -> Result<HashMap<String, String>> {
    if skills.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = std::iter::repeat_n("?", skills.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql =
        format!("SELECT skill, first_seen_at FROM skill_registry WHERE skill IN ({placeholders})");
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(skills.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_err)?;
    let mut out = HashMap::with_capacity(skills.len());
    for row in rows {
        let (skill, first_seen_at) = row.map_err(db_err)?;
        out.insert(skill, first_seen_at);
    }
    Ok(out)
}

/// 新旧判定：`first_seen_at` 的日期前缀 `>= since`（或没有登记）就是 newcomer。
///
/// 只比 `YYYY-MM-DD` 前缀（前 10 个字节），不解析时间也不换算时区：`since` 与
/// `first_seen_at` 都是 UTC，同一天的两个字符串前缀必然相等。短于 10 个字节的脏值
/// 按「没有登记」处理——宁可多报一个新来的，也不要让一条脏数据把老技能判死。
fn kind_of(first_seen_at: Option<&str>, since: &str) -> &'static str {
    match first_seen_at.and_then(|seen| seen.get(..10)) {
        Some(day) if day >= since => SKILL_USAGE_KIND_NEWCOMER,
        Some(_) => SKILL_USAGE_KIND_STALE,
        None => SKILL_USAGE_KIND_NEWCOMER,
    }
}

/// 「被挑中却没读过」的次数：`picked - read`，负数按 0。
///
/// 负数只可能来自被直改过的库（读一条不存在于台账里的记录之类）。与其让它去抵掉别的
/// 技能的缺口、或者把总数算成负的，不如就地压成 0——这一列是给复盘看的信号，不是账本。
fn unread_of(picked: i64, read: i64) -> i64 {
    (picked - read).max(0)
}

/// 从已聚合的 `items` 算复盘名单与计数：
/// `(gaps, totals.gaps, totals.newcomers, totals.thin_gaps)`。
///
/// 纯函数、不碰库：窗口口径（`day >= since` / `GROUP BY skill`）只由 [`LIST`] 定义一次，
/// 复盘跟着同一批行走，不会出现「主表说 read 了 3 次、复盘说没读」这种自相矛盾。
///
/// 排序：`gap` 降序 → 描述薄的在前 → `skill` 升序（名字稳定，两天的报表能对着看）。
/// 「薄在前」在同 `gap` 时才生效：它比不薄的多一个**已知原因**，先看它更省事。
/// 三个计数都在筛选**之前**算：`totals` 回答「一共有几个」，数组回答「先看哪几个」。
///
/// `thin_only = true` 只过滤**返回的数组**：先把全量数数完，再 `retain` 薄条目。
/// 反过来（先筛再数）会让 `totals.thinGaps` 之类跟着视图走——那是把分母做成了入参的
/// 函数，页面上的「一共 N 个」会莫名其妙地缩水。
///
/// **不截断**：返回的是完整排序名单，长度即该视图下的 `matched`；截断（未分页调用的
/// 20/50 条上限）与切片（`offset..offset + limit`）都由 [`Store::skill_usage_window`]
/// 在这同一份 vec 上做——分页和旧数组必须切同一份，否则「第一页」和「前 20 条」会各排各的。
///
/// `thin` 是「技能名 → 描述是否过短」，由调用方一次性查好（见
/// [`thin_description_map`]）；缺项按「未知 = 不薄」处理，不让台账里孤立的名字
/// 伪造出一个已知原因。
fn gaps_all(
    items: &[SkillUsageRow],
    since: &str,
    thin: &HashMap<String, bool>,
    thin_only: bool,
) -> (Vec<SkillUsageGap>, i64, i64, i64) {
    let mut gaps: Vec<SkillUsageGap> = items
        .iter()
        .filter(|item| item.unread > 0)
        .map(|item| SkillUsageGap {
            skill: item.skill.clone(),
            picked: item.picked,
            read: item.read,
            gap: item.unread,
            kind: kind_of(item.first_seen_at.as_deref(), since).to_string(),
            thin_description: thin.get(&item.skill).copied().unwrap_or(false),
        })
        .collect();
    // 先记住全量，再筛选：`totals` 回答「有几个」，开关只决定数组给谁看。
    let total = gaps.len() as i64;
    let newcomers = gaps
        .iter()
        .filter(|gap| gap.kind == SKILL_USAGE_KIND_NEWCOMER)
        .count() as i64;
    let thin_gaps = gaps.iter().filter(|gap| gap.thin_description).count() as i64;
    if thin_only {
        gaps.retain(|gap| gap.thin_description);
    }
    gaps.sort_by(|a, b| {
        b.gap
            .cmp(&a.gap)
            .then_with(|| b.thin_description.cmp(&a.thin_description))
            .then_with(|| a.skill.cmp(&b.skill))
    });
    (gaps, total, newcomers, thin_gaps)
}

/// 一次性读出「技能名 → 描述是否过短」，给复盘名单标已知原因。
///
/// `SkillStore::list()` 只解析 frontmatter（`thinDescription` 在那里顺手算好），一次目录
/// 扫描就够；**不要**退化成「每条 gap 读一次正文」——`items` 在长窗口里可能上千行。
///
/// 目录不存在时 `list()` 返回空 vec（不是错误），所有技能按「不薄」处理；真读失败也
/// 只 `warn` 后返回空表：这是加分信息，判不出来时不能反过来断言描述有问题，更不能让
/// 复盘接口 500。
fn thin_description_map(root: &Path) -> HashMap<String, bool> {
    match SkillStore::new(root).list() {
        Ok(items) => items
            .into_iter()
            .map(|item| (item.name, item.thin_description))
            .collect(),
        Err(err) => {
            tracing::warn!(
                root = %root.display(),
                %err,
                "读技能目录失败，复盘一律按「描述不短」处理"
            );
            HashMap::new()
        }
    }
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
                    let (picked, searched, read, blocked) = kind.counts();
                    stmt.execute(params![
                        &day, skill, picked, searched, read, blocked, &last_at
                    ])
                    .map_err(db_err)?;
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 首见登记：一个写事务里对每个名字做 upsert，**只增不改 `first_seen_at`**。
    ///
    /// 与 [`Store::bump_skill_usage`] 同一口径：空切片直接 `Ok`（不碰库）、非法技能名
    /// 跳过、失败由调用方 `warn` 掉——这是旁路观测，不该让一轮对话失败。
    ///
    /// 调用点只有一个：[`crate::SkillStore`] 之外没有写入口，`render_skills` 在挑中
    /// 技能之后与 `bump_skill_usage(Picked)` 并排调用。**不要挪到搜索路径**：那会把
    /// 首见提前到「第一次被搜到」，而搜到不等于进过候选清单。
    pub async fn touch_skill_seen(&self, names: &[&str]) -> Result<()> {
        let rows: Vec<String> = names
            .iter()
            .filter(|name| SkillStore::is_valid_name(name))
            .map(|name| (*name).to_string())
            .collect();
        if rows.is_empty() {
            return Ok(());
        }
        let now = time::now_iso();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            {
                let mut stmt = tx.prepare_cached(TOUCH_SEEN).map_err(db_err)?;
                for skill in &rows {
                    stmt.execute(params![skill, &now]).map_err(db_err)?;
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
    /// 首见时间在同一把锁里再回查一次 `skill_registry`（一次 `IN (...)`，不是 N+1）。
    /// 描述体检同样在算 `gaps` 之前一次性取（[`thin_description_map`]，一次 `list()`），
    /// 失败按「不薄」处理——复盘不是体检，不能因为它 500。
    ///
    /// 就是 [`Store::skill_usage_filtered`]`(days, false)`：保留这个签名，因为 CLI
    /// 只要全量名单，不该被迫知道筛选开关的存在。
    pub async fn skill_usage(&self, days: i64) -> Result<SkillUsageSummary> {
        self.skill_usage_filtered(days, false).await
    }

    /// 未分页的旧口径：`gaps` 截到当前视图的缺省页长（20 / 50），`offset = 0`。
    ///
    /// **筛选只作用于 `gaps[]`**：`totals` 与 `items` 永远全量。理由见模块文档
    /// 「只看薄缺口」一节——`totals` 是分母/健康度，跟着视图跳变会让人以为数据丢了。
    /// 截断发生在筛选之后，所以「薄缺口有 75 个」时这个数组给你前 50 条，
    /// `totals.thinGaps` 仍然告诉你 75。
    ///
    /// 它只是 [`Store::skill_usage_window`] 的摘要那一半：CLI 和人读表格不该被迫知道
    /// 分页参数的存在，签名因此一个字节都没变。
    pub async fn skill_usage_filtered(
        &self,
        days: i64,
        thin_only: bool,
    ) -> Result<SkillUsageSummary> {
        let (summary, _page) = self
            .skill_usage_window(days, thin_only, gap_limit(thin_only), 0)
            .await?;
        Ok(summary)
    }

    /// 复盘名单的一页（0.86.0）：`gaps` 是排序后的第 `offset..offset + limit` 条。
    ///
    /// 唯一的「翻页」入口。`limit` 由调用方保证在 `1..=SKILL_USAGE_PAGE_LIMIT_MAX`
    /// 内（API 层校验并 400，库层不 clamp）；`offset` 越界**不是错误**：回空数组、
    /// `has_more = false`，`matched` 照旧告诉你一共有几条，客户端据此退到最后一页。
    pub async fn skill_usage_page(
        &self,
        days: i64,
        thin_only: bool,
        limit: usize,
        offset: usize,
    ) -> Result<SkillUsagePage> {
        let (_summary, page) = self
            .skill_usage_window(days, thin_only, limit, offset)
            .await?;
        Ok(page)
    }

    /// 窗口读的唯一实现：一次扫描同时给出摘要（旧口径）与那一页名单。
    ///
    /// 两个入口共用它，是为了让「未分页的 `gaps[]`」和「第一页」切**同一份**排好序的
    /// vec——各自算一次的小实现很容易在排序的次键上分叉。`totals` 与 `items` 与分页
    /// 完全无关：先把全量数完，再切名单。
    pub async fn skill_usage_window(
        &self,
        days: i64,
        thin_only: bool,
        limit: usize,
        offset: usize,
    ) -> Result<(SkillUsageSummary, SkillUsagePage)> {
        let days = days.clamp(SKILL_USAGE_DAYS_MIN, SKILL_USAGE_DAYS_MAX);
        let since = since_day(days);
        let since_for_query = since.clone();
        // 技能库与库文件同属一个数据目录（`<data_dir>/lumen.db` + `<data_dir>/skills`）；
        // 没有父目录的怪路径按「读不到技能库」处理，所有技能判为不薄。
        let skills_root = self.path().parent().map(|dir| dir.join("skills"));
        // 旧数组的长度上限，同时也是 `limit` 的缺省值（见 [`gap_limit`]）。
        let cap = gap_limit(thin_only);
        self.call(move |conn| {
            let mut stmt = conn.prepare(LIST).map_err(db_err)?;
            let mut items = stmt
                .query_map(params![since_for_query], row_to_usage)
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            let names: Vec<&str> = items.iter().map(|item| item.skill.as_str()).collect();
            let seen = first_seen_map(conn, &names)?;
            for item in &mut items {
                item.first_seen_at = seen.get(&item.skill).cloned();
            }
            let thin = match skills_root.as_deref() {
                Some(root) => thin_description_map(root),
                None => HashMap::new(),
            };
            let (all_gaps, gap_count, newcomers, thin_gaps) =
                gaps_all(&items, &since, &thin, thin_only);
            let totals = SkillUsageTotals {
                picked: items.iter().map(|item| item.picked).sum(),
                searched: items.iter().map(|item| item.searched).sum(),
                read: items.iter().map(|item| item.read).sum(),
                blocked: items.iter().map(|item| item.blocked).sum(),
                skills: items.len() as i64,
                gaps: gap_count,
                newcomers,
                thin_gaps,
            };
            // 名单只有一份：旧数组取前 `cap` 条，这一页取 `offset..offset + limit`。
            // `matched` 数的是**筛选后**的全长（`thin_only` 时 = `totals.thin_gaps`）。
            let matched = all_gaps.len() as i64;
            let start = offset.min(all_gaps.len());
            let end = start.saturating_add(limit).min(all_gaps.len());
            let summary_gaps: Vec<SkillUsageGap> = all_gaps.iter().take(cap).cloned().collect();
            let page_gaps: Vec<SkillUsageGap> = all_gaps[start..end].to_vec();
            let has_more = end < all_gaps.len();
            let summary = SkillUsageSummary {
                days,
                since,
                items,
                gaps: summary_gaps,
                totals,
            };
            let page = SkillUsagePage {
                gaps: page_gaps,
                matched,
                has_more,
                limit,
                offset,
            };
            Ok((summary, page))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.85.0 及之前的 `gaps[]` 口径：同一份排序，截到当前视图的上限（20 / 50）。
    ///
    /// 截断已经从纯函数里搬进了 [`Store::skill_usage_window`]（它要跟分页切同一份
    /// 名单），这里留一个薄包装，好让 0.81–0.85 的用例继续断言「数组上限」，而不用
    /// 逐条改写成 `gaps_all(..).0.truncate(..)`。
    fn gaps_from(
        items: &[SkillUsageRow],
        since: &str,
        thin: &HashMap<String, bool>,
        thin_only: bool,
    ) -> (Vec<SkillUsageGap>, i64, i64, i64) {
        let (mut gaps, total, newcomers, thin_gaps) = gaps_all(items, since, thin, thin_only);
        gaps.truncate(gap_limit(thin_only));
        (gaps, total, newcomers, thin_gaps)
    }

    fn row(skill: &str, picked: i64, read: i64) -> SkillUsageRow {
        SkillUsageRow {
            skill: skill.to_string(),
            picked,
            searched: 0,
            read,
            blocked: 0,
            unread: unread_of(picked, read),
            last_at: "2026-01-01T00:00:00.000Z".to_string(),
            first_seen_at: None,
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
    fn kind_of_treats_missing_and_same_day_as_newcomer() {
        let since = "2026-03-01";
        // 没有登记 → newcomer（升级前的老技能也走这条路，见模块文档）。
        assert_eq!(kind_of(None, since), SKILL_USAGE_KIND_NEWCOMER);
        // 首见当天（前缀与 since 相同）→ 窗口内。
        assert_eq!(
            kind_of(Some("2026-03-01T23:59:59.999Z"), since),
            SKILL_USAGE_KIND_NEWCOMER
        );
        // 窗口内更晚的一天 → 还是 newcomer。
        assert_eq!(
            kind_of(Some("2026-03-05T00:00:00.000Z"), since),
            SKILL_USAGE_KIND_NEWCOMER
        );
        // 早一天就是窗口外，哪怕只差一秒。
        assert_eq!(
            kind_of(Some("2026-02-28T23:59:59.999Z"), since),
            SKILL_USAGE_KIND_STALE
        );
        // 过短的脏值按「没有登记」处理：宁可多报一个新来的，也不误判成老技能。
        assert_eq!(kind_of(Some("2026-03"), since), SKILL_USAGE_KIND_NEWCOMER);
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

        let (gaps, total, newcomers, _thin_gaps) =
            gaps_from(&items, "2026-01-01", &HashMap::new(), false);
        // totals 数的是全部 gap>0 的技能，不受 20 条上限影响。
        assert_eq!(total, 21, "gap>0 的技能共 21 个");
        // 这批全都没有登记，所以 newcomers 也应该是全量 21，而不是截断后的 20。
        assert_eq!(newcomers, 21, "newcomers 同样不受 20 条上限影响");
        assert_eq!(gaps.len(), SKILL_USAGE_GAPS_MAX, "数组截到 20 条");
        assert_eq!(gaps[0].skill, "gap-20", "gap 最大的排最前");
        assert_eq!(gaps[0].gap, 9);
        assert_eq!(gaps[0].kind, SKILL_USAGE_KIND_NEWCOMER);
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

    #[test]
    fn gaps_from_splits_newcomers_by_first_seen() {
        let mut items = vec![row("old", 3, 0), row("fresh", 2, 0)];
        items[0].first_seen_at = Some("2026-01-01T00:00:00.000Z".to_string());
        items[1].first_seen_at = Some("2026-03-02T00:00:00.000Z".to_string());

        let (gaps, total, newcomers, _thin_gaps) =
            gaps_from(&items, "2026-03-01", &HashMap::new(), false);
        assert_eq!(total, 2);
        assert_eq!(newcomers, 1, "只有 fresh 落在窗口内");
        assert_eq!(gaps[0].skill, "old", "gap 大的排前面");
        assert_eq!(gaps[0].kind, SKILL_USAGE_KIND_STALE);
        assert_eq!(gaps[1].kind, SKILL_USAGE_KIND_NEWCOMER);
    }

    /// 同 `gap` 时描述薄的排前面，再按名字升序；薄是「已知原因」，不是新的一档。
    #[test]
    fn gaps_from_puts_thin_first_only_within_same_gap() {
        // 插入顺序与期望顺序全都不同：结果只能由 (gap desc, thin first, skill asc) 决定。
        let items = vec![
            row("z-thin", 3, 0),
            row("a-fat", 3, 0),
            row("m-fat", 3, 0),
            // 描述薄，但缺口更小：仍然排在三者之后。
            row("b-thin-small", 1, 0),
        ];
        let thin = HashMap::from([
            ("z-thin".to_string(), true),
            ("b-thin-small".to_string(), true),
        ]);

        let (gaps, total, _newcomers, thin_gaps) = gaps_from(&items, "2026-01-01", &thin, false);
        assert_eq!(total, 4);
        assert_eq!(thin_gaps, 2, "thinGaps 数的是全部 gap 里的薄描述条数");
        let order: Vec<&str> = gaps.iter().map(|gap| gap.skill.as_str()).collect();
        assert_eq!(
            order,
            vec!["z-thin", "a-fat", "m-fat", "b-thin-small"],
            "同 gap 薄在前，其余按名字升序；薄不能盖过 gap 大小"
        );
        assert!(gaps[0].thin_description, "z-thin 应被标成描述薄");
        assert!(!gaps[1].thin_description, "a-fat 不在 thin 表里 → 不薄");
    }

    /// 技能库查不到（只有台账、没有目录）时按「未知 = 不薄」：不伪造已知原因。
    #[test]
    fn gaps_from_treats_missing_thin_entry_as_not_thin() {
        let items = vec![row("orphan", 2, 0)];
        let (gaps, _total, _newcomers, thin_gaps) =
            gaps_from(&items, "2026-01-01", &HashMap::new(), false);
        assert!(!gaps[0].thin_description);
        assert_eq!(thin_gaps, 0);
    }

    // ---- 0.85.0：只看薄缺口 ----
    //
    // 三个用例共用一件事：**开关只换数组，不换计数**。它们直接喂 `gaps_from`，
    // 因为「筛选发生在计数之后」是纯函数里的顺序问题，不需要建库就能钉住。

    /// 2 薄 + 1 不薄：筛选后名单只剩 2 条，而 `totals` 仍是全量的 3 / 2。
    #[test]
    fn thin_only_keeps_only_thin_gaps_but_full_totals() {
        let items = vec![
            // 不薄的缺口最大：不筛时排第一，筛掉它才是这次开关的意义。
            row("fat-big", 5, 0),
            row("thin-a", 2, 0),
            row("thin-b", 1, 0),
        ];
        let thin = HashMap::from([("thin-a".to_string(), true), ("thin-b".to_string(), true)]);

        let (all, all_total, _all_newcomers, all_thin) =
            gaps_from(&items, "2026-01-01", &thin, false);
        assert_eq!(all.len(), 3, "不筛时三条都在");
        assert_eq!(all_total, 3);
        assert_eq!(all_thin, 2);

        let (only_thin, total, _newcomers, thin_gaps) =
            gaps_from(&items, "2026-01-01", &thin, true);
        assert_eq!(only_thin.len(), 2, "筛选后只留两条薄缺口（fat-big 被滤掉）");
        let names: Vec<&str> = only_thin.iter().map(|gap| gap.skill.as_str()).collect();
        assert_eq!(names, vec!["thin-a", "thin-b"], "顺序仍是 gap 降序");
        assert!(
            only_thin.iter().all(|gap| gap.thin_description),
            "名单里不该混进不薄的条目"
        );
        // 关键：分母不跟着视图走。
        assert_eq!(total, 3, "totals.gaps 仍是全量的 3");
        assert_eq!(thin_gaps, 2, "totals.thinGaps 仍是全量的 2");
    }

    /// 60 个薄缺口：薄视图截到 50 条，`totals.thinGaps` 仍是 60。
    ///
    /// 这就是「薄但排在第 21 名之后」那批缺口的下场：全量视图一次只给 20 条，
    /// `thinOnly=1` 把上限放到 50，仍有余量时不会静默丢尾巴。
    #[test]
    fn thin_only_uses_the_wider_cap() {
        // 薄视图的上限比全量视图宽：筛选后的名单本身窄，卡 20 条会让薄缺口多的
        // 新库永远看不全——那正是这个开关要解决的问题。
        let items: Vec<SkillUsageRow> = (0..60)
            .map(|index| row(&format!("thin-{index:02}"), 1, 0))
            .collect();
        let thin: HashMap<String, bool> = items
            .iter()
            .map(|item| (item.skill.clone(), true))
            .collect();

        let (gaps, total, _newcomers, thin_gaps) = gaps_from(&items, "2026-01-01", &thin, true);
        assert_eq!(gaps.len(), SKILL_USAGE_THIN_GAPS_MAX, "薄视图截到 50 条");
        // 常量关系写成编译期断言：两个上限改反了，编到测试就该炸。
        const _: () = assert!(SKILL_USAGE_THIN_GAPS_MAX > SKILL_USAGE_GAPS_MAX);
        assert_eq!(gaps[0].skill, "thin-00");
        assert_eq!(gaps[49].skill, "thin-49", "留的是排序后的前 50 条");
        assert_eq!(total, 60, "totals.gaps 是全量 60");
        assert_eq!(thin_gaps, 60, "totals.thinGaps 是全量 60，不受截断影响");

        // 不筛时仍是 20 条：两个上限各管各的。
        let (all, _, _, _) = gaps_from(&items, "2026-01-01", &thin, false);
        assert_eq!(all.len(), SKILL_USAGE_GAPS_MAX, "全量视图仍是 20 条");
    }

    /// 一个薄缺口都没有时：名单是空数组（不是 null、也不是全量回退）。
    #[test]
    fn thin_only_without_thin_gaps_is_empty() {
        let items = vec![row("fat-a", 3, 0), row("fat-b", 1, 0)];

        let (gaps, total, _newcomers, thin_gaps) =
            gaps_from(&items, "2026-01-01", &HashMap::new(), true);
        assert!(gaps.is_empty(), "没有薄缺口时不该回退成全量名单");
        assert_eq!(total, 2, "totals.gaps 仍说有两个缺口");
        assert_eq!(thin_gaps, 0);
    }

    // ---- 0.86.0：名单分页（真库，因为窗口按 `day >= since` 过滤，只能用今天的行）----

    /// 一次测试用的临时数据目录：`<tmp>/lumen.db` + `<tmp>/skills/<name>/SKILL.md`。
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "lumen-store-usage-page-{}",
                lumen_core::ids::new_id()
            ));
            std::fs::create_dir_all(&path).expect("建临时目录");
            Self(path)
        }

        fn store(&self) -> Store {
            Store::open(self.0.join("lumen.db")).expect("开库")
        }

        /// 写一个技能文件：描述长度决定它算不算「薄」（`trim` 后 < 12 字符）。
        fn skill(&self, name: &str, description: &str) {
            let dir = self.0.join("skills").join(name);
            std::fs::create_dir_all(&dir).expect("建技能目录");
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {description}\n---\n\n正文\n"),
            )
            .expect("写 SKILL.md");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 每个名字各被挑中一次：`gap = 1`，于是名单顺序只剩「薄在前、再按名字」。
    async fn pick_once(store: &Store, names: &[String]) {
        let entries: Vec<(&str, SkillUsageKind)> = names
            .iter()
            .map(|name| (name.as_str(), SkillUsageKind::Picked))
            .collect();
        store.bump_skill_usage(&entries).await.expect("写台账");
    }

    /// 25 条名单、limit=10：三次翻页拿到 10/10/5，`has_more` 是 true/true/false，
    /// `matched` 全程 25（分页不改总数）。
    #[tokio::test]
    async fn page_walks_the_whole_list() {
        let dir = TempDir::new();
        let store = dir.store();
        let names: Vec<String> = (0..25).map(|index| format!("gap-{index:02}")).collect();
        pick_once(&store, &names).await;

        let mut walked: Vec<String> = Vec::new();
        let mut shapes: Vec<(usize, bool)> = Vec::new();
        for offset in [0, 10, 20] {
            let page = store
                .skill_usage_page(7, false, 10, offset)
                .await
                .expect("翻页");
            assert_eq!(page.matched, 25, "offset={offset} 时 matched 该是视图全量");
            assert_eq!((page.limit, page.offset), (10, offset), "回显入参");
            shapes.push((page.gaps.len(), page.has_more));
            walked.extend(page.gaps.into_iter().map(|gap| gap.skill));
        }
        assert_eq!(
            shapes,
            vec![(10, true), (10, true), (5, false)],
            "10 + 10 + 5，最后一页收尾"
        );
        assert_eq!(walked, names, "三页拼起来正好是整份名单，不重不漏");
    }

    /// `offset` 超过 `matched`：空数组、`has_more = false`、`matched` 照旧 25——
    /// 翻页是幂等读，翻过头不是错误。
    #[tokio::test]
    async fn page_offset_past_the_end_is_empty() {
        let dir = TempDir::new();
        let store = dir.store();
        let names: Vec<String> = (0..25).map(|index| format!("gap-{index:02}")).collect();
        pick_once(&store, &names).await;

        let page = store
            .skill_usage_page(7, false, 10, 30)
            .await
            .expect("越界不该是错误");
        assert!(page.gaps.is_empty(), "越界回空数组");
        assert!(!page.has_more, "没东西可翻了");
        assert_eq!(page.matched, 25, "总数照旧，客户端能据此退回最后一页");
        assert_eq!(page.offset, 30, "越界也原样回显");
    }

    /// 薄视图的 `matched` 跟的是 `thin_gaps`（3），不是全量（5）：3 薄 + 2 不薄，
    /// limit=2 翻两页拿到 2 + 1。
    #[tokio::test]
    async fn thin_page_uses_thin_matched() {
        let dir = TempDir::new();
        let store = dir.store();
        for name in ["thin-a", "thin-b", "thin-c"] {
            dir.skill(name, "起草");
        }
        for name in ["fat-a", "fat-b"] {
            dir.skill(name, "把会议记录整理成带负责人的待办清单");
        }
        let names: Vec<String> = ["thin-a", "thin-b", "thin-c", "fat-a", "fat-b"]
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        pick_once(&store, &names).await;

        let first = store
            .skill_usage_page(7, true, 2, 0)
            .await
            .expect("薄视图第一页");
        assert_eq!(first.matched, 3, "薄视图的 matched 是 thin_gaps，不是 5");
        assert_eq!(
            first
                .gaps
                .iter()
                .map(|gap| gap.skill.as_str())
                .collect::<Vec<_>>(),
            vec!["thin-a", "thin-b"],
            "同 gap 时薄的在前、再按名字"
        );
        assert!(first.has_more);

        let second = store
            .skill_usage_page(7, true, 2, 2)
            .await
            .expect("薄视图第二页");
        assert_eq!(second.matched, 3);
        assert_eq!(
            second
                .gaps
                .iter()
                .map(|gap| gap.skill.as_str())
                .collect::<Vec<_>>(),
            vec!["thin-c"]
        );
        assert!(!second.has_more, "3 条薄缺口，第二页就到底");

        let unpaged = store
            .skill_usage_filtered(7, true)
            .await
            .expect("未分页薄视图");
        assert_eq!(unpaged.totals.thin_gaps, 3, "totals 里的分母照旧全量");
        assert_eq!(
            unpaged.gaps.len(),
            3,
            "未分页时数组就是整份（没到 50 条上限）"
        );

        let full = store
            .skill_usage_page(7, false, 10, 0)
            .await
            .expect("全量视图");
        assert_eq!(full.matched, 5, "换回全量视图，matched 是 5");
    }

    /// 分页只切名单：同一次窗口里 `totals` 整对象相等，`items` 逐条相等，
    /// 未分页的 `gaps` 仍截到 20 条。
    #[tokio::test]
    async fn page_does_not_change_totals() {
        let dir = TempDir::new();
        let store = dir.store();
        let names: Vec<String> = (0..25).map(|index| format!("gap-{index:02}")).collect();
        pick_once(&store, &names).await;
        // 让两条各读一次：`read` 进账、`unread` 归零，另有 23 条留在名单里。
        store
            .bump_skill_usage(&[
                ("gap-00", SkillUsageKind::Read),
                ("gap-01", SkillUsageKind::Read),
            ])
            .await
            .expect("写 read");

        let whole = store.skill_usage_filtered(7, false).await.expect("不分页");
        let (summary, page) = store
            .skill_usage_window(7, false, 4, 8)
            .await
            .expect("分页");

        assert_eq!(
            summary.totals, whole.totals,
            "totals 整对象相等（分页不碰账）"
        );
        assert_eq!(summary.items, whole.items, "items 也不受影响");
        assert_eq!(summary.gaps, whole.gaps, "旧口径仍是前 20 条，不看 limit");
        assert_eq!(whole.gaps.len(), 20, "未分页仍截到 SKILL_USAGE_GAPS_MAX");
        assert_eq!(
            page.matched, whole.totals.gaps,
            "全量视图里 matched == totals.gaps"
        );
        assert_eq!(page.limit, 4);
        assert_eq!(
            page.gaps,
            whole.gaps[8..12].to_vec(),
            "这一页就是同一份排序的第 8–11 条"
        );
        assert!(page.has_more, "23 条里翻到第 12 条，后面还有");
    }

    // ---- 0.89.0：被白名单挡掉的那一列（迁移 v18） ----
    //
    // 三个用例都建真库、走真 SQL：这列的风险全在 `ON CONFLICT DO UPDATE` 的写法上
    // （写成覆盖就把这一天的早先计数抹了），纯函数测不出来。

    /// 同一天两次 `Blocked` → 2；再补一次 `Picked` → `picked = 1`、`blocked = 2`。
    /// 两列各加各的，谁也不覆盖谁——这正是「逐列累加」要钉住的地方。
    #[tokio::test]
    async fn blocked_is_summed_not_replaced() {
        let dir = TempDir::new();
        let store = dir.store();
        store
            .bump_skill_usage(&[("wall", SkillUsageKind::Blocked)])
            .await
            .expect("第一次 blocked");
        store
            .bump_skill_usage(&[("wall", SkillUsageKind::Blocked)])
            .await
            .expect("第二次 blocked");
        store
            .bump_skill_usage(&[("wall", SkillUsageKind::Picked)])
            .await
            .expect("再记一次 picked");

        let summary = store.skill_usage_filtered(7, false).await.expect("读台账");
        let row = summary
            .items
            .iter()
            .find(|item| item.skill == "wall")
            .expect("wall 这一行该在");
        assert_eq!(row.blocked, 2, "两次 blocked 累加成 2，不是覆盖成 1");
        assert_eq!(row.picked, 1, "picked 自己累加，不被 blocked 覆盖");
        assert_eq!(row.searched, 0);
        assert_eq!(row.read, 0);
        assert_eq!(row.unread, 1, "unread 只看 picked-read，blocked 不参与");
        assert_eq!(summary.totals.blocked, 2, "totals.blocked 是各行之和");
        assert_eq!(summary.totals.picked, 1);
    }

    /// 只有 `blocked`、`picked` / `read` 为 0 → 复盘名单是空的。
    /// 「被挡掉」和「挑中没读」是两件事：前者模型连名字都没看见。
    #[tokio::test]
    async fn blocked_does_not_change_gaps() {
        let dir = TempDir::new();
        let store = dir.store();
        for _ in 0..5 {
            store
                .bump_skill_usage(&[("shut-out", SkillUsageKind::Blocked)])
                .await
                .expect("写 blocked");
        }

        let summary = store.skill_usage_filtered(7, false).await.expect("读台账");
        assert_eq!(summary.items.len(), 1, "台账里确实有一行");
        assert_eq!(summary.items[0].blocked, 5);
        assert_eq!(summary.items[0].unread, 0, "picked/read 都是 0 → 没有缺口");
        assert!(summary.gaps.is_empty(), "blocked 不进复盘名单");
        assert_eq!(summary.totals.gaps, 0);
        assert_eq!(summary.totals.newcomers, 0);
        assert_eq!(summary.totals.blocked, 5, "但 totals 照样数它");
    }

    /// 迁移 v18 之后老口径照旧：同一天两次 `Picked` 还是 2。
    #[tokio::test]
    async fn upsert_still_accumulates_after_v18() {
        let dir = TempDir::new();
        let store = dir.store();
        for _ in 0..2 {
            store
                .bump_skill_usage(&[("counted", SkillUsageKind::Picked)])
                .await
                .expect("写 picked");
        }

        let summary = store.skill_usage_filtered(7, false).await.expect("读台账");
        let row = &summary.items[0];
        assert_eq!(row.picked, 2, "两次 picked 累加成 2");
        assert_eq!(row.blocked, 0, "没写 blocked 就是 0（DEFAULT 也在起作用）");
    }
}
