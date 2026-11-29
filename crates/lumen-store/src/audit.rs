//! 统一审批日志（`approval_events`）。
//!
//! 语义见 `docs/features/approval-ledger.md`：工具审批与插件能力授权共用一个
//! **只追加**的账本，用来回答「谁在什么时候批准 / 拒绝 / 授权了什么」。
//!
//! 三条约定：
//!
//! - 只追加：除保留策略的裁剪外没有删除或修改路径，也没有对应的 HTTP 写接口；
//! - 一次动作一条：插件授权由 `StoreGrants` 在状态真的变化时写一条镜像事件，
//!   不重复写，也不搬运 `plugin_grant_events` 的历史；
//! - 写失败不打断回合：调用方（agent / API）自行 `tracing::warn!` 兜错，
//!   这里只负责返回 `Result`。

use std::collections::BTreeMap;

use lumen_core::models::ApprovalEvent;
use lumen_core::{time, Result};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

use crate::db::{db_err, Store};

/// 账本最多保留的条数。本地单机工具，日志不该无限长；调大会让 `GET /api/audit`
/// 的首屏更慢，调小会更快丢掉「上周谁批准过」的考古价值。
pub const AUDIT_RETAIN: i64 = 5000;

/// 聚合视图「按对象」最多返回的条数。
pub const AUDIT_ROLLUP_SUBJECTS: i64 = 100;

/// 聚合视图「按天」的默认窗口（天）。
pub const AUDIT_ROLLUP_DAYS: i64 = 14;

/// 聚合视图「按天」允许的最大窗口（天）。
pub const AUDIT_ROLLUP_DAYS_MAX: i64 = 90;

/// 一个对象（工具名或 `<pluginId>:<capability>`）在窗口内的动作计数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditBucket {
    pub subject: String,
    pub kind: String,
    pub allow: i64,
    pub deny: i64,
    pub always: i64,
    pub grant: i64,
    pub revoke: i64,
    pub auto: i64,
    pub last_at: String,
}

/// 某一天的动作计数；`day` 是 UTC 的 `YYYY-MM-DD`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditDay {
    pub day: String,
    pub count: i64,
    pub deny: i64,
}

/// 过滤后整个集合的合计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditTotals {
    pub total: i64,
    pub allow: i64,
    pub deny: i64,
    pub always: i64,
    pub grant: i64,
    pub revoke: i64,
    pub auto: i64,
    pub first_at: Option<String>,
    pub last_at: Option<String>,
}

/// 审批日志的聚合视图：按对象、按天、合计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditRollup {
    pub by_subject: Vec<AuditBucket>,
    pub by_day: Vec<AuditDay>,
    pub totals: AuditTotals,
}

/// 一条审计记录的只读派生视图：把 `meta` JSON 里认识的键翻译成字段，
/// 认不出的键收进 [`AuditMetaView::raw_keys`]，原始 `meta` 字符串保持不动。
///
/// 解析规则（[`AuditMetaView::from_meta`]）：
///
/// - `null` / 空串：得到空视图，`raw_invalid = false`（本来就没有 meta）；
/// - 解析失败或不是 JSON 对象：得到空视图，`raw_invalid = true`，原始串仍保留；
/// - 已知键类型正确就填字段，类型不对（例如 `tool` 是数字）则该键进 `raw_keys`；
/// - 未知键一律进 `raw_keys`，所以以后写 meta 的代码加字段也不会被悄悄吃掉。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditMetaView {
    pub tool: Option<String>,
    /// 参数预览：优先 `arguments` 的紧凑 JSON，其次 `argumentsBytes` 的字节数。
    pub arguments_preview: Option<String>,
    pub call_id: Option<String>,
    pub mode: Option<String>,
    pub approval_id: Option<String>,
    pub capability: Option<String>,
    pub plugin_id: Option<String>,
    /// 插件授权的来源（`api` / `cli` / `auto`）翻成中文说明。
    pub granted_at_note: Option<String>,
    /// 没被结构化识别、但仍可从原始 `meta` 里读到的键。
    pub raw_keys: Vec<String>,
    /// `meta` 不是 JSON 对象（含解析失败）时为 `true`。
    #[serde(default)]
    pub raw_invalid: bool,
}

impl AuditMetaView {
    /// 从原始 `meta` 派生。这是 `row_to_event` 之外的独立函数：列表接口拿到
    /// `ApprovalEvent` 后再调用它，`meta` 本身不做任何改写。
    pub fn from_meta(meta: Option<&str>) -> Self {
        let Some(raw) = meta.map(str::trim).filter(|raw| !raw.is_empty()) else {
            return Self::default();
        };
        let Ok(serde_json::Value::Object(map)) = serde_json::from_str(raw) else {
            return Self {
                raw_invalid: true,
                ..Self::default()
            };
        };

        let mut view = Self::default();
        let mut raw_keys = Vec::new();
        let mut arguments_bytes = None;
        let mut arguments_truncated = false;

        for (key, value) in &map {
            match key.as_str() {
                "tool" => view.tool = string_field(key, value, &mut raw_keys),
                "arguments" => {
                    view.arguments_preview = Some(truncate_preview(&compact_json(value), 120));
                }
                "callId" => view.call_id = string_field(key, value, &mut raw_keys),
                "mode" => view.mode = string_field(key, value, &mut raw_keys),
                "approvalId" => view.approval_id = string_field(key, value, &mut raw_keys),
                "capability" => view.capability = string_field(key, value, &mut raw_keys),
                "pluginId" => view.plugin_id = string_field(key, value, &mut raw_keys),
                "source" => {
                    view.granted_at_note = string_field(key, value, &mut raw_keys)
                        .map(|source| grant_source_note(&source))
                }
                "argumentsBytes" => match value.as_i64() {
                    Some(bytes) => arguments_bytes = Some(bytes),
                    None => raw_keys.push(key.clone()),
                },
                "argumentsTruncated" => match value.as_bool() {
                    Some(flag) => arguments_truncated = flag,
                    None => raw_keys.push(key.clone()),
                },
                _ => raw_keys.push(key.clone()),
            }
        }

        if view.arguments_preview.is_none() {
            if let Some(bytes) = arguments_bytes {
                let mut preview = format!("{{…}} {bytes} 字节");
                if arguments_truncated {
                    preview.push_str("（已截断）");
                }
                view.arguments_preview = Some(preview);
            }
        }
        raw_keys.sort();
        view.raw_keys = raw_keys;
        view
    }

    /// 前端 `kind=tool` / `kind=plugin` 的一行人话；`None` 表示没有可用摘要。
    pub fn summary(&self, kind: &str) -> Option<String> {
        match kind {
            "tool" => {
                let tool = self.tool.clone()?;
                let args = self
                    .arguments_preview
                    .clone()
                    .unwrap_or_else(|| "{…}".to_string());
                Some(format!("工具 {tool} · 参数 {args}"))
            }
            "plugin" => {
                let capability = self.capability.clone()?;
                match &self.plugin_id {
                    Some(plugin) => Some(format!("能力 {capability} · {plugin}")),
                    None => Some(format!("能力 {capability}")),
                }
            }
            _ => None,
        }
    }
}

/// 游标分页的一页：`next_cursor` 为空表示到底，`total` 是过滤后的总条数
/// （不受游标影响）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditPage {
    pub items: Vec<ApprovalEvent>,
    pub next_cursor: Option<i64>,
    pub total: i64,
}

fn string_field(
    key: &str,
    value: &serde_json::Value,
    raw_keys: &mut Vec<String>,
) -> Option<String> {
    match value.as_str() {
        Some(text) => Some(text.to_string()),
        None => {
            raw_keys.push(key.to_string());
            None
        }
    }
}

fn compact_json(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

/// 按字符（不是字节）截断，避免把中文切成半个。
fn truncate_preview(value: &str, max: usize) -> String {
    let mut out: String = value.chars().take(max).collect();
    if value.chars().count() > max {
        out.push('…');
    }
    out
}

fn grant_source_note(source: &str) -> String {
    match source {
        "api" => "页面授权".to_string(),
        "cli" => "CLI 授权".to_string(),
        "auto" => "默认授予".to_string(),
        other => other.to_string(),
    }
}

/// 一条待写入的审计事件：`id` 与 `at` 由数据库/本模块生成。
#[derive(Debug, Clone)]
pub struct NewAuditEvent {
    pub kind: String,
    pub subject: String,
    pub action: String,
    pub actor: String,
    pub session_id: Option<String>,
    pub note: Option<String>,
    pub meta: Option<String>,
}

impl NewAuditEvent {
    pub fn new(
        kind: impl Into<String>,
        subject: impl Into<String>,
        action: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            subject: subject.into(),
            action: action.into(),
            actor: "user".into(),
            session_id: None,
            note: None,
            meta: None,
        }
    }

    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = actor.into();
        self
    }

    pub fn session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn meta(mut self, meta: impl Into<String>) -> Self {
        self.meta = Some(meta.into());
        self
    }
}

/// 审计查询条件：字段之间是 AND，`None` 表示不过滤。
#[derive(Debug, Clone)]
pub struct AuditFilter {
    pub kind: Option<String>,
    pub action: Option<String>,
    pub subject: Option<String>,
    pub session_id: Option<String>,
    /// 起始时间下界，SQL 里是 `at >= ?`。值应当先经过 [`normalize_since`]：
    /// 只给日期时保留 `YYYY-MM-DD`（按字符串前缀比较即当天零点起），
    /// 给 RFC3339 时统一成 UTC 毫秒精度，和 `approval_events.at` 的写法一致。
    pub since: Option<String>,
    /// 游标：只返回 `id < cursor` 的记录。游标就是上一页最后一条的 `id`，
    /// 因为列表固定按 `id DESC` 排序，所以严格小于既不会重复也不会漏行。
    pub cursor: Option<i64>,
    pub limit: i64,
    /// 聚合视图的按天窗口；[`Store::list_audit`] 忽略它。
    /// `since` 非空时按 `since` 的日期起算，本字段被忽略。
    pub days: i64,
}

impl AuditFilter {
    pub fn new(limit: i64) -> Self {
        Self {
            kind: None,
            action: None,
            subject: None,
            session_id: None,
            since: None,
            cursor: None,
            limit,
            days: AUDIT_ROLLUP_DAYS,
        }
    }
}

/// 把用户给的 `since` 收敛成可以和 `approval_events.at` 直接比较的字符串。
///
/// 接受两种写法：
/// - `YYYY-MM-DD`：保留原样，`at >= 'YYYY-MM-DD'` 等价于「当天 00:00 UTC 起」；
/// - RFC3339（带 `Z` 或 `+08:00` 时区）：转成 UTC、毫秒精度、`Z` 结尾，
///   和 [`lumen_core::time::now_iso`] 的落库格式一致。
///
/// 其它输入返回 `None`，由 API 层转成 400，而不是静默忽略一个拼错的时间。
pub fn normalize_since(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.len() == 10
        && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(|date| date.format("%Y-%m-%d").to_string())
            .is_ok()
    {
        return Some(value.to_string());
    }
    time::parse_iso(value).map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

impl Store {
    /// 写一条审计事件，写完顺手裁到 [`AUDIT_RETAIN`] 条（同一个事务）。
    pub async fn record_audit(&self, event: NewAuditEvent) -> Result<ApprovalEvent> {
        let at = time::now_iso();
        let NewAuditEvent {
            kind,
            subject,
            action,
            actor,
            session_id,
            note,
            meta,
        } = event;
        let saved = ApprovalEvent {
            id: 0,
            kind,
            subject,
            action,
            actor,
            at,
            session_id,
            session_title: None,
            note,
            meta,
        };
        let inserted = saved.clone();
        let id = self
            .call_mut(move |conn| {
                let tx = conn.transaction().map_err(db_err)?;
                tx.execute(
                    "INSERT INTO approval_events
                         (kind, subject, action, actor, at, session_id, note, meta)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        inserted.kind,
                        inserted.subject,
                        inserted.action,
                        inserted.actor,
                        inserted.at,
                        inserted.session_id,
                        inserted.note,
                        inserted.meta,
                    ],
                )
                .map_err(db_err)?;
                let id = tx.last_insert_rowid();
                trim(&tx, AUDIT_RETAIN).map_err(db_err)?;
                tx.commit().map_err(db_err)?;
                Ok(id)
            })
            .await?;
        Ok(ApprovalEvent { id, ..saved })
    }

    /// 按 id 查一条审计事件；没有就是 `None`（只读，给「钩子试跑」取样用）。
    ///
    /// 0.35.0 起 `kind=tool` 的记录在 `meta.arguments` 里带参数原文，
    /// 所以一条审批记录能还原成一次真实调用；更早的记录只有工具名。
    pub async fn audit_event(&self, id: i64) -> Result<Option<ApprovalEvent>> {
        self.call(move |conn| {
            conn.query_row(
                "SELECT a.id, a.kind, a.subject, a.action, a.actor, a.at,
                        a.session_id, s.title, a.note, a.meta
                 FROM approval_events a
                 LEFT JOIN sessions s ON s.id = a.session_id
                 WHERE a.id = ?1",
                params![id],
                row_to_event,
            )
            .optional()
            .map_err(db_err)
        })
        .await
    }

    /// 倒序查审计事件；`filter.cursor` 非空时只返回更早的页。
    pub async fn list_audit(&self, filter: AuditFilter) -> Result<Vec<ApprovalEvent>> {
        self.call(move |conn| {
            let limit = filter.limit.clamp(1, AUDIT_RETAIN);
            query_audit(conn, &filter, limit)
        })
        .await
    }

    /// 游标分页：多取一条判断是否还有下一页，`total` 是过滤后的总条数。
    ///
    /// 游标是上一页最后一条的 `id`，下一页查 `id < cursor`；`id` 主键唯一且
    /// 固定 `ORDER BY id DESC`，所以翻页不重不漏。`total` 不随游标缩小，
    /// 前端才能显示「已加载 N / 共 M 条」。
    pub async fn list_audit_page(&self, filter: AuditFilter) -> Result<AuditPage> {
        self.call(move |conn| {
            let limit = filter.limit.clamp(1, AUDIT_RETAIN);
            let mut items = query_audit(conn, &filter, limit + 1)?;
            let has_more = items.len() as i64 > limit;
            if has_more {
                items.truncate(limit as usize);
            }
            let next_cursor = if has_more {
                items.last().map(|event| event.id)
            } else {
                None
            };
            let total = count_audit(conn, &filter)?;
            Ok(AuditPage {
                items,
                next_cursor,
                total,
            })
        })
        .await
    }

    /// 导出用的查询：最多取 [`AUDIT_RETAIN`] 条，并告诉调用方是否还有更多。
    ///
    /// 多查一条（`AUDIT_RETAIN + 1`）来判断截断；只返回前 5000 条，
    /// 响应头 `x-lumen-truncated: 1` 就是由这里的 bool 决定的。
    pub async fn export_audit(&self, filter: AuditFilter) -> Result<(Vec<ApprovalEvent>, bool)> {
        self.call(move |conn| {
            let mut rows = query_audit(conn, &filter, AUDIT_RETAIN + 1)?;
            let truncated = rows.len() as i64 > AUDIT_RETAIN;
            rows.truncate(AUDIT_RETAIN as usize);
            Ok((rows, truncated))
        })
        .await
    }

    /// 聚合视图：按对象、按天、合计。
    ///
    /// 过滤语义与 [`Store::list_audit`] 完全一致（kind / action / subject /
    /// session_id 都是可选的 AND 条件）；`action` 会先过滤再按天分组，所以
    /// `by_day` 的 `count` 也是过滤后的条数。`filter.days` 只影响按天窗口，
    /// 会被夹到 1..=[`AUDIT_ROLLUP_DAYS_MAX`]。
    pub async fn audit_rollup(&self, filter: AuditFilter) -> Result<AuditRollup> {
        let (dates, since_day) = match filter.since.as_deref() {
            Some(since) => {
                let dates = since_dates(since);
                let first = dates.first().cloned().unwrap_or_default();
                (dates, first)
            }
            None => {
                let days = filter.days.clamp(1, AUDIT_ROLLUP_DAYS_MAX);
                let dates = date_range(days);
                let first = dates.first().cloned().unwrap_or_default();
                (dates, first)
            }
        };
        self.call(move |conn| {
            let (where_sql, values) = audit_where(&filter);
            let by_subject = subject_buckets(conn, &where_sql, &values)?;
            let by_day = daily_counts(conn, &where_sql, &values, &dates, &since_day)?;
            let totals = totals(conn, &where_sql, &values)?;
            Ok(AuditRollup {
                by_subject,
                by_day,
                totals,
            })
        })
        .await
    }

    /// 裁到最近 `retain` 条，返回删掉的条数。
    ///
    /// 只给 [`Store::record_audit`] 与测试用：没有任何 HTTP 接口能触发它，
    /// 「审计不可改」这条约束在 API 层仍然成立。
    pub async fn trim_audit(&self, retain: i64) -> Result<usize> {
        self.call(move |conn| trim(conn, retain).map_err(db_err))
            .await
    }
}

/// 把 [`AuditFilter`] 的四个可选条件翻成 `WHERE` 片段，顺序固定，配合同序的
/// 参数值给 `list_audit` 与聚合查询共用。
fn audit_where(filter: &AuditFilter) -> (String, Vec<Value>) {
    let mut sql = String::from(" WHERE 1 = 1");
    let mut values = Vec::new();
    for (column, value) in [
        ("kind", &filter.kind),
        ("action", &filter.action),
        ("subject", &filter.subject),
        ("session_id", &filter.session_id),
    ] {
        if let Some(value) = value {
            sql.push_str(" AND a.");
            sql.push_str(column);
            sql.push_str(" = ?");
            values.push(Value::Text(value.clone()));
        }
    }
    if let Some(since) = &filter.since {
        sql.push_str(" AND a.at >= ?");
        values.push(Value::Text(since.clone()));
    }
    if let Some(cursor) = filter.cursor {
        sql.push_str(" AND a.id < ?");
        values.push(Value::Integer(cursor));
    }
    (sql, values)
}

/// 过滤后的总条数；游标只管翻页，不参与 `total`（否则「共 M 条」会越翻越小）。
fn count_audit(conn: &Connection, filter: &AuditFilter) -> Result<i64> {
    let mut unbounded = filter.clone();
    unbounded.cursor = None;
    let (where_sql, values) = audit_where(&unbounded);
    conn.query_row(
        &format!("SELECT COUNT(*) FROM approval_events a{where_sql}"),
        params_from_iter(values),
        |row| row.get(0),
    )
    .map_err(db_err)
}

/// 按过滤条件倒序取最多 `limit` 条。列表与导出共用同一段 WHERE 和列顺序。
///
/// `LEFT JOIN sessions` 只用来补 `session_title`：`approval_events` 本身没有
/// 外键，会话删了事件仍在，join 不到时标题就是 `NULL`。
fn query_audit(conn: &Connection, filter: &AuditFilter, limit: i64) -> Result<Vec<ApprovalEvent>> {
    let (where_sql, mut values) = audit_where(filter);
    let mut sql = format!(
        "SELECT a.id, a.kind, a.subject, a.action, a.actor, a.at,
                a.session_id, s.title, a.note, a.meta
         FROM approval_events a
         LEFT JOIN sessions s ON s.id = a.session_id{where_sql}"
    );
    sql.push_str(" ORDER BY a.id DESC LIMIT ?");
    values.push(Value::Integer(limit));

    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(params_from_iter(values), row_to_event)
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(db_err)?);
    }
    Ok(out)
}

/// 一行的读取顺序：`id, kind, subject, action, actor, at, session_id,
/// session_title, note, meta`。只被 `query_audit` 与 `audit_event` 共用。
fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalEvent> {
    Ok(ApprovalEvent {
        id: row.get(0)?,
        kind: row.get(1)?,
        subject: row.get(2)?,
        action: row.get(3)?,
        actor: row.get(4)?,
        at: row.get(5)?,
        session_id: row.get(6)?,
        session_title: row.get(7)?,
        note: row.get(8)?,
        meta: row.get(9)?,
    })
}

/// `by_subject`：一个对象一行，按总动作数倒序，同数按 subject 升序。
///
/// `approval_events` 的 action 有 CHECK 约束，六类互斥，所以 `COUNT(*)` 就是
/// 六个计数之和；用 `COUNT(*)` 排序不必把六列再加一遍。
fn subject_buckets(conn: &Connection, where_sql: &str, base: &[Value]) -> Result<Vec<AuditBucket>> {
    let sql = format!(
        "SELECT subject, MAX(kind),
                SUM(CASE WHEN action = 'allow' THEN 1 ELSE 0 END),
                SUM(CASE WHEN action = 'deny' THEN 1 ELSE 0 END),
                SUM(CASE WHEN action = 'always' THEN 1 ELSE 0 END),
                SUM(CASE WHEN action = 'grant' THEN 1 ELSE 0 END),
                SUM(CASE WHEN action = 'revoke' THEN 1 ELSE 0 END),
                SUM(CASE WHEN action = 'auto' THEN 1 ELSE 0 END),
                MAX(at)
         FROM approval_events a{where_sql}
         GROUP BY subject
         ORDER BY COUNT(*) DESC, subject ASC
         LIMIT ?"
    );
    let mut values = base.to_vec();
    values.push(Value::Integer(AUDIT_ROLLUP_SUBJECTS));
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| {
            Ok(AuditBucket {
                subject: row.get(0)?,
                kind: row.get(1)?,
                allow: row.get(2)?,
                deny: row.get(3)?,
                always: row.get(4)?,
                grant: row.get(5)?,
                revoke: row.get(6)?,
                auto: row.get(7)?,
                last_at: row.get(8)?,
            })
        })
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(db_err)?);
    }
    Ok(out)
}

/// `by_day`：先套同一个过滤条件，再按 `substr(at, 1, 10)` 分组。
///
/// 只取窗口内的事件（`>= since`），然后由 [`date_range`] 逐日取数、缺的补 0；
/// 这样窗口外的事件不会混进来，窗口内没人动作的日期也一定有一根 0 柱。
fn daily_counts(
    conn: &Connection,
    where_sql: &str,
    base: &[Value],
    dates: &[String],
    since: &str,
) -> Result<Vec<AuditDay>> {
    let sql = format!(
        "SELECT substr(at, 1, 10) AS day, COUNT(*),
                SUM(CASE WHEN action = 'deny' THEN 1 ELSE 0 END)
         FROM approval_events a{where_sql} AND substr(at, 1, 10) >= ?
         GROUP BY day
         ORDER BY day ASC"
    );
    let mut values = base.to_vec();
    values.push(Value::Text(since.to_string()));
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(db_err)?;
    let mut by_date = BTreeMap::new();
    for row in rows {
        let (day, count, deny) = row.map_err(db_err)?;
        by_date.insert(day, (count, deny));
    }
    Ok(dates
        .iter()
        .map(|day| {
            let (count, deny) = by_date.remove(day).unwrap_or((0, 0));
            AuditDay {
                day: day.clone(),
                count,
                deny,
            }
        })
        .collect())
}

/// `totals`：过滤后整个集合的合计与首末时间；空集合也返回一行 0。
fn totals(conn: &Connection, where_sql: &str, values: &[Value]) -> Result<AuditTotals> {
    let sql = format!(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN action = 'allow' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN action = 'deny' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN action = 'always' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN action = 'grant' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN action = 'revoke' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN action = 'auto' THEN 1 ELSE 0 END), 0),
                MIN(at), MAX(at)
         FROM approval_events a{where_sql}"
    );
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    stmt.query_row(params_from_iter(values), |row| {
        Ok(AuditTotals {
            total: row.get(0)?,
            allow: row.get(1)?,
            deny: row.get(2)?,
            always: row.get(3)?,
            grant: row.get(4)?,
            revoke: row.get(5)?,
            auto: row.get(6)?,
            first_at: row.get(7)?,
            last_at: row.get(8)?,
        })
    })
    .map_err(db_err)
}

/// 最近 `days` 天的 UTC 日期（从旧到新），写法和 `usage::date_range` 一致。
fn date_range(days: i64) -> Vec<String> {
    let today = chrono::Utc::now().date_naive();
    (0..days)
        .rev()
        .map(|i| {
            (today - chrono::Duration::days(i))
                .format("%Y-%m-%d")
                .to_string()
        })
        .collect()
}

/// `since` 命中的按天窗口：从 `since` 当天到今天（UTC，两端都含）。
///
/// 最长仍按 [`AUDIT_ROLLUP_DAYS_MAX`] 截断：一个 2020 年的 `since` 不该让
/// 柱状图画出两千根柱子；截断只影响按天窗口，按对象与合计仍覆盖完整 `since`。
fn since_dates(since: &str) -> Vec<String> {
    let today = chrono::Utc::now().date_naive();
    let day = since.get(..10).unwrap_or(since);
    let start = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap_or(today);
    let earliest = today - chrono::Duration::days(AUDIT_ROLLUP_DAYS_MAX - 1);
    let start = start.clamp(earliest, today);
    let days = (today - start).num_days() + 1;
    date_range(days)
}

fn trim(conn: &Connection, retain: i64) -> rusqlite::Result<usize> {
    if retain <= 0 {
        return Ok(0);
    }
    conn.execute(
        "DELETE FROM approval_events
         WHERE id NOT IN (SELECT id FROM approval_events ORDER BY id DESC LIMIT ?1)",
        params![retain],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn normalizes_date_and_rfc3339_bounds() {
        assert_eq!(
            normalize_since(" 2026-11-30 ").as_deref(),
            Some("2026-11-30")
        );
        assert_eq!(
            normalize_since("2026-11-30T05:06:07+08:00").as_deref(),
            Some("2026-11-29T21:06:07.000Z")
        );
        assert_eq!(
            normalize_since("2026-11-30T05:06:07.123Z").as_deref(),
            Some("2026-11-30T05:06:07.123Z")
        );
        assert_eq!(normalize_since("2026-02-30"), None);
        assert_eq!(normalize_since("昨天"), None);
        assert_eq!(normalize_since(""), None);
    }

    #[tokio::test]
    async fn export_is_capped_and_since_filters() {
        let dir = std::env::temp_dir().join(format!("lumen-audit-export-{}", lumen_core::new_id()));
        let store = Store::open(dir.join("lumen.db")).unwrap();
        let total = AUDIT_RETAIN + 1;
        store
            .call(move |conn| {
                conn.execute_batch("BEGIN").map_err(db_err)?;
                for index in 0..total {
                    conn.execute(
                        "INSERT INTO approval_events(kind, subject, action, actor, at)
                         VALUES ('tool', ?1, 'allow', 'user', '2026-11-30T00:00:00.000Z')",
                        params![format!("tool-{index}")],
                    )
                    .map_err(db_err)?;
                }
                conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(())
            })
            .await
            .unwrap();
        let (rows, truncated) = store.export_audit(AuditFilter::new(10)).await.unwrap();
        assert_eq!(
            rows.len() as i64,
            AUDIT_RETAIN,
            "导出上限按 AUDIT_RETAIN 截断"
        );
        assert!(truncated, "多出的一条只用来置截断标记，不进结果");

        let mut filter = AuditFilter::new(10);
        filter.since = normalize_since("2999-01-01");
        let (rows, truncated) = store.export_audit(filter).await.unwrap();
        assert!(rows.is_empty());
        assert!(!truncated);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn since_day_window_is_capped() {
        let dates = since_dates("2000-01-01T00:00:00.000Z");
        assert_eq!(dates.len() as i64, AUDIT_ROLLUP_DAYS_MAX);
        let today = chrono::Utc::now()
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();
        assert_eq!(dates.last(), Some(&today));
        // 未来时间只画今天一根柱子，不出现空窗口。
        assert_eq!(since_dates("2999-01-01T00:00:00Z").len(), 1);
    }
}
