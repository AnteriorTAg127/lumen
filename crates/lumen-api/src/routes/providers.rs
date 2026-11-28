//! 提供商与模型。
//!
//! - `GET/POST /providers`、`PATCH/DELETE /providers/{id}`
//! - `POST /providers/{id}/test`：用第一个模型发一条 1 token 的请求测连通性
//! - `POST /providers/{id}/discover-models`：用库里已存的密钥拉远程模型列表
//! - `POST /providers/discover-models`：不落库，用临时 kind/baseUrl/apiKey 拉一次
//! - `GET /models`：把各提供商的 `models` 摊平，前端模型选择器直接用

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use lumen_core::ids::prefixed;
use lumen_core::models::{ContentPart, Message, ModelSpec, Provider, ProviderKind, Role};
use lumen_core::time::now_iso;
use lumen_llm::{stream_chat, ChatRequest, DiscoveredModel, StreamEvent};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/providers", get(list_providers).post(create_provider))
        .route(
            "/providers/{id}",
            patch(update_provider).delete(delete_provider),
        )
        .route("/providers/{id}/test", post(test_provider))
        .route("/providers/{id}/discover-models", post(discover_saved))
        .route("/providers/discover-models", post(discover_adhoc))
        .route("/models", get(list_models))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub models: Option<Vec<ModelSpec>>,
}

fn normalize_models(models: Vec<ModelSpec>) -> Vec<ModelSpec> {
    models
        .into_iter()
        .filter(|m| !m.id.trim().is_empty())
        .map(|mut m| {
            if m.display_name.trim().is_empty() {
                m.display_name = m.id.clone();
            }
            m
        })
        .collect()
}

async fn list_providers(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<Provider>>> {
    let providers = state.store.list_providers().await.api()?;
    Ok(Json(providers.into_iter().map(masked_provider).collect()))
}

/// 回给客户端的提供商信息里密钥只留尾 4 位。
///
/// 前端更新时省略 `apiKey`（或传空串）即可保留原密钥；这也避免密钥出现在
/// 网络响应、浏览器 devtools 或截图里。
fn masked_provider(mut provider: Provider) -> Provider {
    provider.api_key = provider.api_key.map(|key| {
        let chars: Vec<char> = key.chars().collect();
        if chars.len() <= 8 {
            "••••".to_string()
        } else {
            let tail: String = chars[chars.len() - 4..].iter().collect();
            format!("••••••••{tail}")
        }
    });
    provider
}

async fn create_provider(
    State(state): State<Arc<AppState>>,
    Json(input): Json<ProviderInput>,
) -> ApiResult<Json<Provider>> {
    let kind = ProviderKind::parse(input.kind.as_deref().unwrap_or("open_ai"));
    let name = input
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("{} 提供商", kind.label()));
    let base_url = input
        .base_url
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| lumen_llm::default_base_url(kind).to_string());
    let models = normalize_models(input.models.unwrap_or_default());
    if models.is_empty() {
        return Err(ApiError::bad_request(
            "models 不能为空：至少给出一个模型（id / displayName / contextWindow ...）",
        ));
    }
    let now = now_iso();
    let provider = Provider {
        id: input.id.unwrap_or_else(|| prefixed("prov")),
        name,
        kind,
        base_url,
        api_key: input.api_key.filter(|k| !k.trim().is_empty()),
        headers: input.headers.unwrap_or_default(),
        enabled: input.enabled.unwrap_or(true),
        models,
        created_at: now.clone(),
        updated_at: now,
    };
    let saved = state.store.upsert_provider(provider).await.api()?;
    Ok(Json(saved))
}

async fn update_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<ProviderInput>,
) -> ApiResult<Json<Provider>> {
    let mut provider = state.store.get_provider(&id).await.api()?;
    if let Some(name) = input
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
    {
        provider.name = name;
    }
    if let Some(kind) = input.kind.as_deref().filter(|k| !k.trim().is_empty()) {
        provider.kind = ProviderKind::parse(kind);
    }
    if let Some(base_url) = input
        .base_url
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
    {
        provider.base_url = base_url;
    }
    // apiKey: 传空串表示“保持不变”（数据库层 COALESCE），显式 null 也保持；
    // 想清空目前只能删库重建，文档里写清楚。
    if let Some(api_key) = input.api_key.filter(|k| !k.trim().is_empty()) {
        provider.api_key = Some(api_key);
    }
    if let Some(headers) = input.headers {
        provider.headers = headers;
    }
    if let Some(enabled) = input.enabled {
        provider.enabled = enabled;
    }
    if let Some(models) = input.models {
        let models = normalize_models(models);
        if models.is_empty() {
            return Err(ApiError::bad_request("models 不能为空"));
        }
        provider.models = models;
    }
    provider.updated_at = now_iso();
    let saved = state.store.upsert_provider(provider).await.api()?;
    Ok(Json(saved))
}

async fn delete_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.delete_provider(&id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

async fn test_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let provider = state.store.get_provider(&id).await.api()?;
    let model = match provider.default_model() {
        Some(model) => model.clone(),
        None => {
            return Err(ApiError::bad_request(
                "该提供商还没有配置模型，无法测试：先 PUT/PATCH 一个 models 条目",
            ))
        }
    };

    let mut probe = Message::new("provider-test", 1, Role::User);
    probe.parts = vec![ContentPart::text("ping")];

    let request = ChatRequest {
        provider: provider.clone(),
        model: model.clone(),
        system: "You are a connectivity probe. Reply with OK.".to_string(),
        messages: vec![probe],
        tools: vec![],
        temperature: 0.0,
        top_p: 1.0,
        max_tokens: 1,
        enable_cache: false,
    };

    let started = Instant::now();
    let mut stream = stream_chat(request);
    let mut reply = String::new();
    let mut error: Option<String> = None;

    let pump = async {
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::Text(text)) => reply.push_str(&text),
                Ok(StreamEvent::Finish { .. }) => break,
                Ok(_) => {}
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }
    };

    if tokio::time::timeout(Duration::from_secs(45), pump)
        .await
        .is_err()
    {
        error = Some("请求超时（45 秒）".to_string());
    }

    let latency_ms = started.elapsed().as_millis() as u64;
    let (ok, message) = match error {
        None => {
            let reply = reply.trim();
            let message = if reply.is_empty() {
                "连接成功".to_string()
            } else {
                format!("连接成功：{}", truncate(reply, 120))
            };
            (true, message)
        }
        Some(err) => (false, format!("连接失败：{err}")),
    };

    Ok(Json(json!({
        "ok": ok,
        "latencyMs": latency_ms,
        "message": message
    })))
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// 拉取模型列表时的临时覆盖项；两个字段都可省略。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverInput {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

/// 设置页回填的是脱敏串，不能当成真密钥发上游。
fn usable_key(value: Option<&str>) -> Option<String> {
    let key = value.map(str::trim).filter(|key| !key.is_empty())?;
    if key.starts_with('•') {
        return None;
    }
    Some(key.to_string())
}

fn usable_base(value: Option<&str>) -> Option<String> {
    value
        .map(|base| base.trim().trim_end_matches('/').to_string())
        .filter(|base| !base.is_empty())
}

/// 上游失败统一包成「拉取模型列表失败：…」，状态码沿用 502，前端直接展示。
fn discover_failure(err: lumen_core::Error) -> ApiError {
    ApiError::new(lumen_core::Error::provider(format!(
        "拉取模型列表失败：{}",
        ApiError::new(err).message()
    )))
}

fn discover_payload(provider_id: Option<String>, models: Vec<DiscoveredModel>) -> Json<Value> {
    Json(json!({
        "providerId": provider_id,
        "count": models.len(),
        "models": models,
    }))
}

/// 用库里已保存的 `apiKey`/`baseUrl`/`kind` 拉列表；body 可覆盖密钥与基址，
/// 这样「还没保存」的表单也能先看到模型清单。
async fn discover_saved(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<DiscoverInput>>,
) -> ApiResult<Json<Value>> {
    let mut provider = state.store.get_provider(&id).await.api()?;
    let input = body.map(|Json(value)| value).unwrap_or_default();
    if let Some(base_url) = usable_base(input.base_url.as_deref()) {
        provider.base_url = base_url;
    }
    if let Some(api_key) = usable_key(input.api_key.as_deref()) {
        provider.api_key = Some(api_key);
    }
    if let Some(kind) = input.kind.as_deref().filter(|kind| !kind.trim().is_empty()) {
        provider.kind = ProviderKind::parse(kind);
    }
    let provider_id = provider.id.clone();
    let models = lumen_llm::discover_models(&provider)
        .await
        .map_err(discover_failure)?;
    Ok(discover_payload(Some(provider_id), models))
}

/// 不落库：新建提供商时先用 `{kind, baseUrl?, apiKey, name?}` 看一眼可用模型。
async fn discover_adhoc(body: Option<Json<DiscoverInput>>) -> ApiResult<Json<Value>> {
    let input = body.map(|Json(value)| value).unwrap_or_default();
    let kind = ProviderKind::parse(input.kind.as_deref().unwrap_or("open_ai"));
    let name = input
        .name
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("{} 提供商", kind.label()));
    let now = now_iso();
    let provider = Provider {
        id: "adhoc".to_string(),
        name,
        kind,
        base_url: usable_base(input.base_url.as_deref())
            .unwrap_or_else(|| lumen_llm::default_base_url(kind).to_string()),
        api_key: usable_key(input.api_key.as_deref()),
        headers: BTreeMap::new(),
        enabled: true,
        models: Vec::new(),
        created_at: now.clone(),
        updated_at: now,
    };
    let models = lumen_llm::discover_models(&provider)
        .await
        .map_err(discover_failure)?;
    Ok(discover_payload(None, models))
}

async fn list_models(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let providers = state.store.list_providers().await.api()?;
    let mut models = Vec::new();
    for provider in providers {
        for spec in &provider.models {
            models.push(json!({
                "providerId": provider.id,
                "providerName": provider.name,
                "kind": provider.kind,
                "enabled": provider.enabled,
                "spec": spec
            }));
        }
    }
    Ok(Json(Value::Array(models)))
}
