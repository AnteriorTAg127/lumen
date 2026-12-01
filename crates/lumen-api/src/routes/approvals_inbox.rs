//! 待确认收件箱：把工具审批与插件页面动作合成一张「正在等我决定」的清单。
//!
//! 0.53.0 起两个来源共用一条裁决端点 `POST /api/approvals/resolve`：每项的
//! `resolve.allow` / `resolve.deny` 直接给出 method + path + body，宿主界面照抄即可，
//! 不用再记「工具审批走 `/api/approvals/{id}`、页面动作走 confirm / cancel」。
//!
//! 这里只做只读汇总：不删任何待办状态。已经过期的不再出现在 `items` 里（`counts` 同步不数），
//! 因为对过期项发 resolve 只会拿到 410，摆出来是噪音。

use std::sync::Arc;

use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use lumen_agent::approvals::PendingApproval;

use crate::routes::plugins::page_actions_snapshot;
use crate::state::AppState;

/// 两个来源共用的裁决端点（相对 API 根）。
const RESOLVE_PATH: &str = "/api/approvals/resolve";

/// 收件箱的对外地址（含 `/api` 前缀，给 `GET /api/approvals` 的 `replacement` 用）。
pub(crate) const INBOX_PATH: &str = "/api/approvals/inbox";

pub fn router() -> Router<Arc<AppState>> {
    // 静态段优先于 `approvals::router()` 里的 `/approvals/{id}`，两者可以共存。
    Router::new().route("/approvals/inbox", get(inbox))
}

/// 脱敏后替换成的占位符（与配置历史里遮密钥用的是同一组点）。
const REDACTED: &str = "••••";

/// 键名命中这些词（子串、大小写不敏感）就整值遮掉。
const SECRET_KEYS: [&str; 8] = [
    "key",
    "token",
    "secret",
    "password",
    "credential",
    "authorization",
    "cookie",
    "signature",
];

/// 值本身像密钥前缀的，不管键名是什么都遮掉。
const SECRET_PREFIXES: [&str; 2] = ["sk-", "ghp_"];

/// `detail` 最多保留的字符数（按字符算，不按字节）。
const DETAIL_LIMIT: usize = 200;

/// `?source=tool|page` 过滤：宿主只想看某一类时不必自己在客户端筛。
///
/// `?include=request`（0.55.0）：工具项多带一份原始 `ApprovalRequest`。默认不带——
/// 默认的 `detail` 是脱敏摘要，只有明确要「完整请求」的调用方（聊天页的审批弹窗
/// 要 `preview` 与 `arguments` 才能续上兜底轮询）才拿得到原文。
#[derive(Debug, Default, serde::Deserialize)]
struct InboxQuery {
    source: Option<String>,
    include: Option<String>,
}

/// `GET /api/approvals/inbox`：两个来源的待确认项按 `createdAt` 升序合并。
async fn inbox(State(state): State<Arc<AppState>>, Query(query): Query<InboxQuery>) -> Response {
    let want = match query.source.as_deref() {
        None | Some("") | Some("all") => None,
        Some("tool") => Some("tool"),
        Some("page") => Some("page"),
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("未知的 source：{other}（可选 tool / page，或省略表示全部）"),
                    "code": "bad_request",
                })),
            )
                .into_response();
        }
    };
    let with_request = match query.include.as_deref() {
        None | Some("") => false,
        Some("request") => true,
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("未知的 include：{other}（可选 request，或省略表示只要脱敏摘要）"),
                    "code": "bad_request",
                })),
            )
                .into_response();
        }
    };
    Json(envelope(&state, want, with_request).await).into_response()
}

/// 收件箱信封本体：`GET /api/approvals/inbox` 与 0.55.0 起收口进来的
/// `GET /api/approvals`（固定 `want = Some("tool")`）共用同一条装配路径，
/// 保证两边的 `items` / `counts` / `source` 逐字段一致。
pub(crate) async fn envelope(
    state: &Arc<AppState>,
    want: Option<&str>,
    with_request: bool,
) -> Value {
    let mut rows: Vec<(DateTime<Utc>, Value)> = Vec::new();
    let mut tool_count = 0usize;
    let mut page_count = 0usize;

    let want_tool = want != Some("page");
    let want_page = want != Some("tool");

    for pending in state.agent.approvals.pending() {
        if !want_tool {
            break;
        }
        // `pending()` 已经不返回过期项；这里再挡一次，避免 TTL 竞态漏出一条死项。
        if is_expired(pending.expires_at.as_deref()) {
            continue;
        }
        tool_count += 1;
        let session_title = session_title(state, &pending.request.session_id).await;
        let created_at = parse_stamp(&pending.request.created_at);
        rows.push((created_at, tool_item(pending, session_title, with_request)));
    }

    for row in page_actions_snapshot().into_iter().filter(|_| want_page) {
        // 快照保留过期项给账本看；收件箱只列还能裁决的，`remainingMs == 0` 就是过期。
        if row["remainingMs"].as_u64() == Some(0) {
            continue;
        }
        page_count += 1;
        let created_at = row["createdAt"]
            .as_str()
            .map(parse_stamp)
            .unwrap_or_else(Utc::now);
        let session_id = row["sessionId"].as_str().map(str::to_string);
        let session_title = match session_id.as_deref() {
            Some(id) => session_title(state, id).await,
            None => None,
        };
        rows.push((created_at, page_item(&row, session_title)));
    }

    rows.sort_by_key(|row| row.0);
    json!({
        "items": rows.into_iter().map(|(_, item)| item).collect::<Vec<_>>(),
        // 计数跟着过滤走：看 `source=tool` 时 `page` 就是 0，别让人以为还有别的待办。
        "counts": { "tool": tool_count, "page": page_count },
        "source": want.unwrap_or("all"),
    })
}

/// 工具审批：`id` 就是 `ApprovalRequest.id`，裁决走统一 resolve 端点。
///
/// `with_request` 为真时多带一份原始 `ApprovalRequest`（`?include=request`）：
/// 聊天页的审批弹窗要在轮询里拿到 `preview` 与 `arguments`。默认不带，`detail`
/// 仍是脱敏摘要——别把密钥原文顺手放进收件箱。
fn tool_item(pending: PendingApproval, session_title: Option<String>, with_request: bool) -> Value {
    let request = pending.request;
    let raw = with_request.then(|| serde_json::to_value(&request).unwrap_or(Value::Null));
    let mut title = request.tool.clone();
    if let Some(reason) = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        title.push_str(" · ");
        title.push_str(reason);
    }
    let id = request.id;
    let (expires_at, remaining_ms) = expiry_fields(pending.expires_at.as_deref());
    let mut item = json!({
        "source": "tool",
        "id": id,
        "title": title,
        "subject": request.tool,
        "sessionId": request.session_id,
        "sessionTitle": session_title,
        "createdAt": request.created_at,
        "expiresAt": expires_at,
        "remainingMs": remaining_ms,
        "detail": summarize(&request.arguments),
        "resolve": resolve_actions(&id),
    });
    if let Some(raw) = raw {
        item["request"] = raw;
    }
    item
}

/// 页面动作：`id` 是确认号，`subject` 是 `插件:工具`，同样走统一 resolve 端点。
fn page_item(row: &Value, session_title: Option<String>) -> Value {
    let id = row["id"].as_str().unwrap_or_default();
    let plugin = row["plugin"].as_str().unwrap_or_default();
    let page = row["page"].as_str().unwrap_or_default();
    let tool = row["tool"].as_str().unwrap_or_default();
    json!({
        "source": "page",
        "id": id,
        "title": format!("插件页面动作：{page}"),
        "subject": format!("{plugin}:{tool}"),
        "sessionId": row["sessionId"],
        "sessionTitle": session_title,
        "createdAt": row["createdAt"],
        "expiresAt": row["expiresAt"],
        "remainingMs": row["remainingMs"],
        "detail": summarize(&row["args"]),
        "resolve": resolve_actions(id),
    })
}

/// 统一裁决的两个动作：宿主界面照抄 `method` / `path` / `body` 就能发。
fn resolve_actions(id: &str) -> Value {
    json!({
        "allow": {
            "method": "POST",
            "path": RESOLVE_PATH,
            "body": { "id": id, "decision": "allow" },
        },
        "deny": {
            "method": "POST",
            "path": RESOLVE_PATH,
            "body": { "id": id, "decision": "deny" },
        },
    })
}

/// 把 `expires_at` 换成 `(原样时间戳, 剩余毫秒)`；缺失就都回 `null`，不编造时间。
fn expiry_fields(expires_at: Option<&str>) -> (Value, Value) {
    let Some(raw) = expires_at.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return (Value::Null, Value::Null);
    };
    match DateTime::parse_from_rfc3339(raw) {
        Ok(at) => {
            let remaining = (at.with_timezone(&Utc) - Utc::now()).num_milliseconds();
            // 负数说明刚好越过 TTL：按 0 报，不当成负数倒计时。
            (json!(raw), json!(remaining.max(0)))
        }
        Err(_) => (json!(raw), Value::Null),
    }
}

/// 已经越过 `expires_at` 的审批不再进收件箱。
fn is_expired(expires_at: Option<&str>) -> bool {
    let Some(raw) = expires_at.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return false;
    };
    match DateTime::parse_from_rfc3339(raw) {
        Ok(at) => at.with_timezone(&Utc) <= Utc::now(),
        Err(_) => false,
    }
}

/// 会话标题只用于展示：会话不存在（比如历史审批指向已删除的会话）就回 `None`，不报错。
async fn session_title(state: &AppState, session_id: &str) -> Option<String> {
    if session_id.trim().is_empty() {
        return None;
    }
    match state.store.get_session(session_id).await {
        Ok(session) if !session.title.trim().is_empty() => Some(session.title),
        _ => None,
    }
}

/// RFC3339 → UTC；解析不了就按「现在」排，不让一条坏时间戳把整张表顶掉。
fn parse_stamp(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|at| at.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

/// `detail` 用紧凑 JSON，先脱敏再截断。
fn summarize(value: &Value) -> String {
    let text = serde_json::to_string(&redact(value)).unwrap_or_else(|_| "{}".into());
    truncate(&text, DETAIL_LIMIT)
}

/// 先按 200 个字符切，再补一个省略号；没超长就原样返回。
fn truncate(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// 递归脱敏：命中敏感键名或像密钥前缀的值都换成 `••••`。
fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, item) in map {
                let secret_key = SECRET_KEYS
                    .iter()
                    .any(|needle| key.to_ascii_lowercase().contains(needle));
                out.insert(
                    key.clone(),
                    if secret_key || is_secret_value(item) {
                        Value::String(REDACTED.into())
                    } else {
                        redact(item)
                    },
                );
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        Value::String(_) if is_secret_value(value) => Value::String(REDACTED.into()),
        other => other.clone(),
    }
}

fn is_secret_value(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        SECRET_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix))
    })
}
