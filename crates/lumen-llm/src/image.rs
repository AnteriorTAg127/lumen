//! 图像生成适配器：两种协议，一条结果归一化路径。
//!
//! | 协议 | 端点 | 差异 |
//! | --- | --- | --- |
//! | OpenAI 兼容 | `{base}/images/generations` | 默认要 `b64_json`：外链会过期、还带防盗链 |
//! | MiniMax 原生 | `{root}/v1/images/generations` | `size` 支持 `auto`，另有 `aspect_ratio` |
//!
//! 只做「一次请求拿到图」这一层：不重试、不排队，落盘与命名交给工具层。
//! 结果允许两种形态——内联 base64（主流：图不会过期）与外链 URL（部分聚合站
//! 只回外链，且链接通常几小时就失效），所以两者都归一成 [`GeneratedImage`]。

use std::time::Duration;

use base64::Engine as _;
use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::media::{minimax_guard, protocol, GenProtocol};
use crate::util::{
    apply_headers, classify_reqwest_error, clean_text, default_base_url, ensure_ok, http_client,
    split_data_url, trim_base, vendor_url,
};

/// 生图比对话慢得多：1024×1024 常见要几十秒，高峰期更久，所以给 180 秒。
const IMAGE_TIMEOUT: Duration = Duration::from_secs(180);
/// base64 结果默认按 PNG 存；OpenAI 兼容站点实际都只回 png 或 webp。
const DEFAULT_MIME: &str = "image/png";

/// 一次生图请求。
#[derive(Debug, Clone, Default)]
pub struct ImageRequest {
    pub prompt: String,
    /// 例如 `1024x1024`；留空交给模型决定默认尺寸。
    pub size: Option<String>,
    pub count: u32,
    /// 画面比例，例如 `16:9`（MiniMax 原生支持；OpenAI 兼容分支忽略）。
    pub aspect_ratio: Option<String>,
    /// 输出格式 `jpeg` / `png`；只对声明了该参数的上游生效。
    pub format: Option<String>,
}

/// 一张生成结果：字节与外链至少有一个。
#[derive(Debug, Clone)]
pub struct GeneratedImage {
    /// 内联字节（上游回 `b64_json` 或 data URL 时）。
    pub bytes: Option<Vec<u8>>,
    /// 外链（上游只给 URL 时）。
    pub url: Option<String>,
    pub mime: Option<String>,
}

/// 发起一次生图请求，返回上游给出的全部图片。
pub async fn generate_images(
    provider: &Provider,
    model: &str,
    req: ImageRequest,
) -> Result<Vec<GeneratedImage>> {
    let (url, body) = match protocol(provider) {
        GenProtocol::OpenAi => (endpoint(provider)?, openai_body(model, &req)),
        GenProtocol::MiniMax => (
            vendor_url(provider, "/v1/images/generations", "图像生成")?,
            minimax_body(model, &req),
        ),
        // Suno / Veo / 可灵只做音乐与视频，生图没有对应形状。
        other => {
            return Err(Error::config(format!(
                "生图只有 OpenAI 兼容与 MiniMax 两种形状，当前提供商被判成 {other:?}：请检查 Base URL"
            )));
        }
    };
    let raw = post_images(url, provider, model, &body).await?;
    collect(&raw)
}

/// OpenAI 兼容请求体：显式要 base64。
fn openai_body(model: &str, req: &ImageRequest) -> Value {
    let mut body = json!({
        "model": model,
        "prompt": req.prompt,
        "n": req.count.max(1),
        // 显式要 base64：不写这一项时多数站点默认回外链，而外链会过期、也带防盗链。
        "response_format": "b64_json",
    });
    if let Some(size) = clean_text(req.size.as_deref()) {
        body["size"] = json!(size);
    }
    body
}

/// MiniMax 请求体：`size` 缺省是 `auto`，比例单独走 `aspect_ratio`。
fn minimax_body(model: &str, req: &ImageRequest) -> Value {
    let size = clean_text(req.size.as_deref()).unwrap_or("auto");
    let mut body = json!({
        "model": model,
        "prompt": req.prompt,
        "n": req.count.max(1),
        "size": size,
        // 外链更省上下文：hex/base64 塞进 JSON 会让响应大几十倍。
        "response_format": "url",
    });
    if let Some(ratio) = clean_text(req.aspect_ratio.as_deref()) {
        body["aspect_ratio"] = json!(ratio);
    }
    // `format` 这类上游没有对应参数的字段直接忽略，不拼进去换 400。
    body
}

/// 发送并解析：超时与 HTTP 归类共用，两条协议只在端点与请求体上不同。
async fn post_images(
    url: reqwest::Url,
    provider: &Provider,
    model: &str,
    body: &Value,
) -> Result<Value> {
    let response = tokio::time::timeout(
        IMAGE_TIMEOUT,
        apply_headers(
            http_client()
                .post(url)
                .header("content-type", "application/json")
                .bearer_auth(provider.api_key.as_deref().unwrap_or_default().trim())
                .json(body),
            provider,
        )
        .send(),
    )
    .await
    .map_err(|_| Error::provider("图像生成超时：180 秒内没有等到响应，稍后重试或换小一点的尺寸"))?
    .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;

    let mut response = response;
    ensure_ok(&mut response, &provider.name, model).await?;
    response
        .json()
        .await
        .map_err(|err| Error::provider(format!("图像生成响应不是合法 JSON：{err}")))
}

fn collect(raw: &Value) -> Result<Vec<GeneratedImage>> {
    // 有些站点 200 里塞 error 信封（限流、内容审核），比「没有图片」有用得多。
    if let Some(message) = upstream_error(raw) {
        return Err(Error::provider(format!("图像生成失败：{message}")));
    }
    minimax_guard(raw, "图像")?;

    let images = collect_images(raw)?;
    if images.is_empty() {
        return Err(Error::provider("图像生成响应里没有图片"));
    }
    Ok(images)
}

/// 生图端点：`{base}/images/generations`。base 已经写到 `/images/generations` 时不重复拼。
fn endpoint(provider: &Provider) -> Result<reqwest::Url> {
    if !matches!(provider.kind, ProviderKind::OpenAi | ProviderKind::MiniMax) {
        return Err(Error::config(format!(
            "提供商「{}」是 {}，图像生成只支持 open_ai 兼容或 minimax 类别：到「设置 → 提供商」改一下类别",
            provider.name,
            provider.kind.label()
        )));
    }
    let base = if provider.base_url.trim().is_empty() {
        default_base_url(provider.kind).to_owned()
    } else {
        trim_base(&provider.base_url)
    };
    let invalid = || Error::config("图像生成端点 URL 无效：请在「设置 → 提供商」检查 Base URL");
    let mut url = reqwest::Url::parse(&base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(invalid());
    }
    url.set_fragment(None);
    if !url
        .path()
        .trim_end_matches('/')
        .ends_with("/images/generations")
    {
        let path = format!("{}/images/generations", url.path().trim_end_matches('/'));
        url.set_path(&path);
    }
    Ok(url)
}

/// 兼容三种上游形状：
/// 1. `{"data":[{"b64_json":"..."}]}`（OpenAI 标准）
/// 2. `{"data":[{"url":"https://..."}]}`
/// 3. `{"images":["https://..."], "data":{"images":[...]}}`（部分聚合站）
fn collect_images(raw: &Value) -> Result<Vec<GeneratedImage>> {
    let mut out: Vec<GeneratedImage> = Vec::new();

    if let Some(data) = raw.get("data") {
        match data {
            Value::Array(items) => {
                for item in items {
                    if let Some(image) = image_from(item)? {
                        push_unique(&mut out, image);
                    }
                }
            }
            // 有的站点把单张结果摊平成 `data: {"url": ...}`。
            Value::Object(_) => {
                if let Some(image) = image_from(data)? {
                    push_unique(&mut out, image);
                }
            }
            _ => {}
        }
    }

    // 形状 3：`images` 既可能在顶层，也可能嵌在 `data` 里；元素是 URL 字符串或对象。
    for holder in [Some(raw), raw.get("data")] {
        let Some(images) = holder.and_then(|holder| holder.get("images")) else {
            continue;
        };
        for item in images.as_array().into_iter().flatten() {
            let image = match item {
                Value::String(url) => image_from_url(url)?,
                other => image_from(other)?,
            };
            if let Some(image) = image {
                push_unique(&mut out, image);
            }
        }
    }

    // 单张结果的极简形状：`{"url": "https://..."}`。
    if out.is_empty() {
        if let Some(image) = image_from(raw)? {
            push_unique(&mut out, image);
        }
    }
    Ok(out)
}

fn image_from(value: &Value) -> Result<Option<GeneratedImage>> {
    if let Some(payload) = ["b64_json", "b64", "image_base64"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
    {
        return Ok(Some(GeneratedImage {
            bytes: Some(decode_base64(payload)?),
            url: None,
            mime: Some(DEFAULT_MIME.to_string()),
        }));
    }
    match value.get("url").and_then(Value::as_str) {
        Some(url) => image_from_url(url),
        None => Ok(None),
    }
}

fn image_from_url(url: &str) -> Result<Option<GeneratedImage>> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(None);
    }
    // 有些站点把 b64 塞成 data URL 放在 url 字段里。
    if url.starts_with("data:") {
        let (mime, payload) = split_data_url(url, DEFAULT_MIME);
        return Ok(Some(GeneratedImage {
            bytes: Some(decode_base64(&payload)?),
            url: None,
            mime: Some(mime),
        }));
    }
    Ok(Some(GeneratedImage {
        bytes: None,
        url: Some(url.to_string()),
        mime: None,
    }))
}

/// 同一张图可能同时出现在 `data[0].url` 与 `images[0]`，按 URL 去重避免重复下载。
fn push_unique(out: &mut Vec<GeneratedImage>, image: GeneratedImage) {
    let duplicate = match (&image.url, &image.bytes) {
        (Some(url), _) => out
            .iter()
            .any(|existing| existing.url.as_deref() == Some(url.as_str())),
        (None, Some(bytes)) => out
            .iter()
            .any(|existing| existing.bytes.as_deref() == Some(bytes.as_slice())),
        (None, None) => true,
    };
    if !duplicate {
        out.push(image);
    }
}

fn decode_base64(payload: &str) -> Result<Vec<u8>> {
    // 上游偶尔在 base64 里混换行，也有站点用 URL 安全字母表，两种都试。
    let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&clean)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&clean))
        .map_err(|err| Error::provider(format!("图像 base64 解码失败：{err}")))
}

fn upstream_error(raw: &Value) -> Option<String> {
    let error = raw.get("error")?;
    if error.is_null() {
        return None;
    }
    let text = match error {
        Value::String(text) => text.clone(),
        other => ["message", "msg", "detail"]
            .iter()
            .find_map(|key| other.get(*key).and_then(Value::as_str))
            .unwrap_or_default()
            .to_string(),
    };
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}
