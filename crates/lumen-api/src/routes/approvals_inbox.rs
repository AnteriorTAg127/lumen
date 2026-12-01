//! 待确认收件箱：把工具审批与插件页面动作合成一张「正在等我决定」的清单。
//!
//! 两个来源各自保留原有的决策端点（工具审批 `POST /api/approvals/{id}`、页面动作
//! 的 confirm / cancel），这里只做只读汇总：不清过期项、不改任何待办状态，
//! 每项都带 `resolve.confirm` / `resolve.deny`，宿主界面照着发请求即可。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use lumen_core::models::ApprovalRequest;
use serde_json::{json, Map, Value};

use crate::routes::plugins::page_actions_snapshot;
use crate::state::AppState;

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

/// `GET /api/approvals/inbox`：两个来源的待确认项按 `createdAt` 升序合并。
async fn inbox(State(state): State<Arc<AppState>>) -> Json<Value> {
    let mut rows: Vec<(DateTime<Utc>, Value)> = Vec::new();
    let mut tool_count = 0usize;
    let mut page_count = 0usize;

    for pending in state.agent.approvals.pending() {
        tool_count += 1;
        let request = pending.request;
        let created_at = parse_stamp(&request.created_at);
        let session_title = session_title(&state, &request.session_id).await;
        rows.push((created_at, tool_item(request, session_title)));
    }

    for row in page_actions_snapshot() {
        page_count += 1;
        let created_at = row["createdAt"]
            .as_str()
            .map(parse_stamp)
            .unwrap_or_else(Utc::now);
        let session_id = row["sessionId"].as_str().map(str::to_string);
        let session_title = match session_id.as_deref() {
            Some(id) => session_title(&state, id).await,
            None => None,
        };
        rows.push((created_at, page_item(&row, session_title)));
    }

    rows.sort_by_key(|row| row.0);
    Json(json!({
        "items": rows.into_iter().map(|(_, item)| item).collect::<Vec<_>>(),
        "counts": { "tool": tool_count, "page": page_count },
    }))
}

/// 工具审批：`id` 就是 `ApprovalRequest.id`，允许/拒绝是同一端点、不同 `decision`。
fn tool_item(request: ApprovalRequest, session_title: Option<String>) -> Value {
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
    let endpoint = format!("POST /api/approvals/{id}");
    json!({
        "source": "tool",
        "id": id,
        "title": title,
        "subject": request.tool,
        "sessionId": request.session_id,
        "sessionTitle": session_title,
        "createdAt": request.created_at,
        "expiresAt": Value::Null,
        "remainingMs": Value::Null,
        "detail": summarize(&request.arguments),
        "resolve": { "confirm": endpoint.clone(), "deny": endpoint },
    })
}

/// 页面动作：`id` 是确认号，`subject` 是 `插件:工具`，确认/撤回分别走各自端点。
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
        "resolve": {
            "confirm": format!("POST /api/plugins/{plugin}/pages/{page}/actions/{tool}/confirm"),
            "deny": format!("POST /api/plugins/page-actions/{id}/cancel"),
        },
    })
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
