//! 语音合成适配器：两种协议，一次返回音频字节。
//!
//! | 协议 | 端点 | 结果形态 |
//! | --- | --- | --- |
//! | OpenAI 兼容 | `{base}/audio/speech` | 响应体**直接是二进制音频**，不是 JSON |
//! | MiniMax 原生 | `{root}/v1/t2a_v2` | `data.audio` 是 hex（`output_format:"url"` 时是链接） |
//!
//! 两条路径都归一成 [`GeneratedMedia`]：能直接落盘的 `bytes` + `ext`/`mime`。
//! 只做「一次请求拿到音频」这一层，落盘与命名交给工具层。

use std::time::Duration;

use lumen_core::models::Provider;
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::media::{
    audio_ext, audio_mime, audio_payload, minimax_guard, protocol, GenProtocol, GeneratedMedia,
};
use crate::util::{
    api_url, apply_headers, classify_reqwest_error, clean_text, ensure_ok, http_client, vendor_url,
};

/// 一句话的 TTS 一般几秒；给 120 秒兜住长文本与排队。
const SPEECH_TIMEOUT: Duration = Duration::from_secs(120);
/// OpenAI 兼容的默认音色。
const DEFAULT_VOICE: &str = "alloy";
/// MiniMax 的默认音色（青涩男声）。
const MINIMAX_DEFAULT_VOICE: &str = "male-qn-qingse";
/// 默认输出格式。
const DEFAULT_FORMAT: &str = "mp3";

/// 一次语音合成请求。
#[derive(Debug, Clone, Default)]
pub struct SpeechRequest {
    /// 要朗读的文本。
    pub text: String,
    /// 音色 id；留空用协议默认音色。
    pub voice: Option<String>,
    /// 输出格式，默认 `mp3`。
    pub format: Option<String>,
}

/// 合成一段语音，返回可落盘的音频字节。
pub async fn generate_speech(
    provider: &Provider,
    model: &str,
    req: SpeechRequest,
) -> Result<GeneratedMedia> {
    let format = clean_text(req.format.as_deref())
        .unwrap_or(DEFAULT_FORMAT)
        .to_ascii_lowercase();
    let voice = clean_text(req.voice.as_deref());
    let text = req.text.trim().to_string();
    if text.is_empty() {
        return Err(Error::bad_request("语音合成需要非空文本"));
    }

    match protocol(provider) {
        GenProtocol::OpenAi => openai_speech(provider, model, &text, voice, &format).await,
        GenProtocol::MiniMax => minimax_speech(provider, model, &text, voice, &format).await,
        // Suno / Veo / 可灵只做音乐与视频，语音合成没有对应形状。
        other => Err(Error::config(format!(
            "语音合成只有 OpenAI 兼容与 MiniMax 两种形状，当前提供商被判成 {other:?}：请检查 Base URL"
        ))),
    }
}

/// `POST {base}/audio/speech`：响应体是裸音频，所以这里不 JSON 化。
async fn openai_speech(
    provider: &Provider,
    model: &str,
    text: &str,
    voice: Option<&str>,
    format: &str,
) -> Result<GeneratedMedia> {
    let url = api_url(provider, "/audio/speech", "语音合成")?;
    let body = json!({
        "model": model,
        "input": text,
        "voice": voice.unwrap_or(DEFAULT_VOICE),
        "response_format": format,
    });

    let response = tokio::time::timeout(
        SPEECH_TIMEOUT,
        apply_headers(
            http_client()
                .post(url)
                .header("content-type", "application/json")
                .bearer_auth(provider.api_key.as_deref().unwrap_or_default().trim())
                .json(&body),
            provider,
        )
        .send(),
    )
    .await
    .map_err(|_| Error::provider("语音合成超时：120 秒内没有等到响应，稍后重试或缩短文本"))?
    .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;

    let mut response = response;
    ensure_ok(&mut response, &provider.name, model).await?;
    // 少数站点会把音频塞进 JSON（`{"audio":"<base64>"}`）：按内容类型分流，别把 JSON 存成 mp3。
    let mime = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or(value)
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let bytes = response
        .bytes()
        .await
        .map_err(|err| Error::provider(format!("语音合成响应读取失败：{err}")))?;

    if mime.starts_with("application/json") || mime.starts_with("text/") {
        let raw: Value = serde_json::from_slice(&bytes)
            .map_err(|err| Error::provider(format!("语音合成响应不是合法 JSON：{err}")))?;
        if let Some(message) = envelope_message(&raw) {
            return Err(Error::provider(format!("语音合成失败：{message}")));
        }
        let (payload, link) = audio_payload(&raw, "语音")?;
        return match (payload, link) {
            (Some(bytes), _) => Ok(GeneratedMedia {
                url: None,
                bytes: Some(bytes),
                mime: Some(audio_mime(format).to_string()),
                ext: Some(audio_ext(format)),
                meta: json!({ "protocol": "open_ai", "format": format }),
            }),
            (None, Some(link)) => Ok(GeneratedMedia {
                url: Some(link),
                bytes: None,
                mime: Some(audio_mime(format).to_string()),
                ext: Some(audio_ext(format)),
                meta: json!({ "protocol": "open_ai", "format": format }),
            }),
            (None, None) => Err(Error::provider("语音合成响应里没有音频数据")),
        };
    }

    if bytes.is_empty() {
        return Err(Error::provider("语音合成响应是空的，没有拿到音频字节"));
    }
    Ok(GeneratedMedia {
        url: None,
        bytes: Some(bytes.to_vec()),
        mime: Some(audio_mime(format).to_string()),
        ext: Some(audio_ext(format)),
        meta: json!({
            "protocol": "open_ai",
            "format": format,
            "voice": voice.unwrap_or(DEFAULT_VOICE),
        }),
    })
}

/// `POST {root}/v1/t2a_v2`：`data.audio` 是 hex，解出来才是音频。
async fn minimax_speech(
    provider: &Provider,
    model: &str,
    text: &str,
    voice: Option<&str>,
    format: &str,
) -> Result<GeneratedMedia> {
    let url = vendor_url(provider, "/v1/t2a_v2", "语音合成")?;
    let body = json!({
        "model": model,
        "text": text,
        // 一次性要完整结果，不要流式分块。
        "stream": false,
        "output_format": "hex",
        "voice_setting": {
            "voice_id": voice.unwrap_or(MINIMAX_DEFAULT_VOICE),
            "speed": 1,
            "vol": 1,
            "pitch": 0,
        },
        "audio_setting": {
            "sample_rate": 32_000,
            "bitrate": 128_000,
            "format": format,
            "channel": 1,
        },
    });

    let raw = crate::media::post_json(&url, provider, model, &body).await?;
    minimax_guard(&raw, "语音")?;
    let (bytes, link) = audio_payload(&raw, "语音")?;
    Ok(GeneratedMedia {
        url: link,
        bytes,
        mime: Some(audio_mime(format).to_string()),
        ext: Some(audio_ext(format)),
        meta: json!({
            "protocol": "minimax",
            "format": format,
            "voice": voice.unwrap_or(MINIMAX_DEFAULT_VOICE),
            "base_resp": raw.get("base_resp").cloned().unwrap_or(Value::Null),
        }),
    })
}

fn envelope_message(raw: &Value) -> Option<String> {
    let error = raw.get("error")?;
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
