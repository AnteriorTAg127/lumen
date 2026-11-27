//! 尝试账本：预留、发出、水位更新与幂等结算。

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use lumen_core::models::{AttemptQuote, BillSource, LlmAttempt};
use lumen_core::{time, Error, Result};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::budgets::{evaluate, Admission, AdmissionRequest};
use crate::db::{db_err, from_json, json, Store};
use crate::{all, read_enum};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AttemptContext {
    pub turn_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub step: i64,
    pub phase: String,
    pub retry_of: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AttemptFilter {
    pub turn_id: Option<String>,
    pub session_id: Option<String>,
    /// Zero means the default (100); maximum 1,000.
    pub limit: usize,
}

fn row_attempt(row: &Row<'_>) -> rusqlite::Result<LlmAttempt> {
    let bill_source = match row.get::<_, Option<String>>("bill_source")? {
        Some(_) => Some(read_enum(row, "bill_source")?),
        None => None,
    };
    Ok(LlmAttempt {
        id: row.get("id")?,
        turn_id: row.get("turn_id")?,
        session_id: row.get("session_id")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        step: row.get("step")?,
        phase: row.get("phase")?,
        retry_of: row.get("retry_of")?,
        usage: from_json(&row.get::<_, String>("usage_json")?),
        phase_state: read_enum(row, "phase_state")?,
        bill_source,
        outcome: row.get("outcome")?,
        error_code: row.get("error_code")?,
        day_key: row.get("day_key")?,
        month_key: row.get("month_key")?,
        reserved_tokens: row.get("reserved_tokens")?,
        reserved_microusd: row.get("reserved_microusd")?,
        used_tokens: row.get("used_tokens")?,
        used_microusd: row.get("used_microusd")?,
        quote: from_json(&row.get::<_, String>("quote_json")?),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn validate_quote(quote: &AttemptQuote) -> Result<()> {
    if quote.tokens < 0 || quote.microusd < 0 {
        return Err(Error::bad_request("用量和微美元必须非负"));
    }
    Ok(())
}

pub(crate) fn reserve(
    conn: &Connection,
    req: &AdmissionRequest,
    context: &AttemptContext,
) -> Result<()> {
    // Budget-only admission lacks provider metadata; real calls pass AttemptContext.
    let changed = conn.execute(
        "INSERT INTO llm_attempts(id,turn_id,session_id,provider_id,model_id,step,phase,retry_of,
         phase_state,day_key,month_key,reserved_tokens,reserved_microusd,quote_json,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'reserved',?9,?10,?11,?12,?13,?14,?14)
         ON CONFLICT(id) DO NOTHING",
        params![req.attempt_id,context.turn_id,req.session_id,context.provider_id,context.model_id,
            context.step,context.phase,context.retry_of,req.day_key,req.month_key,req.quote.tokens,
            req.quote.microusd,json(&req.quote),time::now_iso()],
    ).map_err(db_err)?;
    if changed == 0 {
        return Err(Error::conflict(format!(
            "尝试 ID 已存在: {}",
            req.attempt_id
        )));
    }
    Ok(())
}

impl Store {
    pub async fn get_attempt(&self, id: &str) -> Result<LlmAttempt> {
        let id = id.to_owned();
        self.call(move |conn| {
            conn.query_row("SELECT * FROM llm_attempts WHERE id=?1", [&id], row_attempt)
                .optional()
                .map_err(db_err)?
                .ok_or_else(|| Error::not_found(format!("尝试记录不存在：{id}")))
        })
        .await
    }

    pub async fn list_attempts(&self, filter: AttemptFilter) -> Result<Vec<LlmAttempt>> {
        self.call(move |conn| {
            let mut sql = String::from("SELECT * FROM llm_attempts WHERE 1=1");
            let mut args = Vec::new();
            if let Some(id) = filter.turn_id {
                sql.push_str(" AND turn_id=?");
                args.push(id.into());
            }
            if let Some(id) = filter.session_id {
                sql.push_str(" AND session_id=?");
                args.push(id.into());
            }
            sql.push_str(" ORDER BY created_at DESC,id DESC LIMIT ?");
            let limit = if filter.limit == 0 {
                100
            } else {
                filter.limit.min(1_000)
            };
            args.push(rusqlite::types::Value::Integer(limit as i64));
            all(conn, &sql, params_from_iter(args), row_attempt)
        })
        .await
    }

    pub async fn mark_dispatched(&self, attempt_id: &str) -> Result<bool> {
        let id = attempt_id.to_owned();
        self.call_mut(move |conn| conn.execute(
            "UPDATE llm_attempts SET phase_state='dispatched',updated_at=?2 WHERE id=?1 AND phase_state='reserved'",
            params![id,time::now_iso()],
        ).map(|n| n != 0).map_err(db_err)).await
    }

    /// Deletes only unused reservations. An already dispatched attempt must be settled.
    /// If there is a probe ticket, report it as a local cancellation as well.
    pub async fn release_attempt(&self, attempt_id: &str) -> Result<bool> {
        let id = attempt_id.to_owned();
        self.call_mut(move |conn| {
            conn.execute(
                "DELETE FROM llm_attempts WHERE id=?1 AND phase_state='reserved'",
                [id],
            )
            .map(|n| n != 0)
            .map_err(db_err)
        })
        .await
    }

    pub async fn settle_attempt(
        &self,
        attempt_id: &str,
        used: AttemptQuote,
        bill_source: BillSource,
        outcome: Option<&str>,
        error_code: Option<&str>,
    ) -> Result<bool> {
        self.settle(attempt_id, used, bill_source, outcome, error_code, None)
            .await
    }

    pub async fn settle_attempt_with_usage(
        &self,
        attempt_id: &str,
        used: AttemptQuote,
        bill_source: BillSource,
        outcome: Option<&str>,
        error_code: Option<&str>,
        usage: Value,
    ) -> Result<bool> {
        self.settle(
            attempt_id,
            used,
            bill_source,
            outcome,
            error_code,
            Some(usage),
        )
        .await
    }

    async fn settle(
        &self,
        attempt_id: &str,
        used: AttemptQuote,
        bill_source: BillSource,
        outcome: Option<&str>,
        error_code: Option<&str>,
        usage: Option<Value>,
    ) -> Result<bool> {
        validate_quote(&used)?;
        if bill_source == BillSource::NotBilled && (used.tokens != 0 || used.microusd != 0) {
            return Err(Error::bad_request("not_billed 的结算量必须为零"));
        }
        let id = attempt_id.to_owned();
        let outcome = outcome.map(str::to_owned);
        let error_code = error_code.map(str::to_owned);
        self.call_mut(move |conn| conn.execute(
            "UPDATE llm_attempts SET phase_state='settled',used_tokens=?2,used_microusd=?3,
             bill_source=?4,outcome=?5,error_code=?6,usage_json=COALESCE(?7,usage_json),updated_at=?8
             WHERE id=?1 AND phase_state<>'settled'",
            params![id,used.tokens,used.microusd,bill_source.as_str(),outcome,error_code,
                usage.as_ref().map(json),time::now_iso()],
        ).map(|n| n != 0).map_err(db_err)).await
    }

    /// Persists cumulative observed consumption. If it expands occupied capacity,
    /// recheck limits in the same transaction, but retain the already consumed usage
    /// even on a hard budget decision. The caller must stop the dispatched request.
    pub async fn update_attempt_usage(
        &self,
        attempt_id: &str,
        used: AttemptQuote,
        usage: Value,
    ) -> Result<Admission> {
        validate_quote(&used)?;
        let id = attempt_id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let attempt = tx
                .query_row(
                    "SELECT * FROM llm_attempts WHERE id=?1 AND phase_state='dispatched'",
                    [&id],
                    row_attempt,
                )
                .optional()
                .map_err(db_err)?
                .ok_or_else(|| Error::conflict(format!("尝试 {id} 未处于 dispatched")))?;
            let expands = used.tokens > attempt.reserved_tokens.max(attempt.used_tokens)
                || used.microusd > attempt.reserved_microusd.max(attempt.used_microusd);
            tx.execute(
                "UPDATE llm_attempts SET used_tokens=max(used_tokens,?2),
                used_microusd=max(used_microusd,?3),usage_json=?4,updated_at=?5 WHERE id=?1",
                params![
                    id,
                    used.tokens,
                    used.microusd,
                    json(&usage),
                    time::now_iso()
                ],
            )
            .map_err(db_err)?;
            let decision = if expands {
                evaluate(
                    &tx,
                    &attempt.day_key,
                    &attempt.month_key,
                    &attempt.session_id,
                    &AttemptQuote::default(),
                )?
            } else {
                Admission::Allow
            };
            tx.commit().map_err(db_err)?;
            Ok(decision)
        })
        .await
    }

    /// Startup-only: drop reservations older than 10 minutes; conservatively settle
    /// every dispatched attempt left by the previous service process.
    pub async fn recover_inflight(&self, now: DateTime<Utc>) -> Result<usize> {
        let cutoff = now
            .checked_sub_signed(Duration::minutes(10))
            .ok_or_else(|| Error::bad_request("恢复时间过早"))?
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let now = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let released = tx.execute("DELETE FROM llm_attempts WHERE phase_state='reserved' AND created_at<?1",
                [cutoff]).map_err(db_err)?;
            let settled = tx.execute(
                "UPDATE llm_attempts SET phase_state='settled',bill_source='estimated',outcome='error',
                 error_code='process_interrupted',used_tokens=max(reserved_tokens,used_tokens),
                 used_microusd=max(reserved_microusd,used_microusd),updated_at=?1 WHERE phase_state='dispatched'",
                [now],
            ).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(released + settled)
        }).await
    }
}
