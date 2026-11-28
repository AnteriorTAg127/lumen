//! 远程模型列表拉取。
//!
//! 用提供商已保存的 `apiKey` / `baseUrl` / `kind` 去上游读一次 `/models`，
//! 归一成 [`DiscoveredModel`]，供设置页「拉取模型列表」勾选添加。
//!
//! 与流式适配器的差异：这里只发一次普通 GET，不走 SSE，也不写熔断状态；
//! 失败沿用 [`crate::util::ensure_ok`] 的分类与中文文案。

use std::collections::HashSet;
use std::time::Duration;

use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::{
    apply_headers, classify_reqwest_error, default_base_url, ensure_ok, http_client, trim_base,
};

/// 模型列表拉取的硬性截止时间。
const TIMEOUT: Duration = Duration::from_secs(15);
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Anthropic 列表接口的最大分页。
const ANTHROPIC_LIMIT: usize = 1000;

/// 上游可见的一个模型。
///
/// 字段全部可空：不同家能提供的能力元数据不一致，缺省由前端补默认值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredModel {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub context_window: Option<i64>,
    #[serde(default)]
    pub max_output: Option<i64>,
    #[serde(default)]
    pub owned_by: Option<String>,
    /// 按 id 猜出来的模态，前端添加时作为默认值。
    #[serde(default)]
    pub modality: lumen_core::models::ModelModality,
}

impl DiscoveredModel {
    pub fn new(
        id: impl Into<String>,
        display_name: impl Into<String>,
        context_window: Option<i64>,
        max_output: Option<i64>,
        owned_by: Option<&str>,
    ) -> Self {
        let id = id.into();
        Self {
            modality: lumen_core::models::ModelModality::guess(&id),
            id,
            display_name: display_name.into(),
            context_window,
            max_output,
            owned_by: owned_by.map(str::to_string),
        }
    }
}

/// 按提供商类型去远程拉模型列表。
pub async fn discover_models(provider: &Provider) -> Result<Vec<DiscoveredModel>> {
    match provider.kind {
        ProviderKind::Mock => Ok(vec![DiscoveredModel::new(
            "lumen-mock",
            "Lumen Mock 1.0",
            Some(32_768),
            Some(4096),
            Some("lumen"),
        )]),
        ProviderKind::OpenAi => discover_openai(provider).await,
        ProviderKind::Anthropic => discover_anthropic(provider).await,
        ProviderKind::Gemini => discover_gemini(provider).await,
        // Jev 只提供决策协议，没有可对话的模型清单；能力模型由用户手填。
        ProviderKind::Jev => Ok(Vec::new()),
        // MiniMax 的模型清单不在 OpenAI 兼容面上，这里按原生目录拉。
        ProviderKind::MiniMax => discover_minimax(provider).await,
    }
}

/// MiniMax 原生模型目录：`GET {root}/v1/models` 之外还有固定几张能力模型，
/// 这里只列官方文档给出的文本/图像/语音/音乐/视频模型，方便用户直接勾选。
async fn discover_minimax(provider: &Provider) -> Result<Vec<DiscoveredModel>> {
    const CHAT: &[(&str, &str)] = &[
        ("MiniMax-M3.1-Flash", "MiniMax M3.1 Flash"),
        ("MiniMax-M3", "MiniMax M3"),
        ("MiniMax-M2.7", "MiniMax M2.7"),
    ];
    const MEDIA: &[(&str, &str)] = &[
        ("MiniMax-H3-Image", "MiniMax H3 Image"),
        ("MiniMax-H3-Image-Highspeed", "MiniMax H3 Image Highspeed"),
        ("MiniMax-H3", "MiniMax H3 Video"),
        ("MiniMax-H3-Highspeed", "MiniMax H3 Highspeed"),
        ("MiniMax-H3-Lite", "MiniMax H3 Lite"),
        ("MiniMax-H3-Max", "MiniMax H3 Max"),
        ("MiniMax-H3-Max-Turbo", "MiniMax H3 Max Turbo"),
        ("MiniMax-H3-MG", "MiniMax H3 MG"),
        ("MiniMax-H3-NC", "MiniMax H3 NC"),
        ("speech-2.8-hd", "MiniMax Speech 2.8 HD"),
        ("speech-2.8-turbo", "MiniMax Speech 2.8 Turbo"),
        ("music-3.0", "MiniMax Music 3.0"),
        ("music-2.6", "MiniMax Music 2.6"),
        ("music-cover", "MiniMax Music Cover"),
    ];

    // 先试 OpenAI 兼容的 /models：能拉到就用上游真实清单，拉不到再退回固定表。
    let mut out = Vec::new();
    if let Ok(remote) = discover_openai(provider).await {
        out.extend(remote);
    }
    for (id, name) in CHAT.iter().chain(MEDIA.iter()) {
        if out.iter().any(|m: &DiscoveredModel| m.id == *id) {
            continue;
        }
        out.push(DiscoveredModel::new(
            *id,
            *name,
            None,
            None,
            Some("minimax"),
        ));
    }
    Ok(out)
}

/// 已配置的密钥；空串与纯空白都视为未配置。
fn api_key(provider: &Provider) -> Option<&str> {
    provider
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

fn base_of(provider: &Provider) -> String {
    if provider.base_url.trim().is_empty() {
        default_base_url(provider.kind).to_string()
    } else {
        trim_base(&provider.base_url)
    }
}

/// OpenAI 兼容：已含 `/v1` 就直接接 `/models`，否则补 `/v1`。
fn openai_url(base: &str) -> String {
    if base.ends_with("/models") {
        base.to_string()
    } else if base.ends_with("/v1") || base.contains("/v1/") {
        format!("{base}/models")
    } else {
        format!("{base}/v1/models")
    }
}

/// Anthropic：`{base}/v1/models?limit=1000`。
fn anthropic_url(base: &str) -> String {
    let base = base.trim_end_matches("/models");
    if base.ends_with("/v1") || base.contains("/v1/") {
        format!("{base}/models?limit={ANTHROPIC_LIMIT}")
    } else {
        format!("{base}/v1/models?limit={ANTHROPIC_LIMIT}")
    }
}

/// Gemini：去掉可能重复的 `/v1beta`、`/v1` 后接 `/v1beta/models`。
fn gemini_url(base: &str) -> String {
    let base = base.trim_end_matches("/models");
    let base = base
        .trim_end_matches("/v1beta")
        .trim_end_matches("/v1")
        .to_string();
    format!("{base}/v1beta/models")
}

enum Auth<'a> {
    Bearer(&'a str),
    Anthropic(&'a str),
    Google(&'a str),
    None,
}

async fn fetch_json(provider: &Provider, url: &str, auth: Auth<'_>) -> Result<Value> {
    let mut rb = http_client().get(url).header("accept", "application/json");
    rb = match auth {
        Auth::Bearer(key) => rb.bearer_auth(key),
        Auth::Anthropic(key) => rb
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("x-api-key", key),
        Auth::Google(key) => rb.header("x-goog-api-key", key),
        Auth::None => rb,
    };
    rb = apply_headers(rb, provider);

    let mut resp = tokio::time::timeout(TIMEOUT, rb.send())
        .await
        .map_err(|_| timeout_error())?
        .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.id, "")))?;
    ensure_ok(&mut resp, &provider.id, "").await?;
    let body = tokio::time::timeout(TIMEOUT, resp.text())
        .await
        .map_err(|_| timeout_error())?
        .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.id, "")))?;
    serde_json::from_str(&body)
        .map_err(|err| Error::provider(format!("模型列表响应不是合法 JSON：{err}")))
}

fn timeout_error() -> Error {
    Error::provider(format!("拉取模型列表超时（{} 秒）", TIMEOUT.as_secs()))
}

async fn discover_openai(provider: &Provider) -> Result<Vec<DiscoveredModel>> {
    let url = openai_url(&base_of(provider));
    let auth = api_key(provider).map_or(Auth::None, Auth::Bearer);
    let value = fetch_json(provider, &url, auth).await?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::provider("模型列表响应缺少 data 数组"))?;

    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for item in data {
        let Some(id) = non_empty(item.get("id").and_then(Value::as_str)) else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let owned_by = non_empty(item.get("owned_by").and_then(Value::as_str));
        models.push(DiscoveredModel::new(
            id,
            display_of(item, id),
            first_i64(
                item,
                &["context_window", "context_length", "max_input_tokens"],
            ),
            first_i64(item, &["max_output_tokens", "max_completion_tokens"]),
            owned_by,
        ));
    }
    Ok(models)
}

async fn discover_anthropic(provider: &Provider) -> Result<Vec<DiscoveredModel>> {
    let url = anthropic_url(&base_of(provider));
    let auth = api_key(provider).map_or(Auth::None, Auth::Anthropic);
    let value = fetch_json(provider, &url, auth).await?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::provider("模型列表响应缺少 data 数组"))?;

    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for item in data {
        let Some(id) = non_empty(item.get("id").and_then(Value::as_str)) else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        models.push(DiscoveredModel::new(
            id,
            display_of(item, id),
            first_i64(item, &["context_window", "max_input_tokens"]),
            first_i64(item, &["max_tokens", "max_output_tokens"]),
            non_empty(item.get("owned_by").and_then(Value::as_str)),
        ));
    }
    Ok(models)
}

async fn discover_gemini(provider: &Provider) -> Result<Vec<DiscoveredModel>> {
    let url = gemini_url(&base_of(provider));
    let auth = api_key(provider).map_or(Auth::None, Auth::Google);
    let value = fetch_json(provider, &url, auth).await?;
    let data = value
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::provider("模型列表响应缺少 models 数组"))?;

    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for item in data {
        // `name` 形如 `models/gemini-2.5-pro`，去掉前缀才是模型 key。
        let Some(name) = non_empty(item.get("name").and_then(Value::as_str)) else {
            continue;
        };
        if !supports_generate_content(item) {
            continue;
        }
        let id = name.strip_prefix("models/").unwrap_or(name);
        if !seen.insert(id.to_string()) {
            continue;
        }
        models.push(DiscoveredModel::new(
            id,
            display_of(item, id),
            first_i64(item, &["inputTokenLimit"]),
            first_i64(item, &["outputTokenLimit"]),
            Some("google"),
        ));
    }
    Ok(models)
}

/// Gemini 会把 embedding / aqa 等模型一起返回；只要能 `generateContent` 的对话模型。
fn supports_generate_content(item: &Value) -> bool {
    let Some(methods) = item
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
    else {
        return true;
    };
    methods
        .iter()
        .filter_map(Value::as_str)
        .any(|method| method == "generateContent")
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn display_of(item: &Value, id: &str) -> String {
    ["display_name", "displayName", "name"]
        .iter()
        .filter_map(|key| item.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or(id)
        .to_string()
}

fn first_i64(item: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| item.get(*key).and_then(Value::as_i64))
        .filter(|value| *value > 0)
}
