//! 审批：提交决定（读待确认已收口到收件箱）。
//!
//! 0.53.0 起两个来源（工具审批 / 插件页面动作）合并成**一条**裁决路径：
//! `POST /api/approvals/resolve` 只看 id 前缀——`pa_` 开头是页面动作的一次性确认号，
//! 其它是 [`ApprovalHub`] 里的工具审批。旧的 `POST /api/approvals/{id}` 保留，内部走同一段逻辑。
//!
//! 0.56.0 删掉了 `GET /api/approvals`（0.55.0 起它只是个返回
//! 收件箱信封 + `deprecated` / `replacement` 的兼容壳）：读待确认只剩
//! `GET /api/approvals/inbox`（见 [`crate::routes::approvals_inbox`]）。
//! 这里不再注册任何 GET，旧路径由 `routes::api_not_found` 回 404——不是 405。
//!
//! 错误口径（统一端点）：
//! - 未知 id → 404 `{error, code:"not_found"}`；
//! - 已过期 → 410 `{error, code:"gone"}`；
//! - 非法 decision / scope → 400；
//! - 页面动作（`pa_`）+ `scope=always` → 400 `{error, code:"bad_request"}`，
//!   且**不消费令牌**（校验发生在取令牌之前）。
//!
//! 0.66.0 加了 `POST /api/approvals/resolve-batch`：逐条复用同一段 [`resolve_one`]，
//! **永远 200**，单条失败折进 `results[].{code,error}` 与 `summary.byCode`。
//! 只有「整批都不成立」的请求才 4xx：ids 为空 / 超过 200 条 / note 配 allow /
//! scope=always 且含页面动作（页面动作令牌一次性，不可批量始终允许）。
//!
//! 页面动作的 `always` 现在是**强校验**（单条与批量同一语义）：旧版单条入口把它静默降级成
//! `once` 再打一行 warn，宿主以为「以后都放行」生效了，实际每次仍会再问——不如直接 400，
//! 把「页面动作没有回合上下文，always 落不到任何可复用的授权上」讲清楚。

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use lumen_agent::approvals::ResolveOutcome;
use lumen_core::models::ApprovalDecision;
use serde::Deserialize;
use serde_json::json;

use crate::error::{ApiError, ApiResult};
use crate::routes::plugins::{
    is_page_action_id, resolve_page_action, PageDecision, PageResolveError, PageResolved,
};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // 0.56.0：`GET /api/approvals` 已删除，读待确认只剩
        // `GET /api/approvals/inbox`（由 `approvals_inbox::router()` 注册）。
        // 这里故意不注册这条路径——旧的 GET 落到 `routes::api_not_found`，回 404 而不是 405。
        // 静态段先注册：axum 0.8 的 matchit 静态段优先，`/approvals/resolve` 与
        // `/approvals/{id}` 可以共存；顺序仍然照「静态在前」写，免得后来人担心。
        .route("/approvals/resolve", post(resolve_unified))
        // 批量裁决：逐条复用 `resolve_one`，单条失败只进 results，不把整批变成 4xx/5xx。
        .route("/approvals/resolve-batch", post(resolve_batch))
        .route("/approvals/{id}", post(resolve_approval))
}

/// 批量入口一次最多接多少条 id。前端每页 50 行，200 是留了合并几页的余量。
const MAX_BATCH_IDS: usize = 200;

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

/// 作用范围：一次性，或本会话「始终允许」。
///
/// `always` 只对工具审批有意义：它要落进 [`ApprovalHub`] 的会话级白名单。页面动作没有
/// 回合上下文，也没有可复用授权，带 `always` 一律 400（见 [`reject_page_action_always`]）。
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

    /// 批量入口用：把单条失败折成 `(code, error)`，而不是一个 HTTP 响应。
    ///
    /// 口径与单条入口一致：未知 id → `not_found`，过期 → `gone`，
    /// 其余按 [`ApiError`] 的状态码分（400 → `bad_request`，别的都算 `internal`）。
    fn batch_parts(self) -> (FailureCode, String) {
        match self {
            UnifiedError::Unknown(message) => (FailureCode::NotFound, message),
            UnifiedError::Gone => (
                FailureCode::Gone,
                "这条待确认已经过期，请让发起方重试".to_string(),
            ),
            UnifiedError::Api(err) => {
                let code = match err.status() {
                    StatusCode::BAD_REQUEST => FailureCode::BadRequest,
                    StatusCode::NOT_FOUND => FailureCode::NotFound,
                    StatusCode::GONE => FailureCode::Gone,
                    _ => FailureCode::Internal,
                };
                (code, err.message())
            }
        }
    }
}

/// 批量响应里单条失败的分类码（`summary.byCode` 的四个桶）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureCode {
    NotFound,
    Gone,
    BadRequest,
    Internal,
}

impl FailureCode {
    fn slug(self) -> &'static str {
        match self {
            FailureCode::NotFound => "not_found",
            FailureCode::Gone => "gone",
            FailureCode::BadRequest => "bad_request",
            FailureCode::Internal => "internal",
        }
    }

    /// `byCode` 里的下标，固定四个桶的顺序。
    fn index(self) -> usize {
        match self {
            FailureCode::NotFound => 0,
            FailureCode::Gone => 1,
            FailureCode::BadRequest => 2,
            FailureCode::Internal => 3,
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

/// `POST /api/approvals/resolve-batch` 的请求体。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveBatchBody {
    /// 待裁决的 id 列表：非空、≤ [`MAX_BATCH_IDS`]，重复的按第一次出现处理。
    #[serde(default)]
    pub ids: Option<Vec<String>>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    /// 只对 `pa_` 页面动作的 deny 有意义：作为撤回理由透传给 `PageDecision::Deny`。
    #[serde(default)]
    pub note: Option<String>,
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

    match resolve_one(&state, &id, decision, scope, None).await {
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

/// `POST /api/approvals/resolve-batch`：一次裁决多条，逐条给结果。
///
/// 与单条入口的关系：每一条都走**同一段** [`resolve_one`]，语义完全一致；
/// 差别只在这里把单条失败折进 `results[].code` / `summary.byCode`，HTTP 状态固定 200——
/// 「第 3 条已经过期」不该把同批另外 49 条的成功一起吞掉，前端要按行合并结果。
async fn resolve_batch(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ResolveBatchBody>,
) -> ApiResult<Response> {
    let raw_ids = body.ids.unwrap_or_default();
    if raw_ids.is_empty() {
        return Err(ApiError::bad_request("ids 不能为空"));
    }
    if raw_ids.len() > MAX_BATCH_IDS {
        return Err(ApiError::bad_request(format!(
            "一次最多 {MAX_BATCH_IDS} 条（收到 {} 条）",
            raw_ids.len()
        )));
    }

    let raw = util::required(body.decision.as_deref(), "decision")?;
    let decision = parse_decision(&raw)?;
    let scope = parse_scope(body.scope.as_deref())?;
    let note = util::non_empty(body.note);

    // 去重但保序：同一行被点两次不该产生两条结果，前端仍按请求顺序合并。
    let mut seen = HashSet::new();
    let mut ids: Vec<String> = Vec::with_capacity(raw_ids.len());
    for id in raw_ids {
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }

    if note.is_some() && decision == Decision::Allow {
        return Err(ApiError::bad_request(
            "note 只用于 deny（拒绝时填撤回理由）",
        ));
    }
    // 页面动作的令牌是一次性的：批量入口在进循环前直接拒绝这个组合，而不是静默降级成 once。
    // 单条入口是同一语义（[`resolve_one`] 里拦得更早，同样不消费令牌），这里提前整批拒只是
    // 为了不逐条跑完再回一堆 400——两边文案都点明「令牌一次性、改用 once」。
    if scope == Scope::Always && ids.iter().any(|id| is_page_action_id(id)) {
        return Err(ApiError::bad_request(
            "页面动作的令牌是一次性的，不能批量始终允许；请分成两批或改用 once",
        ));
    }

    let mut results: Vec<serde_json::Value> = Vec::with_capacity(ids.len());
    let mut by_code = [0usize; 4];
    let mut ok_count = 0usize;
    for id in &ids {
        if id.trim().is_empty() {
            by_code[FailureCode::BadRequest.index()] += 1;
            results.push(json!({
                "id": id,
                "ok": false,
                "code": FailureCode::BadRequest.slug(),
                "error": "id 不能为空",
            }));
            continue;
        }
        match resolve_one(&state, id, decision, scope, note.as_deref()).await {
            Ok(resolved) => {
                ok_count += 1;
                results.push(json!({
                    "id": resolved.id,
                    "ok": true,
                    "source": resolved.source,
                    "decision": resolved.decision,
                }));
            }
            Err(err) => {
                let (code, message) = err.batch_parts();
                by_code[code.index()] += 1;
                results.push(json!({
                    "id": id,
                    "ok": false,
                    "code": code.slug(),
                    "error": message,
                }));
            }
        }
    }

    let total = results.len();
    Ok(Json(json!({
        "results": results,
        "summary": {
            "total": total,
            "ok": ok_count,
            "failed": total - ok_count,
            "byCode": {
                "not_found": by_code[FailureCode::NotFound.index()],
                "gone": by_code[FailureCode::Gone.index()],
                "bad_request": by_code[FailureCode::BadRequest.index()],
                "internal": by_code[FailureCode::Internal.index()],
            },
        },
    }))
    .into_response())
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

    match resolve_one(&state, &id, direction, scope, None).await {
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

/// 页面动作 + `scope=always` 的统一拒绝：调用方**必须在取令牌之前**用它。
///
/// 为什么不能「先取出来再判断」：`resolve_page_action` 的一次性语义是「先摘掉再校验」
/// （允许、拒绝、过期、错配都不留第二次机会），一旦进去令牌就被消费了。一次被拒的请求
/// 不该把用户待确认的动作吃掉，所以这里只构造错误，一个状态都不碰。
///
/// 为什么 400 而不是照旧降级成 `once`：页面动作没有回合上下文，「这个页面动作以后都放行」
/// 落不到任何可复用的授权上（工具审批才有会话级白名单）。旧版静默执行让宿主以为按钮生效，
/// 实际每次仍会再问；现在把「一次性令牌不能用 always」直接说清楚，前端才不会画错按钮。
fn reject_page_action_always(id: &str) -> UnifiedError {
    tracing::warn!(
        approval = %id,
        "页面动作不支持 scope=always：返回 400（令牌未消费，调用方可改写 once 重试）"
    );
    UnifiedError::Api(ApiError::bad_request(
        "页面动作的令牌是一次性的，不能 scope=always；请改用 scope=once（页面动作没有回合上下文，always 落不到任何可复用的授权上）",
    ))
}

/// 两个来源的统一裁决实现。
///
/// - `pa_` 前缀 → 页面动作：allow 把一次性令牌换成执行，deny 作废令牌并写 deny 审计；
///   **带 `always` 直接 400，且不消费令牌**（校验在取令牌之前）。
/// - 其它 → 工具审批：走 [`lumen_agent::approvals::ApprovalHub::resolve_outcome`]，
///   `always` 记进会话级「始终允许」。
///
/// `note` 只喂给页面动作的 deny（作为撤回理由写审计）；工具审批忽略，传 `None` 与
/// 0.66.0 之前的行为逐字一致。
async fn resolve_one(
    state: &Arc<AppState>,
    id: &str,
    decision: Decision,
    scope: Scope,
    note: Option<&str>,
) -> Result<Resolved, UnifiedError> {
    if is_page_action_id(id) {
        // 页面动作只有 once：这里先拒，绝不降级执行、也绝不碰令牌。
        // 放在 `resolve_page_action` 之前是这段逻辑的全部要点——后者「先摘掉再校验」。
        if scope == Scope::Always {
            return Err(reject_page_action_always(id));
        }
        let page_decision = match decision {
            Decision::Allow => PageDecision::Allow,
            Decision::Deny => PageDecision::Deny { cancel_note: note },
        };
        return match resolve_page_action(state, id, page_decision, None).await {
            Ok(PageResolved::Allowed(_)) | Ok(PageResolved::Denied) => Ok(Resolved {
                id: id.to_string(),
                source: "page",
                decision: decision.slug(),
            }),
            // 「没发过」与「已经裁决过」在统一端点上是同一件事：这条待确认不在了。
            Err(PageResolveError::NotFound) | Err(PageResolveError::Resolved) => {
                Err(UnifiedError::Unknown(format!(
                    "待确认 {id} 不存在或已处理（一次性令牌可能已经用掉了）"
                )))
            }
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
