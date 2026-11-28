use std::collections::BTreeMap;

use lumen_core::models::{ModelUsage, SessionStats, StatsPoint, UsageEvent, UsageOverview};
use lumen_core::{ids, time, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::Store;

fn row_to_event(row: &Row<'_>) -> rusqlite::Result<UsageEvent> {
    Ok(UsageEvent {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        message_id: row.get("message_id")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        prompt_tokens: row.get("prompt_tokens")?,
        cached_tokens: row.get("cached_tokens")?,
        cache_write_tokens: row.get("cache_write_tokens")?,
        completion_tokens: row.get("completion_tokens")?,
        reasoning_tokens: row.get("reasoning_tokens")?,
        cost_usd: row.get("cost_usd")?,
        ttft_ms: row
            .get::<_, Option<i64>>("ttft_ms")?
            .map(|v| v.max(0) as u64),
        duration_ms: row
            .get::<_, Option<i64>>("duration_ms")?
            .map(|v| v.max(0) as u64),
        tokens_per_sec: row.get("tokens_per_sec")?,
        created_at: row.get("created_at")?,
    })
}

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

impl Store {
    pub async fn insert_usage_event(&self, event: UsageEvent) -> Result<UsageEvent> {
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO usage_events(id, session_id, message_id, provider_id, model_id, prompt_tokens,
                    cached_tokens, cache_write_tokens, completion_tokens, reasoning_tokens, cost_usd,
                    ttft_ms, duration_ms, tokens_per_sec, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                params![
                    event.id,
                    event.session_id,
                    event.message_id,
                    event.provider_id,
                    event.model_id,
                    event.prompt_tokens as i64,
                    event.cached_tokens as i64,
                    event.cache_write_tokens as i64,
                    event.completion_tokens as i64,
                    event.reasoning_tokens as i64,
                    event.cost_usd,
                    event.ttft_ms.map(|v| v as i64),
                    event.duration_ms.map(|v| v as i64),
                    event.tokens_per_sec,
                    event.created_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(event)
        })
        .await
    }

    pub async fn usage_for_message(&self, message_id: &str) -> Result<Option<UsageEvent>> {
        let message_id = message_id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM usage_events WHERE message_id = ?1 ORDER BY created_at DESC LIMIT 1",
                params![message_id],
                row_to_event,
            )
            .optional()
            .map_err(crate::db::db_err)
        })
        .await
    }

    /// 某会话的用量统计（含最近 N 天时间线）。
    pub async fn session_stats(
        &self,
        session_id: &str,
        context_tokens: u64,
        context_window: u32,
        days: i64,
    ) -> Result<SessionStats> {
        let session_id_owned = session_id.to_string();
        let days = days.clamp(1, 365);
        let (mut stats, points) = self
            .call(move |conn| {
                let mut stats = SessionStats {
                    session_id: session_id_owned.clone(),
                    ..Default::default()
                };
                let agg = conn
                    .query_row(
                        "SELECT COUNT(*), COALESCE(SUM(prompt_tokens),0), COALESCE(SUM(cached_tokens),0),
                                COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(completion_tokens),0),
                                COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(cost_usd),0),
                                COALESCE(AVG(ttft_ms),0), COALESCE(AVG(tokens_per_sec),0)
                         FROM usage_events WHERE session_id = ?1",
                        params![session_id_owned],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)? as u64,
                                r.get::<_, i64>(1)? as u64,
                                r.get::<_, i64>(2)? as u64,
                                r.get::<_, i64>(3)? as u64,
                                r.get::<_, i64>(4)? as u64,
                                r.get::<_, i64>(5)? as u64,
                                r.get::<_, f64>(6)?,
                                r.get::<_, f64>(7)?,
                                r.get::<_, f64>(8)?,
                            ))
                        },
                    )
                    .map_err(crate::db::db_err)?;
                stats.requests = agg.0;
                stats.prompt_tokens = agg.1;
                stats.cached_tokens = agg.2;
                stats.cache_write_tokens = agg.3;
                stats.completion_tokens = agg.4;
                stats.reasoning_tokens = agg.5;
                stats.cost_usd = agg.6;
                stats.avg_ttft_ms = agg.7;
                stats.avg_tokens_per_sec = agg.8;

                let mut stmt = conn
                    .prepare(
                        "SELECT substr(created_at,1,10) AS d, COALESCE(SUM(prompt_tokens),0),
                                COALESCE(SUM(cached_tokens),0), COALESCE(SUM(completion_tokens),0),
                                COALESCE(SUM(cost_usd),0), COUNT(*)
                         FROM usage_events WHERE session_id = ?1
                         GROUP BY d ORDER BY d ASC",
                    )
                    .map_err(crate::db::db_err)?;
                let rows = stmt
                    .query_map(params![session_id_owned], |r| {
                        Ok(StatsPoint {
                            date: r.get(0)?,
                            prompt_tokens: r.get::<_, i64>(1)? as u64,
                            cached_tokens: r.get::<_, i64>(2)? as u64,
                            completion_tokens: r.get::<_, i64>(3)? as u64,
                            cost_usd: r.get(4)?,
                            requests: r.get::<_, i64>(5)? as u64,
                        })
                    })
                    .map_err(crate::db::db_err)?;
                let mut points = Vec::new();
                for r in rows {
                    points.push(r.map_err(crate::db::db_err)?);
                }
                Ok((stats, points))
            })
            .await?;

        let mut by_date: BTreeMap<String, StatsPoint> = BTreeMap::new();
        for p in points {
            by_date.insert(p.date.clone(), p);
        }
        stats.timeline = date_range(days)
            .into_iter()
            .map(|d| {
                by_date.remove(&d).unwrap_or(StatsPoint {
                    date: d,
                    ..Default::default()
                })
            })
            .collect();
        stats.context_tokens = context_tokens;
        stats.context_window = context_window;
        stats.context_usage = if context_window == 0 {
            0.0
        } else {
            context_tokens as f64 / context_window as f64
        };
        stats.cache_hit_rate = if stats.prompt_tokens == 0 {
            0.0
        } else {
            stats.cached_tokens as f64 / stats.prompt_tokens as f64
        };
        Ok(stats)
    }

    /// 窗口内的用量汇总（`days` 天，含今天），`timeline` 按天补零。
    pub async fn usage_overview(&self, days: i64) -> Result<UsageOverview> {
        let days = days.clamp(1, 365);
        let since = (chrono::Utc::now() - chrono::Duration::days(days - 1))
            .format("%Y-%m-%d")
            .to_string();
        let mut overview = self.usage_summary(Some(since), true).await?;
        overview.timeline = self.timeline(days).await?;
        Ok(overview)
    }

    /// 全量汇总（不受窗口限制），用于「总平均缓存命中率」。
    pub async fn usage_lifetime(&self) -> Result<UsageOverview> {
        self.usage_summary(None, true).await
    }

    /// 汇总；`since` 为 `Some("YYYY-MM-DD")` 时只统计该日期及之后的事件。
    async fn usage_summary(
        &self,
        since: Option<String>,
        with_models: bool,
    ) -> Result<UsageOverview> {
        let (overview, models) = self
            .call(move |conn| {
                let mut overview = UsageOverview::default();
                let filter = since.clone();
                let agg = conn
                    .query_row(
                        "SELECT COUNT(*), COALESCE(SUM(prompt_tokens),0), COALESCE(SUM(cached_tokens),0),
                                COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(completion_tokens),0),
                                COALESCE(SUM(cost_usd),0), COALESCE(AVG(tokens_per_sec),0)
                         FROM usage_events
                         WHERE (?1 IS NULL OR substr(created_at,1,10) >= ?1)",
                        params![filter],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)? as u64,
                                r.get::<_, i64>(1)? as u64,
                                r.get::<_, i64>(2)? as u64,
                                r.get::<_, i64>(3)? as u64,
                                r.get::<_, i64>(4)? as u64,
                                r.get::<_, f64>(5)?,
                                r.get::<_, f64>(6)?,
                            ))
                        },
                    )
                    .map_err(crate::db::db_err)?;
                overview.requests = agg.0;
                overview.prompt_tokens = agg.1;
                overview.cached_tokens = agg.2;
                overview.cache_write_tokens = agg.3;
                overview.completion_tokens = agg.4;
                overview.cost_usd = agg.5;
                overview.avg_tokens_per_sec = agg.6;

                let mut models = Vec::new();
                if with_models {
                    let mut stmt = conn
                        .prepare(
                            "SELECT provider_id, model_id, COUNT(*), COALESCE(SUM(prompt_tokens),0),
                                    COALESCE(SUM(cached_tokens),0), COALESCE(SUM(completion_tokens),0),
                                    COALESCE(SUM(cost_usd),0)
                             FROM usage_events
                             WHERE (?1 IS NULL OR substr(created_at,1,10) >= ?1)
                             GROUP BY provider_id, model_id ORDER BY 7 DESC",
                        )
                        .map_err(crate::db::db_err)?;
                    let rows = stmt
                        .query_map(params![since], |r| {
                            Ok(ModelUsage {
                                provider_id: r.get(0)?,
                                model_id: r.get(1)?,
                                requests: r.get::<_, i64>(2)? as u64,
                                prompt_tokens: r.get::<_, i64>(3)? as u64,
                                cached_tokens: r.get::<_, i64>(4)? as u64,
                                completion_tokens: r.get::<_, i64>(5)? as u64,
                                cost_usd: r.get(6)?,
                            })
                        })
                        .map_err(crate::db::db_err)?;
                    for r in rows {
                        models.push(r.map_err(crate::db::db_err)?);
                    }
                }
                Ok((overview, models))
            })
            .await?;

        let mut overview = overview;
        overview.by_model = models;
        overview.cache_hit_rate = if overview.prompt_tokens == 0 {
            0.0
        } else {
            overview.cached_tokens as f64 / overview.prompt_tokens as f64
        };
        Ok(overview)
    }

    /// 最近 `days` 天的按日时间线（缺失的日期补零）。
    async fn timeline(&self, days: i64) -> Result<Vec<StatsPoint>> {
        let points = self
            .call(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT substr(created_at,1,10) AS d, COALESCE(SUM(prompt_tokens),0),
                                COALESCE(SUM(cached_tokens),0), COALESCE(SUM(completion_tokens),0),
                                COALESCE(SUM(cost_usd),0), COUNT(*)
                         FROM usage_events GROUP BY d ORDER BY d ASC",
                    )
                    .map_err(crate::db::db_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(StatsPoint {
                            date: r.get(0)?,
                            prompt_tokens: r.get::<_, i64>(1)? as u64,
                            cached_tokens: r.get::<_, i64>(2)? as u64,
                            completion_tokens: r.get::<_, i64>(3)? as u64,
                            cost_usd: r.get(4)?,
                            requests: r.get::<_, i64>(5)? as u64,
                        })
                    })
                    .map_err(crate::db::db_err)?;
                let mut points = Vec::new();
                for r in rows {
                    points.push(r.map_err(crate::db::db_err)?);
                }
                Ok(points)
            })
            .await?;
        let mut by_date: BTreeMap<String, StatsPoint> = BTreeMap::new();
        for point in points {
            by_date.insert(point.date.clone(), point);
        }
        Ok(date_range(days)
            .into_iter()
            .map(|d| {
                by_date.remove(&d).unwrap_or(StatsPoint {
                    date: d,
                    ..Default::default()
                })
            })
            .collect())
    }

    pub async fn new_usage_event(
        &self,
        session_id: &str,
        message_id: Option<String>,
        provider_id: &str,
        model_id: &str,
        usage: &lumen_core::models::Usage,
    ) -> UsageEvent {
        UsageEvent {
            id: ids::new_id(),
            session_id: session_id.to_string(),
            message_id,
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            prompt_tokens: usage.prompt_tokens,
            cached_tokens: usage.cached_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            completion_tokens: usage.completion_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            cost_usd: usage.cost_usd,
            ttft_ms: usage.ttft_ms,
            duration_ms: usage.duration_ms,
            tokens_per_sec: usage.tokens_per_sec,
            created_at: time::now_iso(),
        }
    }

    // -------------------------------------------------------------- 工具调用日志
    pub async fn log_tool_start(
        &self,
        session_id: &str,
        message_id: Option<&str>,
        call_id: &str,
        name: &str,
        args: &serde_json::Value,
    ) -> Result<String> {
        let id = ids::new_id();
        let id_ret = id.clone();
        let session_id = session_id.to_string();
        let message_id = message_id.map(|s| s.to_string());
        let call_id = call_id.to_string();
        let name = name.to_string();
        let args = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO tool_call_log(id, session_id, message_id, call_id, name, args, status, started_at)
                 VALUES (?1,?2,?3,?4,?5,?6,'running',?7)",
                params![id, session_id, message_id, call_id, name, args, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await?;
        Ok(id_ret)
    }

    pub async fn log_tool_finish(
        &self,
        id: &str,
        output: &str,
        is_error: bool,
        duration_ms: u64,
    ) -> Result<()> {
        let id = id.to_string();
        let output = output.chars().take(4000).collect::<String>();
        self.call(move |conn| {
            conn.execute(
                "UPDATE tool_call_log SET result = ?2, is_error = ?3, status = ?4, duration_ms = ?5,
                    finished_at = ?6 WHERE id = ?1",
                params![
                    id,
                    output,
                    if is_error { 1i64 } else { 0i64 },
                    if is_error { "error" } else { "ok" },
                    duration_ms as i64,
                    time::now_iso()
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 最近工具调用，供前端时间线展示。
    pub async fn list_tool_calls(
        &self,
        session_id: &str,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, call_id, name, args, result, is_error, status, started_at, finished_at, duration_ms
                     FROM tool_call_log WHERE session_id = ?1 ORDER BY started_at DESC LIMIT ?2",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id, limit.clamp(1, 200)], |r| {
                    Ok(serde_json::json!({
                        "id": r.get::<_, String>(0)?,
                        "callId": r.get::<_, String>(1)?,
                        "name": r.get::<_, String>(2)?,
                        "args": crate::db::from_json::<serde_json::Value>(&r.get::<_, String>(3)?),
                        "result": r.get::<_, Option<String>>(4)?,
                        "isError": r.get::<_, i64>(5)? != 0,
                        "status": r.get::<_, String>(6)?,
                        "startedAt": r.get::<_, String>(7)?,
                        "finishedAt": r.get::<_, Option<String>>(8)?,
                        "durationMs": r.get::<_, Option<i64>>(9)?,
                    }))
                })
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }
}
