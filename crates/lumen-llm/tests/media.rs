//! 音乐 / 视频「提交 → 轮询」的本地回放：同步结果、pending 轮询、失败状态与
//! 无法识别的响应。
//!
//! 轮询间隔是 3 秒，所以 pending 用例会真的等一次 sleep——用真实时序换
//! 「不需要在生产代码里加测试开关」。

use lumen_core::models::{Provider, ProviderKind};
use lumen_llm::media::{generate_media, MediaKind, MediaRequest};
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
    let err = generate_media(
        &provider(ProviderKind::Gemini, "http://127.0.0.1:1".into()),
        MediaKind::Video,
        "veo-x",
        request("日落"),
    )
    .await
    .expect_err("非 OpenAI 兼容提供商必须报配置错误");
    assert_eq!(err.code(), "config_error");
    assert!(err.to_string().contains("open_ai"), "错误文案：{err}");
}
