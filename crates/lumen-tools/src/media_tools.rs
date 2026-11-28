//! 生成类工具：图像 / 音乐 / 语音 / 视频。
//!
//! 三者都是「读能力模型绑定 → 调适配器 → 落盘 → 排版返回」，差别只在参数与文案，
//! 所以共用一套骨架（[`binding_for`] / [`save_asset`]），避免三份几乎相同的胶水代码。
//!
//! 工具只认「能力模型」这个入口：用户在「设置 → 能力模型」里绑定哪个模型，
//! 就打到哪家提供商，与对话路由完全解耦。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{ModelModality, Provider, ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use lumen_llm::image::{generate_images, ImageRequest};
use lumen_llm::media::{generate_media, GeneratedMedia, MediaKind, MediaRequest};
use lumen_llm::speech::{generate_speech, SpeechRequest};
use serde_json::{json, Value};

use crate::{
    arg_i64, arg_str, bool_prop, integer_prop, object_schema, require_str, string_prop, Tool,
    ToolContext, ToolOutput, ToolRegistry,
};

/// 图像张数上限：一次 4 张已经够排版，再多只是烧钱。
const MAX_IMAGES: i64 = 4;
/// 生成物统一落在工作区的这个子目录，方便用户找、也方便后续工具引用。
const GENERATED_DIR: &str = "generated";

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(ImageGenerate));
    reg.register(Arc::new(MusicGenerate));
    reg.register(Arc::new(VideoGenerate));
    reg.register(Arc::new(AudioGenerate));
}

// ---------------------------------------------------------------------------
// 图像
// ---------------------------------------------------------------------------

struct ImageGenerate;

fn image_spec() -> ToolSpec {
    ToolSpec {
        name: "image_generate".to_string(),
        description: "用「设置 → 能力模型 → 图像模型」里绑定的模型生成图片。图片会保存到工作区 generated/ 目录，返回文件路径（上游只回外链时返回 URL）。".to_string(),
        parameters: object_schema(
            json!({
                "prompt": string_prop("画面描述：主体、风格、构图、光线，越具体越好"),
                "size": string_prop("尺寸，例如 1024x1024；留空由模型决定"),
                "aspect_ratio": string_prop("画幅比例，例如 16:9 / 1:1 / 9:16；留空由模型决定"),
                "format": string_prop("输出格式：png 或 jpeg；留空由模型决定"),
                "count": integer_prop("生成张数，1–4，默认 1"),
            }),
            &["prompt"],
        ),
        read_only: false,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

#[async_trait]
impl Tool for ImageGenerate {
    fn spec(&self) -> ToolSpec {
        image_spec()
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let prompt = require_str(&args, &["prompt"])?;
        // 先校验数量再读设置：参数错误不该依赖用户是否绑过模型。
        let count = arg_i64(&args, &["count", "n"], 1);
        if !(1..=MAX_IMAGES).contains(&count) {
            return Err(Error::bad_request(format!(
                "count 只支持 1–{MAX_IMAGES}，收到 {count}"
            )));
        }
        let size = clean_opt(arg_str(&args, &["size"]));
        let aspect_ratio = clean_opt(arg_str(&args, &["aspect_ratio", "ratio"]));
        let format = clean_opt(arg_str(&args, &["format"]));

        let (provider, model_id) = binding_for(ctx, ModelModality::Image).await?;
        let images = generate_images(
            &provider,
            &model_id,
            ImageRequest {
                prompt: prompt.clone(),
                size,
                count: u32::try_from(count).unwrap_or(1),
                aspect_ratio,
                format,
            },
        )
        .await?;

        let mut lines = vec![format!(
            "已生成 {} 张图像（{} / {model_id}）",
            images.len(),
            provider.name
        )];
        let mut entries = Vec::with_capacity(images.len());
        for (index, image) in images.into_iter().enumerate() {
            if let Some(bytes) = image.bytes {
                let mime = image.mime.unwrap_or_else(|| "image/png".to_string());
                let path = save_asset(ctx, &bytes, &mime, None, &prompt, index).await?;
                lines.push(format!(
                    "{}. 保存到 {path}（{}）",
                    index + 1,
                    human_size(bytes.len())
                ));
                entries.push(json!({ "path": path, "mime": mime, "bytes": bytes.len() }));
            } else if let Some(url) = image.url {
                lines.push(format!("{}. 图片地址 {url}", index + 1));
                entries.push(json!({ "url": url }));
            } else {
                // 适配器已过滤空结果，这里只是不吞掉计数。
                lines.push(format!("{}. 上游没有返回图片内容", index + 1));
            }
        }
        Ok(ToolOutput::ok(lines.join("\n")).with_display(json!({
            "model": model_id,
            "provider": provider.name,
            "images": entries,
        })))
    }
}

// ---------------------------------------------------------------------------
// 音乐 / 视频
// ---------------------------------------------------------------------------

struct MusicGenerate;

fn music_spec() -> ToolSpec {
    ToolSpec {
        name: "music_generate".to_string(),
        description: "用「设置 → 能力模型 → 音乐模型」里绑定的模型生成音乐：给提示词可加歌词。结果保存到工作区 generated/ 目录或返回下载地址。".to_string(),
        parameters: object_schema(
            json!({
                "prompt": string_prop("音乐风格与氛围描述，例如「city pop、女声、复古合成器」"),
                "lyrics": string_prop("歌词：留空则由模型自己写；支持用\\n分段"),
                "duration": integer_prop("时长（秒），5–300；留空由模型决定"),
            }),
            &["prompt"],
        ),
        read_only: false,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

#[async_trait]
impl Tool for MusicGenerate {
    fn spec(&self) -> ToolSpec {
        music_spec()
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let prompt = require_str(&args, &["prompt"])?;
        let lyrics = clean_opt(arg_str(&args, &["lyrics", "text"]));
        let duration = duration_arg(&args, 5, 300)?;

        let (provider, model_id) = binding_for(ctx, ModelModality::Music).await?;
        let media = generate_media(
            &provider,
            MediaKind::Music,
            &model_id,
            MediaRequest {
                prompt: prompt.clone(),
                duration_secs: duration,
                size: None,
                lyrics,
                ..Default::default()
            },
        )
        .await?;
        render_media(ctx, MediaKind::Music, &provider, &model_id, media, &prompt).await
    }
}

struct VideoGenerate;

fn video_spec() -> ToolSpec {
    ToolSpec {
        name: "video_generate".to_string(),
        description: "用「设置 → 能力模型 → 视频模型」里绑定的模型生成视频片段：结果保存到工作区 generated/ 目录或返回下载地址。".to_string(),
        parameters: object_schema(
            json!({
                "prompt": string_prop("画面描述：镜头运动、主体、场景、风格"),
                "duration": integer_prop("时长（秒），1–60；留空由模型决定"),
                "size": string_prop("分辨率，例如 1280x720；留空由模型决定（MiniMax 认 480P / 768P / 2K）"),
                "resolution": string_prop("清晰度档位：480P / 768P / 2K（MiniMax H3 用这个而不是 size）"),
                "ratio": string_prop("画幅比例，例如 16:9 / 9:16 / 1:1；文生视频不能留 adaptive"),
                "image_url": string_prop("首帧图片 URL：给了就是图生视频"),
                "generate_audio": bool_prop("是否带音轨（MiniMax 默认 true）"),
            }),
            &["prompt"],
        ),
        read_only: false,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

#[async_trait]
impl Tool for VideoGenerate {
    fn spec(&self) -> ToolSpec {
        video_spec()
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let prompt = require_str(&args, &["prompt"])?;
        let duration = duration_arg(&args, 1, 60)?;
        let size = clean_opt(arg_str(&args, &["size"]));
        let resolution = clean_opt(arg_str(&args, &["resolution"]));
        let ratio = clean_opt(arg_str(&args, &["ratio", "aspect_ratio"]));
        let image_url = clean_opt(arg_str(&args, &["image_url", "first_frame_url"]));
        let generate_audio = args.get("generate_audio").and_then(Value::as_bool);

        let (provider, model_id) = binding_for(ctx, ModelModality::Video).await?;
        let media = generate_media(
            &provider,
            MediaKind::Video,
            &model_id,
            MediaRequest {
                prompt: prompt.clone(),
                duration_secs: duration,
                size,
                lyrics: None,
                ratio,
                resolution,
                image_url,
                generate_audio,
            },
        )
        .await?;
        render_media(ctx, MediaKind::Video, &provider, &model_id, media, &prompt).await
    }
}

// ---------------------------------------------------------------------------
// 语音
// ---------------------------------------------------------------------------

struct AudioGenerate;

fn audio_spec() -> ToolSpec {
    ToolSpec {
        name: "audio_generate".to_string(),
        description: "用「设置 → 能力模型 → 语音模型」里绑定的模型把文字读成音频（TTS）。音频保存到工作区 generated/ 目录，返回文件路径。".to_string(),
        parameters: object_schema(
            json!({
                "text": string_prop("要朗读的文字：句子之间用标点断句，长文会被上游截断"),
                "voice": string_prop("音色 id，例如 MiniMax 的 female-shaonv / male-qn-qingse，或 OpenAI 的 alloy / verse；留空用上游默认"),
                "format": string_prop("音频格式：mp3 / wav / flac / ogg；留空用上游默认"),
            }),
            &["text"],
        ),
        read_only: false,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

#[async_trait]
impl Tool for AudioGenerate {
    fn spec(&self) -> ToolSpec {
        audio_spec()
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let text = require_str(&args, &["text", "prompt"])?;
        if text.trim().is_empty() {
            return Err(Error::bad_request("text 不能为空白"));
        }
        let voice = clean_opt(arg_str(&args, &["voice", "voice_id"]));
        let format = clean_opt(arg_str(&args, &["format"]));

        let (provider, model_id) = binding_for(ctx, ModelModality::Audio).await?;
        let media = generate_speech(
            &provider,
            &model_id,
            SpeechRequest {
                text: text.clone(),
                voice,
                format,
            },
        )
        .await?;
        // 文件名用正文前若干字做种子，方便在 generated/ 里认出是哪一句。
        let seed: String = text.chars().take(24).collect();
        render_asset(
            ctx,
            "语音",
            "audio/mpeg",
            &provider,
            &model_id,
            media,
            &seed,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// 公共骨架
// ---------------------------------------------------------------------------

/// 从能力模型绑定里解析出「提供商 + 模型」。错误文案直接指向要改设置的地方。
async fn binding_for(ctx: &ToolContext, modality: ModelModality) -> Result<(Provider, String)> {
    let settings = ctx.store.app_settings().await?;
    let reference = settings
        .capabilities
        .slot(modality)
        .cloned()
        .ok_or_else(|| {
            Error::config(format!(
                "还没有绑定{}模型：到「设置 → 能力模型 → {}模型」里选一个",
                modality.label(),
                modality.label()
            ))
        })?;
    let provider = ctx.store.get_provider(&reference.provider_id).await?;
    if !provider.enabled {
        return Err(Error::config(format!(
            "{}提供商「{}」已停用：到「设置 → 提供商」重新启用，或换个能力模型绑定",
            modality.label(),
            provider.name
        )));
    }
    Ok((provider, reference.model_id))
}

async fn render_media(
    ctx: &ToolContext,
    kind: MediaKind,
    provider: &Provider,
    model_id: &str,
    media: GeneratedMedia,
    prompt: &str,
) -> Result<ToolOutput> {
    let label = match kind {
        MediaKind::Music => "音乐",
        MediaKind::Video => "视频",
    };
    render_asset(
        ctx,
        label,
        kind.default_mime(),
        provider,
        model_id,
        media,
        prompt,
    )
    .await
}

/// 落盘 + 排版：图像/音乐/语音/视频共用。`fallback_mime` 只在裸字节没带类型时兜底。
async fn render_asset(
    ctx: &ToolContext,
    label: &str,
    fallback_mime: &str,
    provider: &Provider,
    model_id: &str,
    media: GeneratedMedia,
    prompt: &str,
) -> Result<ToolOutput> {
    let mut lines = vec![format!("已生成{label}（{} / {model_id}）", provider.name)];
    let mut display = json!({
        "model": model_id,
        "provider": provider.name,
        "meta": media.meta,
    });
    if let Some(bytes) = media.bytes {
        let mime = media.mime.unwrap_or_else(|| fallback_mime.to_string());
        let ext = media.ext.clone();
        let path = save_asset(ctx, &bytes, &mime, ext.as_deref(), prompt, 0).await?;
        lines.push(format!("保存到 {path}（{}）", human_size(bytes.len())));
        display["path"] = json!(path);
        display["mime"] = json!(mime);
        display["bytes"] = json!(bytes.len());
    } else if let Some(url) = media.url {
        lines.push(format!("下载地址 {url}"));
        display["url"] = json!(url);
    } else {
        return Err(Error::provider(format!(
            "{label}生成响应里既没有文件内容也没有下载地址"
        )));
    }
    Ok(ToolOutput::ok(lines.join("\n")).with_display(display))
}

/// 把生成物写到 `工作区/generated/<时间戳>-<短哈希>.<ext>`，返回工作区相对路径。
///
/// 写盘失败直接把错误抛给模型：静默丢弃字节会让用户以为「生成成功但没有文件」。
async fn save_asset(
    ctx: &ToolContext,
    bytes: &[u8],
    mime: &str,
    ext: Option<&str>,
    seed: &str,
    index: usize,
) -> Result<String> {
    let dir = ctx.workspace.join(GENERATED_DIR);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|err| Error::tool(format!("无法创建生成目录 {}：{err}", dir.display())))?;
    let ext = ext
        .map(sanitize_ext)
        .unwrap_or_else(|| extension_for(mime).to_string());
    let file = dir.join(format!(
        "{}-{}.{ext}",
        timestamp(),
        short_hash(seed, index, bytes.len())
    ));
    tokio::fs::write(&file, bytes)
        .await
        .map_err(|err| Error::tool(format!("写入 {} 失败：{err}", file.display())))?;
    Ok(relative_path(&ctx.workspace, &file))
}

fn relative_path(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 上游给的扩展名来自 JSON，落盘前只放行 `[a-z0-9]{1,5}`。
fn sanitize_ext(ext: &str) -> String {
    let trimmed: String = ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(5)
        .collect();
    if trimmed.is_empty() {
        "bin".to_string()
    } else {
        trimmed
    }
}

/// MIME → 扩展名；认不出来就 `.bin`，宁可给个奇怪后缀也不要瞎猜格式。
fn extension_for(mime: &str) -> &'static str {
    let mime = mime.split(';').next().unwrap_or(mime).trim();
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/ogg" => "ogg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        _ => "bin",
    }
}

fn timestamp() -> String {
    // 本地时间更贴近用户感知（文件名是拿来翻的，不是拿来排序的）。
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// 短哈希只为避免同秒内多次生成互相覆盖，不做内容寻址，所以用默认 SipHash 就够。
fn short_hash(seed: &str, index: usize, len: usize) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    index.hash(&mut hasher);
    len.hash(&mut hasher);
    format!("{:08x}", hasher.finish() as u32)
}

fn human_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// 时长参数：缺省 → None（交给上游默认），给了就按区间校验，避免到上游才 400。
fn duration_arg(args: &Value, min: i64, max: i64) -> Result<Option<u32>> {
    let value = arg_i64(args, &["duration", "duration_secs"], -1);
    if value < 0 {
        return Ok(None);
    }
    if !(min..=max).contains(&value) {
        return Err(Error::bad_request(format!(
            "duration 只支持 {min}–{max} 秒，收到 {value}"
        )));
    }
    Ok(Some(u32::try_from(value).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::config::AppConfig;
    use lumen_store::Store;

    fn ctx() -> ToolContext {
        let store = Store::open(Path::new(":memory:")).expect("内存库");
        let dir = std::env::temp_dir().join(format!("lumen-gen-tools-{}", std::process::id()));
        let config = AppConfig::resolve(Some(dir), None).expect("配置");
        ToolContext::new(store, config, "s_test")
    }

    #[tokio::test]
    async fn unbound_image_capability_points_to_settings() {
        let err = ImageGenerate
            .call(&ctx(), json!({ "prompt": "一只在窗台上打盹的橘猫" }))
            .await
            .expect_err("未绑定能力模型必须报错");
        assert_eq!(err.code(), "config_error");
        let text = err.to_string();
        assert!(text.contains("能力模型"), "文案：{text}");
        assert!(text.contains("图像"), "文案：{text}");
    }

    #[tokio::test]
    async fn image_count_out_of_range_is_bad_request() {
        let err = ImageGenerate
            .call(&ctx(), json!({ "prompt": "猫", "count": 9 }))
            .await
            .expect_err("count 越界必须报错");
        assert_eq!(err.code(), "bad_request");
        assert!(err.to_string().contains("1–4"), "文案：{err}");
    }

    #[tokio::test]
    async fn media_duration_out_of_range_is_bad_request() {
        let music = MusicGenerate
            .call(&ctx(), json!({ "prompt": "lofi", "duration": 900 }))
            .await
            .expect_err("音乐时长越界必须报错");
        assert_eq!(music.code(), "bad_request");
        assert!(music.to_string().contains("5–300"), "文案：{music}");

        let video = VideoGenerate
            .call(&ctx(), json!({ "prompt": "海浪", "duration": 0 }))
            .await
            .expect_err("视频时长越界必须报错");
        assert!(video.to_string().contains("1–60"), "文案：{video}");
    }

    #[test]
    fn specs_are_write_tools_with_required_prompt() {
        for spec in [image_spec(), music_spec(), video_spec(), audio_spec()] {
            assert!(!spec.read_only, "{} 会写文件", spec.name);
            assert!(!spec.dangerous, "{} 不碰系统", spec.name);
            assert!(matches!(spec.source, ToolSource::Builtin));
            let required = spec.parameters["required"].as_array().expect("required");
            // 语音的必填参数叫 text（它不是「描述」而是正文），其余三个是 prompt。
            let expected = if spec.name == "audio_generate" {
                json!("text")
            } else {
                json!("prompt")
            };
            assert_eq!(required, &vec![expected], "{}", spec.name);
        }
    }

    #[tokio::test]
    async fn unbound_audio_capability_points_to_settings() {
        let err = AudioGenerate
            .call(&ctx(), json!({ "text": "你好，世界" }))
            .await
            .expect_err("未绑定语音模型必须报错");
        assert_eq!(err.code(), "config_error");
        assert!(err.to_string().contains("语音"), "文案：{err}");
    }

    #[test]
    fn upstream_extension_is_sanitized() {
        assert_eq!(sanitize_ext(".MP3"), "mp3");
        assert_eq!(sanitize_ext("../../etc/passwd"), "etcpa");
        assert_eq!(sanitize_ext("   "), "bin");
        assert_eq!(sanitize_ext("mp4"), "mp4");
    }

    #[test]
    fn generated_files_keep_known_extensions_only() {
        assert_eq!(extension_for("image/png"), "png");
        assert_eq!(extension_for("image/jpeg; charset=binary"), "jpg");
        assert_eq!(extension_for("audio/mpeg"), "mp3");
        assert_eq!(extension_for("application/x-weird"), "bin");
    }
}
