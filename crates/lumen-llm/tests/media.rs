//! 音乐 / 视频「提交 → 轮询」的本地回放：同步结果、pending 轮询、失败状态与
//! 无法识别的响应。
//!
//! 轮询间隔是 3 秒，所以 pending 用例会真的等一次 sleep——用真实时序换
//! 「不需要在生产代码里加测试开关」。

use lumen_core::models::{Provider, ProviderKind};
use lumen_llm::media::{
    generate_media, protocol, protocol_for, GenProtocol, MediaKind, MediaRequest,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// 读完一个请求（含 body）并返回原始文本。
async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let read = socket.read(&mut buf).await.expect("读请求");
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..read]);
        let text = String::from_utf8_lossy(&raw).to_string();
        if let Some(split) = text.find("\r\n\r\n") {
            let header_len = split + 4;
            let length = text[..split]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if raw.len() >= header_len + length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&raw).to_string()
}

/// 起一个按顺序回放的假服务器：第 i 次连接回第 i 个响应。
async fn serve_sequence(responses: Vec<String>) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let port = listener.local_addr().expect("地址").port();
    let handle = tokio::spawn(async move {
        let mut requests = Vec::with_capacity(responses.len());
        for response in responses {
            let (mut socket, _) = listener.accept().await.expect("接受连接");
            requests.push(read_request(&mut socket).await);
            socket.write_all(response.as_bytes()).await.expect("写响应");
            socket.flush().await.ok();
        }
        requests
    });
    (port, handle)
}

fn json_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// 非 200 响应：用来验证「轮询偶发 5xx 要重试」。
fn http_error(status: u16, reason: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// 同上，但响应里可能要写回放端口（Veo 的下载地址就指向假服务器自己）。
async fn serve_with<F>(build: F) -> (u16, tokio::task::JoinHandle<Vec<String>>)
where
    F: FnOnce(u16) -> Vec<String>,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let port = listener.local_addr().expect("地址").port();
    let responses = build(port);
    let handle = tokio::spawn(async move {
        let mut requests = Vec::with_capacity(responses.len());
        for response in responses {
            let (mut socket, _) = listener.accept().await.expect("接受连接");
            requests.push(read_request(&mut socket).await);
            socket.write_all(response.as_bytes()).await.expect("写响应");
            socket.flush().await.ok();
        }
        requests
    });
    (port, handle)
}

/// 二进制响应：Veo 的 mp4 下载拿的不是 JSON。
fn binary_response(content_type: &str, body: &[u8]) -> String {
    let mut raw = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    String::from_utf8(raw).expect("响应是 UTF-8")
}

fn provider(kind: ProviderKind, base_url: String) -> Provider {
    Provider {
        id: "prov_test".into(),
        name: "Test".into(),
        kind,
        base_url,
        api_key: Some("sk-test".into()),
        headers: Default::default(),
        enabled: true,
        models: Vec::new(),
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
    }
}

fn request(prompt: &str) -> MediaRequest {
    MediaRequest {
        prompt: prompt.to_string(),
        duration_secs: None,
        size: None,
        lyrics: None,
        ..Default::default()
    }
}

#[tokio::test]
async fn music_submit_returns_result_immediately() {
    let body =
        r#"{"id":"job-1","status":"succeeded","data":[{"url":"https://cdn.test/song.mp3"}]}"#;
    let (port, handle) = serve_sequence(vec![json_response(body)]).await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Music,
        "music-1",
        MediaRequest {
            prompt: "city pop".into(),
            duration_secs: Some(30),
            size: None,
            lyrics: Some("霓虹下的街".into()),
            ..Default::default()
        },
    )
    .await
    .expect("生成成功");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/song.mp3"));
    assert!(media.bytes.is_none());
    assert_eq!(media.meta["status"], "succeeded");

    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 1, "同步结果不该再轮询");
    let raw = &requests[0];
    assert!(
        raw.starts_with("POST /v1/music/generations "),
        "实际请求：{raw}"
    );
    assert!(raw.contains("\"model\":\"music-1\""), "请求体：{raw}");
    assert!(raw.contains("\"prompt\":\"city pop\""), "请求体：{raw}");
    assert!(raw.contains("\"duration\":30"), "请求体：{raw}");
    assert!(raw.contains("\"lyrics\":\"霓虹下的街\""), "请求体：{raw}");
}

#[tokio::test]
async fn video_pending_is_polled_until_completed() {
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"id":"task-42","status":"queued"}"#),
        json_response(
            r#"{"id":"task-42","status":"completed","data":[{"video_url":"https://cdn.test/clip.mp4"}]}"#,
        ),
    ])
    .await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Video,
        "video-1",
        MediaRequest {
            prompt: "海浪拍打礁石".into(),
            duration_secs: Some(5),
            size: Some("1280x720".into()),
            lyrics: None,
            ..Default::default()
        },
    )
    .await
    .expect("轮询成功");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/clip.mp4"));
    assert_eq!(media.meta["status"], "completed");

    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 2, "应该提交一次 + 轮询一次");
    assert!(
        requests[0].starts_with("POST /v1/videos/generations "),
        "提交请求：{}",
        requests[0]
    );
    assert!(
        requests[0].contains("\"size\":\"1280x720\""),
        "请求体：{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("GET /v1/videos/generations/task-42 "),
        "轮询请求：{}",
        requests[1]
    );
}

#[tokio::test]
async fn failed_status_reports_upstream_message() {
    let body =
        r#"{"task_id":"task-9","status":"failed","error":{"message":"提示词未通过内容审核"}}"#;
    let (port, _handle) = serve_sequence(vec![json_response(body)]).await;

    let err = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Music,
        "music-1",
        request("随便写首歌"),
    )
    .await
    .expect_err("failed 状态必须报错");
    assert_eq!(err.code(), "provider_error");
    let text = err.to_string();
    assert!(text.contains("音乐生成失败"), "错误文案：{text}");
    assert!(text.contains("提示词未通过内容审核"), "错误文案：{text}");
}

#[tokio::test]
async fn unknown_shape_reports_truncated_raw_body() {
    let (port, _handle) =
        serve_sequence(vec![json_response(r#"{"ok":true,"weird":"shape"}"#)]).await;
    let err = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Video,
        "video-1",
        request("日落"),
    )
    .await
    .expect_err("无法识别的响应必须报错");
    let text = err.to_string();
    assert!(text.contains("无法识别的生成响应"), "错误文案：{text}");
    assert!(text.contains("weird"), "错误文案应带原文：{text}");
}

#[tokio::test]
async fn non_openai_provider_is_config_error() {
    // Anthropic 类别 + 普通模型名：既不是 MiniMax、也不命中 Suno/Veo/可灵的 base 规则，
    // 落到 OpenAI 兼容形状，而那个形状只接受 open_ai 类别。
    let err = generate_media(
        &provider(ProviderKind::Anthropic, "http://127.0.0.1:1".into()),
        MediaKind::Video,
        "music-1",
        request("日落"),
    )
    .await
    .expect_err("非 OpenAI 兼容提供商必须报配置错误");
    assert_eq!(err.code(), "config_error");
    assert!(err.to_string().contains("open_ai"), "错误文案：{err}");
}

// ---------------------------------------------------------------------------
// 厂商字段形状：Suno / Veo / Kling 与轮询重试
// ---------------------------------------------------------------------------

#[tokio::test]
async fn suno_style_audio_url_is_recognised() {
    let body = r#"{"id":"abc","status":"completed","audio_url":"https://x/y.mp3"}"#;
    let (port, handle) = serve_sequence(vec![json_response(body)]).await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Music,
        "music-1",
        request("city pop"),
    )
    .await
    .expect("Suno 风格应能直接取到 audio_url");

    assert_eq!(media.url.as_deref(), Some("https://x/y.mp3"));
    assert!(media.bytes.is_none());
    assert_eq!(media.meta["status"], "completed");
    assert_eq!(
        handle.await.expect("服务器任务").len(),
        1,
        "同步结果不该再轮询"
    );
}

#[tokio::test]
async fn done_flag_yields_inline_bytes_without_status() {
    // 有的兼容站没有 status 字符串，只有布尔 done，视频放在
    // response.videos[0].bytesBase64Encoded；`aGVsbG8=` 是 "hello"。
    // 模型名特意不带 `veo` 前缀：这条走的是通用 OpenAI 兼容分支，不是 Veo 形状。
    let body = r#"{"name":"operations/1","done":true,"response":{"videos":[{"bytesBase64Encoded":"aGVsbG8=","mimeType":"video/mp4"}]}}"#;
    let (port, handle) = serve_sequence(vec![json_response(body)]).await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Video,
        "vertex-1",
        request("海浪"),
    )
    .await
    .expect("done=true 应视为成功");

    assert!(media.url.is_none(), "内联结果不该被当成外链");
    assert_eq!(media.bytes.as_deref(), Some(&b"hello"[..]));
    assert_eq!(media.mime.as_deref(), Some("video/mp4"));
    assert_eq!(
        media.meta["response"]["videos"][0]["bytesBase64Encoded"], "<base64 已省略>",
        "meta 里不该带原始 base64"
    );
    assert_eq!(
        handle.await.expect("服务器任务").len(),
        1,
        "done=true 不该再轮询"
    );
}

#[tokio::test]
async fn kling_style_task_result_nested_url_is_recognised() {
    let body = r#"{"code":0,"data":{"task_id":"t1","task_status":"succeed","task_result":{"videos":[{"url":"https://cdn.test/kling.mp4"}]}}}"#;
    let (port, handle) = serve_sequence(vec![json_response(body)]).await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Video,
        "kling-1",
        request("霓虹夜市"),
    )
    .await
    .expect("Kling 的 data.task_result.videos[0].url 应能取到");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/kling.mp4"));
    assert!(media.bytes.is_none());
    assert_eq!(media.meta["code"], 0);
    assert_eq!(
        handle.await.expect("服务器任务").len(),
        1,
        "code=0 且带回结果时不该再轮询"
    );
}

#[tokio::test]
async fn poll_retries_once_after_502() {
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"id":"task-r","status":"processing"}"#),
        http_error(502, "Bad Gateway", r#"{"error":{"message":"upstream hiccup"}}"#),
        json_response(
            r#"{"id":"task-r","status":"completed","data":{"video_url":"https://cdn.test/retry.mp4"}}"#,
        ),
    ])
    .await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Video,
        "video-1",
        request("雨夜街道"),
    )
    .await
    .expect("一次 502 不该把任务判失败");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/retry.mp4"));
    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 3, "提交 + 502 轮询 + 重试轮询");
    assert!(
        requests[1].starts_with("GET /v1/videos/generations/task-r "),
        "第一次轮询：{}",
        requests[1]
    );
    assert!(
        requests[2].starts_with("GET /v1/videos/generations/task-r "),
        "重试仍在同一个任务地址：{}",
        requests[2]
    );
}

#[tokio::test]
async fn failed_status_reports_failure_reason() {
    let body = r#"{"id":"t-fail","status":"failed","failure_reason":"音色克隆需要先实名认证"}"#;
    let (port, _handle) = serve_sequence(vec![json_response(body)]).await;

    let err = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Music,
        "music-1",
        request("写首歌"),
    )
    .await
    .expect_err("failed 状态必须报错");
    let text = err.to_string();
    assert!(text.contains("音乐生成失败"), "错误文案：{text}");
    assert!(text.contains("音色克隆需要先实名认证"), "错误文案：{text}");
}

#[tokio::test]
async fn non_zero_envelope_code_is_failure_with_message() {
    let body = r#"{"code":1001,"message":"账户余额不足"}"#;
    let (port, _handle) = serve_sequence(vec![json_response(body)]).await;

    let err = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Video,
        "video-1",
        request("日出"),
    )
    .await
    .expect_err("code 非 0 必须报错");
    let text = err.to_string();
    assert!(text.contains("视频生成失败"), "错误文案：{text}");
    assert!(text.contains("账户余额不足"), "错误文案：{text}");
}

#[tokio::test]
async fn unknown_status_string_keeps_polling() {
    // 厂商各自发明状态名：不认识的字符串当「进行中」，不能当成功也不能当失败。
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"id":"task-u","status":"grooving"}"#),
        json_response(
            r#"{"id":"task-u","status":"succeeded","data":{"audio_url":"https://cdn.test/late.mp3"}}"#,
        ),
    ])
    .await;

    let media = generate_media(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        MediaKind::Music,
        "music-1",
        request("late night jazz"),
    )
    .await
    .expect("未知状态应继续轮询到成功");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/late.mp3"));
    assert_eq!(handle.await.expect("服务器任务").len(), 2, "应再轮询一次");
}

// ---------------------------------------------------------------------------
// Suno 形状：`wait_audio: true` 同步回结果，不认 id 时才轮询
// ---------------------------------------------------------------------------

#[tokio::test]
async fn suno_sync_result_skips_polling() {
    // 中转站最常见的一种：等音频就绪后直接给 audio_url，没有二次查询。
    let body = r#"[{"id":"clip-1","status":"complete","audio_url":"https://cdn.test/suno-1.mp3","metadata":{"duration":184}}]"#;
    let (port, handle) = serve_sequence(vec![json_response(body)]).await;

    let media = generate_media(
        &provider(
            ProviderKind::OpenAi,
            format!("http://127.0.0.1:{port}/suno"),
        ),
        MediaKind::Music,
        "chirp-v4",
        MediaRequest {
            prompt: "city pop, warm bass".into(),
            lyrics: Some("霓虹下的街".into()),
            ..Default::default()
        },
    )
    .await
    .expect("Suno 同步结果应直接返回");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/suno-1.mp3"));
    assert_eq!(media.ext.as_deref(), Some("mp3"), "后缀从 audio_url 推");
    assert_eq!(media.mime.as_deref(), Some("audio/mpeg"));
    assert_eq!(media.meta["metadata"]["duration"], 184);

    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 1, "wait_audio 同步返回后不该再轮询");
    let raw = &requests[0];
    assert!(
        raw.starts_with("POST /suno/api/v1/generate "),
        "提交请求：{raw}"
    );
    assert!(
        raw.contains("\"prompt\":\"霓虹下的街\""),
        "有歌词时 prompt 放歌词：{raw}"
    );
    assert!(
        raw.contains("\"tags\":\"city pop, warm bass\""),
        "有歌词时描述退到 tags：{raw}"
    );
    assert!(raw.contains("\"wait_audio\":true"), "请求体：{raw}");
    assert!(raw.contains("\"make_instrumental\":false"), "请求体：{raw}");
    assert!(raw.contains("\"title\":"), "请求体：{raw}");
}

#[tokio::test]
async fn suno_failure_status_reports_upstream_message() {
    let body =
        r#"[{"id":"clip-2","status":"error","error_message":"歌词包含敏感词，请修改后重试"}]"#;
    let (port, _handle) = serve_sequence(vec![json_response(body)]).await;

    let err = generate_media(
        &provider(
            ProviderKind::OpenAi,
            format!("http://127.0.0.1:{port}/suno"),
        ),
        MediaKind::Music,
        "suno-v4",
        request("随便写首歌"),
    )
    .await
    .expect_err("status=error 必须报错");

    assert_eq!(err.code(), "provider_error");
    let text = err.to_string();
    assert!(text.contains("音乐生成失败"), "错误文案：{text}");
    assert!(
        text.contains("歌词包含敏感词，请修改后重试"),
        "错误文案：{text}"
    );
}

#[tokio::test]
async fn suno_pending_id_is_polled_with_feed_fallback() {
    // 只回 id 的中转：先查 /music/{id}，404 说明这家只提供 /feed?ids=。
    let (port, handle) = serve_sequence(vec![
        json_response(r#"[{"id":"clip-9","status":"submitted"}]"#),
        http_error(404, "Not Found", r#"{"message":"no such clip"}"#),
        json_response(
            r#"[{"id":"clip-9","status":"complete","audio_url":"https://cdn.test/late-suno.mp3"}]"#,
        ),
    ])
    .await;

    let media = generate_media(
        &provider(
            ProviderKind::OpenAi,
            format!("http://127.0.0.1:{port}/suno"),
        ),
        MediaKind::Music,
        "suno-v3.5",
        request("late night jazz"),
    )
    .await
    .expect("404 后应改走 feed 并拿到结果");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/late-suno.mp3"));
    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 3, "提交 + 单曲 404 + feed 命中");
    assert!(
        requests[1].starts_with("GET /suno/api/v1/music/clip-9 "),
        "第一次轮询：{}",
        requests[1]
    );
    assert!(
        requests[2].starts_with("GET /suno/api/v1/feed?ids=clip-9 "),
        "降级轮询：{}",
        requests[2]
    );
}

// ---------------------------------------------------------------------------
// Veo 形状：predictLongRunning 拿 operation，done 之后下载 mp4
// ---------------------------------------------------------------------------

#[tokio::test]
async fn veo_long_running_operation_downloads_mp4() {
    let (port, handle) = serve_with(|port| {
        vec![
            json_response(r#"{"name":"operations/veo-abc"}"#),
            json_response(&format!(
                r#"{{"name":"operations/veo-abc","done":true,"response":{{"generateVideoResponse":{{"generatedSamples":[{{"video":{{"uri":"http://127.0.0.1:{port}/files/clip.mp4"}}}}]}}}}}}"#
            )),
            binary_response("video/mp4", b"fake-mp4-bytes"),
        ]
    })
    .await;

    let media = generate_media(
        &provider(
            ProviderKind::Gemini,
            format!("http://127.0.0.1:{port}/v1beta"),
        ),
        MediaKind::Video,
        "veo-3.1-fast",
        MediaRequest {
            prompt: "海浪拍打礁石".into(),
            duration_secs: Some(5),
            size: Some("1280x720".into()),
            ..Default::default()
        },
    )
    .await
    .expect("Veo 操作完成并下载到字节");

    assert!(media.url.is_none(), "下载到字节后不该留外链");
    assert_eq!(media.bytes.as_deref(), Some(&b"fake-mp4-bytes"[..]));
    assert_eq!(media.ext.as_deref(), Some("mp4"));
    assert_eq!(media.mime.as_deref(), Some("video/mp4"));

    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 3, "提交 + 轮询 + 下载");
    let submit = &requests[0];
    assert!(
        submit.starts_with("POST /v1beta/models/veo-3.1-fast:predictLongRunning "),
        "提交请求：{submit}"
    );
    assert!(
        submit
            .to_ascii_lowercase()
            .contains("x-goog-api-key: sk-test"),
        "Google 原生走 x-goog-api-key：{submit}"
    );
    assert!(
        submit.contains("\"aspectRatio\":\"16:9\""),
        "1280x720 应推成 16:9：{submit}"
    );
    assert!(submit.contains("\"durationSeconds\":5"), "请求体：{submit}");
    assert!(submit.contains("\"sampleCount\":1"), "请求体：{submit}");
    assert!(
        requests[1].starts_with("GET /v1beta/operations/veo-abc "),
        "轮询请求：{}",
        requests[1]
    );
    assert!(
        requests[2].starts_with("GET /files/clip.mp4 "),
        "下载请求：{}",
        requests[2]
    );
}

#[tokio::test]
async fn veo_error_envelope_reports_upstream_message() {
    let body = r#"{"error":{"code":400,"message":"Prompt violates the safety policy: violence"}}"#;
    let (port, _handle) = serve_sequence(vec![json_response(body)]).await;

    let err = generate_media(
        &provider(
            ProviderKind::Gemini,
            format!("http://127.0.0.1:{port}/v1beta"),
        ),
        MediaKind::Video,
        "veo-3",
        request("街头打斗"),
    )
    .await
    .expect_err("Google 错误信封必须报错");

    assert_eq!(err.code(), "provider_error");
    let text = err.to_string();
    assert!(text.contains("视频生成失败"), "错误文案：{text}");
    assert!(
        text.contains("Prompt violates the safety policy"),
        "错误文案：{text}"
    );
}

// ---------------------------------------------------------------------------
// 可灵形状：提交拿 task_id，轮询到 task_status=succeed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kling_task_is_polled_until_succeed() {
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"code":0,"data":{"task_id":"k-77","task_status":"submitted"}}"#),
        json_response(
            r#"{"code":0,"data":{"task_id":"k-77","task_status":"succeed","task_result":{"videos":[{"url":"https://cdn.test/kling-77.mp4"}]}}}"#,
        ),
    ])
    .await;

    let media = generate_media(
        // base 里带 kling 才会被判成可灵形状（中转站通常这样挂路径）。
        &provider(
            ProviderKind::OpenAi,
            format!("http://127.0.0.1:{port}/kling"),
        ),
        MediaKind::Video,
        "kling-v2-pro",
        MediaRequest {
            prompt: "霓虹夜市，缓慢推镜".into(),
            duration_secs: Some(10),
            ..Default::default()
        },
    )
    .await
    .expect("task_status=succeed 应取到视频地址");

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/kling-77.mp4"));
    assert_eq!(media.ext.as_deref(), Some("mp4"));
    assert!(media.bytes.is_none(), "外链结果不预先下载");

    let requests = handle.await.expect("服务器任务");
    assert_eq!(requests.len(), 2, "提交 + 一次轮询");
    let submit = &requests[0];
    assert!(
        submit.starts_with("POST /kling/v1/videos/text2video "),
        "提交请求：{submit}"
    );
    assert!(
        submit.contains("\"model_name\":\"kling-v2-pro\""),
        "请求体：{submit}"
    );
    assert!(
        submit.contains("\"duration\":\"10\""),
        "时长是字符串：{submit}"
    );
    assert!(
        submit.contains("\"aspect_ratio\":\"16:9\""),
        "请求体：{submit}"
    );
    assert!(
        submit.contains("\"mode\":\"pro\""),
        "模型名带 pro 就走专业档：{submit}"
    );
    assert!(
        requests[1].starts_with("GET /kling/v1/videos/text2video/k-77 "),
        "轮询请求：{}",
        requests[1]
    );
}

#[tokio::test]
async fn kling_failed_task_reports_status_message() {
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"code":0,"data":{"task_id":"k-88","task_status":"submitted"}}"#),
        json_response(
            r#"{"code":0,"data":{"task_id":"k-88","task_status":"failed","task_status_msg":"提示词涉及真人肖像，已被拒绝"}}"#,
        ),
    ])
    .await;

    let err = generate_media(
        &provider(
            ProviderKind::OpenAi,
            format!("http://127.0.0.1:{port}/kling"),
        ),
        MediaKind::Video,
        "kling-v2-std",
        request("写实人像特写"),
    )
    .await
    .expect_err("task_status=failed 必须报错");

    assert_eq!(err.code(), "provider_error");
    let text = err.to_string();
    assert!(text.contains("视频生成失败"), "错误文案：{text}");
    assert!(
        text.contains("提示词涉及真人肖像，已被拒绝"),
        "错误文案：{text}"
    );
    assert_eq!(
        handle.await.expect("服务器任务").len(),
        2,
        "失败态不该继续轮询"
    );
}

// ---------------------------------------------------------------------------
// 判定矩阵：同一套判定函数，谁用哪种形状
// ---------------------------------------------------------------------------

#[test]
fn protocol_matrix_picks_vendor_shape() {
    // (类别, base, 模型, 带模型的判定, 不带模型的判定)
    let cases: [(ProviderKind, &str, &str, GenProtocol, GenProtocol); 8] = [
        // OpenAI 兼容：默认形状。
        (
            ProviderKind::OpenAi,
            "https://api.openai.com/v1",
            "music-1",
            GenProtocol::OpenAi,
            GenProtocol::OpenAi,
        ),
        // 非 OpenAi 类别但只要不命中厂商 base 规则，仍走兼容形状（再由端点层拒掉）。
        (
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
            "music-1",
            GenProtocol::OpenAi,
            GenProtocol::OpenAi,
        ),
        // base 含 suno → Suno，跟模型名无关。
        (
            ProviderKind::OpenAi,
            "https://sunoapi.relay.example",
            "chirp-v4",
            GenProtocol::Suno,
            GenProtocol::Suno,
        ),
        // 只有模型名叫 suno-* 不算：Suno 形状认的是 base。
        (
            ProviderKind::OpenAi,
            "https://relay.example.com/v1",
            "suno-v4",
            GenProtocol::OpenAi,
            GenProtocol::OpenAi,
        ),
        // 模型名以 veo 开头 → Veo，是唯一「看模型名」的分支。
        (
            ProviderKind::OpenAi,
            "https://relay.example.com/v1",
            "veo-3.1",
            GenProtocol::Veo,
            GenProtocol::OpenAi,
        ),
        // Gemini 的默认 base 就是 generativelanguage.googleapis.com → Veo。
        (
            ProviderKind::Gemini,
            "",
            "gemini-2.5-flash",
            GenProtocol::Veo,
            GenProtocol::Veo,
        ),
        // MiniMax 类别 → MiniMax。
        (
            ProviderKind::MiniMax,
            "https://api.minimax.io/v1",
            "music-2.5",
            GenProtocol::MiniMax,
            GenProtocol::MiniMax,
        ),
        // base 含 klingai / kling → 可灵。
        (
            ProviderKind::OpenAi,
            "https://api.klingai.com",
            "kling-v2-pro",
            GenProtocol::Kling,
            GenProtocol::Kling,
        ),
    ];

    for (kind, base, model, with_model, without_model) in cases {
        let provider = provider(kind, base.to_string());
        assert_eq!(
            protocol_for(&provider, model),
            with_model,
            "{kind:?} / {base:?} / {model:?} 的判定不对"
        );
        assert_eq!(
            protocol(&provider),
            without_model,
            "{kind:?} / {base:?} 不看模型时的判定不对"
        );
    }
}
