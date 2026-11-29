//! 统一审批日志的只读接口：`GET /api/audit` 与 `GET /api/audit/summary`。
//!
//! 审计不可改：这里只有 `GET`，没有删除或修改端点；保留策略（最近 5000 条）
//! 在存储层写入时裁剪，不是用户能触发的操作。参数语义见
//! `docs/features/approval-ledger.md`：
//!
//! - `kind`：`tool` 或 `plugin`，其它值 400；
//! - `subject`：工具名或 `<pluginId>:<capability>`，精确匹配；
//! - `sessionId`：工具审批记录的会话，插件授权没有会话；
//! - `limit`：默认 100，上限 500，倒序（最新在前）；
//! - `days`：只给聚合接口的按天窗口，默认 14，范围 1–90。

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::ApprovalEvent;
use lumen_store::{AuditFilter, AuditRollup};
use serde::Deserialize;

use crate::{util, ApiError, ApiResult, AppState};

/// 默认返回条数。
const DEFAULT_LIMIT: i64 = 100;
/// 单次请求上限。
const MAX_LIMIT: i64 = 500;
/// 聚合视图按天窗口的默认天数。
const DEFAULT_DAYS: i64 = 14;
/// 聚合视图按天窗口的上限天数。
const MAX_DAYS: i64 = 90;

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/audit", get(list))
        .route("/audit/summary", get(summary))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuditQuery {
    kind: Option<String>,
    action: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    limit: Option<i64>,
}

/// 聚合视图的过滤条件：没有 `action`（那会改变「合计」的含义），`days` 只缩
/// 按天窗口，不影响 `by_subject` 与 `totals`。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SummaryQuery {
    kind: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    days: Option<i64>,
}

fn validate_kind(value: Option<String>) -> ApiResult<Option<String>> {
    let kind = util::non_empty(value);
    if let Some(kind) = kind.as_deref() {
        if kind != "tool" && kind != "plugin" {
            return Err(ApiError::bad_request("kind 只能是 tool 或 plugin"));
        }
    }
    Ok(kind)
}

async fn list(
    State(state): State<Arc<AppState>>,
    Query(args): Query<AuditQuery>,
) -> ApiResult<Json<Vec<ApprovalEvent>>> {
    let kind = validate_kind(args.kind)?;
    let action = util::non_empty(args.action);
    if let Some(value) = action.as_deref() {
        if !matches!(
            value,
            "allow" | "deny" | "always" | "grant" | "revoke" | "auto"
        ) {
            return Err(ApiError::bad_request(
                "action 只能是 allow / deny / always / grant / revoke / auto",
            ));
        }
    }
    let mut filter = AuditFilter::new(util::clamp_limit(args.limit, DEFAULT_LIMIT, MAX_LIMIT));
    filter.kind = kind;
    filter.action = action;
    filter.subject = util::non_empty(args.subject);
    filter.session_id = util::non_empty(args.session_id);
    Ok(Json(state.store.list_audit(filter).await?))
}

async fn summary(
    State(state): State<Arc<AppState>>,
    Query(args): Query<SummaryQuery>,
) -> ApiResult<Json<AuditRollup>> {
    let mut filter = AuditFilter::new(DEFAULT_LIMIT);
    filter.kind = validate_kind(args.kind)?;
    filter.subject = util::non_empty(args.subject);
    filter.session_id = util::non_empty(args.session_id);
    filter.days = util::clamp_limit(args.days, DEFAULT_DAYS, MAX_DAYS);
    Ok(Json(state.store.audit_rollup(filter).await?))
}
