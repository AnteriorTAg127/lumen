//! 原子预算准入与水位。

use chrono::{DateTime, NaiveDate, Utc};
use lumen_core::models::{
    AttemptQuote, Budget, BudgetAction, BudgetScope, BudgetStatus, HealthTicket,
};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::attempts::{reserve, validate_quote, AttemptContext};
use crate::db::{bool_to_i64, db_err, i64_to_bool, Store};
use crate::routing::{acquire_health, circuit_skips, health_of};
use crate::{all, read_enum};

pub const DEFAULT_DAY_LIMIT_MICROUSD: i64 = 5_000_000;
pub const DEFAULT_MONTH_LIMIT_MICROUSD: i64 = 50_000_000;
pub const DEFAULT_SESSION_LIMIT_MICROUSD: i64 = 2_000_000;
pub const DEFAULT_DAY_LIMIT_TOKENS: i64 = 500_000;
pub const DEFAULT_MONTH_LIMIT_TOKENS: i64 = 5_000_000;
pub const DEFAULT_SESSION_LIMIT_TOKENS: i64 = 200_000;
pub const DEFAULT_WARN_PERCENT: i64 = 80;
pub const DEFAULT_BUDGET_ACTION: BudgetAction = BudgetAction::Warn;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdmissionRequest {
    pub attempt_id: String,
    pub session_id: String,
    pub day_key: String,
    pub month_key: String,
    pub quote: AttemptQuote,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Admission {
    Allow,
    Warn,
    Downgrade,
    BlockBudget { reason: String },
    SkipCircuit,
}

/// UTC natural day and month of reservation. Never change these at settlement.
pub fn budget_window_keys(now: DateTime<Utc>) -> (String, String) {
    (
        now.format("%Y-%m-%d").to_string(),
        now.format("%Y-%m").to_string(),
    )
}

fn row_budget(row: &Row<'_>) -> rusqlite::Result<Budget> {
    Ok(Budget {
        id: row.get("id")?,
        scope: read_enum(row, "scope")?,
        session_id: row.get("session_id")?,
        enabled: i64_to_bool(row.get("enabled")?),
        limit_microusd: row.get("limit_microusd")?,
        limit_tokens: row.get("limit_tokens")?,
        warn_percent: row.get("warn_percent")?,
        action: read_enum(row, "action")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn scope_budget(conn: &Connection, scope: BudgetScope, session_id: &str) -> Result<Budget> {
    let record = match scope {
        BudgetScope::Session => conn.query_row(
            "SELECT * FROM budgets WHERE session_id=?1 AND session_id IS NOT NULL",
            [session_id],
            row_budget,
        ),
        _ => conn.query_row(
            "SELECT * FROM budgets WHERE scope=?1 AND session_id IS NULL",
            [scope.as_str()],
            row_budget,
        ),
    }
    .optional()
    .map_err(db_err)?;
    Ok(record.unwrap_or_else(|| {
        let (microusd, tokens) = match scope {
            BudgetScope::Day => (DEFAULT_DAY_LIMIT_MICROUSD, DEFAULT_DAY_LIMIT_TOKENS),
            BudgetScope::Month => (DEFAULT_MONTH_LIMIT_MICROUSD, DEFAULT_MONTH_LIMIT_TOKENS),
            BudgetScope::Session => (DEFAULT_SESSION_LIMIT_MICROUSD, DEFAULT_SESSION_LIMIT_TOKENS),
        };
        Budget {
            id: String::new(),
            scope,
            session_id: (scope == BudgetScope::Session).then(|| session_id.into()),
            enabled: true,
            limit_microusd: Some(microusd),
            limit_tokens: Some(tokens),
            warn_percent: DEFAULT_WARN_PERCENT,
            action: DEFAULT_BUDGET_ACTION,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }))
}

fn validate_budget(budget: &Budget) -> Result<()> {
    if (budget.scope == BudgetScope::Session) != budget.session_id.is_some()
        || (budget.limit_tokens.is_none() && budget.limit_microusd.is_none())
        || budget.limit_tokens.is_some_and(|n| n < 0)
        || budget.limit_microusd.is_some_and(|n| n < 0)
        || !(1..=99).contains(&budget.warn_percent)
    {
        return Err(Error::bad_request("预算作用域、上限或告警水位无效"));
    }
    Ok(())
}

// SQLite SUM's signed-64-bit accumulator can overflow with valid individual rows.
// Scan indexed windows and accumulate exactly in checked i128 instead.
fn totals(
    conn: &Connection,
    scope: BudgetScope,
    window: &str,
    quote: &AttemptQuote,
) -> Result<(i128, i128)> {
    let column = match scope {
        BudgetScope::Day => "day_key",
        BudgetScope::Month => "month_key",
        BudgetScope::Session => "session_id",
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT CASE WHEN phase_state='settled' THEN used_microusd ELSE max(reserved_microusd,used_microusd) END,
                CASE WHEN phase_state='settled' THEN used_tokens ELSE max(reserved_tokens,used_tokens) END
         FROM llm_attempts WHERE {column}=?1"
    )).map_err(db_err)?;
    let mut rows = stmt.query([window]).map_err(db_err)?;
    let (mut microusd, mut tokens) = (i128::from(quote.microusd), i128::from(quote.tokens));
    while let Some(row) = rows.next().map_err(db_err)? {
        let add = |sum: i128, col| -> Result<i128> {
            sum.checked_add(i128::from(row.get::<_, i64>(col).map_err(db_err)?))
                .ok_or_else(|| Error::internal("账本聚合溢出"))
        };
        microusd = add(microusd, 0usize)?;
        tokens = add(tokens, 1usize)?;
    }
    Ok((microusd, tokens))
}

fn flags(spent: i128, limit: Option<i64>, warn_percent: i64) -> (bool, bool) {
    let Some(limit) = limit.map(i128::from) else {
        return (false, false);
    };
    // Compare with the rounded-up threshold. Both operands originate as i64.
    let warn_at = (limit * i128::from(warn_percent) + 99) / 100;
    (spent > limit, spent > 0 && spent >= warn_at)
}

fn percent(spent: i128, limit: Option<i64>) -> Option<f64> {
    // No finite percentage for a zero budget with positive spend. `exceeded` still reports it.
    limit.and_then(|n| match (spent, n) {
        (0, 0) => Some(0.0),
        (_, 0) => None,
        (_, _) => Some(100.0 * spent as f64 / n as f64),
    })
}

fn windows<'a>(day: &'a str, month: &'a str, session: &'a str) -> [(BudgetScope, &'a str); 3] {
    [
        (BudgetScope::Day, day),
        (BudgetScope::Month, month),
        (BudgetScope::Session, session),
    ]
}

pub(crate) fn evaluate(
    conn: &Connection,
    day: &str,
    month: &str,
    session: &str,
    quote: &AttemptQuote,
) -> Result<Admission> {
    let mut decision = Admission::Allow;
    for (scope, window) in windows(day, month, session) {
        let budget = scope_budget(conn, scope, session)?;
        if !budget.enabled {
            continue;
        }
        let (microusd, tokens) = totals(conn, scope, window, quote)?;
        let (money_exceeded, money_warn) =
            flags(microusd, budget.limit_microusd, budget.warn_percent);
        let (token_exceeded, token_warn) = flags(tokens, budget.limit_tokens, budget.warn_percent);
        if money_exceeded || token_exceeded {
            match budget.action {
                BudgetAction::Block => {
                    return Ok(Admission::BlockBudget {
                        reason: format!(
                            "{scope}:{}",
                            if money_exceeded { "microusd" } else { "tokens" }
                        ),
                    })
                }
                BudgetAction::Downgrade => decision = Admission::Downgrade,
                BudgetAction::Warn if decision == Admission::Allow => decision = Admission::Warn,
                BudgetAction::Warn => {}
            }
        } else if (money_warn || token_warn) && decision == Admission::Allow {
            decision = Admission::Warn;
        }
    }
    Ok(decision)
}

impl Store {
    pub async fn list_budgets(&self) -> Result<Vec<Budget>> {
        self.call(|conn| {
            all(
                conn,
                "SELECT * FROM budgets ORDER BY scope,session_id,id",
                [],
                row_budget,
            )
        })
        .await
    }

    pub async fn get_budget(&self, id: &str) -> Result<Budget> {
        let id = id.to_owned();
        self.call(move |conn| {
            conn.query_row("SELECT * FROM budgets WHERE id=?1", [&id], row_budget)
                .optional()
                .map_err(db_err)?
                .ok_or_else(|| Error::not_found(format!("预算 {id}")))
        })
        .await
    }

    pub async fn upsert_budget(&self, mut budget: Budget) -> Result<Budget> {
        validate_budget(&budget)?;
        if budget.id.is_empty() {
            budget.id = ids::prefixed("budget");
        }
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            if let Some(session_id) = &budget.session_id {
                tx.query_row("SELECT 1 FROM sessions WHERE id=?1", [session_id], |_| Ok(()))
                    .optional().map_err(db_err)?.ok_or_else(|| Error::not_found(format!("会话 {session_id}")))?;
            }
            let conflict_target = match budget.scope {
                BudgetScope::Session => "(session_id) WHERE session_id IS NOT NULL",
                _ => "(scope) WHERE session_id IS NULL",
            };
            let saved = tx.query_row(&format!(
                "INSERT INTO budgets(id,scope,session_id,enabled,limit_microusd,limit_tokens,warn_percent,action,created_at,updated_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)
                 ON CONFLICT {conflict_target} DO UPDATE SET enabled=excluded.enabled,limit_microusd=excluded.limit_microusd,
                    limit_tokens=excluded.limit_tokens,warn_percent=excluded.warn_percent,action=excluded.action,
                    updated_at=excluded.updated_at RETURNING *"),
                params![budget.id,budget.scope.as_str(),budget.session_id,bool_to_i64(budget.enabled),
                    budget.limit_microusd,budget.limit_tokens,budget.warn_percent,budget.action.as_str(),time::now_iso()],
                row_budget).map_err(|err| {
                    if err.sqlite_error().is_some_and(|e| e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY) {
                        Error::conflict(format!("预算 ID 已用于另一作用域: {}", budget.id))
                    } else { db_err(err) }
                })?;
            tx.commit().map_err(db_err)?;
            Ok(saved)
        }).await
    }

    pub async fn delete_budget(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            conn.execute("DELETE FROM budgets WHERE id=?1", [id])
                .map(|n| n != 0)
                .map_err(db_err)
        })
        .await
    }

    /// `spent_*` includes the full active occupancy plus settled usage.
    pub async fn budget_status(
        &self,
        now: DateTime<Utc>,
        session_id: &str,
    ) -> Result<Vec<BudgetStatus>> {
        let (day, month) = budget_window_keys(now);
        let session = session_id.to_owned();
        self.call(move |conn| {
            let tx = conn.unchecked_transaction().map_err(db_err)?;
            let statuses = windows(&day, &month, &session)
                .into_iter()
                .map(|(scope, window)| {
                    let b = scope_budget(&tx, scope, &session)?;
                    let (microusd, tokens) = totals(&tx, scope, window, &AttemptQuote::default())?;
                    let (money_exceeded, money_warn) =
                        flags(microusd, b.limit_microusd, b.warn_percent);
                    let (token_exceeded, token_warn) =
                        flags(tokens, b.limit_tokens, b.warn_percent);
                    Ok(BudgetStatus {
                        scope,
                        window: window.into(),
                        limit_microusd: b.limit_microusd,
                        limit_tokens: b.limit_tokens,
                        spent_microusd: i64::try_from(microusd).unwrap_or(i64::MAX),
                        spent_tokens: i64::try_from(tokens).unwrap_or(i64::MAX),
                        percent_microusd: percent(microusd, b.limit_microusd),
                        percent_tokens: percent(tokens, b.limit_tokens),
                        action: b.action,
                        exceeded: b.enabled && (money_exceeded || token_exceeded),
                        warn: b.enabled && (money_warn || token_warn),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            tx.commit().map_err(db_err)?;
            Ok(statuses)
        })
        .await
    }

    /// Budget-only admission; use `admit_provider_attempt` for real model calls.
    pub async fn admit_attempt(&self, req: AdmissionRequest) -> Result<Admission> {
        self.admit(req, AttemptContext::default(), None)
            .await
            .map(|(decision, _)| decision)
    }

    /// Reserve cost and acquire the unique half-open probe (if any) in one transaction.
    pub async fn admit_provider_attempt(
        &self,
        req: AdmissionRequest,
        context: AttemptContext,
        now_ms: i64,
    ) -> Result<(Admission, Option<HealthTicket>)> {
        self.admit(req, context, Some(now_ms)).await
    }

    async fn admit(
        &self,
        req: AdmissionRequest,
        context: AttemptContext,
        now_ms: Option<i64>,
    ) -> Result<(Admission, Option<HealthTicket>)> {
        validate_quote(&req.quote)?;
        if req.attempt_id.is_empty() || req.session_id.is_empty() || context.step < 0 {
            return Err(Error::bad_request("尝试标识、会话或步号无效"));
        }
        let day = NaiveDate::parse_from_str(&req.day_key, "%Y-%m-%d")
            .ok()
            .filter(|day| day.format("%Y-%m-%d").to_string() == req.day_key);
        if !day.is_some_and(|day| day.format("%Y-%m").to_string() == req.month_key) {
            return Err(Error::bad_request("预算 UTC 日/月键不匹配或格式无效"));
        }
        if now_ms.is_some()
            && (context.provider_id.is_empty()
                || context.model_id.is_empty()
                || context.phase.is_empty())
        {
            return Err(Error::bad_request("尝试缺少提供商、模型或阶段"));
        }
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            if let Some(at) = now_ms {
                if health_of(&tx, &context.provider_id)?
                    .as_ref()
                    .is_some_and(|h| circuit_skips(h, at))
                {
                    return Ok((Admission::SkipCircuit, None));
                }
            }
            let decision = evaluate(
                &tx,
                &req.day_key,
                &req.month_key,
                &req.session_id,
                &req.quote,
            )?;
            if !matches!(decision, Admission::Allow | Admission::Warn) {
                return Ok((decision, None));
            }
            let ticket = if let Some(at) = now_ms {
                let Some(ticket) = acquire_health(&tx, &context.provider_id, &req.attempt_id, at)?
                else {
                    return Ok((Admission::SkipCircuit, None));
                };
                Some(ticket)
            } else {
                None
            };
            reserve(&tx, &req, &context)?;
            tx.commit().map_err(db_err)?;
            Ok((decision, ticket))
        })
        .await
    }
}
