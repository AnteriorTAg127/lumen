//! 回合 Trace 与 Span 的持久化。保留策略见 `docs/features/cost-reliability.md` §9。

use std::collections::HashMap;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use lumen_core::models::cost::{TraceSpan, TraceStatus, TurnTrace};
use lumen_core::{time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde_json::{json, Value};

use crate::db::{db_err, json as encode_json};
use crate::{all, read_enum, read_json, Store};

const SPAN_CAP: usize = 512;
const TRACE_CAP: i64 = 100_000;
const PURGE_BATCH: usize = 500;
const RETENTION_DAYS: i64 = 30;

#[derive(Debug, Clone)]
pub struct TraceFilter {
    pub session_id: Option<String>,
    pub status: Option<TraceStatus>,
    /// Inclusive RFC 3339 lower bound on creation time.
    pub since: Option<String>,
    pub limit: usize,
}

impl Default for TraceFilter {
    fn default() -> Self {
        Self {
            session_id: None,
            status: None,
            since: None,
            limit: 50,
        }
    }
}

fn row_to_trace(row: &Row<'_>) -> rusqlite::Result<TurnTrace> {
    Ok(TurnTrace {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        status: read_enum(row, "status")?,
        detail_kept: row.get("detail_kept")?,
        duration_ms: row.get("duration_ms")?,
        error_code: row.get("error_code")?,
        summary: read_json(row, "summary_json")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        finished_at: row.get("finished_at")?,
    })
}

fn row_to_span(row: &Row<'_>) -> rusqlite::Result<TraceSpan> {
    Ok(TraceSpan {
        id: row.get("id")?,
        trace_id: row.get("trace_id")?,
        parent_id: row.get("parent_id")?,
        name: row.get("name")?,
        start_offset_ms: row.get("start_offset_ms")?,
        duration_ms: row.get("duration_ms")?,
        status: row.get("status")?,
        attrs: read_json(row, "attrs_json")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn not_found(id: &str) -> Error {
    Error::not_found(format!("Trace {id}"))
}

fn load_trace(conn: &Connection, id: &str) -> Result<TurnTrace> {
    conn.query_row("SELECT * FROM traces WHERE id=?1", [id], row_to_trace)
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| not_found(id))
}

fn load_spans(conn: &Connection, id: &str) -> Result<Vec<TraceSpan>> {
    all(
        conn,
        "SELECT * FROM trace_spans WHERE trace_id=?1 ORDER BY start_offset_ms,id",
        [id],
        row_to_span,
    )
}

fn active(status: TraceStatus) -> bool {
    matches!(status, TraceStatus::Queued | TraceStatus::Running)
}

fn mark_truncated(summary: &mut Value) {
    match summary {
        Value::Object(fields) => {
            fields.insert("truncated".to_owned(), Value::Bool(true));
        }
        value => *value = json!({"truncated": true, "value": value.take()}),
    }
}

// Stored timestamps use fixed millisecond precision. Round a sub-millisecond
// cutoff up so both SQL predicates (`>=` since, `<` expiry) stay exact.
fn timestamp_cutoff(at: DateTime<Utc>) -> Result<String> {
    let at = at
        .checked_add_signed(Duration::nanoseconds(i64::from(
            (1_000_000 - at.timestamp_subsec_nanos() % 1_000_000) % 1_000_000,
        )))
        .ok_or_else(|| Error::bad_request("Trace 时间超出范围"))?;
    Ok(at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn diagnostic(span: &TraceSpan) -> bool {
    span.status != "ok"
        || span.name.split(['.', '_', '-']).any(|part| {
            part.eq_ignore_ascii_case("fallback") || part.eq_ignore_ascii_case("failover")
        })
        || ["fallback", "failover", "degraded"]
            .iter()
            .any(|key| match span.attrs.get(*key) {
                None | Some(Value::Null | Value::Bool(false)) => false,
                Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
                Some(Value::String(s)) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
                _ => true,
            })
}

/// Resolve the combined forest before writing anything. Depths also give a
/// parent-first insertion / child-first deletion order, without FK deferral.
fn span_forest(spans: &[&TraceSpan]) -> Result<(Vec<Option<usize>>, Vec<usize>)> {
    let mut indices = HashMap::with_capacity(spans.len());
    for (i, span) in spans.iter().enumerate() {
        if indices.insert(span.id.as_str(), i).is_some() {
            return Err(Error::conflict(format!("Span {} 已存在", span.id)));
        }
    }
    let parents = spans
        .iter()
        .map(|span| {
            span.parent_id
                .as_deref()
                .map(|id| {
                    indices
                        .get(id)
                        .copied()
                        .ok_or_else(|| Error::bad_request(format!("缺少父 Span {id}")))
                })
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    let mut depths = vec![0; spans.len()];
    let mut visited = vec![false; spans.len()];
    let mut path = Vec::new();
    for start in 0..spans.len() {
        let mut cursor = Some(start);
        while let Some(i) = cursor {
            if depths[i] != 0 {
                break;
            }
            if visited[i] {
                return Err(Error::bad_request("Span 父子关系成环"));
            }
            visited[i] = true;
            path.push(i);
            cursor = parents[i];
        }
        let mut depth = cursor.map_or(0, |i| depths[i]);
        for i in path.drain(..).rev() {
            depth += 1;
            depths[i] = depth;
        }
    }
    Ok((parents, depths))
}

fn retain_spans(spans: &[&TraceSpan], parents: &[Option<usize>], depths: &[usize]) -> Vec<bool> {
    if spans.len() <= SPAN_CAP {
        return vec![true; spans.len()];
    }
    let mut timeline: Vec<_> = (0..spans.len()).collect();
    timeline.sort_unstable_by_key(|&i| (spans[i].start_offset_ms, spans[i].id.as_str()));
    let mut kept = vec![false; spans.len()];
    let mut remaining = SPAN_CAP;
    let mut path = Vec::new();
    let mut select = |i: usize| {
        if remaining == 0 || kept[i] || depths[i] > SPAN_CAP {
            return;
        }
        path.clear();
        let mut cursor = Some(i);
        while let Some(j) = cursor {
            if kept[j] {
                break;
            }
            if path.len() == remaining {
                return;
            }
            path.push(j);
            cursor = parents[j];
        }
        remaining -= path.len();
        for &j in &path {
            kept[j] = true;
        }
    };

    // Compare the retained rows plus this batch (not previously evicted spans).
    // Order is (start_offset_ms, id). Try diagnostic spans (status != "ok" or
    // explicit fallback markers) first, then alternate earliest/latest across
    // the timeline. A candidate and all its
    // missing ancestors are admitted together or skipped if they would exceed
    // the cap. In particular, a too-deep diagnostic or endpoint can be omitted;
    // we never reparent a retained span or leave it subject to a parent cascade.
    for &i in &timeline {
        if diagnostic(spans[i]) {
            select(i);
        }
    }
    for (&first, &last) in timeline
        .iter()
        .zip(timeline.iter().rev())
        .take(timeline.len().div_ceil(2))
    {
        select(first);
        select(last);
    }
    kept
}

impl Store {
    pub async fn create_trace(
        &self,
        id: &str,
        session_id: &str,
        status: TraceStatus,
    ) -> Result<TurnTrace> {
        let (id, session_id) = (id.to_owned(), session_id.to_owned());
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let now = time::now_iso();
            let trace = tx
                .query_row(
                    "INSERT INTO traces(id,session_id,status,created_at,updated_at,finished_at)
                 VALUES (?1,?2,?3,?4,?4,?5) ON CONFLICT(id) DO NOTHING RETURNING *",
                    params![
                        id,
                        session_id,
                        status.as_str(),
                        now,
                        (!active(status)).then_some(&now)
                    ],
                    row_to_trace,
                )
                .optional()
                .map_err(|err| {
                    if err.sqlite_error().is_some_and(|e| {
                        e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
                    }) {
                        Error::not_found(format!("会话 {session_id}"))
                    } else {
                        db_err(err)
                    }
                })?
                .ok_or_else(|| Error::conflict(format!("Trace {id} 已存在")))?;
            tx.commit().map_err(db_err)?;
            Ok(trace)
        })
        .await
    }

    /// Promote a queued trace when it leaves the queue. Already running is a no-op.
    pub async fn mark_trace_running(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            match load_trace(&tx, &id)?.status {
                TraceStatus::Queued => {
                    tx.execute(
                        "UPDATE traces SET status='running',updated_at=?2 WHERE id=?1",
                        params![id, time::now_iso()],
                    )
                    .map_err(db_err)?;
                }
                TraceStatus::Running => {}
                _ => return Err(Error::conflict(format!("Trace {id} 已结束"))),
            }
            tx.commit().map_err(db_err)
        })
        .await
    }

    pub async fn finish_trace(
        &self,
        id: &str,
        status: TraceStatus,
        duration_ms: i64,
        error_code: Option<&str>,
        mut summary: Value,
    ) -> Result<TurnTrace> {
        if active(status) || duration_ms < 0 {
            return Err(Error::bad_request("Trace 定稿状态或耗时无效"));
        }
        let (id, error_code) = (id.to_owned(), error_code.map(str::to_owned));
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let before = load_trace(&tx, &id)?;
            if before.summary.get("truncated") == Some(&Value::Bool(true)) {
                mark_truncated(&mut summary);
            }
            let trace = tx
                .query_row(
                    "UPDATE traces SET status=?2,duration_ms=?3,error_code=?4,summary_json=?5,
                 updated_at=?6,finished_at=COALESCE(finished_at,?6) WHERE id=?1 RETURNING *",
                    params![
                        id,
                        status.as_str(),
                        duration_ms,
                        error_code,
                        encode_json(&summary),
                        time::now_iso()
                    ],
                    row_to_trace,
                )
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(trace)
        })
        .await
    }

    pub async fn get_trace(&self, id: &str) -> Result<TurnTrace> {
        let id = id.to_owned();
        self.call(move |conn| load_trace(conn, &id)).await
    }

    pub async fn list_traces(&self, filter: TraceFilter) -> Result<Vec<TurnTrace>> {
        let since = filter
            .since
            .as_deref()
            .map(|since| {
                timestamp_cutoff(
                    time::parse_iso(since)
                        .ok_or_else(|| Error::bad_request("Trace since 应为 RFC3339 时间"))?,
                )
            })
            .transpose()?;
        self.call(move |conn| {
            // Use the session/timeline index when filtering on a session.
            let sql = if filter.session_id.is_some() {
                "SELECT * FROM traces WHERE session_id=?1 AND (?2 IS NULL OR status=?2)
                 AND created_at>=COALESCE(?3,'') ORDER BY created_at DESC,id DESC LIMIT ?4"
            } else {
                "SELECT * FROM traces WHERE ?1 IS NULL AND (?2 IS NULL OR status=?2)
                 AND created_at>=COALESCE(?3,'') ORDER BY created_at DESC,id DESC LIMIT ?4"
            };
            all(
                conn,
                sql,
                params![
                    filter.session_id,
                    filter.status.map(TraceStatus::as_str),
                    since,
                    sql_limit(filter.limit)
                ],
                row_to_trace,
            )
        })
        .await
    }

    pub async fn append_spans(&self, trace_id: &str, spans: &[TraceSpan]) -> Result<()> {
        if spans
            .iter()
            .any(|s| s.trace_id != trace_id || s.start_offset_ms < 0 || s.duration_ms < 0)
        {
            return Err(Error::bad_request("Span 的 Trace ID、偏移或耗时无效"));
        }
        let (trace_id, batch) = (trace_id.to_owned(), spans.to_owned());
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let mut trace = load_trace(&tx, &trace_id)?;
            if batch.is_empty() {
                return Ok(());
            }
            let existing = load_spans(&tx, &trace_id)?;
            let spans: Vec<_> = existing.iter().chain(&batch).collect();
            let (parents, depths) = span_forest(&spans)?;
            let kept = retain_spans(&spans, &parents, &depths);
            {
                let mut evicted: Vec<_> = (0..existing.len()).filter(|&i| !kept[i]).collect();
                evicted.sort_unstable_by_key(|&i| std::cmp::Reverse(depths[i]));
                let mut delete = tx.prepare("DELETE FROM trace_spans WHERE trace_id=?1 AND id=?2").map_err(db_err)?;
                for i in evicted {
                    delete.execute(params![trace_id, spans[i].id]).map_err(db_err)?;
                }
                let mut added: Vec<_> = (existing.len()..spans.len()).filter(|&i| kept[i]).collect();
                added.sort_unstable_by_key(|&i| depths[i]);
                let mut insert = tx.prepare(
                    "INSERT INTO trace_spans(id,trace_id,parent_id,name,start_offset_ms,duration_ms,status,attrs_json,created_at,updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                ).map_err(db_err)?;
                for i in added {
                    let s = spans[i];
                    insert.execute(params![s.id, trace_id, s.parent_id, s.name, s.start_offset_ms, s.duration_ms, s.status,
                        encode_json(&s.attrs), s.created_at, s.updated_at]).map_err(db_err)?;
                }
            }
            if spans.len() > SPAN_CAP {
                mark_truncated(&mut trace.summary);
            }
            tx.execute("UPDATE traces SET summary_json=?2,updated_at=?3 WHERE id=?1",
                params![trace_id, encode_json(&trace.summary), time::now_iso()]).map_err(db_err)?;
            tx.commit().map_err(db_err)
        }).await
    }

    pub async fn spans_of(&self, trace_id: &str) -> Result<Vec<TraceSpan>> {
        let trace_id = trace_id.to_owned();
        self.call(move |conn| {
            load_trace(conn, &trace_id)?;
            load_spans(conn, &trace_id)
        })
        .await
    }

    pub async fn slowest_traces(&self, limit: usize) -> Result<Vec<TurnTrace>> {
        self.call(move |conn| {
            all(
                conn,
                "SELECT * FROM traces WHERE finished_at IS NOT NULL AND duration_ms IS NOT NULL
                 ORDER BY duration_ms DESC,id DESC LIMIT ?1",
                [sql_limit(limit)],
                row_to_trace,
            )
        })
        .await
    }

    pub async fn delete_trace(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            if tx
                .execute("DELETE FROM traces WHERE id=?1", [&id])
                .map_err(db_err)?
                == 0
            {
                return Err(not_found(&id));
            }
            tx.commit().map_err(db_err)
        })
        .await
    }

    /// Delete up to 500 terminal traces, first by age and then to enforce the
    /// total trace cap. Call again after a full batch to continue draining.
    pub async fn purge_traces(&self, now: DateTime<Utc>) -> Result<usize> {
        let cutoff = timestamp_cutoff(
            now.checked_sub_signed(Duration::days(RETENTION_DAYS))
                .ok_or_else(|| Error::bad_request("Trace 清理时间超出范围"))?,
        )?;
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let mut deleted = tx.execute(
                "DELETE FROM traces WHERE id IN (
                    SELECT id FROM traces WHERE finished_at < ?1 AND status NOT IN ('queued','running')
                    ORDER BY finished_at,id LIMIT ?2
                 )", params![cutoff, sql_limit(PURGE_BATCH)],
            ).map_err(db_err)?;
            if deleted < PURGE_BATCH {
                let count: i64 = tx.query_row("SELECT count(*) FROM traces", [], |row| row.get(0)).map_err(db_err)?;
                let limit = (count - TRACE_CAP).clamp(0, sql_limit(PURGE_BATCH - deleted));
                if limit > 0 {
                    deleted += tx.execute(
                        "DELETE FROM traces WHERE id IN (
                            SELECT id FROM traces WHERE finished_at IS NOT NULL AND status NOT IN ('queued','running')
                            ORDER BY finished_at,id LIMIT ?1
                         )", [limit],
                    ).map_err(db_err)?;
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(deleted)
        }).await
    }

    /// Startup-only: call before accepting turns, when active rows are known
    /// to be orphaned. Unknown monotonic duration stays NULL.
    pub async fn recover_orphaned_traces(&self) -> Result<usize> {
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let recovered = tx
                .execute(
                    "UPDATE traces SET status='error',error_code='process_interrupted',
                 updated_at=?1,finished_at=?1 WHERE status IN ('queued','running')",
                    [time::now_iso()],
                )
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(recovered)
        })
        .await
    }
}
