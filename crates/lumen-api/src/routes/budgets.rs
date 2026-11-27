//! 预算配置、水位和金额单位转换。
use std::sync::Arc;

use axum::{
    extract::{
        rejection::{JsonRejection, PathRejection, QueryRejection},
        Path, Query, State,
    },
    routing::{get, put},
    Json, Router,
};
use chrono::{DateTime, Utc};
use lumen_core::models::{Budget, BudgetAction, BudgetScope, BudgetStatus};
use lumen_store::{DEFAULT_BUDGET_ACTION, DEFAULT_WARN_PERCENT};
use serde::{Deserialize, Serialize};

use crate::{body, path, query, util, ApiError, ApiResult, AppState};

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/budgets", get(list))
        .route("/budgets/{scope}", put(upsert))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BudgetQuery {
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BudgetBody {
    session_id: Option<String>,
    enabled: Option<bool>,
    limit_usd: Option<serde_json::Number>,
    limit_tokens: Option<i64>,
    warn_percent: Option<i64>,
    action: Option<BudgetAction>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BudgetView {
    #[serde(flatten)]
    status: BudgetStatus,
    window_key: String,
    enabled: bool,
    id: Option<String>,
    session_id: Option<String>,
    warn_percent: i64,
    reserved_microusd: Option<i64>,
    reserved_tokens: Option<i64>,
    accounting_since: Option<String>,
    estimated: Option<bool>,
    note: &'static str,
}

#[derive(Serialize)]
pub(crate) struct BudgetViews {
    pub(crate) items: Vec<BudgetView>,
}

pub(crate) async fn views(
    s: &AppState,
    now: DateTime<Utc>,
    session_id: Option<&str>,
) -> ApiResult<BudgetViews> {
    if let Some(id) = session_id {
        s.store.get_session(id).await?;
    }
    let config = s.store.list_budgets().await?;
    let items = s
        .store
        .budget_status(now, session_id.unwrap_or_default())
        .await?
        .into_iter()
        .filter(|v| v.scope != BudgetScope::Session || session_id.is_some())
        .map(|status| {
            let scope_session = session_id.filter(|_| status.scope == BudgetScope::Session);
            let budget = config
                .iter()
                .find(|b| b.scope == status.scope && b.session_id.as_deref() == scope_session);
            BudgetView {
                window_key: status.window.clone(),
                status,
                enabled: budget.is_none_or(|v| v.enabled),
                id: budget.map(|v| v.id.clone()),
                session_id: scope_session.map(str::to_owned),
                warn_percent: budget.map_or(DEFAULT_WARN_PERCENT, |v| v.warn_percent),
                reserved_microusd: None,
                reserved_tokens: None,
                accounting_since: None,
                estimated: None,
                note: "预留与估算字段将在后续聚合落地",
            }
        })
        .collect();
    Ok(BudgetViews { items })
}

async fn list(
    State(s): State<Arc<AppState>>,
    args: Result<Query<BudgetQuery>, QueryRejection>,
) -> ApiResult<Json<BudgetViews>> {
    let session = query(args)?
        .session_id
        .map(|id| util::required(Some(&id), "sessionId"))
        .transpose()?;
    Ok(Json(views(&s, Utc::now(), session.as_deref()).await?))
}

fn usd_limit(value: serde_json::Number) -> ApiResult<i64> {
    let raw = value.to_string();
    let (whole, frac) = raw.split_once('.').unwrap_or((&raw, ""));
    let bad =
        || ApiError::bad_request("limitUsd 须为非负金额，最多六位小数，且微美元值须在 i64 范围内");
    // serde_json may print small decimals in exponent notation; normalize only those
    // whose scaled value is an integer (within formatting roundoff).
    if raw.contains(['e', 'E']) {
        let (mantissa, exponent) = raw.split_once(['e', 'E']).ok_or_else(bad)?;
        let exponent = exponent.parse::<i32>().map_err(|_| bad())?;
        let decimals = mantissa.split_once('.').map_or(0, |(_, f)| f.len() as i32);
        let digits = mantissa.replace('.', "");
        let number = digits
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .ok_or_else(bad)?;
        let shift = exponent + 6 - decimals;
        if shift >= 0 {
            return 10_i64
                .checked_pow(shift as u32)
                .and_then(|factor| number.checked_mul(factor))
                .ok_or_else(bad);
        }
        return 10_i64
            .checked_pow((-shift) as u32)
            .filter(|n| number % n == 0)
            .map(|n| number / n)
            .ok_or_else(bad);
    }
    if whole.starts_with('-') || frac.len() > 6 {
        return Err(bad());
    }
    let unit = whole.parse::<i64>().map_err(|_| bad())?;
    let tail = if frac.is_empty() {
        0
    } else {
        frac.parse::<i64>().map_err(|_| bad())? * 10_i64.pow(6 - frac.len() as u32)
    };
    unit.checked_mul(1_000_000)
        .and_then(|v| v.checked_add(tail))
        .ok_or_else(bad)
}

async fn upsert(
    State(s): State<Arc<AppState>>,
    scope: Result<Path<String>, PathRejection>,
    payload: Result<Json<BudgetBody>, JsonRejection>,
) -> ApiResult<Json<BudgetView>> {
    let scope: BudgetScope = path(scope)?.parse()?;
    let data = body(payload)?;
    let session_id = match (scope, data.session_id.as_deref()) {
        (BudgetScope::Session, id) => Some(util::required(id, "sessionId")?),
        (_, None) => None,
        _ => return Err(ApiError::bad_request("只有 session 预算可填写 sessionId")),
    };
    s.store
        .upsert_budget(Budget {
            id: String::new(),
            scope,
            session_id: session_id.clone(),
            enabled: data.enabled.unwrap_or(true),
            limit_microusd: data.limit_usd.map(usd_limit).transpose()?,
            limit_tokens: data.limit_tokens,
            warn_percent: data.warn_percent.unwrap_or(DEFAULT_WARN_PERCENT),
            action: data.action.unwrap_or(DEFAULT_BUDGET_ACTION),
            created_at: String::new(),
            updated_at: String::new(),
        })
        .await?;
    let view = views(&s, Utc::now(), session_id.as_deref())
        .await?
        .items
        .into_iter()
        .find(|v| v.status.scope == scope)
        .ok_or_else(|| ApiError::internal("预算写入后未返回对应水位"))?;
    Ok(Json(view))
}
