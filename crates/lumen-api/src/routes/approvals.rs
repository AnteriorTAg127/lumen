//! 审批：查询挂起的审批请求、提交决定。
//!
//! 0.53.0 起两个来源（工具审批 / 插件页面动作）合并成**一条**裁决路径：
//! `POST /api/approvals/resolve` 只看 id 前缀——`pa_` 开头是页面动作的一次性确认号，
//! 其它是 [`ApprovalHub`] 里的工具审批。旧的 `POST /api/approvals/{id}` 保留，内部走同一段逻辑。
//!
//! 错误口径（统一端点）：
//! - 未知 id → 404 `{error, code:"not_found"}`；
//! - 已过期 → 410 `{error, code:"gone"}`；
//! - 非法 decision / scope → 400。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_agent::approvals::ResolveOutcome;
use lumen_core::models::ApprovalDecision;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::routes::approvals_inbox;
use crate::routes::plugins::{
    is_page_action_id, resolve_page_action, PageDecision, PageOrigin, PageResolveError,
    PageResolved,
};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/approvals", get(list_approvals))
        // 静态段先注册：axum 0.8 的 matchit 静态段优先，`/approvals/resolve` 与
        // `/approvals/{id}` 可以共存；顺序仍然照「静态在前」写，免得后来人担心。
        .route("/approvals/resolve", post(resolve_unified))
        .route("/approvals/{id}", post(resolve_approval))
}

/// 裁决方向（统一词表：`allow` / `deny`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allow,
    Deny,
}

impl Decision {
    fn slug(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Deny => "deny",
        }
    }
}

/// 作用范围：一次性，或本会话「始终允许」。`always` 只对工具审批有意义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Once,
    Always,
}

/// 一条裁决的去向（成功时的回执）。
struct Resolved {
    id: String,
    source: &'static str,
    decision: &'static str,
}

/// 统一裁决的失败：普通 API 错误（400 / 500），或契约钉住的 404 / 410。
enum UnifiedError {
    Api(ApiError),
    Unknown(String),
    Gone,
}

impl UnifiedError {
    fn respond(self) -> Response {
        match self {
            UnifiedError::Api(err) => err.into_response(),
            // 契约给的形状只有 error / code 两个键，这里不额外塞 detail。
            UnifiedError::Unknown(message) => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": message, "code": "not_found" })),
            )
                .into_response(),
            UnifiedError::Gone => (
                StatusCode::GONE,
                Json(json!({
                    "error": "这条待确认已经过期，请让发起方重试",
                    "code": "gone",
                })),
            )
                .into_response(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionBody {
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/approvals/resolve` 的请求体。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveBody {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub decision: Option<String>,
    /// `once`（默认）或 `always`；`always` 等价旧的 `ApprovalDecision::AlwaysAllow`。
    #[serde(default)]
    pub scope: Option<String>,
}

/// `GET /api/approvals`：0.55.0 起只为兼容保留，不再是裸数组。
///
/// 返回的信封与收件箱同构，固定只看工具审批（等价
/// `GET /api/approvals/inbox?source=tool`），`items[].source` 恒为 `tool`。
/// 另加两个顶层迁移信号：
/// - `deprecated: true`：这条路由已经收口，新代码别再读；
/// - `replacement: "/api/approvals/inbox"`：该改去的地方。
///
/// 走 `approvals_inbox::envelope` 而不是自己拼一份，是为了让两边的
/// `items` / `counts` / `source` 永远逐字段一致——收口后只有一个入口在装配。
async fn list_approvals(State(state): State<Arc<AppState>>) -> Json<Value> {
    let mut envelope = approvals_inbox::envelope(&state, Some("tool"), false).await;
    if let Some(fields) = envelope.as_object_mut() {
        fields.insert("deprecated".to_string(), json!(true));
        fields.insert(
            "replacement".to_string(),
            json!(approvals_inbox::INBOX_PATH),
        );
    }
    Json(envelope)
}

/// `POST /api/approvals/resolve`：两个来源的唯一裁决入口。
async fn resolve_unified(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ResolveBody>,
) -> ApiResult<Response> {
    let id = util::required(body.id.as_deref(), "id")?;
    let raw = util::required(body.decision.as_deref(), "decision")?;
    let decision = parse_decision(&raw)?;
    let scope = parse_scope(body.scope.as_deref())?;

    match resolve_one(&state, &id, decision, scope).await {
        Ok(resolved) => Ok(Json(json!({
            "id": resolved.id,
            "source": resolved.source,
            "decision": resolved.decision,
            "state": "resolved",
        }))
        .into_response()),
        Err(err) => Ok(err.respond()),
    }
}

/// 旧端点 `POST /api/approvals/{id}`：保留，内部同样落到 [`resolve_one`]。
async fn resolve_approval(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<DecisionBody>,
) -> ApiResult<Response> {
    let raw = util::required(body.decision.as_deref(), "decision")?;
    let decision = util::parse_decision(&raw)?;
    let (direction, scope) = match decision {
        ApprovalDecision::Deny => (Decision::Deny, Scope::Once),
        ApprovalDecision::AlwaysAllow => (Decision::Allow, Scope::Always),
        ApprovalDecision::Approve => (Decision::Allow, Scope::Once),
    };

    match resolve_one(&state, &id, direction, scope).await {
        Ok(resolved) => Ok(Json(json!({
            "ok": true,
            "resolved": true,
            "id": resolved.id,
            "source": resolved.source,
            "decision": resolved.decision,
            "note": util::non_empty(body.note),
        }))
        .into_response()),
        Err(err) => Ok(err.respond()),
    }
}

/// 两个来源的统一裁决实现。
///
/// - `pa_` 前缀 → 页面动作：allow 把一次性令牌换成执行，deny 作废令牌并写 deny 审计；
/// - 其它 → 工具审批：走 [`lumen_agent::approvals::ApprovalHub::resolve_outcome`]，
///   `always` 记进会话级「始终允许」。
async fn resolve_one(
    state: &Arc<AppState>,
    id: &str,
    decision: Decision,
    scope: Scope,
) -> Result<Resolved, UnifiedError> {
    if is_page_action_id(id) {
        if scope == Scope::Always {
            // 页面动作的令牌是一次性的：没有「该插件页面动作以后都放行」这种东西，
            // 这里按 once 处理，只留一条告警方便发现调用方用错。
            tracing::warn!(approval = %id, "页面动作不支持 scope=always，按 once 处理");
        }
        let page_decision = match decision {
            Decision::Allow => PageDecision::Allow,
            Decision::Deny => PageDecision::Deny { cancel_note: None },
        };
        return match resolve_page_action(state, id, page_decision, None, PageOrigin::Unified).await
        {
            Ok(PageResolved::Allowed(_)) | Ok(PageResolved::Denied) => Ok(Resolved {
                id: id.to_string(),
                source: "page",
                decision: decision.slug(),
            }),
            Err(PageResolveError::NotFound) => Err(UnifiedError::Unknown(format!(
                "待确认 {id} 不存在或已处理（一次性令牌可能已经用掉了）"
            ))),
            Err(PageResolveError::Expired) => Err(UnifiedError::Gone),
            Err(PageResolveError::Mismatch) => Err(UnifiedError::Api(ApiError::bad_request(
                "待确认与插件页面动作不匹配",
            ))),
            Err(PageResolveError::Api(err)) => Err(UnifiedError::Api(err)),
        };
    }

    let hub_decision = match (decision, scope) {
        (Decision::Allow, Scope::Always) => ApprovalDecision::AlwaysAllow,
        (Decision::Allow, Scope::Once) => ApprovalDecision::Approve,
        (Decision::Deny, _) => ApprovalDecision::Deny,
    };
    match state.agent.approvals.resolve_outcome(id, hub_decision) {
        ResolveOutcome::Resolved => {
            if hub_decision == ApprovalDecision::AlwaysAllow {
                tracing::info!(approval = %id, "用户选择始终允许该工具");
            }
            Ok(Resolved {
                id: id.to_string(),
                source: "tool",
                decision: decision.slug(),
            })
        }
        ResolveOutcome::Expired => Err(UnifiedError::Gone),
        ResolveOutcome::Unknown => Err(UnifiedError::Unknown(format!(
            "审批 {id} 不存在或已处理（可能是等待超时自动拒绝）"
        ))),
    }
}

/// 请求体的 `decision`：只认 `allow` / `deny`（`approve` / `reject` 作为同义词收下）。
fn parse_decision(raw: &str) -> ApiResult<Decision> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow" | "approve" => Ok(Decision::Allow),
        "deny" | "reject" => Ok(Decision::Deny),
        other => Err(ApiError::bad_request(format!(
            "未知的 decision：{other}（可选 allow / deny）"
        ))),
    }
}

/// 请求体的 `scope`：缺省 `once`；`always` 只对工具审批有意义。
fn parse_scope(raw: Option<&str>) -> ApiResult<Scope> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some("once") => Ok(Scope::Once),
        Some("always") => Ok(Scope::Always),
        Some(other) => Err(ApiError::bad_request(format!(
            "未知的 scope：{other}（可选 once / always）"
        ))),
    }
}
