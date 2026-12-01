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
    pub limit: i64,
    pub before_id: Option<String>,
}

impl PluginLogFilter {
    /// 某插件的默认筛选：不限会话、不限等级、不限时间、第一页从最新开始。
    pub fn for_plugin(plugin_id: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            session_id: None,
            min_level: None,
            since: None,
            until: None,
            limit: PLUGIN_LOG_PAGE_MAX,
            before_id: None,
        }
    }

    /// SQL 里的等级阈值（`?5`）：`None` 表示不筛。
    pub fn min_rank(&self) -> Option<i64> {
        self.min_level.map(LogLevel::rank)
    }

    /// 入口归一：空白字符串一律视为没传，时间归一成定长 UTC 毫秒串，`limit` 夹取。
    ///
    /// 时间串如果**不是** RFC3339 会被 [`normalize_log_since`] 丢成 `None`（等于不筛）——
    /// 这是有意的宽容：存储层不做参数校验，`400` 由 HTTP / CLI 层给；直接调存储层的
    /// 内部调用方（宿主、测试）不该因为一个时间串就把整次查询作废。
    fn normalized(mut self) -> Self {
        self.session_id = normalize_session(self.session_id.as_deref()).map(str::to_string);
        self.since = self.since.as_deref().and_then(normalize_log_since);
        self.until = self.until.as_deref().and_then(normalize_log_since);
        self.before_id = normalize_session(self.before_id.as_deref()).map(str::to_string);
        self.limit = self.limit.clamp(1, PLUGIN_LOG_FETCH_MAX);
        self
    }
}

/// [`Store::list_plugin_logs_filtered`] 与 [`Store::count_plugin_logs_filtered`] 共用的
/// WHERE 主体（`?1`..`?5`）：插件、会话、时间下界、时间上界、等级阈值。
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
                END >= ?5)";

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
    /// at <  (SELECT at FROM plugin_logs WHERE id = ?6)
    /// OR (at = (SELECT at FROM plugin_logs WHERE id = ?6) AND id < ?6)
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
        self.call(move |conn| {
            let sql = format!(
                "SELECT id, plugin_id, level, message, at, session_id
                 FROM plugin_logs
                 WHERE {FILTER_WHERE}
                   AND (?6 IS NULL
                        OR at < (SELECT cursor.at FROM plugin_logs cursor WHERE cursor.id = ?6)
                        OR (at = (SELECT cursor.at FROM plugin_logs cursor WHERE cursor.id = ?6)
                            AND id < ?6))
                 ORDER BY at DESC, id DESC
                 LIMIT ?7"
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
    pub async fn count_plugin_logs_filtered(&self, filter: &PluginLogFilter) -> Result<i64> {
        let filter = filter.clone().normalized();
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
}
