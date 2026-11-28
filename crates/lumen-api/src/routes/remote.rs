//! 里程碑 F3：远程工具代理的入站端点与本机暴露清单。

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use lumen_core::models::devices::{DeviceRole, DEFAULT_REMOTE_TOOLS};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 需要令牌的本机端点。
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/remote/tools", get(list_exposed))
        .route("/devices/{id}/remote-tools", put(set_exposed))
}

/// 免令牌：对端带 HMAC 票据来调用（票据本身就是凭据）。
pub fn public_router() -> Router<Arc<AppState>> {
    Router::new().route("/remote/tools/{tool}/call", post(call))
}

async fn list_exposed(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let tools = state.agent.registry.specs();
    let names: Vec<String> = tools.iter().map(|spec| spec.name.clone()).collect();
    Ok(Json(json!({
        "defaults": DEFAULT_REMOTE_TOOLS,
        "available": names,
        "note": "对端能调用的工具在每台设备的 remoteTools 里指定，默认只有只读五项",
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetExposedBody {
    tools: Vec<String>,
}

async fn set_exposed(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<SetExposedBody>,
) -> ApiResult<Json<Value>> {
    let device = state.store.get_device(&id).await?;
    if device.role == DeviceRole::SelfDevice {
        return Err(ApiError::bad_request("本机不需要远程工具清单"));
    }
    let known = state.agent.registry.names();
    let mut tools = Vec::new();
    for name in body.tools {
        let name = name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        if !known.iter().any(|item| item == &name) {
            return Err(ApiError::bad_request(format!("没有这个工具：{name}")));
        }
        tools.push(name);
    }
    tools.sort();
    tools.dedup();
    let mut meta = device.meta.clone();
    if meta.get("remoteTools").is_none() {
        meta["remoteTools"] = json!(DEFAULT_REMOTE_TOOLS);
    }
    meta["remoteTools"] = json!(tools);
    let updated = state
        .store
        .update_device(&id, None, None, None, Some(&meta), None)
        .await?;
    Ok(Json(json!({ "device": updated, "remoteTools": tools })))
}

/// 入站调用：校验 HMAC → 看 allowlist → 交给注册表执行。
async fn call(
    State(state): State<Arc<AppState>>,
    Path(tool): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let device_id = header(&headers, "x-lumen-device")?;
    let stamp: i64 = header(&headers, "x-lumen-timestamp")?
        .parse()
        .map_err(|_| ApiError::unauthorized("x-lumen-timestamp 不是整数"))?;
    let signature = header(&headers, "x-lumen-signature")?;

    let inbound =
        lumen_agent::remote::authorize(&state.store, &device_id, &tool, stamp, &body, &signature)
            .await?;

    // 只接受工具参数，不接受调用方指定会话（避免跨会话读取）。
    let payload: Value = serde_json::from_slice(&body)
        .map_err(|err| ApiError::bad_request(format!("请求体不是 JSON：{err}")))?;
    let arguments = payload
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let ctx =
        lumen_tools::ToolContext::new(state.store.clone(), state.config.clone(), String::new());
    let started = std::time::Instant::now();
    let output = state.agent.registry.call(&ctx, &tool, arguments).await?;
    let elapsed = started.elapsed().as_millis() as i64;

    state
        .store
        .log_device_event(
            &inbound.device_id,
            "in",
            lumen_core::models::devices::actions::TOOL_CALL,
            &inbound.tool,
            if output.is_error { "error" } else { "ok" },
            &truncate(&output.content, 300),
            elapsed,
        )
        .await?;

    Ok(Json(json!({
        "content": output.content,
        "display": output.display,
        "isError": output.is_error,
    })))
}

fn header(headers: &HeaderMap, name: &str) -> ApiResult<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::unauthorized(format!("缺少请求头 {name}")))
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}
