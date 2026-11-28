//! 音乐 / 视频生成适配器：通用的「提交任务 → 轮询取结果」。
//!
//! 音乐与视频厂商的接口细节五花八门，但同步形状基本收敛成两条：
//! 提交后直接给结果，或给一个任务 id 再查状态。这里按这个共识实现，
//! 不绑定任何一家；字段别名只是容错，不改变提交请求的形状。
//!
//! # 协议维度
//!
//! 适配器按 [`protocol`] 分成两套：
//!
//! | 协议 | 音乐 | 视频 |
//! | --- | --- | --- |
//! | [`GenProtocol::OpenAi`] | `POST {base}/music/generations` | `POST {base}/videos/generations` + 轮询 |
//! | [`GenProtocol::MiniMax`] | `POST {root}/v1/music_generation`（hex 音频） | `POST {root}/v2/video_generation` + `GET {root}/v2/query/video_generation/{id}` |
//!
//! `root` 是去掉末尾 `/v1` 的厂商根地址（[`crate::util::root`]）：MiniMax 的 base
//! 默认带 `/v1`，视频却在 `/v2` 下，所以不能拿 base 直接拼。OpenAI 分支的历史行为
//! （字段容错、5xx 重试、轮询节奏）一字未改。
//!
//! # 支持的字段形状
//!
//! 结果字段按下面的优先级依次尝试，全部缺失才报「无法识别的生成响应」：
//!
//! | 优先级 | 类别 | 字段 |
//! | --- | --- | --- |
//! | 1 | 外链 | `url` `audio_url` `video_url` `output_url` `download_url` `file_url` `result_url` `link`（值可以是字符串，也可以是 `{url}` / `{href}` 对象） |
//! | 2 | base64 | `b64_json` `b64` `base64` `audio_base64` `video_base64` `data_base64`，外加 Veo/Vertex 的 `bytesBase64Encoded`；`data:...;base64,` 前缀会先剥掉再解码 |
//! | 3 | 容器 | 顶层对象、`data`（对象，或数组取第一个有结果的元素）、`data.result`、`data.output`、`output`、`result`、`artifacts`（数组取第一个）、`artifacts[0].base64`、Kling 的 `data.task_result`、Veo 的 `response.videos` |
//!
//! 容器下探最多 4 层（`data.task_result.videos[0]` 正好是 3 层），是定长递归，
//! 不做无界遍历：只认上面列出的容器键，任意层级里出现 `url` 之类的键才收。
//!
//! 任务态字段：
//!
//! | 用途 | 字段 |
//! | --- | --- |
//! | 任务 id | `id` `task_id` `taskId` `job_id` `jobId` `prediction_id` `request_id`（同样支持套在 `data` 里） |
//! | 状态 | `status` `state` `task_status`（取值统一归一小写）；Veo 风格用布尔 `done` |
//! | 成功态 | `succeeded` `success` `succeed` `completed` `completed_ok` `done` `finished` `ready`，或 `done == true` |
//! | 失败态 | `failed` `error` `cancelled` `canceled` `rejected` `timeout`，或信封 `code` 非 0；文案取 `error` / `message` / `failure_reason` / `detail` 里第一个非空值 |
//! | 其它 | 一律当「进行中」继续轮询（不认识的字符串会 `tracing::debug!` 记一次原值） |
//!
//! 轮询间隔 3 秒、上限 100 次；单次轮询返回 5xx 会先重试这一跳（最多 3 次，
//! 0.5s/1s/1.5s 线性退避），连续 3 次重试都失败才抛错——偶发 502 不会被当成任务失败。
//!
//! # 已知不支持
//!
//! - 需要额外私有签名头（AWS SigV4、各类 `X-Signature`）或 cookie 会话的上游：
//!   只能通过提供商的自定义 header 传固定值，无法按请求现算签名。
//! - websocket / SSE 推流式进度：这里只做 HTTP 轮询。
//! - 二段式接口（先换临时 token 再带 token 取结果）。
//! - Veo 只回 `{"name":"operations/xxx"}` 且 `done` 缺省时不轮询：`name` 不是任务 id，
//!   拼接出来的 `.../operations/xxx` 并不是各家通用的查询地址。

use std::time::Duration;

use base64::Engine as _;
use lumen_core::error::FailureKind;
use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::util::{
    apply_headers, classify_reqwest_error, clean_text, default_base_url, ensure_ok, hex_decode,
    http_client, split_data_url, trim_base, truncate, vendor_url,
};

/// 提交阶段：任务入队通常很快，但上游排队时会慢一会儿。
const SUBMIT_TIMEOUT: Duration = Duration::from_secs(120);
/// 单次轮询：查状态应该秒回，留一分钟足够。
const POLL_TIMEOUT: Duration = Duration::from_secs(60);
/// 轮询间隔与上限：3 秒 × 100 次 ≈ 5 分钟，覆盖绝大多数音乐/视频任务。
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_POLLS: usize = 100;
/// 单次轮询遇到 5xx 的重试次数：连续失败超过这个数才把错误抛出去。
const POLL_RETRIES: u32 = 3;
/// 5xx 重试的起跳等待，按次数线性退避（0.5s / 1s / 1.5s）。
const POLL_RETRY_DELAY: Duration = Duration::from_millis(500);
/// 容器下探深度上限：`data.task_result.videos[0]` 是 3 层，留一层余量。
const MAX_DEPTH: usize = 4;

/// 外链字段，按优先级排列：先找现成链接，省一次 base64 解码。
const URL_KEYS: &[&str] = &[
    "url",
    "audio_url",
    "video_url",
    "output_url",
    "download_url",
    "file_url",
    "result_url",
    "link",
];

/// 内联 base64 字段。
const BASE64_KEYS: &[&str] = &[
    "b64_json",
    "b64",
    "base64",
    "audio_base64",
    "video_base64",
    "data_base64",
    // Veo / Vertex：`response.videos[0].bytesBase64Encoded`
    "bytesBase64Encoded",
    "bytes_base64_encoded",
];

/// 同一层里声明的 MIME（Veo 会跟 base64 一起给）。
const MIME_KEYS: &[&str] = &["mime_type", "mimeType", "content_type", "contentType"];

/// 已知容器键：只有这些字段会被下探，避免在任意对象里瞎翻。
const CONTAINER_KEYS: &[&str] = &[
    "data",
    "result",
    "output",
    "task_result",
    "artifacts",
    "response",
    "videos",
    "audios",
    "generations",
    "results",
    "items",
    "files",
    "outputs",
];

/// 任务 id 字段（可套在 `data` 里）。
const TASK_ID_KEYS: &[&str] = &[
    "id",
    "task_id",
    "taskId",
    "job_id",
    "jobId",
    "prediction_id",
    "request_id",
];

/// 状态字段，取值统一归一小写后比对。
const STATUS_KEYS: &[&str] = &["status", "state", "task_status", "taskStatus"];

const SUCCESS_STATES: &[&str] = &[
    "succeeded",
    "success",
    "succeed",
    "succeeds",
    "completed",
    "completed_ok",
    "done",
    "finished",
    "ready",
];

const FAILURE_STATES: &[&str] = &[
    "failed",
    "failure",
    "error",
    "cancelled",
    "canceled",
    "rejected",
    "timeout",
    "expired",
];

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

/// 生成类能力走的线上协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenProtocol {
    /// OpenAI 兼容形状：`{base}/{kind}/generations`。
    OpenAi,
    /// MiniMax 原生形状：`/v1/music_generation`、`/v2/video_generation`。
    MiniMax,
}

/// 按提供商类别选协议：MiniMax 走原生接口，其它仍按 OpenAI 兼容处理。
pub fn protocol(provider: &Provider) -> GenProtocol {
    match provider.kind {
        ProviderKind::MiniMax => GenProtocol::MiniMax,
        _ => GenProtocol::OpenAi,
    }
}

/// 一次媒体生成请求。
#[derive(Debug, Clone, Default)]
pub struct MediaRequest {
    pub prompt: String,
    /// 时长（秒）。上游多数字段名就叫 `duration`。
    pub duration_secs: Option<u32>,
    /// 视频分辨率，例如 `1280x720`。
    pub size: Option<String>,
    /// 音乐歌词；多数模型支持「给词作曲」。
    pub lyrics: Option<String>,
    /// 画面比例，例如 `16:9`；MiniMax 视频用它。
    pub ratio: Option<String>,
    /// 分辨率档位，例如 `768P`；MiniMax 视频只认 `480P` / `768P` / `2K`。
    pub resolution: Option<String>,
    /// 图生视频的首帧图地址；MiniMax 视频会用 `role:"first_frame"` 送上去。
    pub image_url: Option<String>,
    /// 是否让上游生成音轨；`None` 表示交给协议默认值。
    pub generate_audio: Option<bool>,
}

/// 生成结果。
#[derive(Debug, Clone)]
pub struct GeneratedMedia {
    pub url: Option<String>,
    pub bytes: Option<Vec<u8>>,
    pub mime: Option<String>,
    /// 落盘用的扩展名（`mp3` / `mp4` …）；上游没说明时为 `None`。
    pub ext: Option<String>,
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
    match protocol(provider) {
        GenProtocol::OpenAi => openai_media(provider, kind, model, req).await,
        GenProtocol::MiniMax => minimax_media(provider, kind, model, req).await,
    }
}

/// OpenAI 兼容分支：历史行为原样保留（含厂商字段容错与轮询重试）。
async fn openai_media(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    req: MediaRequest,
) -> Result<GeneratedMedia> {
    let submit_url = endpoint(provider, kind)?;

    // `resolution` 是 MiniMax 的档位名：OpenAI 兼容站点多数只认 `size`，能顶就顶。
    let size = clean_text(req.size.as_deref().or(req.resolution.as_deref()));
    let lyrics = clean_text(req.lyrics.as_deref());

    let mut body = json!({ "model": model, "prompt": req.prompt });
    if let Some(duration) = req.duration_secs {
        body["duration"] = json!(duration);
    }
    if let Some(size) = size {
        body["size"] = json!(size);
    }
    if let Some(lyrics) = lyrics {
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

/// MiniMax 视频时长区间：只接受 4–15 秒的整数。
const MINIMAX_MIN_DURATION: u32 = 4;
const MINIMAX_MAX_DURATION: u32 = 15;
/// 没给时长时的默认值（官方示例就是 6 秒）。
const MINIMAX_DEFAULT_DURATION: u32 = 6;
/// 没给分辨率时的默认档位。
const MINIMAX_DEFAULT_RESOLUTION: &str = "768P";
/// 纯文生视频不能用 `adaptive`，默认按 16:9。
const MINIMAX_DEFAULT_RATIO: &str = "16:9";

/// MiniMax 分支：音乐一次拿 hex 音频，视频提交任务后轮询。
async fn minimax_media(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    req: MediaRequest,
) -> Result<GeneratedMedia> {
    match kind {
        MediaKind::Music => minimax_music(provider, model, &req).await,
        MediaKind::Video => minimax_video(provider, model, &req).await,
    }
}

/// `POST {root}/v1/music_generation`：`data.audio` 默认是 hex 编码的 mp3。
async fn minimax_music(
    provider: &Provider,
    model: &str,
    req: &MediaRequest,
) -> Result<GeneratedMedia> {
    let url = vendor_url(provider, "/v1/music_generation", "音乐生成")?;
    let format = "mp3";
    let body = json!({
        "model": model,
        "prompt": req.prompt,
        // 空歌词也发：这个键缺省时上游按缺参数处理。
        "lyrics": req.lyrics.clone().unwrap_or_default(),
        // 默认 hex：音频直接进 JSON，省一次外链下载（链接也会过期）。
        "output_format": "hex",
        "audio_setting": {
            "sample_rate": 44_100,
            "bitrate": 256_000,
            "format": format,
        },
    });

    let raw = post_json(&url, provider, model, &body).await?;
    minimax_guard(&raw, "音乐")?;
    let (bytes, link) = audio_payload(&raw, "音乐")?;
    let mut meta = meta_of(&raw);
    scrub_inline_audio(&mut meta);
    Ok(GeneratedMedia {
        url: link,
        bytes,
        mime: Some(audio_mime(format).to_string()),
        ext: Some(audio_ext(format)),
        meta,
    })
}

/// `POST {root}/v2/video_generation` + `GET {root}/v2/query/video_generation/{id}`。
async fn minimax_video(
    provider: &Provider,
    model: &str,
    req: &MediaRequest,
) -> Result<GeneratedMedia> {
    let submit_url = vendor_url(provider, "/v2/video_generation", "视频生成")?;

    let mut content = vec![json!({ "type": "text", "text": req.prompt })];
    if let Some(image) = clean_text(req.image_url.as_deref()) {
        // 图生视频：首帧图按 `first_frame` 角色送，ratio 允许 adaptive。
        content.push(json!({
            "type": "image_url",
            "image_url": { "url": image },
            "role": "first_frame",
        }));
    }

    let body = json!({
        "model": model,
        "content": content,
        "resolution": minimax_resolution(req),
        "duration": req
            .duration_secs
            .unwrap_or(MINIMAX_DEFAULT_DURATION)
            .clamp(MINIMAX_MIN_DURATION, MINIMAX_MAX_DURATION),
        "ratio": minimax_ratio(req),
        "generate_audio": req.generate_audio.unwrap_or(true),
    });

    let raw = post_json(&submit_url, provider, model, &body).await?;
    minimax_guard(&raw, "视频")?;
    let task = task_node(&raw);
    let task_id = clean_text(task.get("task_id").and_then(Value::as_str))
        .or_else(|| clean_text(task.get("id").and_then(Value::as_str)))
        .ok_or_else(|| unknown_shape(&raw))?;
    minimax_poll(provider, model, task_id).await
}

/// 轮询视频任务：`queued|running` 继续等，`succeeded` 取 `content.url`。
async fn minimax_poll(provider: &Provider, model: &str, task_id: &str) -> Result<GeneratedMedia> {
    let mut url = vendor_url(provider, "/v2/query/video_generation", "视频生成")?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| Error::config("视频查询端点不是层级路径，无法拼接任务 id"))?;
        segments.push(task_id);
    }

    let mut last_status = String::new();
    for _ in 0..MAX_POLLS {
        tokio::time::sleep(POLL_INTERVAL).await;
        let raw = get_json(&url, provider, model).await?;
        minimax_guard(&raw, "视频")?;
        let task = task_node(&raw);
        let status = task
            .get("status")
            .and_then(Value::as_str)
            .map(|text| text.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if SUCCESS_STATES.contains(&status.as_str()) {
            let link = video_link(task).ok_or_else(|| {
                Error::provider(format!(
                    "视频生成完成但响应里没有视频地址：{}",
                    truncate(&raw.to_string(), 300)
                ))
            })?;
            return Ok(GeneratedMedia {
                url: Some(link),
                bytes: None,
                mime: Some("video/mp4".to_string()),
                ext: Some("mp4".to_string()),
                meta: meta_of(&raw),
            });
        }
        if FAILURE_STATES.contains(&status.as_str()) {
            return Err(Error::provider(format!(
                "视频生成失败：{}",
                minimax_failure_text(&raw, task)
            )));
        }
        if status.is_empty() {
            tracing::debug!(
                task = task_id,
                "MiniMax 视频查询没有状态字段，按进行中继续轮询"
            );
        }
        last_status = status;
    }
    let status = if last_status.is_empty() {
        "未完成"
    } else {
        last_status.as_str()
    };
    Err(Error::provider(format!(
        "视频生成超时：约 5 分钟内任务 {task_id} 一直是 {status}，稍后到服务商控制台查看结果"
    )))
}

/// MiniMax 的视频结果有两种形状：`{"task":{...}}` 与摊平的顶层字段。
fn task_node(raw: &Value) -> &Value {
    raw.get("task")
        .filter(|node| node.is_object())
        .unwrap_or(raw)
}

fn video_link(task: &Value) -> Option<String> {
    ["video_url", "url", "download_url"]
        .iter()
        .find_map(|key| clean_text(task.get(*key).and_then(Value::as_str)))
        .or_else(|| clean_text(task.pointer("/content/url").and_then(Value::as_str)))
        .or_else(|| clean_text(task.pointer("/content/video_url").and_then(Value::as_str)))
        .map(str::to_string)
}

fn minimax_failure_text(raw: &Value, task: &Value) -> String {
    let detail = ["error", "message", "failure_reason", "detail", "status_msg"]
        .iter()
        .find_map(|key| task.get(*key).and_then(text_of))
        .or_else(|| {
            raw.pointer("/base_resp/status_msg")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        });
    match detail {
        Some(text) => truncate(text, 300),
        None => "上游未说明原因".to_string(),
    }
}

/// MiniMax 只认 `480P` / `768P` / `2K`：给了别的档位就近映射，别让上游 400。
fn minimax_resolution(req: &MediaRequest) -> String {
    if let Some(resolution) = clean_text(req.resolution.as_deref()) {
        return normalize_resolution(resolution);
    }
    // 用户给的是 `1280x720` 这类尺寸时按高度归到最近的档位。
    if let Some(size) = clean_text(req.size.as_deref()) {
        let height = size
            .split(['x', 'X'])
            .nth(1)
            .and_then(|height| height.trim().parse::<u32>().ok())
            .unwrap_or_default();
        return match height {
            0 => MINIMAX_DEFAULT_RESOLUTION.to_string(),
            h if h >= 1440 => "2K".to_string(),
            h if h >= 720 => MINIMAX_DEFAULT_RESOLUTION.to_string(),
            _ => "480P".to_string(),
        };
    }
    MINIMAX_DEFAULT_RESOLUTION.to_string()
}

fn normalize_resolution(text: &str) -> String {
    match text.trim().to_ascii_uppercase().as_str() {
        "480" | "480P" => "480P".to_string(),
        // 720p 不在官方档位里，取最近的 768P。
        "720" | "720P" | "768" | "768P" => MINIMAX_DEFAULT_RESOLUTION.to_string(),
        "1080" | "1080P" | "1440" | "1440P" | "2160" | "2160P" | "2K" => "2K".to_string(),
        other => other.to_string(),
    }
}

fn minimax_ratio(req: &MediaRequest) -> String {
    let explicit = clean_text(req.ratio.as_deref());
    let image_to_video = clean_text(req.image_url.as_deref()).is_some();
    match explicit {
        // 纯文生视频不能 adaptive：给了图才允许交给上游按首帧决定。
        Some("adaptive") | Some("ADAPTIVE") if !image_to_video => MINIMAX_DEFAULT_RATIO.to_string(),
        Some(ratio) => ratio.to_string(),
        None if image_to_video => "adaptive".to_string(),
        None => MINIMAX_DEFAULT_RATIO.to_string(),
    }
}

/// MiniMax 的错误有三种来源：OpenAI 信封（`type:"error"`）、`error` 对象、
/// 以及老式的 `base_resp.status_code != 0`；最后都归一成 Provider 错误。
pub(crate) fn minimax_guard(raw: &Value, label: &str) -> Result<()> {
    let envelope = raw.get("type").and_then(Value::as_str) == Some("error")
        || raw.get("error").is_some_and(|error| !error.is_null());
    if envelope {
        return Err(Error::provider(format!(
            "{label}生成失败：{}",
            envelope_error(raw)
        )));
    }
    if let Some(base) = raw.get("base_resp") {
        let code = base.get("status_code").map(|value| match value {
            Value::Number(number) => number.to_string(),
            Value::String(text) => text.trim().to_string(),
            other => other.to_string(),
        });
        if let Some(code) = code.filter(|code| !matches!(code.as_str(), "0" | "0.0" | "200")) {
            let message = base
                .get("status_msg")
                .and_then(text_of)
                .unwrap_or("上游未说明原因");
            return Err(Error::provider(format!(
                "{label}生成失败：status_code={code}，{}",
                truncate(message, 300)
            )));
        }
    }
    Ok(())
}

fn envelope_error(raw: &Value) -> String {
    let message = raw
        .get("error")
        .and_then(text_of)
        .or_else(|| raw.get("message").and_then(text_of))
        .unwrap_or("上游未说明原因");
    let code = raw
        .get("error")
        .and_then(|error| error.get("http_code").or_else(|| error.get("code")))
        .and_then(Value::as_str);
    match code {
        Some(code) => format!("{}（code={code}）", truncate(message, 240)),
        None => truncate(message, 300),
    }
}

/// MiniMax 音频结果：`data.audio` 在 `output_format:"hex"` 时是 hex，
/// 显式要 url 时是链接；两种都收，别把链接当 hex 解。
pub(crate) fn audio_payload(raw: &Value, label: &str) -> Result<(Option<Vec<u8>>, Option<String>)> {
    let audio = raw.pointer("/data/audio");
    let text = match audio {
        Some(Value::String(text)) => clean_text(Some(text)),
        Some(other) => clean_text(other.get("url").and_then(Value::as_str)),
        None => None,
    };
    let Some(text) = text else {
        return Err(Error::provider(format!("{label}生成响应里没有音频数据")));
    };
    if text.starts_with("http://") || text.starts_with("https://") {
        return Ok((None, Some(text.to_string())));
    }
    Ok((Some(hex_decode(text)?), None))
}

/// hex 音频可达几百 KB：meta 里只留占位，链接原样保留。
pub(crate) fn scrub_inline_audio(meta: &mut Value) {
    if let Some(audio) = meta.pointer_mut("/data/audio") {
        if audio
            .as_str()
            .is_some_and(|text| !text.starts_with("http://") && !text.starts_with("https://"))
        {
            *audio = json!("<音频数据已省略>");
        }
    }
}

/// 音频格式 → MIME。
pub(crate) fn audio_mime(format: &str) -> &'static str {
    match format.trim().to_ascii_lowercase().as_str() {
        "mp3" | "mpeg" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "opus" => "audio/opus",
        "aac" => "audio/aac",
        "pcm" => "audio/pcm",
        _ => "application/octet-stream",
    }
}

/// 音频格式 → 落盘扩展名；认不出来就照抄用户给的格式。
pub(crate) fn audio_ext(format: &str) -> String {
    match format.trim().to_ascii_lowercase().as_str() {
        "mp3" | "mpeg" => "mp3".to_string(),
        "wav" => "wav".to_string(),
        "flac" => "flac".to_string(),
        "ogg" => "ogg".to_string(),
        "opus" => "opus".to_string(),
        "aac" => "aac".to_string(),
        "pcm" => "pcm".to_string(),
        other => other.to_string(),
    }
}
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

/// 一条响应属于哪个阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// 明确成功，或 `done == true`。
    Success,
    /// 明确失败。
    Failure,
    /// 中间态：`queued` / `processing` 之类，以及所有不认识的字符串。
    Pending,
    /// 响应里根本没有状态字段。
    Unknown,
}

/// 一次响应的归类结果。
struct Outcome {
    media: Option<GeneratedMedia>,
    task_id: Option<String>,
    /// 失败原因（失败状态、非 0 的 `code` 或上游 error 信封）。
    error: Option<String>,
    /// 归一后的小写状态；`None` 表示响应里没有状态字段。
    status: Option<String>,
}

fn read(raw: &Value) -> Result<Outcome> {
    let status = status_of(raw);
    let stage = stage_of(status.as_deref(), raw);
    // 失败判定的优先级：信封码 > 状态字段 > 单独出现的 error 对象（Veo 的
    // `{"done":true,"error":{...}}` 就靠这一条才不会掉进「无法识别」）。
    let error = if let Some(code) = code_of(raw).filter(|code| code_failed(code)) {
        Some(failure_message(raw, Some(&code)))
    } else if stage == Stage::Failure {
        Some(failure_message(raw, None))
    } else {
        raw.get("error")
            .filter(|value| !value.is_null())
            .and_then(text_of)
            .map(|text| truncate(text, 300))
    };
    // 失败状态的响应里不应该再有可用结果，先判失败再取媒体，避免把占位物当成品。
    let media = if error.is_some() {
        None
    } else {
        media_of(raw)?
    };
    Ok(Outcome {
        media,
        task_id: task_id_of(raw),
        error,
        status,
    })
}

/// 状态原文（小写），先看顶层再看 `data`。
fn status_of(raw: &Value) -> Option<String> {
    fn pick(node: &Value) -> Option<String> {
        STATUS_KEYS
            .iter()
            .find_map(|key| node.get(*key).and_then(Value::as_str))
            .map(|text| text.trim().to_ascii_lowercase())
            .filter(|text| !text.is_empty())
    }
    pick(raw).or_else(|| raw.get("data").and_then(pick))
}

fn stage_of(status: Option<&str>, raw: &Value) -> Stage {
    if let Some(status) = status {
        if SUCCESS_STATES.contains(&status) {
            return Stage::Success;
        }
        if FAILURE_STATES.contains(&status) {
            return Stage::Failure;
        }
        // 不认识的字符串不当失败：厂商各自发明状态名，继续轮询比误报更有用。
        tracing::debug!(status, "媒体任务状态未识别，按进行中继续轮询");
        return Stage::Pending;
    }
    match done_flag(raw) {
        Some(true) => Stage::Success,
        Some(false) => Stage::Pending,
        None => Stage::Unknown,
    }
}

/// Veo / Vertex 风格：没有状态字符串，只有布尔 `done`。
fn done_flag(raw: &Value) -> Option<bool> {
    let pick = |node: &Value| node.get("done").and_then(Value::as_bool);
    pick(raw).or_else(|| raw.get("data").and_then(pick))
}

/// Kling 风格的信封码：`code` 出现且非 0 时整条响应按失败处理。
fn code_of(raw: &Value) -> Option<String> {
    let value = raw
        .get("code")
        .or_else(|| raw.get("data").and_then(|data| data.get("code")))?;
    let text = match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.trim().to_ascii_lowercase(),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn code_failed(code: &str) -> bool {
    !matches!(
        code,
        "0" | "0.0" | "200" | "ok" | "success" | "succeed" | "succeeded"
    )
}

fn task_id_of(raw: &Value) -> Option<String> {
    fn pick(node: &Value) -> Option<String> {
        TASK_ID_KEYS.iter().find_map(|key| {
            let value = node.get(*key)?;
            let text = match value {
                Value::String(text) => text.trim().to_string(),
                Value::Number(number) => number.to_string(),
                _ => return None,
            };
            (!text.is_empty()).then_some(text)
        })
    }
    pick(raw).or_else(|| raw.get("data").and_then(pick))
}

/// 从响应里捞第一个可用结果。
fn media_of(raw: &Value) -> Result<Option<GeneratedMedia>> {
    pick_media(raw, 0, raw)
}

/// 走到哪一层就在那一层找字段；没找到再下探已知容器（最多 [`MAX_DEPTH`] 层）。
fn pick_media(node: &Value, depth: usize, raw: &Value) -> Result<Option<GeneratedMedia>> {
    if depth > MAX_DEPTH {
        return Ok(None);
    }
    match node {
        Value::Object(_) => {
            if let Some(media) = media_direct(node, raw)? {
                return Ok(Some(media));
            }
            for key in CONTAINER_KEYS {
                let Some(child) = node.get(*key) else {
                    continue;
                };
                // 容器字段只认对象/数组；字符串交给同层的外链键处理。
                if !(child.is_object() || child.is_array()) {
                    continue;
                }
                if let Some(media) = pick_media(child, depth + 1, raw)? {
                    return Ok(Some(media));
                }
            }
            Ok(None)
        }
        Value::Array(items) => {
            for item in items {
                if let Some(media) = pick_media(item, depth + 1, raw)? {
                    return Ok(Some(media));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// 在当前这一层找结果：外链优先，其次 base64。
fn media_direct(node: &Value, raw: &Value) -> Result<Option<GeneratedMedia>> {
    for key in URL_KEYS {
        let Some(link) = node.get(*key).and_then(link_of) else {
            continue;
        };
        return Ok(Some(media_from_link(&link, node, raw)?));
    }
    for key in BASE64_KEYS {
        let Some(payload) = node.get(*key).and_then(Value::as_str) else {
            continue;
        };
        if let Some(media) = media_from_base64(payload, node, raw)? {
            return Ok(Some(media));
        }
    }
    Ok(None)
}

/// 外链字段的取值：字符串，或 `{url}` / `{href}` 小对象。
fn link_of(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim(),
        Value::Object(_) => ["url", "href", "src"]
            .iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
            .map(str::trim)?,
        _ => return None,
    };
    (!text.is_empty()).then(|| text.to_string())
}

fn media_from_link(link: &str, node: &Value, raw: &Value) -> Result<GeneratedMedia> {
    if link.starts_with("data:") {
        let (mime, payload) = split_data_url(link, "");
        let mime = if mime.is_empty() {
            mime_of(node)
        } else {
            Some(mime)
        };
        return Ok(GeneratedMedia {
            url: None,
            bytes: Some(decode_base64(&payload)?),
            mime,
            ext: None,
            meta: meta_of(raw),
        });
    }
    Ok(GeneratedMedia {
        url: Some(link.to_string()),
        bytes: None,
        mime: None,
        ext: None,
        meta: meta_of(raw),
    })
}

fn media_from_base64(payload: &str, node: &Value, raw: &Value) -> Result<Option<GeneratedMedia>> {
    let (mime, payload) = split_data_url(payload, "");
    if payload.trim().is_empty() {
        return Ok(None);
    }
    let bytes = decode_base64(&payload)?;
    let mime = if mime.is_empty() {
        mime_of(node)
    } else {
        Some(mime)
    };
    Ok(Some(GeneratedMedia {
        url: None,
        bytes: Some(bytes),
        mime,
        ext: None,
        meta: meta_of(raw),
    }))
}

fn mime_of(node: &Value) -> Option<String> {
    MIME_KEYS
        .iter()
        .find_map(|key| node.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|mime| !mime.is_empty())
        .map(str::to_owned)
}

fn decode_base64(payload: &str) -> Result<Vec<u8>> {
    let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&clean)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&clean))
        .map_err(|err| Error::provider(format!("媒体 base64 解码失败：{err}")))
}

/// 失败文案：`error` / `message` / `failure_reason` / `detail` 里第一个非空值。
fn failure_message(raw: &Value, code: Option<&str>) -> String {
    if let Some(text) = [
        "error",
        "message",
        "failure_reason",
        "detail",
        "msg",
        "reason",
    ]
    .iter()
    .find_map(|key| raw.get(*key).and_then(text_of))
    .or_else(|| {
        raw.get("data").and_then(|data| {
            [
                "error",
                "message",
                "failure_reason",
                "detail",
                "msg",
                "reason",
            ]
            .iter()
            .find_map(|key| data.get(*key).and_then(text_of))
        })
    }) {
        return truncate(text, 300);
    }
    match code {
        Some(code) => format!("上游返回 code={code}，未给出失败原因"),
        None => "上游未说明原因".to_string(),
    }
}

/// 字符串直接取；`{"error":{"message":...}}` 这类对象取第一个像消息的字段。
fn text_of(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => {
            let text = text.trim();
            (!text.is_empty()).then_some(text)
        }
        Value::Object(_) => [
            "message",
            "msg",
            "detail",
            "reason",
            "failure_reason",
            "error",
        ]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty()),
        _ => None,
    }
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
        let raw = fetch_status(&url, provider, model, task_id).await?;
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
        last_status = outcome.status.unwrap_or_default();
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

/// 查一次状态；5xx 属于上游抖动，重试这一次轮询而不是把任务判失败。
async fn fetch_status(
    url: &reqwest::Url,
    provider: &Provider,
    model: &str,
    task_id: &str,
) -> Result<Value> {
    let mut attempt = 0u32;
    loop {
        match get_json(url, provider, model).await {
            Ok(raw) => return Ok(raw),
            Err(err) if attempt < POLL_RETRIES && is_transient(&err) => {
                attempt += 1;
                tracing::debug!(
                    attempt,
                    task = task_id,
                    error = %err,
                    "媒体任务轮询遇到上游临时错误，重试"
                );
                tokio::time::sleep(POLL_RETRY_DELAY * attempt).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// 5xx（或分类为服务端错误）才算可重试；鉴权、参数、404 直接抛。
fn is_transient(err: &Error) -> bool {
    match err {
        Error::Upstream(failure) => {
            failure.kind == FailureKind::ServerError
                || failure
                    .status
                    .is_some_and(|status| (500..600).contains(&status))
        }
        _ => false,
    }
}

pub(crate) async fn post_json(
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
                    if BASE64_KEYS.contains(&key.as_str()) {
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
