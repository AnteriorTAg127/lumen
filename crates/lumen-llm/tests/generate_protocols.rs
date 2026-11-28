//! 生成类能力的「协议」维度回放：同一套公开 API，分别打 OpenAI 兼容形状与
//! MiniMax 原生形状（`/v1/music_generation`、`/v1/t2a_v2`、`/v2/video_generation`）。
//!
//! 用本地 `TcpListener` 假服务器按顺序回放响应，重点断言**请求打到了哪个路径**
//! 与**返回的字节是否真的解出来了**——协议分派错了这两条都会当场炸。
//!
//! MiniMax 的 base 带 `/v1`（`https://api.minimax.io/v1`），而视频接口在 `/v2/`，
//! 所以这里也用带 `/v1` 的 base 起服务，顺带盯住 `root(base)` 的裁剪逻辑。

use lumen_core::models::{Provider, ProviderKind};
use lumen_llm::image::{generate_images, ImageRequest};
use lumen_llm::media::{generate_media, MediaKind, MediaRequest};
use lumen_llm::speech::{generate_speech, SpeechRequest};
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

/// 二进制响应：OpenAI 的 TTS 就回裸音频，不是 JSON。
fn binary_response(content_type: &str, body: &[u8]) -> String {
    let mut raw = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    String::from_utf8_lossy(&raw).to_string()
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

/// MiniMax 的 base 与真实部署一致：带 `/v1` 尾巴。
fn minimax_provider(port: u16) -> Provider {
    provider(ProviderKind::MiniMax, format!("http://127.0.0.1:{port}/v1"))
}

fn openai_provider(port: u16) -> Provider {
    provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1"))
}

/// 请求行（`POST /v1/... HTTP/1.1`），用来断言打到了哪个路径。
fn request_line(request: &str) -> &str {
    request.lines().next().unwrap_or_default()
}

fn request_body(request: &str) -> String {
    request
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn minimax_music_sends_hex_and_decodes_audio() {
    let audio = b"fake-music-bytes".to_vec();
    let body = format!(
        r#"{{"data":{{"audio":"{}","status":2}},"base_resp":{{"status_code":0,"status_msg":"success"}},"extra_info":{{"music_duration":12000,"music_size":{}}}}}"#,
        hex(&audio),
        audio.len()
    );
    let (port, handle) = serve_sequence(vec![json_response(&body)]).await;

    let media = generate_media(
        &minimax_provider(port),
        MediaKind::Music,
        "music-3.0",
        MediaRequest {
            prompt: "city pop".into(),
            lyrics: Some("霓虹下的街".into()),
            ..Default::default()
        },
    )
    .await
    .expect("MiniMax 音乐生成成功");

    let requests = handle.await.expect("回放结束");
    let line = request_line(&requests[0]);
    assert!(
        line.contains("POST /v1/music_generation "),
        "请求行：{line}"
    );
    let sent = request_body(&requests[0]);
    assert!(sent.contains(r#""output_format":"hex""#), "请求体：{sent}");
    assert!(sent.contains(r#""model":"music-3.0""#), "请求体：{sent}");
    assert!(sent.contains("霓虹下的街"), "请求体：{sent}");

    assert_eq!(media.bytes.as_deref(), Some(audio.as_slice()));
    assert_eq!(media.ext.as_deref(), Some("mp3"));
    assert_eq!(media.mime.as_deref(), Some("audio/mpeg"));
    // hex 音频不该整段留在 meta 里（前端要展示的话会撑爆响应）。
    assert!(
        media.meta.pointer("/data/audio").is_some(),
        "meta：{}",
        media.meta
    );
    assert!(
        media.meta.pointer("/data/audio").and_then(|v| v.as_str()) != Some(hex(&audio).as_str()),
        "meta 里不该保留完整 hex"
    );
}

#[tokio::test]
async fn minimax_speech_honours_voice_and_decodes_hex() {
    let audio = b"fake-tts-bytes".to_vec();
    let body = format!(
        r#"{{"data":{{"audio":"{}"}},"extra_info":{{"audio_length":800}},"base_resp":{{"status_code":0,"status_msg":"success"}}}}"#,
        hex(&audio)
    );
    let (port, handle) = serve_sequence(vec![json_response(&body)]).await;

    let media = generate_speech(
        &minimax_provider(port),
        "speech-2.8-hd",
        SpeechRequest {
            text: "你好，世界".into(),
            voice: Some("female-shaonv".into()),
            format: None,
        },
    )
    .await
    .expect("MiniMax TTS 成功");

    let requests = handle.await.expect("回放结束");
    let line = request_line(&requests[0]);
    assert!(line.contains("POST /v1/t2a_v2 "), "请求行：{line}");
    let sent = request_body(&requests[0]);
    assert!(
        sent.contains(r#""voice_id":"female-shaonv""#),
        "请求体：{sent}"
    );
    assert!(sent.contains(r#""stream":false"#), "请求体：{sent}");
    assert!(sent.contains("你好，世界"), "请求体：{sent}");

    assert_eq!(media.bytes.as_deref(), Some(audio.as_slice()));
    assert_eq!(media.ext.as_deref(), Some("mp3"));
}

#[tokio::test]
async fn minimax_video_polls_until_succeeded() {
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"task_id":"t1"}"#),
        json_response(r#"{"task":{"id":"t1","status":"queued"}}"#),
        json_response(
            r#"{"task":{"id":"t1","status":"succeeded","content":{"url":"https://cdn.test/v.mp4"},"resolution":"768P","duration":6,"ratio":"16:9"}}"#,
        ),
    ])
    .await;

    let media = generate_media(
        &minimax_provider(port),
        MediaKind::Video,
        "MiniMax-H3",
        MediaRequest {
            prompt: "海浪拍打礁石".into(),
            duration_secs: Some(9),
            ratio: Some("16:9".into()),
            ..Default::default()
        },
    )
    .await
    .expect("MiniMax 视频轮询成功");

    let requests = handle.await.expect("回放结束");
    assert_eq!(requests.len(), 3, "提交 + 两次轮询");

    let submit = request_line(&requests[0]);
    assert!(
        submit.contains("POST /v2/video_generation "),
        "提交请求行：{submit}"
    );
    let sent = request_body(&requests[0]);
    assert!(sent.contains(r#""duration":9"#), "请求体：{sent}");
    assert!(sent.contains(r#""resolution":"768P""#), "请求体：{sent}");
    assert!(sent.contains(r#""ratio":"16:9""#), "请求体：{sent}");

    for poll in &requests[1..] {
        let line = request_line(poll);
        assert!(
            line.contains("GET /v2/query/video_generation/t1 "),
            "轮询请求行：{line}"
        );
    }

    assert_eq!(media.url.as_deref(), Some("https://cdn.test/v.mp4"));
    assert_eq!(media.ext.as_deref(), Some("mp4"));
}

#[tokio::test]
async fn minimax_video_accepts_flat_query_shape() {
    // 查询结果也可能摊平在顶层（字段不在 `task` 里）。
    let (port, handle) = serve_sequence(vec![
        json_response(r#"{"task_id":"flat-1"}"#),
        json_response(r#"{"status":"succeeded","video_url":"https://cdn.test/flat.mp4"}"#),
    ])
    .await;

    let media = generate_media(
        &minimax_provider(port),
        MediaKind::Video,
        "MiniMax-H3",
        MediaRequest {
            prompt: "城市夜景".into(),
            image_url: Some("https://cdn.test/first.png".into()),
            ..Default::default()
        },
    )
    .await
    .expect("摊平形状也要能解析");

    let requests = handle.await.expect("回放结束");
    let sent = request_body(&requests[0]);
    assert!(
        sent.contains(r#""role":"first_frame""#),
        "图生视频请求体：{sent}"
    );
    let line = request_line(&requests[1]);
    assert!(
        line.contains("GET /v2/query/video_generation/flat-1 "),
        "轮询请求行：{line}"
    );
    assert_eq!(media.url.as_deref(), Some("https://cdn.test/flat.mp4"));
}

#[tokio::test]
async fn minimax_image_uses_native_endpoint_and_returns_url() {
    let (port, handle) = serve_sequence(vec![json_response(
        r#"{"data":[{"url":"https://cdn.test/cat.png"}]}"#,
    )])
    .await;

    let images = generate_images(
        &minimax_provider(port),
        "MiniMax-H3-Image",
        ImageRequest {
            prompt: "一只猫".into(),
            count: 1,
            aspect_ratio: Some("16:9".into()),
            ..Default::default()
        },
    )
    .await
    .expect("MiniMax 生图成功");

    let requests = handle.await.expect("回放结束");
    let line = request_line(&requests[0]);
    assert!(
        line.contains("POST /v1/images/generations "),
        "请求行：{line}"
    );
    let sent = request_body(&requests[0]);
    assert!(sent.contains(r#""size":"auto""#), "请求体：{sent}");
    assert!(sent.contains(r#""aspect_ratio":"16:9""#), "请求体：{sent}");
    assert!(
        sent.contains(r#""model":"MiniMax-H3-Image""#),
        "请求体：{sent}"
    );

    assert_eq!(images.len(), 1);
    assert_eq!(images[0].url.as_deref(), Some("https://cdn.test/cat.png"));
}

#[tokio::test]
async fn openai_speech_returns_binary_audio() {
    let audio = b"ID3-fake-mpeg".to_vec();
    let (port, handle) = serve_sequence(vec![binary_response("audio/mpeg", &audio)]).await;

    let media = generate_speech(
        &openai_provider(port),
        "gpt-4o-mini-tts",
        SpeechRequest {
            text: "hello".into(),
            voice: None,
            format: None,
        },
    )
    .await
    .expect("OpenAI TTS 成功");

    let requests = handle.await.expect("回放结束");
    let line = request_line(&requests[0]);
    assert!(line.contains("POST /v1/audio/speech "), "请求行：{line}");
    let sent = request_body(&requests[0]);
    assert!(sent.contains(r#""voice":"alloy""#), "请求体：{sent}");
    assert!(
        sent.contains(r#""response_format":"mp3""#),
        "请求体：{sent}"
    );

    assert_eq!(media.bytes.as_deref(), Some(audio.as_slice()));
    assert_eq!(media.ext.as_deref(), Some("mp3"));
    assert_eq!(media.mime.as_deref(), Some("audio/mpeg"));
}

#[tokio::test]
async fn openai_music_behaviour_is_unchanged() {
    // 回归：非 MiniMax 仍然打 `{base}/music/generations` 并原样解析旧形状。
    let (port, handle) = serve_sequence(vec![json_response(
        r#"{"id":"job-1","status":"succeeded","data":[{"url":"https://cdn.test/song.mp3"}]}"#,
    )])
    .await;

    let media = generate_media(
        &openai_provider(port),
        MediaKind::Music,
        "suno-v3",
        MediaRequest {
            prompt: "city pop".into(),
            duration_secs: Some(30),
            lyrics: Some("霓虹下的街".into()),
            ..Default::default()
        },
    )
    .await
    .expect("OpenAI 兼容音乐生成成功");

    let requests = handle.await.expect("回放结束");
    let line = request_line(&requests[0]);
    assert!(
        line.contains("POST /v1/music/generations "),
        "请求行：{line}"
    );
    assert_eq!(media.url.as_deref(), Some("https://cdn.test/song.mp3"));
}
