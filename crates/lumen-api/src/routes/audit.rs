//! 统一审批日志的只读接口：`GET /api/audit`、`GET /api/audit/page` 与
//! `GET /api/audit/summary`。
//!
//! 审计不可改：这里只有 `GET`，没有删除或修改端点；保留策略（最近 5000 条）
//! 在存储层写入时裁剪，不是用户能触发的操作。参数语义见
//! `docs/features/approval-ledger.md`：
//!
//! - `kind`：`tool` 或 `plugin`，其它值 400；
//! - `subject`：工具名或 `<pluginId>:<capability>`，精确匹配；
//! - `sessionId`：工具审批记录的会话，插件授权没有会话；
//! - `limit`：默认 100，上限 500，倒序（最新在前）；
//! - `cursor`：只在 `/audit/page` 上生效，是上一页最后一条的 `id`，下一页查
//!   `id < cursor`；`/audit` 保持 0.36.0 的数组形状，不认这个参数；
//! - `days`：只给聚合接口的按天窗口，默认 14，范围 1–90；
//! - `since`：RFC3339 或 `YYYY-MM-DD`，SQL 里是 `at >= ?`；同时给 `days` 时
//!   `since` 优先（见 `audit_rollup` 的按天窗口）。
//!
//! 导出接口 `GET /api/audit/export?format=json|csv` 沿用列表的全部过滤条件，
//! 最多 `AUDIT_RETAIN` 条；超过时截断并通过 `x-lumen-truncated: 1` 告知调用方。

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::ApprovalEvent;
use lumen_core::time;
use lumen_store::audit::{normalize_since, AuditMetaView};
use lumen_store::{AuditFilter, AuditRollup, AUDIT_RETAIN};
use serde::{Deserialize, Serialize};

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
        .route("/audit/page", get(page))
        .route("/audit/summary", get(summary))
        .route("/audit/export", get(export))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuditQuery {
    kind: Option<String>,
    action: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
    limit: Option<i64>,
}

/// `/audit/page` 的过滤条件：在列表条件上多一个游标。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageQuery {
    kind: Option<String>,
    action: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
    limit: Option<i64>,
    cursor: Option<i64>,
}

/// 列表项：原始 `ApprovalEvent` 平铺，再加一个只读的 `metaView`。
///
/// `meta` 字符串原样保留，老客户端按旧字段读不受影响；新客户端只读
/// `metaView`，点开详情再看 `meta`。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuditItem {
    #[serde(flatten)]
    event: ApprovalEvent,
    meta_view: AuditMetaView,
}

impl AuditItem {
    fn new(event: ApprovalEvent) -> Self {
        let meta_view = AuditMetaView::from_meta(event.meta.as_deref());
        Self { event, meta_view }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuditPageResponse {
    items: Vec<AuditItem>,
    next_cursor: Option<i64>,
    total: i64,
}

/// 聚合视图的过滤条件：没有 `action`（那会改变「合计」的含义），`days` 只缩
/// 按天窗口，不影响 `by_subject` 与 `totals`。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SummaryQuery {
    kind: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
    days: Option<i64>,
}

/// 导出接口的过滤条件：没有 `limit`（上限固定为 `AUDIT_RETAIN`，不是调用方可调的窗口）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExportQuery {
    kind: Option<String>,
    action: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
    format: Option<String>,
}

/// 导出 JSON 的 `filter` 回显：只含真正参与过滤的字段，camelCase，缺省是 null。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportFilter {
    kind: Option<String>,
    action: Option<String>,
    subject: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportPayload {
    generated_at: String,
    filter: ExportFilter,
    items: Vec<ApprovalEvent>,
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

fn validate_action(value: Option<String>) -> ApiResult<Option<String>> {
    let action = util::non_empty(value);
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
    Ok(action)
}

/// `since` 的合法性在入口处判定：拼错的时间返回 400，不静默当成「不过滤」。
fn validate_since(value: Option<String>) -> ApiResult<Option<String>> {
    match util::non_empty(value) {
        Some(raw) => normalize_since(&raw)
            .map(Some)
            .ok_or_else(|| ApiError::bad_request("since 需要 RFC3339 或 YYYY-MM-DD")),
        None => Ok(None),
    }
}

/// 0.36.0 的列表接口：仍然返回数组，只是每项多了 `sessionTitle` 与 `metaView`。
/// 新客户端请用 `/audit/page`，那里才有游标和总数。
async fn list(
    State(state): State<Arc<AppState>>,
    Query(args): Query<AuditQuery>,
) -> ApiResult<Json<Vec<AuditItem>>> {
    let mut filter = AuditFilter::new(util::clamp_limit(args.limit, DEFAULT_LIMIT, MAX_LIMIT));
    filter.kind = validate_kind(args.kind)?;
    filter.action = validate_action(args.action)?;
    filter.subject = util::non_empty(args.subject);
    filter.session_id = util::non_empty(args.session_id);
    filter.since = validate_since(args.since)?;
    let items = state.store.list_audit(filter).await?;
    Ok(Json(items.into_iter().map(AuditItem::new).collect()))
}

/// 游标分页：`{ items, nextCursor, total }`。过滤条件与 `/audit` 一致。
async fn page(
    State(state): State<Arc<AppState>>,
    Query(args): Query<PageQuery>,
) -> ApiResult<Json<AuditPageResponse>> {
    let mut filter = AuditFilter::new(util::clamp_limit(args.limit, DEFAULT_LIMIT, MAX_LIMIT));
    filter.kind = validate_kind(args.kind)?;
    filter.action = validate_action(args.action)?;
    filter.subject = util::non_empty(args.subject);
    filter.session_id = util::non_empty(args.session_id);
    filter.since = validate_since(args.since)?;
    filter.cursor = args.cursor;
    let page = state.store.list_audit_page(filter).await?;
    Ok(Json(AuditPageResponse {
        items: page.items.into_iter().map(AuditItem::new).collect(),
        next_cursor: page.next_cursor,
        total: page.total,
    }))
}

async fn summary(
    State(state): State<Arc<AppState>>,
    Query(args): Query<SummaryQuery>,
) -> ApiResult<Json<AuditRollup>> {
    let mut filter = AuditFilter::new(DEFAULT_LIMIT);
    filter.kind = validate_kind(args.kind)?;
    filter.subject = util::non_empty(args.subject);
    filter.session_id = util::non_empty(args.session_id);
    filter.since = validate_since(args.since)?;
    filter.days = util::clamp_limit(args.days, DEFAULT_DAYS, MAX_DAYS);
    Ok(Json(state.store.audit_rollup(filter).await?))
}

async fn export(
    State(state): State<Arc<AppState>>,
    Query(args): Query<ExportQuery>,
) -> ApiResult<Response> {
    let format = args
        .format
        .as_deref()
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase();
    if format != "json" && format != "csv" {
        return Err(ApiError::bad_request("format 只能是 json 或 csv"));
    }
    let kind = validate_kind(args.kind)?;
    let action = validate_action(args.action)?;
    let since = validate_since(args.since)?;
    let subject = util::non_empty(args.subject);
    let session_id = util::non_empty(args.session_id);
    let mut filter = AuditFilter::new(AUDIT_RETAIN);
    filter.kind = kind.clone();
    filter.action = action.clone();
    filter.subject = subject.clone();
    filter.session_id = session_id.clone();
    filter.since = since.clone();
    let (items, truncated) = state.store.export_audit(filter).await?;
    let today = time::now_iso();
    let date = today.get(..10).unwrap_or("audit");
    let filename = format!("lumen-audit-{date}.{format}");

    if format == "csv" {
        // Excel 只有看到 UTF-8 BOM 才会按 UTF-8 打开；否则中文列名与 note 会乱码。
        // 换行用 CRLF，符合 RFC 4180，Excel / Numbers / LibreOffice 都认。
        let mut body = String::from("\u{feff}");
        body.push_str("at,kind,subject,action,actor,sessionId,note\r\n");
        for item in &items {
            let columns = [
                item.at.as_str(),
                item.kind.as_str(),
                item.subject.as_str(),
                item.action.as_str(),
                item.actor.as_str(),
                item.session_id.as_deref().unwrap_or(""),
                item.note.as_deref().unwrap_or(""),
            ];
            body.push_str(
                &columns
                    .iter()
                    .map(|value| csv_field(value))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            body.push_str("\r\n");
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/csv; charset=utf-8"),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
        );
        if truncated {
            headers.insert(
                HeaderName::from_static("x-lumen-truncated"),
                HeaderValue::from_static("1"),
            );
        }
        return Ok((headers, body).into_response());
    }

    let payload = ExportPayload {
        generated_at: today,
        filter: ExportFilter {
            kind,
            action,
            subject,
            session_id,
            since,
        },
        items,
    };
    let mut response = Json(payload).into_response();
    if truncated {
        response.headers_mut().insert(
            HeaderName::from_static("x-lumen-truncated"),
            HeaderValue::from_static("1"),
        );
    }
    Ok(response)
}

/// CSV 字段转义：含逗号、双引号或换行时整体加引号，内部双引号翻倍。
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}
