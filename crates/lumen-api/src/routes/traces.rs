//! Trace 查询、稳定游标与可靠性汇总。
use crate::{budgets, path, query, util, ApiError, ApiResult, AppState};
use axum::{
    extract::{
        rejection::{PathRejection, QueryRejection},
        Path, Query, State,
    },
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Duration, Utc};
use lumen_core::models::{
    AttemptPhase, LlmAttempt, ProviderHealth, TraceSpan, TraceStatus, TurnTrace,
};
use lumen_store::{AttemptFilter, TraceFilter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/traces", get(list))
        .route("/traces/{id}", get(detail))
        .route("/stats/reliability", get(reliability))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TraceQuery {
    session_id: Option<String>,
    status: Option<String>,
    #[serde(alias = "since")]
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceList {
    items: Vec<TurnTrace>,
    next_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Cursor<T> {
    created_at: T,
    id: String,
}

fn read_cursor(raw: &str) -> ApiResult<Cursor<DateTime<Utc>>> {
    let invalid = || ApiError::bad_request("无效的游标");
    if raw.len() > 1024 {
        return Err(invalid());
    }
    let cursor = URL_SAFE_NO_PAD.decode(raw).map_err(|_| invalid())?;
    let result: Cursor<DateTime<Utc>> = serde_json::from_slice(&cursor).map_err(|_| invalid())?;
    if result.id.is_empty() {
        return Err(invalid());
    }
    Ok(result)
}

async fn list(
    State(s): State<Arc<AppState>>,
    args: Result<Query<TraceQuery>, QueryRejection>,
) -> ApiResult<Json<TraceList>> {
    let args = query(args)?;
    let status = args
        .status
        .map(|value| {
            value.parse::<TraceStatus>().map_err(|_| {
                ApiError::bad_request(
                    "status 须为 queued、running、complete、error、canceled 或 degraded",
                )
            })
        })
        .transpose()?;
    let minimum = Utc::now() - Duration::days(30);
    if matches!((args.from, args.to), (Some(from), Some(to)) if from >= to) {
        return Err(ApiError::bad_request("Trace from 须早于 to"));
    }
    let from = args.from.unwrap_or(minimum).max(minimum);
    let cursor = args.cursor.as_deref().map(read_cursor).transpose()?;
    let limit = util::clamp_limit(args.limit, 50, 100) as usize;
    let database_limit = if cursor.is_some() || args.to.is_some() {
        usize::MAX
    } else {
        limit + 1
    };
    let mut items = s
        .store
        .list_traces(TraceFilter {
            session_id: args.session_id,
            status,
            since: Some(from.to_rfc3339()),
            limit: database_limit,
        })
        .await?
        .into_iter()
        .filter(|trace| {
            let Ok(created) = trace.created_at.parse::<DateTime<Utc>>() else {
                return false;
            };
            args.to.is_none_or(|to| created < to)
                && cursor
                    .as_ref()
                    .is_none_or(|c| (created, &trace.id) < (c.created_at, &c.id))
        })
        .take(limit + 1)
        .collect::<Vec<_>>();
    let next_cursor = if items.len() > limit {
        items.pop();
        items
            .last()
            .map(|t| {
                serde_json::to_vec(&Cursor {
                    created_at: &t.created_at,
                    id: t.id.clone(),
                })
                .map(|raw| URL_SAFE_NO_PAD.encode(raw))
            })
            .transpose()?
    } else {
        None
    };
    Ok(Json(TraceList { items, next_cursor }))
}

#[derive(Serialize)]
struct TraceDetail {
    trace: TurnTrace,
    spans: Vec<TraceSpan>,
    attempts: Vec<LlmAttempt>,
}

async fn detail(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<TraceDetail>> {
    let id = path(id)?;
    let trace = s.store.get_trace(&id).await?;
    let spans = s.store.spans_of(&id).await?;
    let attempts = s
        .store
        .list_attempts(AttemptFilter {
            turn_id: Some(id),
            session_id: Some(trace.session_id.clone()),
            limit: 200,
        })
        .await?;
    Ok(Json(TraceDetail {
        trace,
        spans,
        attempts,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReliabilityQuery {
    days: Option<i64>,
    top: Option<usize>,
    session_id: Option<String>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Totals {
    attempts: usize,
    successes: usize,
    failures: usize,
    retries: usize,
}

fn success(a: &LlmAttempt) -> bool {
    a.outcome.as_deref() == Some("ok")
}

impl Totals {
    fn add(&mut self, a: &LlmAttempt) {
        self.attempts += 1;
        self.retries += usize::from(a.retry_of.is_some());
        if success(a) {
            self.successes += 1;
        } else if a.phase_state == AttemptPhase::Settled {
            self.failures += 1;
        }
    }
}

#[derive(Default, Serialize)]
struct ProviderStats {
    #[serde(flatten)]
    totals: Totals,
    #[serde(rename = "providerId")]
    provider_id: String,
    health: Option<ProviderHealth>,
}

async fn reliability(
    State(s): State<Arc<AppState>>,
    args: Result<Query<ReliabilityQuery>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let args = query(args)?;
    let days = args.days.unwrap_or(7);
    let top = args.top.unwrap_or(10);
    if !(1..=30).contains(&days) || !(1..=50).contains(&top) {
        return Err(ApiError::bad_request("days 须在 1–30 内，top 须在 1–50 内"));
    }
    let now = Utc::now();
    let from = now - Duration::days(days);
    let budgets = budgets::views(&s, now, args.session_id.as_deref()).await?;
    let mut providers = BTreeMap::new();
    for provider in s.store.list_providers().await? {
        providers.insert(
            provider.id.clone(),
            ProviderStats {
                provider_id: provider.id,
                ..Default::default()
            },
        );
    }
    for health in s.store.list_provider_health().await? {
        providers
            .entry(health.provider_id.clone())
            .or_insert_with(|| ProviderStats {
                provider_id: health.provider_id.clone(),
                ..Default::default()
            })
            .health = Some(health.clone());
    }
    let recent = s
        .store
        .list_attempts(AttemptFilter {
            session_id: args.session_id.clone(),
            turn_id: None,
            limit: 1000,
        })
        .await?;
    let partial = recent.len() == 1000
        && recent
            .last()
            .and_then(|a| a.created_at.parse::<DateTime<Utc>>().ok())
            .is_some_and(|at| at >= from);
    let mut turns: BTreeMap<&str, (bool, bool, usize, usize)> = BTreeMap::new();
    let mut models: BTreeMap<(&str, &str), (usize, i128, i128)> = BTreeMap::new();
    for a in recent.iter().filter(|a| {
        a.created_at
            .parse::<DateTime<Utc>>()
            .is_ok_and(|at| at >= from && at <= now)
    }) {
        providers
            .entry(a.provider_id.clone())
            .or_insert_with(|| ProviderStats {
                provider_id: a.provider_id.clone(),
                ..Default::default()
            })
            .totals
            .add(a);
        let model = models.entry((&a.provider_id, &a.model_id)).or_default();
        model.0 += 1;
        model.1 += i128::from(a.used_tokens);
        model.2 += i128::from(a.used_microusd);
        if let Some(id) = a.turn_id.as_deref() {
            let turn = turns.entry(id).or_default();
            turn.0 |= success(a);
            turn.1 |= a.phase_state != AttemptPhase::Settled;
            turn.2 += usize::from(a.retry_of.is_some());
            turn.3 += 1;
        }
    }
    let total = turns.len();
    let completed = turns.values().filter(|(_, pending, _, _)| !pending).count();
    let succeeded = turns
        .values()
        .filter(|(ok, pending, _, _)| *ok && !pending)
        .count();
    let retries = turns
        .values()
        .map(|(_, _, retries, _)| retries)
        .sum::<usize>();
    let attempts = turns
        .values()
        .map(|(_, _, _, attempts)| attempts)
        .sum::<usize>();
    let models = models
        .into_iter()
        .map(|((provider, model), (attempts, tokens, cost))| {
            json!({
                "providerId": provider, "modelId": model, "attempts": attempts,
                "tokens": i64::try_from(tokens).unwrap_or(i64::MAX),
                "costMicrousd": i64::try_from(cost).unwrap_or(i64::MAX),
            })
        })
        .collect::<Vec<_>>();
    let mut slow = s
        .store
        .list_traces(TraceFilter {
            session_id: args.session_id,
            status: None,
            since: Some(from.to_rfc3339()),
            limit: usize::MAX,
        })
        .await?;
    slow.retain(|t| t.finished_at.is_some() && t.duration_ms.is_some());
    slow.sort_unstable_by(|a, b| {
        b.duration_ms
            .cmp(&a.duration_ms)
            .then_with(|| b.id.cmp(&a.id))
    });
    slow.truncate(top);
    Ok(Json(json!({
        "window": { "from": from, "to": now, "days": days, "partial": partial },
        "providers": providers.into_values().collect::<Vec<_>>(),
        "turns": { "total": total, "completed": completed, "successes": succeeded,
            "successRate": (completed > 0).then(|| succeeded as f64 / completed as f64),
            "averageRetries": (total > 0).then(|| retries as f64 / total as f64),
            "averageAttempts": (total > 0).then(|| attempts as f64 / total as f64), "byModel": models },
        "budgets": budgets.items,
        "queue": { "queued": 0, "capacity": null, "note": "队列限制尚未启用" },
        "slowTraces": slow,
    })))
}
