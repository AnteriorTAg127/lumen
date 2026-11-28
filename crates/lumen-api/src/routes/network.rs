//! 出网诊断：当前代理状态 + 一次真实连通性探测。
//!
//! 设置页里改完代理，用户需要一句确定的话「到底通没通」。这里不做「猜测式」
//! 判断，而是拿**当前生效的客户端**真发一个请求，把状态码与耗时原样返回。
//! 顺带把环境变量里的代理也暴露出来，省得用户分不清「我配了」和「环境里有」。

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::ApiResult;
use crate::state::AppState;

/// 默认探测目标：MiniMax 的 OpenAI 兼容模型目录。选它是因为
/// ①国内常常直连不通，正好能验证代理是否生效；②未鉴权时也会回 401/403，
/// 拿到任何 HTTP 状态码就说明链路通了。
const DEFAULT_PROBE_URL: &str = "https://api.minimax.io/v1/models";

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/network", get(status))
        .route("/network/test", post(probe))
}

async fn status(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let settings = state.store.app_settings().await?;
    Ok(Json(json!({
        "proxy": settings.network.proxy.clone().unwrap_or_default(),
        "noProxy": settings.network.no_proxy.clone().unwrap_or_default(),
        "connectTimeoutSecs": settings.network.connect_timeout(),
        "description": lumen_llm::net::current_description(),
        "usesProxy": lumen_llm::net::current_uses_proxy(),
        "envProxy": lumen_llm::net::env_proxy(),
        "defaultProbeUrl": DEFAULT_PROBE_URL,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ProbeInput {
    url: Option<String>,
}

async fn probe(
    State(_state): State<Arc<AppState>>,
    Json(input): Json<ProbeInput>,
) -> ApiResult<Json<Value>> {
    let url = input
        .url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or(DEFAULT_PROBE_URL)
        .to_string();

    let started = Instant::now();
    let outcome = lumen_llm::http_client()
        .get(&url)
        .header("accept", "application/json")
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await;

    let latency_ms = started.elapsed().as_millis() as u64;
    let payload = match outcome {
        Ok(response) => {
            let status = response.status().as_u16();
            json!({
                "ok": true,
                "status": status,
                "latencyMs": latency_ms,
                "url": url,
                "description": lumen_llm::net::current_description(),
                "usesProxy": lumen_llm::net::current_uses_proxy(),
                "detail": if status == 401 || status == 403 {
                    "链路已通（上游返回鉴权失败，属正常：只验证连通性）"
                } else {
                    "链路已通"
                },
            })
        }
        Err(err) => json!({
            "ok": false,
            "status": 0,
            "latencyMs": latency_ms,
            "url": url,
            "description": lumen_llm::net::current_description(),
            "usesProxy": lumen_llm::net::current_uses_proxy(),
            "error": lumen_llm::net::describe_error(&err),
        }),
    };
    Ok(Json(payload))
}
