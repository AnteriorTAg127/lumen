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

use lumen_core::models::ApprovalEvent;
use lumen_core::{time, Result};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection};

use crate::db::{db_err, Store};

/// 账本最多保留的条数。本地单机工具，日志不该无限长；调大会让 `GET /api/audit`
/// 的首屏更慢，调小会更快丢掉「上周谁批准过」的考古价值。
pub const AUDIT_RETAIN: i64 = 5000;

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
    pub limit: i64,
}

impl AuditFilter {
    pub fn new(limit: i64) -> Self {
        Self {
            kind: None,
            action: None,
            subject: None,
            session_id: None,
            limit,
        }
    }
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

    /// 倒序查审计事件。
    pub async fn list_audit(&self, filter: AuditFilter) -> Result<Vec<ApprovalEvent>> {
        self.call(move |conn| {
            let mut sql = String::from(
                "SELECT id, kind, subject, action, actor, at, session_id, note, meta
                 FROM approval_events WHERE 1 = 1",
            );
            let mut values: Vec<Value> = Vec::new();
            if let Some(kind) = filter.kind {
                sql.push_str(" AND kind = ?");
                values.push(Value::Text(kind));
            }
            if let Some(action) = filter.action {
                sql.push_str(" AND action = ?");
                values.push(Value::Text(action));
            }
            if let Some(subject) = filter.subject {
                sql.push_str(" AND subject = ?");
                values.push(Value::Text(subject));
            }
            if let Some(session_id) = filter.session_id {
                sql.push_str(" AND session_id = ?");
                values.push(Value::Text(session_id));
            }
            sql.push_str(" ORDER BY id DESC LIMIT ?");
            values.push(Value::Integer(filter.limit.clamp(1, AUDIT_RETAIN)));

            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(params_from_iter(values), |row| {
                    Ok(ApprovalEvent {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        subject: row.get(2)?,
                        action: row.get(3)?,
                        actor: row.get(4)?,
                        at: row.get(5)?,
                        session_id: row.get(6)?,
                        note: row.get(7)?,
                        meta: row.get(8)?,
                    })
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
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
