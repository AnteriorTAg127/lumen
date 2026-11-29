//! 音乐 / 视频生成适配器：通用的「提交任务 → 轮询取结果」。
//!
//! 音乐与视频厂商的接口细节五花八门，但同步形状基本收敛成两条：
//! 提交后直接给结果，或给一个任务 id 再查状态。这里按这个共识实现，
//! 不绑定任何一家；字段别名只是容错，不改变提交请求的形状。
//!
//! # 协议维度
//!
//! 适配器按 [`protocol`] / [`protocol_for`] 分成五套：
//!
//! | 协议 | 音乐 | 视频 |
//! | --- | --- | --- |
//! | [`GenProtocol::OpenAi`] | `POST {base}/music/generations` | `POST {base}/videos/generations` + 轮询 |
//! | [`GenProtocol::MiniMax`] | `POST {root}/v1/music_generation`（hex 音频） | `POST {root}/v2/video_generation` + `GET {root}/v2/query/video_generation/{id}` |
//! | [`GenProtocol::Suno`] | `POST {root}/api/v1/generate`（同步 `audio_url`，必要时 `GET {root}/api/v1/music/{id}`） | — |
//! | [`GenProtocol::Veo`] | — | `POST {root}/v1beta/models/{model}:predictLongRunning` + `GET {root}/v1beta/{name}` |
//! | [`GenProtocol::Kling`] | — | `POST {root}/v1/videos/text2video` + `GET {root}/v1/videos/text2video/{task_id}` |
//!
//! Suno 只出音乐、Veo / Kling 只出视频：形状与能力对不上时直接给一条配置错误，
//! 而不是拿音乐请求去撞视频端点。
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
//! - OpenAI 兼容分支遇到 `{"name":"operations/xxx"}` 不轮询：`name` 不是通用任务 id，
//!   拼出来的 `.../operations/xxx` 也不是各家通用的查询地址；Veo 形状自己认这个字段。

use std::time::Duration;

use base64::Engine as _;
use lumen_core::error::FailureKind;
use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::util::{
    apply_headers, base_of, classify_reqwest_error, clean_text, default_base_url, ensure_ok,
    hex_decode, http_client, split_data_url, trim_base, truncate, vendor_url,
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

    /// 同上，猜默认容器后缀；落盘层靠它挑文件名。
    pub fn default_ext(self) -> &'static str {
        match self {
            MediaKind::Music => "mp3",
            MediaKind::Video => "mp4",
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
    /// Suno 兼容中转：`/api/v1/generate`，同步回 `audio_url`。
    Suno,
    /// Google Veo：`models/{model}:predictLongRunning` 长任务。
    Veo,
    /// 可灵（含中转）：`/v1/videos/text2video` 任务 + 轮询。
    Kling,
}

/// 协议判定表——全仓只有这一处决定「谁用什么形状」：
///
/// | 顺序 | 条件（大小写不敏感） | 协议 | 端点形状 |
/// | --- | --- | --- | --- |
/// | 1 | base 含 `suno` | [`GenProtocol::Suno`] | `/api/v1/generate` + `/api/v1/music/{id}` |
/// | 2 | base 含 `generativelanguage.googleapis.com`，或模型名以 `veo` 开头 | [`GenProtocol::Veo`] | `/v1beta/models/{model}:predictLongRunning` |
/// | 3 | base 含 `klingai` 或 `kling` | [`GenProtocol::Kling`] | `/v1/videos/text2video` |
/// | 4 | `ProviderKind::MiniMax` | [`GenProtocol::MiniMax`] | `/v1/music_generation`、`/v2/video_generation` |
/// | 5 | 其它 | [`GenProtocol::OpenAi`] | `{base}/{kind}/generations` |
///
/// base 优先于类别：中转站常把 Suno / 可灵挂在 `open_ai` 类别下，靠域名或路径段
/// （`https://xx/suno`、`https://api.klingai.com`）就能分流，不用再建新类别。
/// 唯一要看模型名的只有 Veo——它的 base 与 Gemini 共用，没法只看地址区分。
pub fn protocol(provider: &Provider) -> GenProtocol {
    detect(provider, "")
}

/// 带模型名的判定：[`generate_media`] 用这个，其余调用方用 [`protocol`] 即可。
pub fn protocol_for(provider: &Provider, model: &str) -> GenProtocol {
    detect(provider, model)
}

fn detect(provider: &Provider, model: &str) -> GenProtocol {
    let base = base_of(provider).to_ascii_lowercase();
    if base.contains("suno") {
        return GenProtocol::Suno;
    }
    if base.contains("generativelanguage.googleapis.com")
        || model.trim().to_ascii_lowercase().starts_with("veo")
    {
        return GenProtocol::Veo;
    }
    if base.contains("klingai") || base.contains("kling") {
        return GenProtocol::Kling;
    }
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
    match protocol_for(provider, model) {
        GenProtocol::OpenAi => openai_media(provider, kind, model, req).await,
        GenProtocol::MiniMax => minimax_media(provider, kind, model, req).await,
        GenProtocol::Suno => suno_media(provider, kind, model, req).await,
        GenProtocol::Veo => veo_media(provider, kind, model, req).await,
        GenProtocol::Kling => kling_media(provider, kind, model, req).await,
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
// ---------------------------------------------------------------------------
// Suno：音乐专用，`wait_audio: true` 同步回 audio_url，拿不到才轮询
// ---------------------------------------------------------------------------

/// 提交端点：中转站基本都是 `/api/v1/generate`，与模型名无关（`chirp`、`suno-v4`、
/// `suno-v3.5` 打的都是这一个），所以这里不做模型分支。
const SUNO_SUBMIT_PATH: &str = "/api/v1/generate";
/// 单曲查询：sunoapi 系中转用它。
const SUNO_SONG_PATH: &str = "/api/v1/music";
/// 另一批中转只在 feed 上按 ids 查，单曲查询 404 后切过去。
const SUNO_FEED_PATH: &str = "/api/v1/feed";

async fn suno_media(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    req: MediaRequest,
) -> Result<GeneratedMedia> {
    if kind != MediaKind::Music {
        return Err(Error::config(format!(
            "提供商「{}」按 Suno 形状只提供音乐生成：视频请改绑别的提供商，或把 Base URL 换成视频站点",
            provider.name
        )));
    }
    let url = vendor_url(provider, SUNO_SUBMIT_PATH, "音乐生成")?;
    let raw = post_json(&url, provider, model, &suno_body(&req)).await?;
    // 关键：多数中转站 `wait_audio: true` 时就是同步返回，别攥着 id 白等五分钟。
    if let Some(media) = suno_ready(&raw)? {
        return Ok(media);
    }
    let id = suno_id(&raw).ok_or_else(|| unknown_shape(&raw))?;
    suno_poll(provider, model, &id).await
}

/// Suno 的 `prompt` 是歌词位、`tags` 是风格位：有词就把词放 `prompt`，描述退到
/// `tags`；没词时描述留在 `prompt`，让上游自己写词。
fn suno_body(req: &MediaRequest) -> Value {
    let lyrics = clean_text(req.lyrics.as_deref());
    let prompt = lyrics.unwrap_or_else(|| req.prompt.trim());
    let tags = if lyrics.is_some() {
        req.prompt.trim()
    } else {
        ""
    };
    json!({
        "prompt": prompt,
        "tags": tags,
        // 标题只是展示用：取描述前 80 字，避免部分中转站对空标题报 400。
        "title": truncate(req.prompt.trim(), 80),
        // 没有「纯音乐」入参，统一让上游按 prompt 写词；要伴奏由调用方写进描述。
        "make_instrumental": false,
        // 同步等音频：中转站靠这一项直接回 audio_url。
        "wait_audio": true,
    })
}

/// Suno 的响应有时是裸数组，有时套在 `{code,message,data:[...]}` 里。
fn suno_items(raw: &Value) -> Vec<&Value> {
    match raw.get("data") {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(node @ Value::Object(_)) => vec![node],
        _ => match raw {
            Value::Array(items) => items.iter().collect(),
            _ => vec![raw],
        },
    }
}

/// 一次 Suno 响应：能直接用的结果 / 明确的失败 / 还得继续等。
fn suno_ready(raw: &Value) -> Result<Option<GeneratedMedia>> {
    if let Some(code) = code_of(raw).filter(|code| code_failed(code)) {
        return Err(Error::provider(format!(
            "音乐生成失败：{}",
            failure_message(raw, Some(&code))
        )));
    }
    for item in suno_items(raw) {
        let status = suno_status(item);
        if status
            .as_deref()
            .is_some_and(|status| FAILURE_STATES.contains(&status))
        {
            return Err(Error::provider(format!(
                "音乐生成失败：{}",
                suno_message(item)
            )));
        }
        if let Some(link) = suno_link(item) {
            // meta 用命中的那一首，而不是整个数组：时长只挂在 `metadata.duration` 上。
            return Ok(Some(linked_media(link, MediaKind::Music, None, item)));
        }
        // 已经 complete 却没有地址：再等也不会变出来，直接带上原文报错。
        if status
            .as_deref()
            .is_some_and(|status| SUCCESS_STATES.contains(&status))
        {
            return Err(Error::provider(format!(
                "音乐生成完成但响应里没有音频地址：{}",
                truncate(&raw.to_string(), 500)
            )));
        }
    }
    Ok(None)
}

/// `GET {root}/api/v1/music/{id}`；单曲查询 404 时换 `GET {root}/api/v1/feed?ids={id}`。
async fn suno_poll(provider: &Provider, model: &str, id: &str) -> Result<GeneratedMedia> {
    let mut url = poll_url(&vendor_url(provider, SUNO_SONG_PATH, "音乐生成")?, id)?;
    let mut on_feed = false;
    let mut last_status = String::new();
    for _ in 0..MAX_POLLS {
        tokio::time::sleep(POLL_INTERVAL).await;
        let raw = match get_json(&url, provider, model).await {
            Ok(raw) => raw,
            Err(err) if !on_feed && is_not_found(&err) => {
                on_feed = true;
                tracing::debug!(task = id, "Suno 单曲查询 404，改用 feed?ids= 查询");
                url = vendor_url(provider, SUNO_FEED_PATH, "音乐生成")?;
                url.query_pairs_mut().append_pair("ids", id);
                continue;
            }
            Err(err) => return Err(err),
        };
        if let Some(media) = suno_ready(&raw)? {
            return Ok(media);
        }
        if let Some(status) = suno_items(&raw).first().and_then(|item| suno_status(item)) {
            last_status = status;
        }
    }
    Err(Error::provider(format!(
        "音乐生成超时：约 5 分钟内任务 {id} 一直是 {}，稍后到服务商控制台查看结果",
        status_label(&last_status)
    )))
}

fn suno_status(item: &Value) -> Option<String> {
    let status = ["status", "state"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
        .map(|text| text.trim().to_ascii_lowercase())
        .filter(|text| !text.is_empty())?;
    // Suno 官方与中转站写 `complete`，而通用成功集合认的是 `completed`：在这里归一，
    // 免得「已完成但没地址」被当成进行中白等五分钟。
    Some(match status.as_str() {
        "complete" => "completed".to_string(),
        _ => status,
    })
}

fn suno_link(item: &Value) -> Option<String> {
    ["audio_url", "audioUrl", "stream_audio_url", "url"]
        .iter()
        .find_map(|key| item.get(*key).and_then(link_of))
}

fn suno_id(raw: &Value) -> Option<String> {
    suno_items(raw).into_iter().find_map(|item| {
        ["id", "clip_id", "task_id"]
            .iter()
            .find_map(|key| clean_text(item.get(*key).and_then(Value::as_str)).map(str::to_string))
    })
}

/// 失败文案：Suno 把原因放在 `error_message`，非 0 的 `code` 则配 `message`。
fn suno_message(item: &Value) -> String {
    [
        "error_message",
        "errorMessage",
        "error",
        "message",
        "msg",
        "detail",
    ]
    .iter()
    .find_map(|key| item.get(*key).and_then(text_of))
    .or_else(|| {
        item.pointer("/metadata/error_message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    })
    .map_or_else(|| "上游未说明原因".to_string(), |text| truncate(text, 300))
}

// ---------------------------------------------------------------------------
// Veo（Google）：`predictLongRunning` 拿 operation name，等到 done 再下 mp4
// ---------------------------------------------------------------------------

/// Veo 的成片时长只有 4–8 秒；默认 8 秒（官方示例值）。
const VEO_MIN_DURATION: u32 = 4;
const VEO_MAX_DURATION: u32 = 8;
const VEO_DEFAULT_DURATION: u32 = 8;
/// 纯文生视频的默认画幅。
const VEO_DEFAULT_RATIO: &str = "16:9";

async fn veo_media(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    req: MediaRequest,
) -> Result<GeneratedMedia> {
    if kind != MediaKind::Video {
        return Err(Error::config(format!(
            "提供商「{}」按 Veo 形状只提供视频生成：音乐请改绑别的提供商",
            provider.name
        )));
    }
    let url = veo_url(
        provider,
        &format!("/v1beta/models/{}:predictLongRunning", model.trim()),
    )?;
    let mut body = json!({
        "instances": [{ "prompt": req.prompt }],
        "parameters": {
            "aspectRatio": veo_ratio(&req),
            "durationSeconds": req
                .duration_secs
                .unwrap_or(VEO_DEFAULT_DURATION)
                .clamp(VEO_MIN_DURATION, VEO_MAX_DURATION),
            // 一条请求只产一条片子：多采样既贵又要额外挑。
            "sampleCount": 1,
        },
    });
    if let Some(image) = clean_text(req.image_url.as_deref()) {
        body["instances"][0]["image"] = veo_image(provider, model, image).await?;
    }

    let raw = post_json_with(&url, provider, model, &body, Auth::GoogleKey).await?;
    veo_guard(&raw)?;
    let name = clean_text(raw.get("name").and_then(Value::as_str))
        .ok_or_else(|| unknown_shape(&raw))?
        .to_string();
    veo_poll(provider, model, &name).await
}

/// Veo 的 base 默认就带 `/v1beta`（Gemini 的默认地址），拼端点前先退掉版本段。
fn veo_base(provider: &Provider) -> String {
    let base = base_of(provider);
    let trimmed = ["/v1beta", "/v1alpha", "/v1"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(&base);
    trimmed.trim_end_matches('/').to_string()
}

fn veo_url(provider: &Provider, path: &str) -> Result<reqwest::Url> {
    let full = format!("{}{}", veo_base(provider), path);
    let mut url = reqwest::Url::parse(&full)
        .map_err(|_| Error::config("视频生成端点 URL 无效：请在「设置 → 提供商」检查 Base URL"))?;
    url.set_fragment(None);
    Ok(url)
}

/// Google 的错误信封：`{"error":{"code":403,"message":"..."}}`。
fn veo_guard(raw: &Value) -> Result<()> {
    let Some(error) = raw.get("error").filter(|error| !error.is_null()) else {
        return Ok(());
    };
    let message = text_of(error).unwrap_or("上游未说明原因");
    Err(Error::provider(format!(
        "视频生成失败：{}",
        truncate(message, 300)
    )))
}

/// `done:true` 之后取视频地址；Veo 3 / 3.1 的三种已知落点都认。
fn veo_video_uri(raw: &Value) -> Option<String> {
    [
        "/response/generateVideoResponse/generatedSamples/0/video/uri",
        "/response/generatedVideos/0/video/uri",
        "/response/videos/0/video/uri",
        "/response/videos/0/uri",
    ]
    .iter()
    .find_map(|path| clean_text(raw.pointer(path).and_then(Value::as_str)).map(str::to_string))
}

async fn veo_poll(provider: &Provider, model: &str, name: &str) -> Result<GeneratedMedia> {
    let url = veo_url(
        provider,
        &format!("/v1beta/{}", name.trim_start_matches('/')),
    )?;
    for _ in 0..MAX_POLLS {
        tokio::time::sleep(POLL_INTERVAL).await;
        let raw = get_json_with(&url, provider, model, Auth::GoogleKey).await?;
        veo_guard(&raw)?;
        match raw.get("done").and_then(Value::as_bool) {
            Some(true) => {
                let uri = veo_video_uri(&raw).ok_or_else(|| {
                    Error::provider(format!(
                        "视频生成完成但响应里没有视频地址：{}",
                        truncate(&raw.to_string(), 500)
                    ))
                })?;
                let bytes = fetch_binary(provider, model, &uri, Auth::GoogleKey, "视频").await?;
                let ext = ext_from(Some(&uri), bytes.1.as_deref(), MediaKind::Video);
                return Ok(GeneratedMedia {
                    url: None,
                    mime: mime_from(bytes.1.as_deref(), ext.as_deref(), MediaKind::Video),
                    ext,
                    bytes: Some(bytes.0),
                    meta: meta_of(&raw),
                });
            }
            Some(false) => {}
            None => tracing::debug!(task = name, "Veo 轮询没有 done 字段，按进行中继续轮询"),
        }
    }
    Err(Error::provider(format!(
        "视频生成超时：约 5 分钟内操作 {name} 一直没有 done=true，稍后到服务商控制台查看结果"
    )))
}

/// Veo 的 `instances[0].image` 只收内联字节：`data:` 直接拆，http(s) 先下回来再 base64。
async fn veo_image(provider: &Provider, model: &str, link: &str) -> Result<Value> {
    if link.starts_with("data:") {
        let (mime, payload) = split_data_url(link, "image/png");
        return Ok(json!({ "bytesBase64Encoded": payload, "mimeType": mime }));
    }
    let (bytes, content_type) =
        fetch_binary(provider, model, link, Auth::GoogleKey, "首帧图").await?;
    let payload = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(json!({
        "bytesBase64Encoded": payload,
        "mimeType": content_type.unwrap_or_else(|| "image/png".to_string()),
    }))
}

fn veo_ratio(req: &MediaRequest) -> String {
    if let Some(ratio) = clean_text(req.ratio.as_deref()) {
        // Veo 只认 16:9 / 9:16（3.x 另有 1:1），其余交给尺寸推导。
        if ["16:9", "9:16", "1:1"].contains(&ratio) {
            return ratio.to_string();
        }
    }
    clean_text(req.size.as_deref())
        .and_then(ratio_of_size)
        .unwrap_or(VEO_DEFAULT_RATIO)
        .to_string()
}

// ---------------------------------------------------------------------------
// 可灵（Kling）：提交任务拿 task_id，轮询到 task_status=succeed
// ---------------------------------------------------------------------------

const KLING_TEXT_PATH: &str = "/v1/videos/text2video";
/// 图生视频是可灵的另一个端点，body 多一个 `image`。
const KLING_IMAGE_PATH: &str = "/v1/videos/image2video";
const KLING_SUCCESS: &[&str] = &["succeed", "succeeded", "success", "completed", "complete"];
const KLING_FAILURE: &[&str] = &["failed", "failure", "error", "cancelled", "canceled"];

async fn kling_media(
    provider: &Provider,
    kind: MediaKind,
    model: &str,
    req: MediaRequest,
) -> Result<GeneratedMedia> {
    if kind != MediaKind::Video {
        return Err(Error::config(format!(
            "提供商「{}」按可灵形状只提供视频生成：音乐请改绑别的提供商",
            provider.name
        )));
    }
    let image = clean_text(req.image_url.as_deref());
    let path = if image.is_some() {
        KLING_IMAGE_PATH
    } else {
        KLING_TEXT_PATH
    };
    let mut body = json!({
        "model_name": model,
        "prompt": req.prompt,
        // 可灵只认字符串 "5"/"10"：给数字会被判参数错误。
        "duration": kling_duration(req.duration_secs),
        "aspect_ratio": kling_ratio(&req),
        "mode": kling_mode(model),
    });
    if let Some(image) = image {
        body["image"] = json!(image);
    }

    let url = vendor_url(provider, path, "视频生成")?;
    let raw = post_json(&url, provider, model, &body).await?;
    kling_guard(&raw)?;
    let task_id = clean_text(raw.pointer("/data/task_id").and_then(Value::as_str))
        .or_else(|| clean_text(raw.get("task_id").and_then(Value::as_str)))
        .ok_or_else(|| unknown_shape(&raw))?
        .to_string();
    kling_poll(provider, model, path, &task_id).await
}

async fn kling_poll(
    provider: &Provider,
    model: &str,
    path: &str,
    task_id: &str,
) -> Result<GeneratedMedia> {
    let url = poll_url(&vendor_url(provider, path, "视频生成")?, task_id)?;
    let mut last_status = String::new();
    for _ in 0..MAX_POLLS {
        tokio::time::sleep(POLL_INTERVAL).await;
        let raw = get_json(&url, provider, model).await?;
        kling_guard(&raw)?;
        let data = raw
            .get("data")
            .filter(|data| data.is_object())
            .unwrap_or(&raw);
        let status = data
            .get("task_status")
            .and_then(Value::as_str)
            .map(|text| text.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if KLING_SUCCESS.contains(&status.as_str()) {
            let link = clean_text(
                data.pointer("/task_result/videos/0/url")
                    .and_then(Value::as_str),
            )
            .ok_or_else(|| {
                Error::provider(format!(
                    "视频生成完成但响应里没有视频地址：{}",
                    truncate(&raw.to_string(), 500)
                ))
            })?;
            return Ok(linked_media(link.to_string(), MediaKind::Video, None, &raw));
        }
        if KLING_FAILURE.contains(&status.as_str()) {
            return Err(Error::provider(format!(
                "视频生成失败：{}",
                kling_message(&raw, data)
            )));
        }
        last_status = status;
    }
    Err(Error::provider(format!(
        "视频生成超时：约 5 分钟内任务 {task_id} 一直是 {}，稍后到服务商控制台查看结果",
        status_label(&last_status)
    )))
}

/// 可灵的错误信封：`code != 0` 时整条响应按失败处理，文案在 `message`。
fn kling_guard(raw: &Value) -> Result<()> {
    if let Some(code) = code_of(raw).filter(|code| code_failed(code)) {
        return Err(Error::provider(format!(
            "视频生成失败：{}",
            failure_message(raw, Some(&code))
        )));
    }
    Ok(())
}

fn kling_message(raw: &Value, data: &Value) -> String {
    ["task_status_msg", "status_msg", "message", "msg"]
        .iter()
        .find_map(|key| {
            data.get(*key)
                .and_then(text_of)
                .or_else(|| raw.get(*key).and_then(text_of))
        })
        .map_or_else(|| "上游未说明原因".to_string(), |text| truncate(text, 300))
}

/// 可灵只认 5 秒与 10 秒；超过 5 秒一律按 10 秒要。
fn kling_duration(secs: Option<u32>) -> &'static str {
    match secs {
        Some(secs) if secs > 5 => "10",
        _ => "5",
    }
}

fn kling_ratio(req: &MediaRequest) -> String {
    if let Some(ratio) = clean_text(req.ratio.as_deref()) {
        if ["16:9", "9:16", "1:1"].contains(&ratio) {
            return ratio.to_string();
        }
    }
    clean_text(req.size.as_deref())
        .and_then(ratio_of_size)
        .unwrap_or("16:9")
        .to_string()
}

/// `mode` 只有 `std` / `pro` 两档：模型名带 `pro` 就走专业档。
fn kling_mode(model: &str) -> &'static str {
    if model.to_ascii_lowercase().contains("pro") {
        "pro"
    } else {
        "std"
    }
}

// ---------------------------------------------------------------------------
// 三种新形状共用的结果归一
// ---------------------------------------------------------------------------

/// `1280x720` → `16:9`；只分横 / 竖 / 方三档，其余交给调用方的默认值。
fn ratio_of_size(size: &str) -> Option<&'static str> {
    let (width, height) = size.split_once(['x', 'X'])?;
    let width: f64 = width.trim().parse().ok()?;
    let height: f64 = height.trim().parse().ok()?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let ratio = width / height;
    Some(if ratio > 1.2 {
        "16:9"
    } else if ratio < 0.83 {
        "9:16"
    } else {
        "1:1"
    })
}

/// 认得的媒体后缀；只认这些，避免把 `api.example.com` 的 `.com` 当扩展名。
const MEDIA_EXTS: &[&str] = &[
    "mp3", "mp4", "wav", "m4a", "ogg", "opus", "flac", "aac", "webm", "mov",
];

fn ext_of_mime(mime: &str) -> Option<&'static str> {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    Some(match mime.as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/aac" => "aac",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        _ => return None,
    })
}

fn ext_of_link(link: &str) -> Option<&'static str> {
    let path = link.split(['?', '#']).next().unwrap_or(link);
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    MEDIA_EXTS.iter().copied().find(|known| *known == ext)
}

/// 扩展名：Content-Type 最权威，其次 URL 后缀，最后按类别兜底。
fn ext_from(link: Option<&str>, content_type: Option<&str>, kind: MediaKind) -> Option<String> {
    content_type
        .and_then(ext_of_mime)
        .or_else(|| link.and_then(ext_of_link))
        .map_or_else(
            || Some(kind.default_ext().to_string()),
            |ext| Some(ext.to_string()),
        )
}

fn mime_from(content_type: Option<&str>, ext: Option<&str>, kind: MediaKind) -> Option<String> {
    if let Some(mime) = clean_text(content_type) {
        return Some(mime.to_string());
    }
    let mime = match ext {
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("m4a") => "audio/mp4",
        Some("ogg") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("flac") => "audio/flac",
        Some("aac") => "audio/aac",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        _ => kind.default_mime(),
    };
    Some(mime.to_string())
}

/// 只有外链的结果：`ext`/`mime` 按链接与响应头补齐，别让落盘层再猜一次。
fn linked_media(
    link: String,
    kind: MediaKind,
    content_type: Option<&str>,
    raw: &Value,
) -> GeneratedMedia {
    let ext = ext_from(Some(&link), content_type, kind);
    GeneratedMedia {
        url: Some(link),
        bytes: None,
        mime: mime_from(content_type, ext.as_deref(), kind),
        ext,
        meta: meta_of(raw),
    }
}

/// 上游 404：Suno 的查询路径存在两种中转实现，靠这个判断要不要换路径。
fn is_not_found(err: &Error) -> bool {
    matches!(
        err,
        Error::Upstream(failure)
            if failure.status == Some(404) || failure.kind == FailureKind::NotFound
    )
}

/// 超时文案里的状态：没收到过状态就给「未完成」。
fn status_label(status: &str) -> &str {
    if status.is_empty() {
        "未完成"
    } else {
        status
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

/// 出网鉴权：中转站一律 Bearer，Google 原生（Veo）只认 `x-goog-api-key`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Auth {
    /// `Authorization: Bearer {api_key}`。
    Bearer,
    /// `x-goog-api-key: {api_key}`。
    GoogleKey,
}

fn with_auth(
    request: reqwest::RequestBuilder,
    provider: &Provider,
    auth: Auth,
) -> reqwest::RequestBuilder {
    let key = provider.api_key.as_deref().unwrap_or_default().trim();
    match auth {
        Auth::Bearer => request.bearer_auth(key),
        Auth::GoogleKey => request.header("x-goog-api-key", key),
    }
}

pub(crate) async fn post_json(
    url: &reqwest::Url,
    provider: &Provider,
    model: &str,
    body: &Value,
) -> Result<Value> {
    post_json_with(url, provider, model, body, Auth::Bearer).await
}

async fn post_json_with(
    url: &reqwest::Url,
    provider: &Provider,
    model: &str,
    body: &Value,
    auth: Auth,
) -> Result<Value> {
    let request = http_client()
        .post(url.clone())
        .header("content-type", "application/json")
        .json(body);
    let response = tokio::time::timeout(
        SUBMIT_TIMEOUT,
        apply_headers(with_auth(request, provider, auth), provider).send(),
    )
    .await
    .map_err(|_| Error::provider("媒体生成提交超时：120 秒内没有等到响应"))?
    .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;
    finish(response, provider, model).await
}

async fn get_json(url: &reqwest::Url, provider: &Provider, model: &str) -> Result<Value> {
    get_json_with(url, provider, model, Auth::Bearer).await
}

async fn get_json_with(
    url: &reqwest::Url,
    provider: &Provider,
    model: &str,
    auth: Auth,
) -> Result<Value> {
    let request = http_client().get(url.clone());
    let response = tokio::time::timeout(
        POLL_TIMEOUT,
        apply_headers(with_auth(request, provider, auth), provider).send(),
    )
    .await
    .map_err(|_| Error::provider("媒体生成轮询超时：60 秒内没有等到响应"))?
    .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;
    finish(response, provider, model).await
}

/// 下载产物字节（Veo 的 mp4、图生视频的首帧图），返回 `(字节, Content-Type)`。
async fn fetch_binary(
    provider: &Provider,
    model: &str,
    link: &str,
    auth: Auth,
    what: &str,
) -> Result<(Vec<u8>, Option<String>)> {
    let parsed = reqwest::Url::parse(link)
        .map_err(|_| Error::config(format!("{what}地址不是合法 URL：{}", truncate(link, 200))))?;
    // Google 生成物常放在另一个存储域名上，只有同主机才跟着带密钥。
    let request = if same_host(&parsed, provider) {
        with_auth(http_client().get(parsed), provider, auth)
    } else {
        http_client().get(parsed)
    };
    let mut response =
        tokio::time::timeout(SUBMIT_TIMEOUT, apply_headers(request, provider).send())
            .await
            .map_err(|_| Error::provider(format!("{what}下载超时：120 秒内没有等到响应")))?
            .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;
    ensure_ok(&mut response, &provider.name, model).await?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase);
    let bytes = tokio::time::timeout(SUBMIT_TIMEOUT, response.bytes())
        .await
        .map_err(|_| Error::provider(format!("{what}读取超时：120 秒内没读完响应体")))?
        .map_err(|err| Error::from(classify_reqwest_error(&err, &provider.name, model)))?;
    Ok((bytes.to_vec(), content_type))
}

fn same_host(url: &reqwest::Url, provider: &Provider) -> bool {
    reqwest::Url::parse(&base_of(provider))
        .ok()
        .is_some_and(|base| base.host_str() == url.host_str())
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
