//! 路由配置与 provider 熔断状态。

use lumen_core::models::{
    HealthState, HealthTicket, HealthVerdict, ModelSpec, NewRoutingRule, ProviderHealth,
    RoutingRule, RoutingStrategy,
};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};

use crate::db::{bool_to_i64, db_err, from_json, i64_to_bool, json, Store};
use crate::{all, read_enum, read_json};

const BREAKER_FAILURES: i64 = 3;
const BREAKER_WINDOW_MS: i64 = 60_000;
const BREAKER_COOLDOWN_MS: i64 = 30_000;

fn row_rule(row: &Row<'_>) -> rusqlite::Result<RoutingRule> {
    Ok(RoutingRule {
        id: row.get("id")?,
        name: row.get("name")?,
        enabled: i64_to_bool(row.get("enabled")?),
        priority: row.get("priority")?,
        session_id: row.get("session_id")?,
        persona_id: row.get("persona_id")?,
        task_tags: from_json(&row.get::<_, String>("task_tags_json")?),
        min_input_tokens: row.get("min_input_tokens")?,
        max_input_tokens: row.get("max_input_tokens")?,
        max_attempt_microusd: row.get("max_attempt_microusd")?,
        strategy: read_json(row, "strategy_json")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn validate_rule(conn: &Connection, rule: &mut RoutingRule) -> Result<()> {
    rule.task_tags.sort_unstable();
    rule.task_tags.dedup();
    if rule.task_tags.len() > 8
        || rule.task_tags.iter().any(|tag| {
            tag.is_empty()
                || tag.len() > 32
                || !tag.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
        })
    {
        return Err(Error::bad_request(
            "任务标签最多 8 个，每项须匹配 [a-z0-9_-]{1,32}",
        ));
    }
    if rule.name.trim().is_empty()
        || !(0..=10_000).contains(&rule.priority)
        || rule.min_input_tokens.is_some_and(|x| x < 0)
        || rule
            .max_input_tokens
            .is_some_and(|x| x < rule.min_input_tokens.unwrap_or(0))
        || rule.max_attempt_microusd.is_some_and(|x| x < 0)
    {
        return Err(Error::bad_request("路由规则名称、优先级或范围无效"));
    }
    for (id, query) in [
        (&rule.session_id, "SELECT 1 FROM sessions WHERE id=?1"),
        (&rule.persona_id, "SELECT 1 FROM personas WHERE id=?1"),
    ] {
        if let Some(id) = id {
            if conn
                .query_row(query, [id], |_| Ok(()))
                .optional()
                .map_err(db_err)?
                .is_none()
            {
                return Err(Error::bad_request(format!("路由规则引用不存在: {id}")));
            }
        }
    }
    let RoutingStrategy {
        primary,
        fallbacks,
        tool_loop,
        final_answer,
    } = &rule.strategy;
    if tool_loop.is_some() != final_answer.is_some() {
        return Err(Error::bad_request("toolLoop 与 finalAnswer 必须成对配置"));
    }
    for (primary, fallbacks) in std::iter::once((primary, fallbacks)).chain(
        [tool_loop, final_answer]
            .into_iter()
            .flatten()
            .map(|s| (&s.primary, &s.fallbacks)),
    ) {
        if fallbacks.len() > 2 {
            return Err(Error::bad_request("每个阶段最多可配置 2 个备选模型"));
        }
        for reference in std::iter::once(primary).chain(fallbacks) {
            let models: Option<String> = conn
                .query_row(
                    "SELECT models FROM providers WHERE id=?1",
                    [&reference.provider_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            if !models.is_some_and(|raw| {
                from_json::<Vec<ModelSpec>>(&raw)
                    .iter()
                    .any(|m| m.id == reference.model_id)
            }) {
                return Err(Error::bad_request(format!("路由目标不存在: {reference}")));
            }
        }
    }
    Ok(())
}

fn row_health(row: &Row<'_>) -> rusqlite::Result<ProviderHealth> {
    Ok(ProviderHealth {
        provider_id: row.get("provider_id")?,
        state: read_enum(row, "state")?,
        generation: row.get("generation")?,
        consecutive_failures: row.get("consecutive_failures")?,
        last_failure_at_ms: row.get("last_failure_at_ms")?,
        open_until_ms: row.get("open_until_ms")?,
        probe_attempt_id: row.get("probe_attempt_id")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn health_of(conn: &Connection, provider_id: &str) -> Result<Option<ProviderHealth>> {
    conn.query_row(
        "SELECT * FROM provider_health WHERE provider_id=?1",
        [provider_id],
        row_health,
    )
    .optional()
    .map_err(db_err)
}

pub(crate) fn circuit_skips(health: &ProviderHealth, now_ms: i64) -> bool {
    match health.state {
        HealthState::Closed => false,
        HealthState::Open => !health.open_until_ms.is_some_and(|until| until <= now_ms),
        // Recovery can transition to half-open before an attempt claims the probe.
        HealthState::HalfOpen => health.probe_attempt_id.is_some(),
    }
}

fn ensure_health(conn: &Connection, provider_id: &str) -> Result<ProviderHealth> {
    conn.execute(
        "INSERT INTO provider_health(provider_id,state,created_at,updated_at)
         SELECT id,'closed',?2,?2 FROM providers WHERE id=?1 ON CONFLICT(provider_id) DO NOTHING",
        params![provider_id, time::now_iso()],
    )
    .map_err(db_err)?;
    health_of(conn, provider_id)?
        .ok_or_else(|| Error::not_found(format!("提供商不存在：{provider_id}")))
}

fn recover_expired(conn: &Connection, provider_id: Option<&str>, now_ms: i64) -> Result<usize> {
    conn.execute(
        "UPDATE provider_health SET state='half_open', generation=generation+1,
         probe_attempt_id=NULL, open_until_ms=NULL, updated_at=?1
         WHERE state='open' AND open_until_ms IS NOT NULL AND open_until_ms <= ?2
         AND (?3 IS NULL OR provider_id=?3)",
        params![time::now_iso(), now_ms, provider_id],
    )
    .map_err(db_err)
}

fn save_health(conn: &Connection, health: &ProviderHealth) -> Result<()> {
    conn.execute(
        "UPDATE provider_health SET state=?2, generation=?3, consecutive_failures=?4,
         last_failure_at_ms=?5, open_until_ms=?6, probe_attempt_id=?7, updated_at=?8 WHERE provider_id=?1",
        params![health.provider_id, health.state.as_str(), health.generation, health.consecutive_failures,
            health.last_failure_at_ms, health.open_until_ms, health.probe_attempt_id, time::now_iso()],
    ).map_err(db_err)?;
    Ok(())
}

pub(crate) fn acquire_health(
    conn: &Connection,
    provider_id: &str,
    attempt_id: &str,
    now_ms: i64,
) -> Result<Option<HealthTicket>> {
    let mut health = ensure_health(conn, provider_id)?;
    if circuit_skips(&health, now_ms) {
        return Ok(None);
    }
    if health.state != HealthState::Closed {
        if health.state == HealthState::Open {
            health.state = HealthState::HalfOpen;
            health.generation += 1;
            health.open_until_ms = None;
        }
        health.probe_attempt_id = Some(attempt_id.into());
        save_health(conn, &health)?;
    }
    Ok(Some(HealthTicket {
        provider_id: provider_id.into(),
        attempt_id: attempt_id.into(),
        generation: health.generation,
        is_probe: health.state == HealthState::HalfOpen,
    }))
}

impl Store {
    pub async fn list_routing_rules(&self) -> Result<Vec<RoutingRule>> {
        self.call(|conn| {
            all(
                conn,
                "SELECT * FROM routing_rules ORDER BY priority DESC, session_id IS NOT NULL DESC,
             persona_id IS NOT NULL DESC, json_array_length(task_tags_json) DESC,
             ((min_input_tokens IS NOT NULL) + (max_input_tokens IS NOT NULL)) DESC, id ASC",
                [],
                row_rule,
            )
        })
        .await
    }

    pub async fn get_routing_rule(&self, id: &str) -> Result<RoutingRule> {
        let id = id.to_owned();
        self.call(move |conn| {
            conn.query_row("SELECT * FROM routing_rules WHERE id=?1", [&id], row_rule)
                .optional()
                .map_err(db_err)?
                .ok_or_else(|| Error::not_found(format!("路由规则 {id}")))
        })
        .await
    }

    pub async fn create_routing_rule(&self, input: NewRoutingRule) -> Result<RoutingRule> {
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let now = time::now_iso();
            let mut rule = RoutingRule {
                id: ids::prefixed("route"), name: input.name, enabled: input.enabled, priority: input.priority,
                session_id: input.session_id, persona_id: input.persona_id, task_tags: input.task_tags,
                min_input_tokens: input.min_input_tokens, max_input_tokens: input.max_input_tokens,
                max_attempt_microusd: input.max_attempt_microusd, strategy: input.strategy,
                created_at: now.clone(), updated_at: now,
            };
            validate_rule(&tx, &mut rule)?;
            tx.execute("INSERT INTO routing_rules(id,name,enabled,priority,session_id,persona_id,task_tags_json,
                min_input_tokens,max_input_tokens,max_attempt_microusd,strategy_json,created_at,updated_at)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12)", params![rule.id,rule.name,
                bool_to_i64(rule.enabled),rule.priority,rule.session_id,rule.persona_id,json(&rule.task_tags),
                rule.min_input_tokens,rule.max_input_tokens,rule.max_attempt_microusd,json(&rule.strategy),rule.created_at])
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(rule)
        }).await
    }

    pub async fn update_routing_rule(&self, mut rule: RoutingRule) -> Result<RoutingRule> {
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            validate_rule(&tx, &mut rule)?;
            rule.updated_at = time::now_iso();
            rule.created_at = tx.query_row("UPDATE routing_rules SET name=?2,enabled=?3,priority=?4,
                session_id=?5,persona_id=?6,task_tags_json=?7,min_input_tokens=?8,max_input_tokens=?9,
                max_attempt_microusd=?10,strategy_json=?11,updated_at=?12 WHERE id=?1 RETURNING created_at",
                params![rule.id,rule.name,bool_to_i64(rule.enabled),rule.priority,rule.session_id,rule.persona_id,
                    json(&rule.task_tags),rule.min_input_tokens,rule.max_input_tokens,rule.max_attempt_microusd,
                    json(&rule.strategy),rule.updated_at], |row| row.get(0))
                .optional().map_err(db_err)?.ok_or_else(|| Error::not_found(format!("路由规则 {}",rule.id)))?;
            tx.commit().map_err(db_err)?;
            Ok(rule)
        }).await
    }

    pub async fn delete_routing_rule(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            conn.execute("DELETE FROM routing_rules WHERE id=?1", [id])
                .map(|n| n != 0)
                .map_err(db_err)
        })
        .await
    }

    pub async fn get_provider_health(&self, provider_id: &str) -> Result<Option<ProviderHealth>> {
        let provider_id = provider_id.to_owned();
        self.call(move |conn| health_of(conn, &provider_id)).await
    }

    pub async fn list_provider_health(&self) -> Result<Vec<ProviderHealth>> {
        self.call(|conn| {
            all(
                conn,
                "SELECT * FROM provider_health ORDER BY provider_id",
                [],
                row_health,
            )
        })
        .await
    }

    /// Reports a completed ticket. Older generations cannot alter the current breaker.
    pub async fn report_health(
        &self,
        ticket: HealthTicket,
        verdict: HealthVerdict,
        now_ms: i64,
    ) -> Result<bool> {
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let Some(mut h) = health_of(&tx, &ticket.provider_id)? else {
                return Ok(false);
            };
            if h.generation != ticket.generation {
                return Ok(false);
            }
            if ticket.is_probe {
                if h.state != HealthState::HalfOpen
                    || h.probe_attempt_id.as_deref() != Some(&ticket.attempt_id)
                {
                    return Ok(false);
                }
                h.generation += 1;
                h.probe_attempt_id = None;
                if verdict.dispatched && !verdict.canceled && verdict.success {
                    h.state = HealthState::Closed;
                    h.open_until_ms = None;
                    h.consecutive_failures = 0;
                    h.last_failure_at_ms = None;
                } else {
                    h.state = HealthState::Open;
                    h.open_until_ms = Some(now_ms.saturating_add(BREAKER_COOLDOWN_MS));
                }
            } else {
                if h.state != HealthState::Closed || !verdict.dispatched || verdict.canceled {
                    return Ok(false);
                }
                if verdict.success || !verdict.retryable {
                    h.consecutive_failures = 0;
                    h.last_failure_at_ms = None;
                } else {
                    if h.last_failure_at_ms
                        .is_some_and(|last| now_ms.saturating_sub(last) > BREAKER_WINDOW_MS)
                    {
                        h.consecutive_failures = 0;
                    }
                    h.consecutive_failures = h.consecutive_failures.saturating_add(1);
                    h.last_failure_at_ms = Some(now_ms);
                    if h.consecutive_failures >= BREAKER_FAILURES {
                        h.state = HealthState::Open;
                        h.generation += 1;
                        h.open_until_ms = Some(now_ms.saturating_add(BREAKER_COOLDOWN_MS));
                    }
                }
            }
            save_health(&tx, &h)?;
            tx.commit().map_err(db_err)?;
            Ok(true)
        })
        .await
    }

    /// Move expired open breakers into half-open without taking a probe ticket.
    pub async fn recover_provider_health(&self, now_ms: i64) -> Result<usize> {
        self.call_mut(move |conn| recover_expired(conn, None, now_ms))
            .await
    }

    pub async fn recover_provider(&self, provider_id: &str, now_ms: i64) -> Result<ProviderHealth> {
        let provider_id = provider_id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            recover_expired(&tx, Some(&provider_id), now_ms)?;
            let health = ensure_health(&tx, &provider_id)?;
            tx.commit().map_err(db_err)?;
            Ok(health)
        })
        .await
    }

    /// Only at exclusive service startup: reclaim tickets lost with the previous process.
    /// Ordinary recovery must never revoke a probe that another connection may own.
    pub async fn recover_orphaned_provider_probes(&self, now_ms: i64) -> Result<usize> {
        self.call_mut(move |conn| {
            conn.execute(
                "UPDATE provider_health SET state='open',generation=generation+1,probe_attempt_id=NULL,
                 open_until_ms=?1,updated_at=?2 WHERE state='half_open' AND probe_attempt_id IS NOT NULL",
                params![now_ms.saturating_add(BREAKER_COOLDOWN_MS), time::now_iso()],
            ).map_err(db_err)
        })
        .await
    }
}
