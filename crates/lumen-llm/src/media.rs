//! 音乐 / 视频生成适配器：通用的「提交任务 → 轮询取结果」。
//!
//! 音乐与视频厂商的接口细节五花八门，但同步形状基本收敛成两条：
//! 提交后直接给结果，或给一个任务 id 再查状态。这里按这个共识实现，
//! 不绑定任何一家；字段别名（`video_url` / `audio_url` 等）只是容错。

use std::time::Duration;

use base64::Engine as _;
use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::util::{
    apply_headers, classify_reqwest_error, default_base_url, ensure_ok, http_client,
    split_data_url, trim_base, truncate,
};

/// 提交阶段：任务入队通常很快，但上游排队时会慢一会儿。
const SUBMIT_TIMEOUT: Duration = Duration::from_secs(120);
/// 单次轮询：查状态应该秒回，留一分钟足够。
const POLL_TIMEOUT: Duration = Duration::from_secs(60);
/// 轮询间隔与上限：3 秒 × 100 次 ≈ 5 分钟，覆盖绝大多数音乐/视频任务。
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_POLLS: usize = 100;

/// 生成哪一类媒体；只影响端点段名与文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Music,
    Video,
}

impl MediaKind {
    fn segment(self) -> &'static str {
        match self {
            MediaKind::Music => "music",
            MediaKind::Video => "videos",
        }
    }

    fn label(self) -> &'static str {
        match self {
            MediaKind::Music => "音乐",
            MediaKind::Video => "视频",
        }
    }

    /// 上游没说是哪种容器时按类别猜默认 MIME。
    pub fn default_mime(self) -> &'static str {
        match self {
            MediaKind::Music => "audio/mpeg",
            MediaKind::Video => "video/mp4",
        }
    }
}

/// 一次媒体生成请求。
#[derive(Debug, Clone)]
pub struct MediaRequest {
    pub prompt: String,
    /// 时长（秒）。上游多数字段名就叫 `duration`。
    pub duration_secs: Option<u32>,
    /// 视频分辨率，例如 `1280x720`。
    pub size: Option<String>,
    /// 音乐歌词；多数模型支持「给词作曲」。
    pub lyrics: Option<String>,
}

/// 生成结果。
#[derive(Debug, Clone)]
pub struct GeneratedMedia {
    pub url: Option<String>,
    pub bytes: Option<Vec<u8>>,
    pub mime: Option<String>,
    /// 上游响应（base64 等大字段已替换成占位），供前端展示任务 id、状态等。
    pub meta: Value,
}

/// 提交一次生成任务；需要轮询时在这里一并等完。
pub async fn generate_media(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    req: MediaRequest,
) -> Result<GeneratedMedia> {
    let submit_url = endpoint(provider, kind)?;

    let mut body = json!({ "model": model, "prompt": req.prompt });
    if let Some(duration) = req.duration_secs {
        body["duration"] = json!(duration);
    }
    if let Some(size) = req.size.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body["size"] = json!(size);
    }
    if let Some(lyrics) = req
        .lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body["lyrics"] = json!(lyrics);
    }

    let raw = post_json(&submit_url, provider, model, &body).await?;
    let outcome = read(&raw)?;
    if let Some(message) = outcome.error {
        return Err(Error::provider(format!(
            "{}生成失败：{message}",
            kind.label()
        )));
    }
    // 路径一：提交就带回结果。
    if let Some(media) = outcome.media {
        return Ok(media);
    }
    // 路径二：拿任务 id 轮询。
    let Some(task_id) = outcome.task_id else {
        return Err(unknown_shape(&raw));
    };
    poll(provider, kind, model, &submit_url, &task_id).await
}

/// 提交端点：`{base}/music/generations`、`{base}/videos/generations`。
fn endpoint(provider: &Provider, kind: MediaKind) -> Result<reqwest::Url> {
    if !matches!(provider.kind, ProviderKind::OpenAi) {
        return Err(Error::config(format!(
            "提供商「{}」是 {}，{}生成只支持 OpenAI 兼容类别：到「设置 → 提供商」新建一个类别为 open_ai 的提供商",
            provider.name,
            provider.kind.label(),
            kind.label()
        )));
    }
    let base = if provider.base_url.trim().is_empty() {
        default_base_url(provider.kind).to_owned()
    } else {
        trim_base(&provider.base_url)
    };
    let suffix = format!("/{}/generations", kind.segment());
    let invalid = || Error::config("媒体生成端点 URL 无效：请在「设置 → 提供商」检查 Base URL");
    let mut url = reqwest::Url::parse(&base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(invalid());
    }
    url.set_fragment(None);
    if !url.path().trim_end_matches('/').ends_with(&suffix) {
        let path = format!("{}{suffix}", url.path().trim_end_matches('/'));
        url.set_path(&path);
    }
    Ok(url)
}

/// 轮询地址：提交端点后面接任务 id。
fn poll_url(submit_url: &reqwest::Url, task_id: &str) -> Result<reqwest::Url> {
    let mut url = submit_url.clone();
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| Error::config("媒体生成端点不是层级路径，无法拼接任务 id"))?;
        segments.push(task_id);
    }
    Ok(url)
}

/// 一次响应的归类结果。
struct Outcome {
    media: Option<GeneratedMedia>,
    task_id: Option<String>,
    /// 失败原因（`failed` / `error` 状态或上游 error 信封）。
    error: Option<String>,
}

fn read(raw: &Value) -> Result<Outcome> {
    let status = status_of(raw);
    let failure = matches!(
        status.as_str(),
        "failed" | "failure" | "error" | "cancelled" | "canceled" | "expired" | "rejected"
    );
    // 失败状态的响应里不应该再有可用结果，先判失败再取图，避免把占位物当成品。
    let error = if failure {
        Some(failure_message(raw))
    } else {
        None
    };
    let media = if failure { None } else { media_of(raw)? };
    Ok(Outcome {
        media,
        task_id: task_id_of(raw),
        error,
    })
}

fn status_of(raw: &Value) -> String {
    ["status", "state", "task_status", "taskStatus"]
        .iter()
        .find_map(|key| raw.get(*key).and_then(Value::as_str))
        .or_else(|| {
            raw.get("data")
                .and_then(|data| data.get("status"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn task_id_of(raw: &Value) -> Option<String> {
    let own = ["id", "task_id", "taskId"]
        .iter()
        .find_map(|key| raw.get(*key).and_then(Value::as_str));
    own.or_else(|| {
        raw.get("data").and_then(|data| {
            ["id", "task_id", "taskId"]
                .iter()
                .find_map(|key| data.get(*key).and_then(Value::as_str))
        })
    })
    .map(str::trim)
    .filter(|id| !id.is_empty())
    .map(str::to_owned)
}

/// 从响应里捞第一个可用结果：先看 `data`，再看 `output` / `result`，最后看顶层。
fn media_of(raw: &Value) -> Result<Option<GeneratedMedia>> {
    let holders = [
        Some(raw),
        raw.get("data"),
        raw.get("output"),
        raw.get("result"),
    ];
    for holder in holders.into_iter().flatten() {
        if let Some(items) = holder.as_array() {
            for item in items {
                if let Some(media) = media_from(item, raw)? {
                    return Ok(Some(media));
                }
            }
            continue;
        }
        if let Some(media) = media_from(holder, raw)? {
            return Ok(Some(media));
        }
    }
    Ok(None)
}

fn media_from(item: &Value, raw: &Value) -> Result<Option<GeneratedMedia>> {
    if let Some(payload) = ["b64_json", "b64", "audio_base64", "video_base64", "base64"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
    {
        return Ok(Some(GeneratedMedia {
            url: None,
            bytes: Some(decode_base64(payload)?),
            mime: None,
            meta: meta_of(raw),
        }));
    }
    let Some(url) = ["url", "video_url", "audio_url", "music_url"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|url| !url.is_empty())
    else {
        return Ok(None);
    };
    if url.starts_with("data:") {
        let (mime, payload) = split_data_url(url, "");
        return Ok(Some(GeneratedMedia {
            url: None,
            bytes: Some(decode_base64(&payload)?),
            mime: (!mime.is_empty()).then_some(mime),
            meta: meta_of(raw),
        }));
    }
    Ok(Some(GeneratedMedia {
        url: Some(url.to_string()),
        bytes: None,
        mime: None,
        meta: meta_of(raw),
    }))
}

fn decode_base64(payload: &str) -> Result<Vec<u8>> {
    let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&clean)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&clean))
        .map_err(|err| Error::provider(format!("媒体 base64 解码失败：{err}")))
}

fn failure_message(raw: &Value) -> String {
    let candidates = [
        raw.get("error"),
        raw.get("message"),
        raw.get("msg"),
        raw.pointer("/data/error"),
        raw.pointer("/data/message"),
    ];
    for candidate in candidates.into_iter().flatten() {
        match candidate {
            Value::String(text) if !text.trim().is_empty() => {
                return truncate(text.trim(), 300);
            }
            Value::Object(_) => {
                if let Some(text) = ["message", "msg", "detail", "reason"]
                    .iter()
                    .find_map(|key| candidate.get(*key).and_then(Value::as_str))
                    .filter(|text| !text.trim().is_empty())
                {
                    return truncate(text.trim(), 300);
                }
            }
            _ => {}
        }
    }
    "上游未说明原因".to_string()
}

fn unknown_shape(raw: &Value) -> Error {
    let text = serde_json::to_string(raw).unwrap_or_default();
    Error::provider(format!("无法识别的生成响应：{}", truncate(&text, 500)))
}

async fn poll(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    submit_url: &reqwest::Url,
    task_id: &str,
) -> Result<GeneratedMedia> {
    let url = poll_url(submit_url, task_id)?;
    let mut last_status = String::new();
    for _ in 0..MAX_POLLS {
        tokio::time::sleep(POLL_INTERVAL).await;
        let raw = get_json(&url, provider, model).await?;
        let outcome = read(&raw)?;
        if let Some(message) = outcome.error {
            return Err(Error::provider(format!(
                "{}生成失败：{message}",
                kind.label()
            )));
        }
        if let Some(media) = outcome.media {
            return Ok(media);
        }
        last_status = status_of(&raw);
    }
    let status = if last_status.is_empty() {
        "未完成"
    } else {
        last_status.as_str()
    };
    Err(Error::provider(format!(
        "{}生成超时：约 5 分钟内任务 {task_id} 一直是 {status}，稍后到服务商控制台查看结果",
        kind.label()
    )))
}

async fn post_json(
    url: &reqwest::Url,
    provider: &Provider,
    model: &str,
    body: &Value,
) -> Result<Value> {
    let response = tokio::time::timeout(
        SUBMIT_TIMEOUT,
        apply_headers(
            http_client()
                .post(url.clone())
                .header("content-type", "application/json")
                .bearer_auth(provider.api_key.as_deref().unwrap_or_default().trim())
                .json(body),
            provider,
        )
        .send(),
    )
    .await
    .map_err(|_| Error::provider("媒体生成提交超时：120 秒内没有等到响应"))?
    .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;
    finish(response, provider, model).await
}

async fn get_json(url: &reqwest::Url, provider: &Provider, model: &str) -> Result<Value> {
    let request = http_client()
        .get(url.clone())
        .bearer_auth(provider.api_key.as_deref().unwrap_or_default().trim());
    let response = tokio::time::timeout(POLL_TIMEOUT, apply_headers(request, provider).send())
        .await
        .map_err(|_| Error::provider("媒体生成轮询超时：60 秒内没有等到响应"))?
        .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;
    finish(response, provider, model).await
}

async fn finish(
    mut response: reqwest::Response,
    provider: &Provider,
    model: &str,
) -> Result<Value> {
    ensure_ok(&mut response, &provider.name, model).await?;
    response
        .json()
        .await
        .map_err(|err| Error::provider(format!("媒体生成响应不是合法 JSON：{err}")))
}

/// 上游原始响应留作诊断，但把 base64/data URL 换成占位符，免得几百 KB 进前端。
fn meta_of(raw: &Value) -> Value {
    fn scrub(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    if matches!(
                        key.as_str(),
                        "b64_json" | "b64" | "audio_base64" | "video_base64" | "base64"
                    ) {
                        *item = json!("<base64 已省略>");
                    } else {
                        scrub(item);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(scrub),
            Value::String(text) if text.starts_with("data:") && text.len() > 200 => {
                *text = "<data URL 已省略>".to_string();
            }
            _ => {}
        }
    }
    let mut out = raw.clone();
    scrub(&mut out);
    out
}
