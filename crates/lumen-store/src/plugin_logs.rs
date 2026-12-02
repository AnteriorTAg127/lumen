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
//! - **删除是显式的**：除了保留策略裁剪，只有 [`Store::clear_plugin_logs`] 能删；
//! - **筛选集中在一条 SQL 里**：[`PluginLogFilter`] 把「会话 / 等级阈值 / 时间窗口 /
//!   上一页游标」合成 [`Store::list_plugin_logs_filtered`] 的一条语句，每个条件都写成
//!   `(?n IS NULL OR …)`，所以「筛」与「不筛」共用同一份 SQL，不存在两份会走偏的实现。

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

/// 导出一次最多带走多少行（`GET /api/plugins/logs/export`）。
///
/// 导出不是翻页：它一次把「当前筛选下最新的一批」装进一个文件，交付给 Excel / 归档。
/// 上限放在这一层是因为**夹取发生在存储层**（[`Store::export_aggregate_logs`]），
/// 和 [`PLUGIN_LOG_FETCH_MAX`] 挡住页面分页是同一个道理；HTTP 端点那边的
/// `EXPORT_ROW_LIMIT` 直接取这个值，不另写一份数字。
pub const PLUGIN_LOG_EXPORT_MAX: i64 = 5000;

/// [`Store::export_aggregate_logs`] 一次最多抓的行数：比 [`PLUGIN_LOG_EXPORT_MAX`]
/// 多 1。和 [`PLUGIN_LOG_FETCH_MAX`] 同一个技巧——多出来的那一行只用来判断「还有
/// 没有更多」（响应头 `x-lumen-truncated: 1`），不会写进文件：`LIMIT` 加一就够，
/// 不用再补一条 `EXISTS` 查询。**夹取的上界必须是这个值**，否则端点拿
/// `rows + 1` 来探针会被夹回 `rows`，永远判不出截断。
pub const PLUGIN_LOG_EXPORT_FETCH_MAX: i64 = PLUGIN_LOG_EXPORT_MAX + 1;

/// 单条 `message` 的最大字符数。宿主在写库前按字符截断，保证一条日志不会因为
/// 插件打印了整个响应体而把表格撑爆；`Store` 不再二次截断（CLI 导入的历史数据
/// 应当保持原样）。
pub const PLUGIN_LOG_MESSAGE_MAX: usize = 2000;

/// 搜索词的字符数上限：超出的部分直接截掉（**不报错**），截断与否由
/// [`normalize_log_search`] 一并告诉调用方，好让 HTTP / CLI 在原样回显搜索词时
/// 标一个「已截断」。
///
/// 200 是个经验值：正常人的排错关键词是「某个错误码」「某个函数名」，两百字已经
/// 远超；再长基本是误把整段堆栈粘进了搜索框，而 `LIKE '%…%'` 的成本还跟模式长度
/// 线性相关（见 `docs/features/plugin-logs.md` 里的实测）。
pub const PLUGIN_LOG_SEARCH_MAX: usize = 200;

/// [`Store::plugin_log_sessions`] 单次最多返回的会话数。
pub const PLUGIN_LOG_SESSION_LIMIT_MAX: i64 = 50;

/// [`Store::plugin_log_sessions`] 的默认会话数（页面下拉一屏够用）。
pub const PLUGIN_LOG_SESSION_LIMIT: i64 = 20;

/// 未归属回合的显示名。`session_id` 用空串表示，页面据此把这一组当成「没有回合」。
pub const PLUGIN_LOG_ORPHAN_TITLE: &str = "(未归属回合)";

/// [`Store::list_plugin_logs_filtered`] 一次最多抓的行数：比 [`PLUGIN_LOG_PAGE_MAX`]
/// 多 1。多出来的那一行只用来判断「还有没有更早的」（`hasMore`），不会发给客户端——
/// `LIMIT` 加一就够，不用再补一条 `EXISTS` 查询。调用方自己把结果截到
/// [`PLUGIN_LOG_PAGE_MAX`]。
pub const PLUGIN_LOG_FETCH_MAX: i64 = PLUGIN_LOG_PAGE_MAX + 1;

/// 日志等级：`debug < info < warn < error`。
///
/// 表里的 `level` 是**归一过的裸字符串**（[`normalize_level`]），这个枚举只是给查询
/// 参数用的强类型视图：`min_level` 的语义是「≥ 该级别」，靠 [`LogLevel::rank`] 换算成
/// SQL 里的数字阈值。等级顺序只写在两处——这里的 `Ord` 派生和 [`FILTER_WHERE`] 里的
/// `CASE level …`，改一处就要同时改另一处。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// 四个等级，按严重程度从轻到重。错误文案、文档、下拉选项都按这个顺序列。
    pub const ALL: [LogLevel; 4] = [
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Warn,
        LogLevel::Error,
    ];

    /// 错误文案里给用户列的候选词。
    pub const NAMES: &'static str = "debug / info / warn / error";

    /// 解析查询参数里的等级名：大小写不敏感、容忍首尾空白；**其它一律 `None`**。
    ///
    /// 这里刻意不学写入路径的 [`normalize_level`]（那个把未知等级按 `info` 兜住）：
    /// 查询参数写错是用户手误，静默降级成 `info` 只会让人以为「warn 的日志没了」，
    /// 调用方拿到 `None` 应当回 400。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    /// 严重程度名次：`debug = 0` … `error = 3`（等于枚举的声明顺序）。
    pub fn rank(self) -> i64 {
        match self {
            Self::Debug => 0,
            Self::Info => 1,
            Self::Warn => 2,
            Self::Error => 3,
        }
    }
}

/// 一个插件**全量**日志的四级计数（`GET /api/plugins/{id}/logs` 的 `levels`）。
///
/// 这份计数**不受任何筛选影响**：它要是自己也被 `level=warn` 筛过，页面上的
/// 「≥ debug（4）」就永远只会显示非零的那一档，用户看不到「还有多少条 debug」；
/// 分页同理，翻第二页时计数不能跟着变。所以它由一条独立的
/// `SELECT level, COUNT(*) … GROUP BY level` 取，只按 `plugin_id` 收窄。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct PluginLogLevelCounts {
    pub debug: i64,
    pub info: i64,
    pub warn: i64,
    pub error: i64,
}

impl PluginLogLevelCounts {
    /// 把一行 `level -> count` 累加进来；`level` 先过 [`normalize_level`]，
    /// 所以历史脏值（比如手改库留下的 `fatal`）落在 `info`，四级之和永远等于总条数。
    pub fn add(&mut self, level: &str, count: i64) {
        match normalize_level(level) {
            "debug" => self.debug += count,
            "warn" => self.warn += count,
            "error" => self.error += count,
            _ => self.info += count,
        }
    }

    pub fn total(&self) -> i64 {
        self.debug + self.info + self.warn + self.error
    }

    /// 「≥ 该级别」的条数：页面下拉里「≥ warn」这一项直接显示它。
    pub fn at_least(&self, level: LogLevel) -> i64 {
        match level {
            LogLevel::Debug => self.total(),
            LogLevel::Info => self.info + self.warn + self.error,
            LogLevel::Warn => self.warn + self.error,
            LogLevel::Error => self.error,
        }
    }
}

/// 一次插件日志查询的全部筛选条件。
///
/// 构造时用 [`PluginLogFilter::for_plugin`] 拿默认值，再按需改字段：
///
/// ```
/// # use lumen_store::plugin_logs::{LogLevel, PluginLogFilter};
/// let filter = PluginLogFilter {
///     min_level: Some(LogLevel::Warn),
///     since: Some("2026-11-30T00:00:00.000Z".into()),
///     ..PluginLogFilter::for_plugin("hello")
/// };
/// # let _ = filter;
/// ```
///
/// 字段语义：
/// - `session_id`：`None` / 空白 = 不筛会话；
/// - `min_level`：**「≥ 该级别」**，`Some(Warn)` 等价于只看 `warn` + `error`；
/// - `since` / `until`：RFC3339，两端都含（`at >= since`、`at <= until`）；
/// - `search`：消息内容的子串（大小写不敏感，`%` / `_` 按**字面**匹配）。`None` /
///   空白 = 不搜索；超过 [`PLUGIN_LOG_SEARCH_MAX`] 的尾巴在入口截掉；
/// - `limit`：夹到 `1..=`[`PLUGIN_LOG_FETCH_MAX`]；
/// - `before_id`：游标，「只要这一条**更早**的」。它比较的是 `(at, id)` 这个二元组，
///   不是单纯的 id 大小——同毫秒的多条日志靠 `id DESC` 决胜负，游标沿用同一把尺子，
///   所以翻页既不重复也不漏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLogFilter {
    pub plugin_id: String,
    pub session_id: Option<String>,
    pub min_level: Option<LogLevel>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub search: Option<String>,
    pub limit: i64,
    pub before_id: Option<String>,
}

impl PluginLogFilter {
    /// 某插件的默认筛选：不限会话、不限等级、不限时间、不搜索、第一页从最新开始。
    pub fn for_plugin(plugin_id: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            session_id: None,
            min_level: None,
            since: None,
            until: None,
            search: None,
            limit: PLUGIN_LOG_PAGE_MAX,
            before_id: None,
        }
    }

    /// SQL 里的等级阈值（`?5`）：`None` 表示不筛。
    pub fn min_rank(&self) -> Option<i64> {
        self.min_level.map(LogLevel::rank)
    }

    /// 绑进 SQL 的 `LIKE` 模式（`?6`）：`None` 表示不搜索。
    ///
    /// 模式已经在 [`normalized`](Self::normalized) 里归一过，这里只加 `%…%` 并转义。
    fn search_pattern(&self) -> Option<String> {
        self.search.as_deref().map(like_pattern)
    }

    /// 入口归一：空白字符串一律视为没传，时间归一成定长 UTC 毫秒串，`limit` 夹取，
    /// 搜索词 trim + 按字符截到 [`PLUGIN_LOG_SEARCH_MAX`]。
    ///
    /// 时间串如果**不是** RFC3339 会被 [`normalize_log_since`] 丢成 `None`（等于不筛）——
    /// 这是有意的宽容：存储层不做参数校验，`400` 由 HTTP / CLI 层给；直接调存储层的
    /// 内部调用方（宿主、测试）不该因为一个时间串就把整次查询作废。
    fn normalized(mut self) -> Self {
        self.session_id = normalize_session(self.session_id.as_deref()).map(str::to_string);
        self.since = self.since.as_deref().and_then(normalize_log_since);
        self.until = self.until.as_deref().and_then(normalize_log_since);
        self.search = normalize_log_search(self.search.as_deref()).search;
        self.before_id = normalize_session(self.before_id.as_deref()).map(str::to_string);
        self.limit = self.limit.clamp(1, PLUGIN_LOG_FETCH_MAX);
        self
    }
}

/// [`Store::list_plugin_logs_filtered`] 与 [`Store::count_plugin_logs_filtered`] 共用的
/// WHERE 主体（`?1`..`?6`）：插件、会话、时间下界、时间上界、等级阈值、消息搜索。
///
/// 每个条件都是 `(?n IS NULL OR …)`，等于让**一条** SQL 同时覆盖「筛」与「不筛」。
///
/// 时间比较的前提，写清楚免得以后有人「优化」掉归一：
/// `at` 落库时是 `time::now_iso()` 的产物，也就是 `2026-11-30T00:02:32.880Z`
/// 这种**定长** UTC 毫秒串（24 字符，永远带 `Z`、永远三位小数）；入口的 `since` /
/// `until` 又被 [`normalize_log_since`] 归一到同一个形状。定长 + 同一时区 ⇒
/// 字符串的字典序**就是**时间的先后，所以 `at >= ?3` / `at <= ?4` 直接做字符串比较
/// 是对的，不需要任何 SQLite 的日期函数。反过来，如果谁把 `at` 换成带 `+08:00` 偏移
/// 或者不带毫秒的形式，这个比较立刻失真——归一那一步是这条 SQL 成立的前提。
///
/// 等级阈值用 `CASE` 而不是 `level IN (…)` 列表：名次只有一处定义（[`LogLevel::rank`]
/// 的 SQL 版），新增等级不会漏改；`ELSE 1` 把历史脏值当 `info`，和 [`normalize_level`]
/// 的口径一致。
///
/// 消息搜索是 `message LIKE ?6 ESCAPE '\'`，模式由 [`like_pattern`] 生成：两侧包 `%`，
/// 用户输入里的 `\` / `%` / `_` 全部反斜杠转义，于是「`50%`」只匹配字面含 `50%` 的
/// 消息，不会退化成「以 50 开头」。`LIKE` 在 SQLite 里对 ASCII **默认就是大小写
/// 不敏感**（`case_sensitive_like` 没开），中文没有大小写，所以这条 SQL 不需要
/// `LOWER()` 之类的包装。不用 FTS5 的理由见 `docs/features/plugin-logs.md`。
const FILTER_WHERE: &str = "plugin_id = ?1
           AND (?2 IS NULL OR session_id = ?2)
           AND (?3 IS NULL OR at >= ?3)
           AND (?4 IS NULL OR at <= ?4)
           AND (?5 IS NULL OR
                CASE level
                    WHEN 'debug' THEN 0
                    WHEN 'info' THEN 1
                    WHEN 'warn' THEN 2
                    WHEN 'error' THEN 3
                    ELSE 1
                END >= ?5)
           AND (?6 IS NULL OR message LIKE ?6 ESCAPE '\\')";

/// 跨插件聚合（[`AggregateLogFilter`]）共用的 WHERE 主体（`?1`..`?6`）：会话、时间
/// 下界、时间上界、等级阈值、插件集合、消息搜索。
///
/// 和 [`FILTER_WHERE`] 的区别只有一点：**没有** `plugin_id = ?1` 这个硬绑定，插件换
/// 成可选的集合。会话筛选保持同一位置（`?1`），所以两个入口的「按会话收窄」是同一
/// 条 `session_id = ?`，不靠前端先查会话再过滤。时间比较走字符串的前提见
/// [`FILTER_WHERE`] 的注释（`at` 与入参都是归一过的定长 UTC 毫秒串），这里一模一样。
///
/// 插件集合用 `IN (SELECT value FROM json_each(?5))` 而不是拼 `?N, ?N+1, …`：
/// 占位符数量不必随插件个数膨胀，一条 SQL 同时覆盖「一个插件」「三个插件」「全部插件」
/// 三种情形；`plugins` 传 `NULL` 时 `json_each(NULL)` 是空集，`?5 IS NULL` 先短路，
/// 结果就是「不筛」。（同一个写法在 `knowledge.rs` 的 `RetrievalWhere::ids` 里已经在用。）
const AGGREGATE_WHERE: &str = "(?1 IS NULL OR session_id = ?1)
           AND (?2 IS NULL OR at >= ?2)
           AND (?3 IS NULL OR at <= ?3)
           AND (?4 IS NULL OR
                CASE level
                    WHEN 'debug' THEN 0
                    WHEN 'info' THEN 1
                    WHEN 'warn' THEN 2
                    WHEN 'error' THEN 3
                    ELSE 1
                END >= ?4)
           AND (?5 IS NULL OR plugin_id IN (SELECT value FROM json_each(?5)))
           AND (?6 IS NULL OR message LIKE ?6 ESCAPE '\\')";

/// [`Store::aggregate_log_levels`] 的 WHERE 主体（`?1`..`?4`）：会话、时间下界、
/// 时间上界、插件集合——**故意没有**等级阈值，也**故意没有**消息搜索。
///
/// 四级计数是给页面顶上那四张卡的：切到「≥ warn」时 `debug` / `info` 两张卡必须还能
/// 显示这个窗口里有多少条，否则它们永远是 0，卡片就成了摆设。所以这里只跟会话、
/// 时间窗和插件集合走，不吃 [`AggregateLogFilter::min_level`]。
///
/// 搜索同理：四张卡回答的是「这个窗口里有多少条」，不是「有多少条命中关键词」。如果
/// 它跟着搜索走，搜索没命中时四张卡全变 0，页面就只能说「没有日志」——但真相是
/// 「有 4213 条日志，只是都被当前的搜索挡住了」，那才是用户需要看到的结论。所以
/// 空状态的判断（`levels` 有数 vs 明细为空）继续成立。
const AGGREGATE_SCOPE_WHERE: &str = "(?1 IS NULL OR session_id = ?1)
           AND (?2 IS NULL OR at >= ?2)
           AND (?3 IS NULL OR at <= ?3)
           AND (?4 IS NULL OR plugin_id IN (SELECT value FROM json_each(?4)))";

/// `session` 筛选参数的长度上限。
///
/// 会话 id 是宿主生成的短标识（`new_id()`），64 个字符足够覆盖任何真实值。超长输入
/// 直接拒绝而不是截断：截断会静默指向另一个（或不存在的）会话，让导出看起来「成功
/// 但少了几行」，比 400 难查得多。HTTP 与 CLI 共用这一个常量。
pub const SESSION_FILTER_MAX: usize = 64;

/// [`AggregateLogFilter::plugins`] 最多认多少个插件。
///
/// 上限只为防呆：`plugins` 会整串塞进 `json_each`，而列表型参数通常来自 URL，几十个
/// 插件够用了；超出的部分按传入顺序截断（去重后计数），免得一个人手写几千条把语句
/// 撑成一次全表扫。
pub const AGGREGATE_PLUGIN_MAX: usize = 64;

/// 跨插件的筛选条件：和 [`PluginLogFilter`] 同语义，只是**不再绑定单个插件**，换成
/// 可选的插件集合。
///
/// 字段语义：
/// - `session_id`：只留这个会话写的行；`None` / 空白 = **全部会话**（包括 `session_id`
///   为 `NULL` 的加载期日志）；
/// - `min_level`：**「≥ 该级别」**，`Some(Warn)` 等价于只看 `warn` + `error`；
/// - `since` / `until`：RFC3339，两端都含（`at >= since`、`at <= until`）；
/// - `plugins`：`None` / 空 / 全空白 = **全部插件**（不是「一个都不要」）；
/// - `search`：消息内容的子串，口径与 [`PluginLogFilter::search`] 完全一致（同一份
///   [`like_pattern`]，所以两个入口的命中集合一定相同）；
/// - `limit`：夹到 `1..=`[`PLUGIN_LOG_FETCH_MAX`]；
/// - `before_id`：游标，「只要这一条**更早**的」，比较的是 `(at, id)` 二元组。
///
/// 游标跨插件时用的是**同一个** `(at, id)` 全序：`id` 由 [`lumen_core::new_id`] 生成，
/// 全局唯一、不按插件分段，所以「上一页最后一条」可能属于插件 A，而下一页的第一条
/// 属于插件 B——两个比较键（`at` 再 `id`）都不依赖插件，翻页仍然既不重复也不漏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateLogFilter {
    pub session_id: Option<String>,
    pub min_level: Option<LogLevel>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub plugins: Option<Vec<String>>,
    pub search: Option<String>,
    pub limit: i64,
    pub before_id: Option<String>,
}

impl AggregateLogFilter {
    /// 全部插件、全部会话、不限等级、不限时间、不搜索、第一页从最新开始。
    pub fn all() -> Self {
        Self {
            session_id: None,
            min_level: None,
            since: None,
            until: None,
            plugins: None,
            search: None,
            limit: PLUGIN_LOG_PAGE_MAX,
            before_id: None,
        }
    }

    /// SQL 里的等级阈值（`?4`）：`None` 表示不筛。
    pub fn min_rank(&self) -> Option<i64> {
        self.min_level.map(LogLevel::rank)
    }

    /// 绑进 SQL 的 `LIKE` 模式（`?6`）：`None` 表示不搜索。
    fn search_pattern(&self) -> Option<String> {
        self.search.as_deref().map(like_pattern)
    }

    /// 归一后的插件集合：去首尾空白、丢空串、按首次出现去重（保序），最多
    /// [`AGGREGATE_PLUGIN_MAX`] 个。
    ///
    /// 顺序保留是给调用方看的——SQL 里是 `IN`，不关心顺序；但「`?plugin=b,a` 记成
    /// `[b, a]`」让日志、错误信息和测试的输出可预测。
    pub fn plugin_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for raw in self.plugins.iter().flatten() {
            let id = raw.trim();
            if id.is_empty() || out.iter().any(|seen| seen == id) {
                continue;
            }
            out.push(id.to_string());
            if out.len() >= AGGREGATE_PLUGIN_MAX {
                break;
            }
        }
        out
    }

    /// 入口归一：会话去空白、时间归一成定长 UTC 毫秒串、搜索词 trim + 截断、游标
    /// 去空白、`limit` 夹取、插件集合去重。
    fn normalized(mut self) -> Self {
        self.session_id = normalize_session(self.session_id.as_deref()).map(str::to_string);
        self.since = self.since.as_deref().and_then(normalize_log_since);
        self.until = self.until.as_deref().and_then(normalize_log_since);
        self.search = normalize_log_search(self.search.as_deref()).search;
        self.before_id = normalize_session(self.before_id.as_deref()).map(str::to_string);
        self.limit = self.limit.clamp(1, PLUGIN_LOG_FETCH_MAX);
        let ids = self.plugin_ids();
        self.plugins = if ids.is_empty() { None } else { Some(ids) };
        self
    }

    /// 绑进 SQL 的插件集合（`?5` / `?4`）：JSON 数组串，`None` 表示不筛。
    fn plugins_json(&self) -> Option<String> {
        self.plugins.as_ref().map(crate::db::json)
    }
}

/// 跨插件视图里的一条日志：字段与 [`PluginLogEntry`] 一一对应。
///
/// 单独一个类型不是冗余：两者的**查询条件**不同（单插件 vs 插件集合），类型分开，
/// 「把聚合过滤器传给 `list_plugin_logs_filtered`」这类错配在编译期就过不去。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AggregateLogEntry {
    pub id: String,
    pub plugin_id: String,
    pub level: String,
    pub message: String,
    pub at: String,
    pub session_id: Option<String>,
}

impl From<PluginLogEntry> for AggregateLogEntry {
    fn from(entry: PluginLogEntry) -> Self {
        Self {
            id: entry.id,
            plugin_id: entry.plugin_id,
            level: entry.level,
            message: entry.message,
            at: entry.at,
            session_id: entry.session_id,
        }
    }
}

/// 一个插件在当前筛选下的计数：总共多少条、其中多少 `warn`、多少 `error`。
///
/// 给 `GET /api/plugins/logs` 的 `plugins` 字段用——一眼看出「哪个插件在刷错」，
/// 不用逐个插件点开。序列化成 `{id, total, warn, error}`（`pluginId` 在 JSON 里叫
/// `id`，因为这个数组的每一项就是「一个插件的 tally」，上下文已经说明它是插件 id）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogTally {
    #[serde(rename = "id")]
    pub plugin_id: String,
    pub total: i64,
    pub warn: i64,
    pub error: i64,
}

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

    /// 按 [`PluginLogFilter`] 取一页日志，新的在前（`ORDER BY at DESC, id DESC`）。
    ///
    /// **一条** SQL 覆盖全部筛选维度，条件全用 `(?n IS NULL OR …)`；时间比较直接走
    /// 字符串（前提见 [`FILTER_WHERE`] 的注释）。
    ///
    /// 游标（`before_id`）的语义是「只要比这一条更早的」，比较的是 `(at, id)`：
    ///
    /// ```sql
    /// at <  (SELECT at FROM plugin_logs WHERE id = ?7)
    /// OR (at = (SELECT at FROM plugin_logs WHERE id = ?7) AND id < ?7)
    /// ```
    ///
    /// 展开成这样而不是 `(at, id) < (…)` 行值比较，是因为 `CASE`/子查询在 SQLite 上
    /// 的写法更直白，也让「同毫秒 → 比 id」这条规则肉眼可见。子查询按主键取，最多一行；
    /// **如果游标 id 已经不存在**（比如它被 2000 条上限裁掉了），子查询给 `NULL`，
    /// 两个比较都不成立，于是这一页是空的——宁可少给一页，也不回退成「第一页」把日志
    /// 重复一遍；调用方看到 `hasMore == false` 就知道该从头再来了。
    ///
    /// `limit` 夹到 `1..=`[`PLUGIN_LOG_FETCH_MAX`]（比页面上限多 1，留给 `hasMore` 探测），
    /// 返回的条数可能比 `limit` 多一条，调用方自己截。
    pub async fn list_plugin_logs_filtered(
        &self,
        filter: &PluginLogFilter,
    ) -> Result<Vec<PluginLogEntry>> {
        let filter = filter.clone().normalized();
        let search = filter.search_pattern();
        self.call(move |conn| {
            let sql = format!(
                "SELECT id, plugin_id, level, message, at, session_id
                 FROM plugin_logs
                 WHERE {FILTER_WHERE}
                   AND (?7 IS NULL
                        OR at < (SELECT cursor.at FROM plugin_logs cursor WHERE cursor.id = ?7)
                        OR (at = (SELECT cursor.at FROM plugin_logs cursor WHERE cursor.id = ?7)
                            AND id < ?7))
                 ORDER BY at DESC, id DESC
                 LIMIT ?8"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![
                        filter.plugin_id,
                        filter.session_id,
                        filter.since,
                        filter.until,
                        filter.min_rank(),
                        search,
                        filter.before_id,
                        filter.limit,
                    ],
                    row_to_entry,
                )
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 同 [`PluginLogFilter`] 条件下共有多少条（响应里的 `total`）。
    ///
    /// **忽略 `before_id` 与 `limit`**：`total` 回答的是「这个筛选下一共多少条」，
    /// 翻页时它必须是个不动的数，否则「已显示 200 / 共 4213 条」会随着每次翻页缩水。
    /// **吃 `search`**：它跟的是同一个筛选，翻页时不能变成「全部日志的条数」。
    pub async fn count_plugin_logs_filtered(&self, filter: &PluginLogFilter) -> Result<i64> {
        let filter = filter.clone().normalized();
        let search = filter.search_pattern();
        self.call(move |conn| {
            let sql = format!("SELECT COUNT(*) FROM plugin_logs WHERE {FILTER_WHERE}");
            conn.query_row(
                &sql,
                params![
                    filter.plugin_id,
                    filter.session_id,
                    filter.since,
                    filter.until,
                    filter.min_rank(),
                    search,
                ],
                |row| row.get(0),
            )
            .map_err(db_err)
        })
        .await
    }

    /// 该插件**全量**日志的四级计数（不受任何筛选影响，见 [`PluginLogLevelCounts`]）。
    pub async fn plugin_log_levels(&self, plugin_id: &str) -> Result<PluginLogLevelCounts> {
        let plugin_id = plugin_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT level, COUNT(*) FROM plugin_logs
                     WHERE plugin_id = ?1
                     GROUP BY level",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![plugin_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(db_err)?;
            let mut counts = PluginLogLevelCounts::default();
            for row in rows {
                let (level, count) = row.map_err(db_err)?;
                counts.add(&level, count);
            }
            Ok(counts)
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

    // ---- 跨插件聚合（`GET /api/plugins/logs`）--------------------------------
    //
    // 三个方法吃同一个 [`AggregateLogFilter`]、共用 [`AGGREGATE_WHERE`]，但**各自
    // 忽略的东西不同**，这是刻意的：
    //
    // | 方法                    | 会话 | 时间窗 | 等级阈值 | 插件集合 | 搜索 | 游标/limit |
    // |-------------------------|------|--------|----------|----------|------|------------|
    // | `list_aggregate_logs`   | 吃   | 吃     | 吃       | 吃       | 吃   | 吃         |
    // | `aggregate_log_plugins` | 吃   | 吃     | 吃       | 吃       | 吃   | **忽略**   |
    // | `aggregate_log_levels`  | 吃   | 吃     | **忽略** | 吃       | **忽略** | **忽略** |
    //
    // 会话是**范围**而不是「过滤条件」：选中一个会话时，明细、tally、四张计数卡
    // 都应该只描述那个会话，否则「这个会话有 4213 条」和「全部会话有 50000 条」
    // 会同时出现在屏幕上。
    //
    // `plugins` 这份 tally 答的是「当前这个筛选下，谁在刷错」——如果它不吃等级阈值，
    // 选着「≥ warn」却看到某插件 total 里混着 debug，表格和下面的明细就对不上；搜索
    // 同理，tally 的 total 必须和明细行数对得上，否则「命中 3 条」下面却列着 12 条。
    // 反过来 `levels` 是四张计数卡，必须忽略阈值与搜索，否则切到 warn 或搜个不存在的
    // 词时 debug/info 永远是 0，空状态也就说不清「没日志」还是「都被筛掉了」。

    /// 跨插件取一页日志，新的在前（`ORDER BY at DESC, id DESC`）。
    ///
    /// 每个筛选维度都是 `(?n IS NULL OR …)`，所以「筛」与「不筛」共用**一条** SQL，
    /// 不存在两份会走偏的实现（时间比较的前提见 [`FILTER_WHERE`] 的注释）。
    ///
    /// 搜索 `search` 与单插件版共用 [`like_pattern`]（同一份转义、同一个 `ESCAPE '\'`），
    /// 所以「聚合页搜到的行」与「逐插件搜到的行」是同一个集合，前端切页不需要换口径。
    ///
    /// 游标语义与 [`Store::list_plugin_logs_filtered`] 完全一致：只要比 `(at, id)` 更早
    /// 的行。跨插件时子查询按主键取 `at`，仍然最多一行；**游标 id 已被 2000 条上限裁掉**
    /// 时子查询给 `NULL`，两边比较都不成立 → 这一页是空的（宁可少给一页，也不回退成
    /// 第一页把日志重复一遍）。
    ///
    /// `limit` 夹到 `1..=`[`PLUGIN_LOG_FETCH_MAX`]，返回条数可能比 `limit` 多一条——
    /// 多的那条留给调用方判断 `hasMore`。
    pub async fn list_aggregate_logs(
        &self,
        filter: &AggregateLogFilter,
    ) -> Result<Vec<AggregateLogEntry>> {
        let filter = filter.clone().normalized();
        let plugins = filter.plugins_json();
        let search = filter.search_pattern();
        self.call(move |conn| {
            let sql = format!(
                "SELECT id, plugin_id, level, message, at, session_id
                 FROM plugin_logs
                 WHERE {AGGREGATE_WHERE}
                   AND (?7 IS NULL
                        OR at < (SELECT cursor.at FROM plugin_logs cursor WHERE cursor.id = ?7)
                        OR (at = (SELECT cursor.at FROM plugin_logs cursor WHERE cursor.id = ?7)
                            AND id < ?7))
                 ORDER BY at DESC, id DESC
                 LIMIT ?8"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![
                        filter.session_id,
                        filter.since,
                        filter.until,
                        filter.min_rank(),
                        plugins,
                        search,
                        filter.before_id,
                        filter.limit,
                    ],
                    row_to_aggregate_entry,
                )
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 导出用：跨插件取**最新的一批**，`limit` 夹到
    /// `1..=`[`PLUGIN_LOG_EXPORT_FETCH_MAX`]（上限 + 1，留给「还有更多」的探针行）。
    ///
    /// 为什么不复用 [`Store::list_aggregate_logs`]：那条路是给页面翻页的，
    /// [`AggregateLogFilter::normalized`] 会把 `limit` 夹到
    /// `1..=`[`PLUGIN_LOG_FETCH_MAX`]（`PLUGIN_LOG_PAGE_MAX + 1` = 501）。导出要一次
    /// 带走 5000 行，套用同一条
    /// 归一就等于「导出的总是第一页」——文件看起来正常，行数却永远停在 500，
    /// 这种错比报错更难发现。所以这条 SQL 自己拿 `limit` 参数，也只夹到导出的上限。
    ///
    /// **游标不参与**：导出的是「当前筛选下最新的一批」，续传交给页面的「加载更早」。
    /// 传入的 [`AggregateLogFilter::before_id`] 在这里被忽略（不参与 SQL），因为
    /// 「拿着导出文件的最后一行接着导」会让人以为文件是连续的分片，而它其实是快照。
    ///
    /// 其余筛选维度与 [`Store::list_aggregate_logs`] 共用 [`AGGREGATE_WHERE`]：同一个
    /// 会话、同一个时间窗、同一个等级阈值、同一份插件集合、同一个 [`like_pattern`]——导出的行集合
    /// 一定是「同一筛选下页面第一次打开时看到的那批」，不会多也不会少。
    ///
    /// 调用方多取一条（`limit + 1`）就能判断「还有更多」；本方法不替它截断，也不返回
    /// 截断标记——导出端点的 `hasMore` / `x-lumen-truncated` 由那一层决定。
    pub async fn export_aggregate_logs(
        &self,
        filter: &AggregateLogFilter,
        limit: i64,
    ) -> Result<Vec<AggregateLogEntry>> {
        let filter = filter.clone().normalized();
        let limit = limit.clamp(1, PLUGIN_LOG_EXPORT_FETCH_MAX);
        let plugins = filter.plugins_json();
        let search = filter.search_pattern();
        self.call(move |conn| {
            let sql = format!(
                "SELECT id, plugin_id, level, message, at, session_id
                 FROM plugin_logs
                 WHERE {AGGREGATE_WHERE}
                 ORDER BY at DESC, id DESC
                 LIMIT ?7"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![
                        filter.session_id,
                        filter.since,
                        filter.until,
                        filter.min_rank(),
                        plugins,
                        search,
                        limit,
                    ],
                    row_to_aggregate_entry,
                )
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 当前筛选下**每个插件**的 `{total, warn, error}`，给页面上的「按插件」条用。
    ///
    /// 吃时间窗（`since`/`until`）、等级阈值与插件集合，**忽略 `before_id` 与 `limit`**：
    /// 它描述的是整个筛选，不是这一页。排序按「谁在刷错」——
    /// `error DESC, warn DESC, total DESC, plugin_id ASC`（最后的 id 只是让同分顺序稳定）。
    ///
    /// 没有日志的插件不出现（`GROUP BY plugin_id` 的天然结果），调用方要用插件清单
    /// 补齐顺序的话自己在外层做——存储层不猜哪些插件「应该」有日志。
    pub async fn aggregate_log_plugins(
        &self,
        filter: &AggregateLogFilter,
    ) -> Result<Vec<PluginLogTally>> {
        let filter = filter.clone().normalized();
        let plugins = filter.plugins_json();
        let search = filter.search_pattern();
        self.call(move |conn| {
            let sql = format!(
                "SELECT plugin_id,
                        COUNT(*) AS total,
                        COALESCE(SUM(CASE WHEN level = 'warn' THEN 1 ELSE 0 END), 0) AS warn,
                        COALESCE(SUM(CASE WHEN level = 'error' THEN 1 ELSE 0 END), 0) AS error
                 FROM plugin_logs
                 WHERE {AGGREGATE_WHERE}
                 GROUP BY plugin_id
                 ORDER BY error DESC, warn DESC, total DESC, plugin_id ASC"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![
                        filter.session_id,
                        filter.since,
                        filter.until,
                        filter.min_rank(),
                        plugins,
                        search
                    ],
                    |row| {
                        Ok(PluginLogTally {
                            plugin_id: row.get(0)?,
                            total: row.get(1)?,
                            warn: row.get(2)?,
                            error: row.get(3)?,
                        })
                    },
                )
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 当前**时间窗 + 插件集合**下的四级计数（`debug` / `info` / `warn` / `error`）。
    ///
    /// 与单插件版 [`Store::plugin_log_levels`] 的差别只在范围：那边是「该插件的全部
    /// 日志、不受任何筛选影响」，这边跟着 `session_id`/`since`/`until`/`plugins` 走，但仍然
    /// **忽略 `min_level`**（理由见 [`AGGREGATE_SCOPE_WHERE`]）——四张卡要能回答
    /// 「这个窗口里各有多少条」，而不是「在我选的阈值之上各有多少条」。
    pub async fn aggregate_log_levels(
        &self,
        filter: &AggregateLogFilter,
    ) -> Result<PluginLogLevelCounts> {
        let filter = filter.clone().normalized();
        let plugins = filter.plugins_json();
        self.call(move |conn| {
            let sql = format!(
                "SELECT level, COUNT(*) FROM plugin_logs
                 WHERE {AGGREGATE_SCOPE_WHERE}
                 GROUP BY level"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![filter.session_id, filter.since, filter.until, plugins],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .map_err(db_err)?;
            let mut counts = PluginLogLevelCounts::default();
            for row in rows {
                let (level, count) = row.map_err(db_err)?;
                counts.add(&level, count);
            }
            Ok(counts)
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
///
/// [`PluginLogFilter`] 与 [`AggregateLogFilter`] 共用这一份：单插件端点、聚合列表、
/// 导出、CLI 的「空白等于没给」必须是同一个判断，否则同一个 `--session " "` 在
/// 页面上是「全部会话」、在命令行里却成了「筛一个叫空串的会话」。
fn normalize_session(session_id: Option<&str>) -> Option<&str> {
    session_id.map(str::trim).filter(|id| !id.is_empty())
}

/// [`normalize_log_search`] 的返回值：进 SQL 的搜索词（`None` 表示不搜索）+ 是否被
/// [`PLUGIN_LOG_SEARCH_MAX`] 截过。
///
/// 截断**不报错**（用户粘了一大段堆栈不该换来一个 400），但必须能被客户端看见——
/// 否则「我明明搜的是整段，怎么结果对不上」会变成一个查不出来的谜。HTTP 把它摊平成
/// 响应里的 `search` / `searchTruncated` 两个字段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogSearch {
    pub search: Option<String>,
    pub truncated: bool,
}

/// 搜索词归一：trim → 空白/缺失当「不搜」→ 按**字符**截到 [`PLUGIN_LOG_SEARCH_MAX`]。
///
/// 按字符而不是按字节截：`&s[..200]` 会在一半的位置切碎中文（一个汉字三字节），
/// 直接 panic；`chars().take(200)` 不会。
pub fn normalize_log_search(raw: Option<&str>) -> LogSearch {
    let Some(raw) = raw else {
        return LogSearch::default();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return LogSearch::default();
    }
    let mut search = String::with_capacity(trimmed.len().min(PLUGIN_LOG_SEARCH_MAX * 3));
    let mut truncated = false;
    for (index, ch) in trimmed.chars().enumerate() {
        if index >= PLUGIN_LOG_SEARCH_MAX {
            truncated = true;
            break;
        }
        search.push(ch);
    }
    LogSearch {
        search: Some(search),
        truncated,
    }
}

/// 把一个**已归一**的搜索词变成 `LIKE` 模式：两侧包 `%`，并把用户输入里的 `\`、`%`、
/// `_` 全部用 `\` 转义（配合 SQL 里的 `ESCAPE '\'`）。
///
/// 不转义的话，搜「`50%`」会变成 `%50%%`——`%` 是通配符，于是 `5000` 也命中；搜
/// 「`a_b`」会把 `axb` 一起捞进来。转义之后 `50%` 只匹配字面含 `50%` 的消息，`a_b`
/// 只匹配字面含 `a_b` 的消息。
///
/// **顺序无关**：这里逐字符遍历、遇到三个特殊字符就先补 `\` 再补原字符，所以不会出现
/// 「先转义 `%` 再转义 `\`、把刚补的 `\` 又转义一遍」的经典双重转义错误。
pub fn like_pattern(raw: &str) -> String {
    let mut pattern = String::with_capacity(raw.len() + 2);
    pattern.push('%');
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                pattern.push('\\');
                pattern.push(ch);
            }
            _ => pattern.push(ch),
        }
    }
    pattern.push('%');
    pattern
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

/// 跨插件一页日志的行映射。列序与 [`Store::list_aggregate_logs`] 的 `SELECT` 对齐
/// （`id, plugin_id, level, message, at, session_id`）。
fn row_to_aggregate_entry(row: &Row<'_>) -> rusqlite::Result<AggregateLogEntry> {
    Ok(AggregateLogEntry {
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

    #[test]
    fn level_ordering_and_parsing() {
        // 排序只有一处真相：debug < info < warn < error。
        assert!(LogLevel::Debug < LogLevel::Info);
        assert!(LogLevel::Info < LogLevel::Warn);
        assert!(LogLevel::Warn < LogLevel::Error);
        assert_eq!(
            LogLevel::ALL.map(LogLevel::rank),
            [0, 1, 2, 3],
            "rank 必须和 Ord 一致，SQL 里的 CASE 按它写的"
        );
        assert_eq!(LogLevel::parse(" WARN "), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("Error"), Some(LogLevel::Error));
        // 查询参数不学写入路径兜底：拼错的等级必须是 `None`，好让上层回 400。
        assert_eq!(LogLevel::parse("warning"), None);
        assert_eq!(LogLevel::parse(""), None);
        assert_eq!(LogLevel::parse("fatal"), None);

        let counts = PluginLogLevelCounts {
            debug: 1,
            info: 2,
            warn: 3,
            error: 4,
        };
        assert_eq!(counts.total(), 10);
        assert_eq!(counts.at_least(LogLevel::Debug), 10);
        assert_eq!(counts.at_least(LogLevel::Info), 9);
        assert_eq!(counts.at_least(LogLevel::Warn), 7);
        assert_eq!(counts.at_least(LogLevel::Error), 4);
    }

    /// 一个用后即删的临时库：下面的用例要真跑 SQL，纯结构体测不出来。
    struct TempStore {
        dir: std::path::PathBuf,
        store: Store,
    }

    impl TempStore {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("lumen-log-filter-{}", lumen_core::new_id()));
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::open(dir.join("filter.sqlite")).unwrap();
            Self { dir, store }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 直插样本：`at` 由用例指定，才能造出「跨小时」「同一毫秒多条」这些现场。
    async fn seed(store: &Store, rows: &[(&str, &str, &str)]) {
        for (level, message, at) in rows {
            store
                .insert_plugin_log(PluginLogEntry::new("demo", *level, *message).at(*at))
                .await
                .unwrap();
        }
    }

    fn levels_of(rows: &[PluginLogEntry]) -> Vec<&str> {
        rows.iter().map(|row| row.level.as_str()).collect()
    }

    #[tokio::test]
    async fn min_level_is_a_threshold_and_levels_ignore_the_filter() {
        let temp = TempStore::new();
        seed(
            &temp.store,
            &[
                ("debug", "调试细节", "2026-11-30T08:00:00.000Z"),
                ("info", "启动完成", "2026-11-30T08:01:00.000Z"),
                ("WARN", "kv 写入被拒", "2026-11-30T08:02:00.000Z"),
                ("error", "请求超时", "2026-11-30T08:03:00.000Z"),
            ],
        )
        .await;

        let mut filter = PluginLogFilter::for_plugin("demo");
        filter.min_level = Some(LogLevel::Warn);
        let rows = temp.store.list_plugin_logs_filtered(&filter).await.unwrap();
        // 阈值不是等值：`≥ warn` 必须带上 error，并且仍然是新的在前。
        assert_eq!(levels_of(&rows), ["error", "warn"]);
        assert_eq!(rows[1].message, "kv 写入被拒", "写入归一后的 warn");

        filter.min_level = Some(LogLevel::Debug);
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            4,
            "min_level=debug 等于四级全要"
        );

        filter.min_level = Some(LogLevel::Info);
        assert_eq!(
            levels_of(&temp.store.list_plugin_logs_filtered(&filter).await.unwrap()),
            ["error", "warn", "info"],
            "min_level=info 只掉一条 debug"
        );

        // `total` 跟着筛选走，`levels` 不跟：它是全量四级计数。
        filter.min_level = Some(LogLevel::Error);
        assert_eq!(
            temp.store
                .count_plugin_logs_filtered(&filter)
                .await
                .unwrap(),
            1
        );
        let counts = temp.store.plugin_log_levels("demo").await.unwrap();
        assert_eq!(
            counts,
            PluginLogLevelCounts {
                debug: 1,
                info: 1,
                warn: 1,
                error: 1,
            }
        );
        assert_eq!(counts.at_least(LogLevel::Warn), 2);
        assert_eq!(counts.total(), 4, "levels 的四级之和就是该插件的总条数");

        // 不存在的插件：两块都空，不是错误（404 由 HTTP 层给）。
        assert_eq!(
            temp.store.plugin_log_levels("ghost").await.unwrap(),
            PluginLogLevelCounts::default()
        );
    }

    #[tokio::test]
    async fn since_and_until_bound_the_window_inclusively() {
        let temp = TempStore::new();
        seed(
            &temp.store,
            &[
                ("info", "八点", "2026-11-30T08:00:00.000Z"),
                ("info", "九点", "2026-11-30T09:00:00.000Z"),
                ("info", "十点", "2026-11-30T10:00:00.000Z"),
            ],
        )
        .await;

        let mut filter = PluginLogFilter::for_plugin("demo");
        // 不带毫秒 / 带时区偏移的输入都由 `normalize_log_since` 归一成定长 UTC 串，
        // 归一之后 SQL 里的字符串比较才等价于时间比较。
        filter.since = Some("2026-11-30T08:00:00Z".into());
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            3,
            "since 是闭区间，08:00 那条本身要留下"
        );

        filter.since = Some("2026-11-30T17:00:00+08:00".into());
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            2,
            "17:00+08:00 就是 09:00Z"
        );

        filter.until = Some("2026-11-30T09:00:00.000Z".into());
        assert_eq!(
            levels_of(&temp.store.list_plugin_logs_filtered(&filter).await.unwrap()),
            ["info"],
            "since 与 until 同时给就是闭区间交集，只剩 09:00 那一条"
        );

        filter.since = None;
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            2,
            "until 单独用：09:00 以及更早"
        );

        filter.since = Some("2026-12-01T00:00:00Z".into());
        filter.until = None;
        assert!(temp
            .store
            .list_plugin_logs_filtered(&filter)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            temp.store
                .count_plugin_logs_filtered(&filter)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn before_id_paging_neither_duplicates_nor_skips() {
        let temp = TempStore::new();
        // 五条里三条同一个毫秒：游标只比 `at` 会重复或漏行，必须靠 `id DESC` 决胜。
        seed(
            &temp.store,
            &[
                ("info", "八点", "2026-11-30T08:00:00.000Z"),
                ("info", "九点-甲", "2026-11-30T09:00:00.000Z"),
                ("warn", "九点-乙", "2026-11-30T09:00:00.000Z"),
                ("error", "九点-丙", "2026-11-30T09:00:00.000Z"),
                ("info", "十点", "2026-11-30T10:00:00.000Z"),
            ],
        )
        .await;

        let whole = temp
            .store
            .list_plugin_logs_filtered(&PluginLogFilter::for_plugin("demo"))
            .await
            .unwrap();
        assert_eq!(whole.len(), 5);

        // 一页两行地翻到底，把每页拼起来。
        let mut paged: Vec<PluginLogEntry> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..10 {
            let filter = PluginLogFilter {
                limit: 2,
                before_id: cursor.clone(),
                ..PluginLogFilter::for_plugin("demo")
            };
            let page = temp.store.list_plugin_logs_filtered(&filter).await.unwrap();
            let Some(last) = page.last() else { break };
            cursor = Some(last.id.clone());
            paged.extend(page);
        }

        let ids: Vec<&str> = paged.iter().map(|row| row.id.as_str()).collect();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 5, "任何一条都不能在相邻两页里重复出现");
        assert_eq!(
            ids,
            whole.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            "翻页拼起来必须和一次取完的顺序完全一致（同毫秒的按 id DESC）"
        );

        // 游标指向一条已经不存在的行（比如被 2000 条上限裁掉）：给空页而不是回退到第一页。
        let filter = PluginLogFilter {
            before_id: Some("no-such-id".into()),
            ..PluginLogFilter::for_plugin("demo")
        };
        assert!(temp
            .store
            .list_plugin_logs_filtered(&filter)
            .await
            .unwrap()
            .is_empty());

        // `limit` 夹到 `1..=PLUGIN_LOG_FETCH_MAX`：0 给 1 行，超大给上限（多取一条留给 hasMore）。
        let filter = PluginLogFilter {
            limit: 0,
            ..PluginLogFilter::for_plugin("demo")
        };
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            1
        );
        let filter = PluginLogFilter {
            limit: 10_000,
            ..PluginLogFilter::for_plugin("demo")
        };
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            5
        );
    }

    /// 跨插件样本：插件 id 与 `at` 都由用例指定，好造出「同一毫秒、不同插件」的现场。
    async fn seed_for(store: &Store, plugin_id: &str, rows: &[(&str, &str, &str)]) {
        for (level, message, at) in rows {
            store
                .insert_plugin_log(PluginLogEntry::new(plugin_id, *level, *message).at(*at))
                .await
                .unwrap();
        }
    }

    /// 排序键 `(at, id)`：`ORDER BY at DESC, id DESC` 就是它的逆序。
    fn order_of(rows: &[AggregateLogEntry]) -> Vec<(String, String)> {
        rows.iter()
            .map(|row| (row.at.clone(), row.id.clone()))
            .collect()
    }

    /// 同一插件的两条日志分属两个会话：`session_id` 只放行其中一条，且会话是
    /// **范围**——四张计数卡与插件 tally 也一起收窄，不能出现「明细 1 条、卡片 2 条」。
    #[tokio::test]
    async fn aggregate_session_filter_keeps_only_that_session() {
        let temp = TempStore::new();
        temp.store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "info", "会话 A 的日志")
                    .at("2026-11-30T10:00:00.000Z")
                    .session("sess-a"),
            )
            .await
            .unwrap();
        temp.store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "error", "会话 B 的日志")
                    .at("2026-11-30T09:00:00.000Z")
                    .session("sess-b"),
            )
            .await
            .unwrap();

        let filter = AggregateLogFilter {
            session_id: Some("sess-a".to_string()),
            ..AggregateLogFilter::all()
        };
        let rows = temp.store.list_aggregate_logs(&filter).await.unwrap();
        assert_eq!(rows.len(), 1, "只该拿到会话 A 的那一条");
        assert_eq!(rows[0].message, "会话 A 的日志");
        assert_eq!(rows[0].session_id.as_deref(), Some("sess-a"));

        let levels = temp.store.aggregate_log_levels(&filter).await.unwrap();
        assert_eq!(
            (levels.debug, levels.info, levels.warn, levels.error),
            (0, 1, 0, 0)
        );
        let tally = temp.store.aggregate_log_plugins(&filter).await.unwrap();
        assert_eq!(tally.len(), 1);
        assert_eq!(tally[0].total, 1, "tally 跟着会话收窄");

        let exported = temp.store.export_aggregate_logs(&filter, 10).await.unwrap();
        assert_eq!(exported.len(), 1, "导出与列表共用同一个 session 条件");
        assert_eq!(exported[0].session_id.as_deref(), Some("sess-a"));

        let all = temp
            .store
            .list_aggregate_logs(&AggregateLogFilter::all())
            .await
            .unwrap();
        assert_eq!(all.len(), 2, "不筛会话时两条都在");
    }

    /// 空白 / 纯空格的 `session` 等于没给：不能变成「筛一个叫空串的会话」。
    #[tokio::test]
    async fn aggregate_blank_session_equals_no_session() {
        let temp = TempStore::new();
        temp.store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "info", "有会话")
                    .at("2026-11-30T10:00:00.000Z")
                    .session("sess-a"),
            )
            .await
            .unwrap();
        temp.store
            .insert_plugin_log(
                PluginLogEntry::new("demo", "info", "没有会话").at("2026-11-30T09:00:00.000Z"),
            )
            .await
            .unwrap();

        for blank in ["", "   ", "\t"] {
            let filter = AggregateLogFilter {
                session_id: Some(blank.to_string()),
                ..AggregateLogFilter::all()
            };
            let rows = temp.store.list_aggregate_logs(&filter).await.unwrap();
            assert_eq!(rows.len(), 2, "空白 {blank:?} 必须等于不筛");
            assert_eq!(
                temp.store
                    .export_aggregate_logs(&filter, 10)
                    .await
                    .unwrap()
                    .len(),
                2
            );
        }

        // 带首尾空格的**非空** id 仍然去空白后生效。
        let filter = AggregateLogFilter {
            session_id: Some("  sess-a  ".to_string()),
            ..AggregateLogFilter::all()
        };
        let rows = temp.store.list_aggregate_logs(&filter).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].message, "有会话");
    }

    #[tokio::test]
    async fn aggregate_merges_plugins_in_one_at_id_order() {
        let temp = TempStore::new();
        seed_for(
            &temp.store,
            "alpha",
            &[
                ("warn", "alpha-七点", "2026-11-30T07:00:00.000Z"),
                ("info", "alpha-九点", "2026-11-30T09:00:00.000Z"),
                ("info", "alpha-十点", "2026-11-30T10:00:00.000Z"),
            ],
        )
        .await;
        seed_for(
            &temp.store,
            "beta",
            &[
                ("info", "beta-八点", "2026-11-30T08:00:00.000Z"),
                ("error", "beta-九点", "2026-11-30T09:00:00.000Z"),
            ],
        )
        .await;

        let whole = temp
            .store
            .list_aggregate_logs(&AggregateLogFilter::all())
            .await
            .unwrap();
        assert_eq!(whole.len(), 5, "两个插件的行必须合到同一页里");
        assert!(whole.iter().any(|row| row.plugin_id == "alpha"));
        assert!(whole.iter().any(|row| row.plugin_id == "beta"));

        // 排序是 `(at, id)` 的全序：严格递减。09:00 那两条同毫秒但不同插件，
        // 谁在前只由 id 决定，不看插件名——游标据此仍然只比这两个键。
        let order = order_of(&whole);
        for pair in order.windows(2) {
            assert!(pair[0] > pair[1], "必须是 at DESC, id DESC：{pair:?}");
        }
        assert_eq!(
            order[0].0, "2026-11-30T10:00:00.000Z",
            "最新的一条排最前，与插件无关"
        );
        assert_eq!(
            whole
                .iter()
                .filter(|row| row.at == "2026-11-30T09:00:00.000Z")
                .count(),
            2,
            "同一毫秒的两条都在（一条 alpha 一条 beta）"
        );

        // 跨插件翻页：每页 2 条拼起来必须和一次取完**完全一致**——游标不吃插件边界。
        let mut paged: Vec<AggregateLogEntry> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..10 {
            let filter = AggregateLogFilter {
                limit: 2,
                before_id: cursor.clone(),
                ..AggregateLogFilter::all()
            };
            let page = temp.store.list_aggregate_logs(&filter).await.unwrap();
            let Some(last) = page.last() else { break };
            cursor = Some(last.id.clone());
            paged.extend(page);
        }
        assert_eq!(order_of(&paged), order, "跨插件翻页既不重复也不漏");

        // 游标指向一条已经不存在的行（被 2000 条上限裁掉）：空页，而不是退回第一页。
        let gone = AggregateLogFilter {
            before_id: Some("no-such-id".into()),
            ..AggregateLogFilter::all()
        };
        assert!(temp
            .store
            .list_aggregate_logs(&gone)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn plugins_filter_narrows_the_set_and_empty_means_all() {
        let temp = TempStore::new();
        seed_for(
            &temp.store,
            "alpha",
            &[
                ("warn", "alpha-一", "2026-11-30T08:00:00.000Z"),
                ("error", "alpha-二", "2026-11-30T09:00:00.000Z"),
            ],
        )
        .await;
        seed_for(
            &temp.store,
            "beta",
            &[("info", "beta-一", "2026-11-30T10:00:00.000Z")],
        )
        .await;
        seed_for(
            &temp.store,
            "gamma",
            &[("debug", "gamma-一", "2026-11-30T11:00:00.000Z")],
        )
        .await;

        let mut filter = AggregateLogFilter {
            plugins: Some(vec![" alpha ".into(), "beta".into()]),
            ..AggregateLogFilter::all()
        };
        let rows = temp.store.list_aggregate_logs(&filter).await.unwrap();
        assert_eq!(rows.len(), 3, "只剩 alpha + beta 的行");
        assert!(rows
            .iter()
            .all(|row| row.plugin_id == "alpha" || row.plugin_id == "beta"));

        // 空白、空串、重复都被吃掉，保序去重（`?plugin=b,a` 记成 `[b, a]`）。
        filter.plugins = Some(vec![
            " alpha ".into(),
            "".into(),
            "   ".into(),
            "alpha".into(),
        ]);
        assert_eq!(filter.plugin_ids(), ["alpha"]);
        assert_eq!(
            temp.store.list_aggregate_logs(&filter).await.unwrap().len(),
            2
        );

        // 空集合不是「一个都不要」：`Some(vec![])` 与 `None` 都是「全部插件」。
        filter.plugins = Some(Vec::new());
        assert_eq!(
            temp.store.list_aggregate_logs(&filter).await.unwrap().len(),
            4
        );
        filter.plugins = None;
        assert_eq!(
            temp.store.list_aggregate_logs(&filter).await.unwrap().len(),
            4
        );

        // 三个方法认同一个插件集合：tally 与 levels 也一起收窄。
        filter.plugins = Some(vec!["gamma".into()]);
        let tally = temp.store.aggregate_log_plugins(&filter).await.unwrap();
        assert_eq!(tally.len(), 1);
        assert_eq!(tally[0].plugin_id, "gamma");
        assert_eq!(
            temp.store
                .aggregate_log_levels(&filter)
                .await
                .unwrap()
                .debug,
            1
        );

        // 只写了一个插件 id 时，JSON 里也是数组而不是裸串（`json_each` 的前提）。
        filter.plugins = Some(vec!["alpha".into()]);
        assert_eq!(
            filter.clone().normalized().plugins_json().as_deref(),
            Some(r#"["alpha"]"#)
        );
    }

    #[tokio::test]
    async fn tally_counts_warn_and_error_and_levels_ignore_the_threshold() {
        let temp = TempStore::new();
        seed_for(
            &temp.store,
            "alpha",
            &[
                ("debug", "alpha-八点", "2026-11-30T08:00:00.000Z"),
                ("info", "alpha-九点", "2026-11-30T09:00:00.000Z"),
                ("warn", "alpha-十点", "2026-11-30T10:00:00.000Z"),
                ("error", "alpha-十一点", "2026-11-30T11:00:00.000Z"),
            ],
        )
        .await;
        seed_for(
            &temp.store,
            "beta",
            &[
                ("warn", "beta-十点半", "2026-11-30T10:30:00.000Z"),
                ("warn", "beta-十一点半", "2026-11-30T11:30:00.000Z"),
            ],
        )
        .await;

        // tally：每插件 {total, warn, error}，按「谁在刷错」排（error DESC, warn DESC,
        // total DESC），同分才看插件 id。
        let tally = temp
            .store
            .aggregate_log_plugins(&AggregateLogFilter::all())
            .await
            .unwrap();
        assert_eq!(
            tally,
            vec![
                PluginLogTally {
                    plugin_id: "alpha".into(),
                    total: 4,
                    warn: 1,
                    error: 1,
                },
                PluginLogTally {
                    plugin_id: "beta".into(),
                    total: 2,
                    warn: 2,
                    error: 0,
                },
            ]
        );

        // 等级阈值：tally **吃**（否则表格里的 warn/error 和下面的明细对不上），
        // levels **不吃**（否则切到 warn 时 debug/info 两张卡永远是 0）。
        let warn_only = AggregateLogFilter {
            min_level: Some(LogLevel::Warn),
            ..AggregateLogFilter::all()
        };
        let tally = temp.store.aggregate_log_plugins(&warn_only).await.unwrap();
        assert_eq!(tally[0].total, 2, "alpha 的 ≥warn 只有 warn + error");
        assert_eq!((tally[0].warn, tally[0].error), (1, 1));
        assert_eq!(tally[1].total, 2);
        let levels = temp.store.aggregate_log_levels(&warn_only).await.unwrap();
        assert_eq!(
            levels,
            PluginLogLevelCounts {
                debug: 1,
                info: 1,
                warn: 3,
                error: 1,
            },
            "levels 忽略阈值：四张卡要能显示被阈值挡掉的那两级"
        );
        assert_eq!(levels.total(), 6);

        // 时间窗：三个方法都吃（闭区间），`before_id`/`limit` 只影响明细那条查询。
        let window = AggregateLogFilter {
            since: Some("2026-11-30T10:00:00Z".into()),
            min_level: None,
            ..AggregateLogFilter::all()
        };
        let tally = temp.store.aggregate_log_plugins(&window).await.unwrap();
        assert_eq!(
            tally
                .iter()
                .map(|row| (row.plugin_id.as_str(), row.total))
                .collect::<Vec<_>>(),
            [("alpha", 2), ("beta", 2)],
            "10:00 之后：alpha 的 warn + error、beta 的两条 warn"
        );
        assert_eq!(
            temp.store
                .aggregate_log_levels(&window)
                .await
                .unwrap()
                .total(),
            4
        );
        let page = AggregateLogFilter {
            limit: 1,
            ..window.clone()
        };
        let rows = temp.store.list_aggregate_logs(&page).await.unwrap();
        assert_eq!(rows.len(), 1, "limit 只影响明细");
        assert_eq!(
            temp.store.aggregate_log_plugins(&page).await.unwrap().len(),
            2,
            "tally 忽略 limit：它是整个筛选的汇总，不是这一页"
        );

        // `limit` 夹到 `1..=PLUGIN_LOG_FETCH_MAX`，和单插件版一致。
        let capped = AggregateLogFilter {
            limit: 10_000,
            ..AggregateLogFilter::all()
        };
        assert_eq!(
            temp.store.list_aggregate_logs(&capped).await.unwrap().len(),
            6
        );
        let zero = AggregateLogFilter {
            limit: 0,
            ..AggregateLogFilter::all()
        };
        assert_eq!(
            temp.store.list_aggregate_logs(&zero).await.unwrap().len(),
            1
        );

        // 空库：三块都是空的，不是错误。
        let empty = TempStore::new();
        assert!(empty
            .store
            .list_aggregate_logs(&AggregateLogFilter::all())
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            empty
                .store
                .aggregate_log_levels(&AggregateLogFilter::all())
                .await
                .unwrap(),
            PluginLogLevelCounts::default()
        );
        assert!(empty
            .store
            .aggregate_log_plugins(&AggregateLogFilter::all())
            .await
            .unwrap()
            .is_empty());
    }

    // ---- 按消息内容搜索 ------------------------------------------------------

    #[test]
    fn like_pattern_escapes_wildcards() {
        // 两侧包 `%`，中间的 `\` / `%` / `_` 逐个转义：`50%` 只能是字面量，
        // 不能退化成「以 50 开头」，否则 `5000` 会一起命中。
        assert_eq!(like_pattern("50%"), r"%50\%%");
        assert_eq!(like_pattern("a_b"), r"%a\_b%");
        assert_eq!(like_pattern(r"c:\temp"), r"%c:\\temp%");
        assert_eq!(like_pattern("超时"), "%超时%");
        // 空串不该出现在这里（归一那步已经把它变成 `None`），但即使出现也只是一个 `%%`。
        assert_eq!(like_pattern(""), "%%");

        // 归一：trim、空白 → 不搜、按字符截到上限。
        assert_eq!(normalize_log_search(None), LogSearch::default());
        assert_eq!(normalize_log_search(Some("   ")), LogSearch::default());
        assert_eq!(
            normalize_log_search(Some("  超时  ")),
            LogSearch {
                search: Some("超时".into()),
                truncated: false,
            }
        );
        let long = "中".repeat(PLUGIN_LOG_SEARCH_MAX + 5);
        let cut = normalize_log_search(Some(&long));
        assert_eq!(
            cut.search.as_deref().map(|s| s.chars().count()),
            Some(PLUGIN_LOG_SEARCH_MAX),
            "按字符截断，不能把汉字切成两半"
        );
        assert!(cut.truncated, "截断必须能被告知，否则前端不知道词被改过");
        assert!(!normalize_log_search(Some(&"a".repeat(PLUGIN_LOG_SEARCH_MAX))).truncated);
    }

    #[tokio::test]
    async fn search_escapes_wildcards_and_ignores_ascii_case() {
        let temp = TempStore::new();
        seed(
            &temp.store,
            &[
                ("info", "5000 requests", "2026-11-30T08:00:00.000Z"),
                ("info", "50% off", "2026-11-30T08:01:00.000Z"),
                ("info", "axb", "2026-11-30T08:02:00.000Z"),
                ("info", "a_b", "2026-11-30T08:03:00.000Z"),
                ("info", "Timeout 连接超时", "2026-11-30T08:04:00.000Z"),
                ("info", "TIMEOUT 再一次", "2026-11-30T08:05:00.000Z"),
            ],
        )
        .await;

        let mut filter = PluginLogFilter::for_plugin("demo");
        filter.search = Some("50%".into());
        let rows = temp.store.list_plugin_logs_filtered(&filter).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.message.as_str()).collect::<Vec<_>>(),
            ["50% off"],
            "`%` 必须按字面匹配，不然 5000 也会被捞进来"
        );

        filter.search = Some("a_b".into());
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .iter()
                .map(|r| r.message.as_str())
                .collect::<Vec<_>>(),
            ["a_b"],
            "`_` 必须按字面匹配，不然 axb 也会被捞进来"
        );

        // 大小写不敏感（ASCII；SQLite 的 LIKE 默认如此）。中文没有大小写，按子串。
        filter.search = Some("timeout".into());
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            2,
            "Timeout / TIMEOUT 都算命中"
        );
        filter.search = Some("  超时  ".into());
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            1,
            "搜索词会 trim；中文按子串匹配"
        );

        // 空白 = 不搜索，行为必须和 `None` 一模一样。
        filter.search = Some("   ".into());
        assert_eq!(
            temp.store
                .list_plugin_logs_filtered(&filter)
                .await
                .unwrap()
                .len(),
            6
        );
    }

    #[tokio::test]
    async fn search_stacks_with_level_and_time_window() {
        let temp = TempStore::new();
        seed(
            &temp.store,
            &[
                ("debug", "retry 1", "2026-11-30T07:00:00.000Z"),
                ("warn", "retry 2", "2026-11-30T08:00:00.000Z"),
                ("error", "retry 3", "2026-11-30T09:00:00.000Z"),
                ("error", "别的错误", "2026-11-30T09:30:00.000Z"),
            ],
        )
        .await;

        let filter = PluginLogFilter {
            search: Some("retry".into()),
            min_level: Some(LogLevel::Warn),
            since: Some("2026-11-30T08:00:00.000Z".into()),
            until: Some("2026-11-30T09:00:00.000Z".into()),
            ..PluginLogFilter::for_plugin("demo")
        };
        let rows = temp.store.list_plugin_logs_filtered(&filter).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.message.as_str()).collect::<Vec<_>>(),
            ["retry 3", "retry 2"],
            "搜索和等级阈值、时间窗是 AND 关系"
        );
        assert_eq!(
            temp.store
                .count_plugin_logs_filtered(&filter)
                .await
                .unwrap(),
            2,
            "total 也吃 search，翻页时不能退化成全部日志的条数"
        );

        // 没命中：明细为空，但四张卡不吃 search（单插件版本来就与筛选无关）。
        let missed = PluginLogFilter {
            search: Some("根本没有这个词".into()),
            ..PluginLogFilter::for_plugin("demo")
        };
        assert!(temp
            .store
            .list_plugin_logs_filtered(&missed)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            temp.store
                .count_plugin_logs_filtered(&missed)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            temp.store.plugin_log_levels("demo").await.unwrap().total(),
            4
        );
    }

    #[tokio::test]
    async fn aggregate_search_is_the_same_set_as_per_plugin_search() {
        let temp = TempStore::new();
        seed_for(
            &temp.store,
            "alpha",
            &[
                ("info", "kv flush ok", "2026-11-30T08:00:00.000Z"),
                ("error", "kv flush failed", "2026-11-30T08:01:00.000Z"),
                ("info", "别的", "2026-11-30T08:02:00.000Z"),
            ],
        )
        .await;
        seed_for(
            &temp.store,
            "beta",
            &[
                ("info", "KV flush 另一个插件", "2026-11-30T08:03:00.000Z"),
                ("warn", "无关", "2026-11-30T08:04:00.000Z"),
            ],
        )
        .await;

        // 聚合搜索：只回匹配行，且和单插件搜索的并集逐条相同。
        let aggregate = AggregateLogFilter {
            search: Some("kv flush".into()),
            ..AggregateLogFilter::all()
        };
        let merged = temp.store.list_aggregate_logs(&aggregate).await.unwrap();
        assert_eq!(
            merged
                .iter()
                .map(|row| (row.plugin_id.as_str(), row.message.as_str()))
                .collect::<Vec<_>>(),
            [
                ("beta", "KV flush 另一个插件"),
                ("alpha", "kv flush failed"),
                ("alpha", "kv flush ok"),
            ],
            "大小写不敏感（KV 命中 kv），只回命中行，仍是新到旧"
        );

        let mut single = Vec::new();
        for plugin in ["alpha", "beta"] {
            let filter = PluginLogFilter {
                search: Some("kv flush".into()),
                ..PluginLogFilter::for_plugin(plugin)
            };
            single.extend(temp.store.list_plugin_logs_filtered(&filter).await.unwrap());
        }
        let mut merged_ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        let mut single_ids: Vec<&str> = single.iter().map(|r| r.id.as_str()).collect();
        merged_ids.sort_unstable();
        single_ids.sort_unstable();
        assert_eq!(
            merged_ids, single_ids,
            "聚合与单插件必须命中同一批行（同一份 LIKE 模式）"
        );

        // tally 吃 search（表格的 total 要与明细对得上）…
        let tally = temp.store.aggregate_log_plugins(&aggregate).await.unwrap();
        assert_eq!(
            tally
                .iter()
                .map(|t| (t.plugin_id.as_str(), t.total))
                .collect::<Vec<_>>(),
            [("alpha", 2), ("beta", 1)]
        );
        // …四张卡不吃 search：搜索没命中时，卡上仍然是这个窗口里的真实条数。
        assert_eq!(
            temp.store
                .aggregate_log_levels(&aggregate)
                .await
                .unwrap()
                .total(),
            5,
            "levels 只跟时间窗和插件集合走"
        );
        assert_eq!(
            temp.store
                .aggregate_log_levels(&AggregateLogFilter {
                    search: Some("根本没有".into()),
                    ..AggregateLogFilter::all()
                })
                .await
                .unwrap()
                .total(),
            5,
            "搜不到东西也不能把卡片清成 0，否则空状态会骗人"
        );
    }

    #[tokio::test]
    async fn export_takes_a_bigger_batch_than_paging_clamps_to() {
        let temp = TempStore::new();
        let store = &temp.store;
        // 600 > PLUGIN_LOG_FETCH_MAX(501)：这条用例的整个意义就是「导出不是分页」。
        for index in 0..600_i64 {
            let at = format!(
                "2026-11-30T{:02}:{:02}:{:02}.{:03}Z",
                index / 3600,
                index / 60 % 60,
                index % 60,
                index % 1000
            );
            store
                .insert_plugin_log(
                    PluginLogEntry::new("demo", "info", format!("第 {index} 行")).at(&at),
                )
                .await
                .unwrap();
        }

        let filter = AggregateLogFilter::all();
        let page = store.list_aggregate_logs(&filter).await.unwrap();
        assert_eq!(page.len(), 500, "分页那条路默认就是 PLUGIN_LOG_PAGE_MAX");
        let greedy = AggregateLogFilter {
            limit: 99_999,
            ..AggregateLogFilter::all()
        };
        assert_eq!(
            store.list_aggregate_logs(&greedy).await.unwrap().len(),
            501,
            "分页那条路再怎么写也翻不过 501：normalized 把 limit 夹到 FETCH_MAX"
        );

        let exported = store.export_aggregate_logs(&filter, 600).await.unwrap();
        assert_eq!(
            exported.len(),
            600,
            "导出必须能一次带走 600 行，套用分页的 501 夹取会让文件永远停在 500 行"
        );
        assert_eq!(exported[0].message, "第 599 行", "仍然是最新在前");
        assert_eq!(exported[599].message, "第 0 行");

        // `limit` 自己也有上下界：超上限按上限、非正数按 1。
        assert_eq!(
            store
                .export_aggregate_logs(&filter, 99_999)
                .await
                .unwrap()
                .len(),
            600,
            "上限是 PLUGIN_LOG_EXPORT_MAX，600 行全在范围内"
        );
        assert_eq!(
            store.export_aggregate_logs(&filter, 0).await.unwrap().len(),
            1
        );
        assert_eq!(
            store
                .export_aggregate_logs(&filter, -5)
                .await
                .unwrap()
                .len(),
            1
        );

        // 游标不参与：给了 `before_id` 也还是「最新的一批」，否则导出文件的末行会
        // 让人以为能接着导，实际是另一份快照。
        let cursor = exported[300].id.clone();
        let with_cursor = AggregateLogFilter {
            before_id: Some(cursor),
            ..AggregateLogFilter::all()
        };
        let again = store.export_aggregate_logs(&with_cursor, 3).await.unwrap();
        assert_eq!(
            again.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            exported
                .iter()
                .take(3)
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            "导出忽略 before_id，永远从最新开始"
        );
    }

    /// 「还有更多」的探针行必须活着穿过上限。
    ///
    /// 端点拿 `rows + 1` 来问 [`Store::export_aggregate_logs`]；存储层要是把它夹回
    /// `rows`，导出就永远报「没有更多」，5000 行之后的历史静默消失——这条用例钉住
    /// 「夹取上界 = [`PLUGIN_LOG_EXPORT_FETCH_MAX`]，不是 `EXPORT_MAX`」。
    #[tokio::test]
    async fn export_keeps_the_probe_row_above_the_ceiling() {
        let temp = TempStore::new();
        let store = &temp.store;
        // 5100 > PLUGIN_LOG_EXPORT_MAX(5000)：多出来的 100 行只能靠探针行发现。
        let rows = PLUGIN_LOG_EXPORT_MAX + 100;
        store
            .call_mut(move |conn| {
                let tx = conn.transaction().map_err(db_err)?;
                for index in 0..rows {
                    let at = format!(
                        "2026-11-30T{:02}:{:02}:{:02}.{:03}Z",
                        index / 3600,
                        index / 60 % 60,
                        index % 60,
                        index % 1000
                    );
                    tx.execute(
                        "INSERT INTO plugin_logs (id, plugin_id, level, message, at, session_id)
                         VALUES (?1, 'demo', 'info', ?2, ?3, NULL)",
                        params![format!("id-{index:05}"), format!("第 {index} 行"), at],
                    )
                    .map_err(db_err)?;
                }
                tx.commit().map_err(db_err)?;
                Ok(())
            })
            .await
            .unwrap();

        let filter = AggregateLogFilter::all();
        assert_eq!(
            store
                .export_aggregate_logs(&filter, PLUGIN_LOG_EXPORT_MAX)
                .await
                .unwrap()
                .len(),
            PLUGIN_LOG_EXPORT_MAX as usize,
            "平着给上限，就正好给 5000 行"
        );
        let probe = store
            .export_aggregate_logs(&filter, PLUGIN_LOG_EXPORT_MAX + 1)
            .await
            .unwrap();
        assert_eq!(
            probe.len(),
            PLUGIN_LOG_EXPORT_MAX as usize + 1,
            "多出来的那一行是探针行（判断 hasMore / x-lumen-truncated）"
        );
        assert_eq!(probe[0].message, "第 5099 行", "仍然是最新在前");
        assert_eq!(
            store
                .export_aggregate_logs(&filter, 1_000_000)
                .await
                .unwrap()
                .len(),
            PLUGIN_LOG_EXPORT_MAX as usize + 1,
            "再贪也只能拿到上限 +1，探针行之外不多给一行"
        );
    }

    /// 手工跑的对照实验：`--ignored` 才跑，用来给文档里的「真实毫秒数」出数。
    ///
    /// `cargo test -p lumen-store --release like_scan_timing -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "手工基准：打印 LIKE 扫描耗时，不参与常规测试"]
    async fn like_scan_timing() {
        let temp = TempStore::new();
        let store = &temp.store;
        // 一只插件写满 2000 条（就是上限），再来 63 只，凑出聚合页最坏的扫描面。
        // `at` 摊在 28 天里，好让「带 since 的聚合」和「全量聚合」是两个量级。
        let start = std::time::Instant::now();
        for plugin in 0..64 {
            let id = if plugin == 0 {
                "demo".to_string()
            } else {
                format!("p{plugin}")
            };
            for index in 0..PLUGIN_LOG_RETAIN {
                let message = if index % 97 == 0 {
                    format!("kv 写入被拒 #{index}")
                } else {
                    format!("冒烟日志：开始探测 #{index}")
                };
                let day = 1 + (index % 28);
                let at = format!(
                    "2026-11-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
                    index % 24,
                    index % 60,
                    index % 60,
                    index % 1000
                );
                store
                    .insert_plugin_log(PluginLogEntry::new(&id, "info", &message).at(&at))
                    .await
                    .unwrap();
            }
        }
        println!(
            "写入 {} 行耗时 {:?}",
            64 * PLUGIN_LOG_RETAIN,
            start.elapsed()
        );

        let single = PluginLogFilter {
            search: Some("kv 写入".into()),
            ..PluginLogFilter::for_plugin("demo")
        };
        let mut best = std::time::Duration::MAX;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let page = store.list_plugin_logs_filtered(&single).await.unwrap();
            best = best.min(t.elapsed());
            assert!(!page.is_empty());
        }
        println!("单插件明细 LIKE（2000 行）：{best:?}");

        let mut best = std::time::Duration::MAX;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let total = store.count_plugin_logs_filtered(&single).await.unwrap();
            best = best.min(t.elapsed());
            assert!(total > 0);
        }
        println!("单插件 COUNT + LIKE（2000 行）：{best:?}");

        let all = AggregateLogFilter {
            search: Some("kv 写入".into()),
            ..AggregateLogFilter::all()
        };
        let mut best = std::time::Duration::MAX;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let page = store.list_aggregate_logs(&all).await.unwrap();
            best = best.min(t.elapsed());
            assert!(!page.is_empty());
        }
        println!("聚合明细 LIKE（128000 行、全时间窗）：{best:?}");

        let windowed = AggregateLogFilter {
            since: Some("2026-11-26T00:00:00.000Z".into()),
            ..all.clone()
        };
        let mut best = std::time::Duration::MAX;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let page = store.list_aggregate_logs(&windowed).await.unwrap();
            best = best.min(t.elapsed());
            assert!(!page.is_empty());
        }
        println!("聚合明细 LIKE（128000 行、近 3 天）：{best:?}");

        let mut best = std::time::Duration::MAX;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let tally = store.aggregate_log_plugins(&all).await.unwrap();
            best = best.min(t.elapsed());
            assert!(!tally.is_empty());
        }
        println!("聚合 tally + LIKE（128000 行）：{best:?}");

        let day = AggregateLogFilter {
            since: Some("2026-11-28T00:00:00.000Z".into()),
            ..all
        };
        let mut best = std::time::Duration::MAX;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let page = store.list_aggregate_logs(&day).await.unwrap();
            best = best.min(t.elapsed());
            assert!(!page.is_empty());
        }
        println!("聚合明细 LIKE（128000 行、近 1 天）：{best:?}");
    }
}
