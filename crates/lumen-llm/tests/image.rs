//! 图像生成协议的本地回放：端点拼接、鉴权、请求体字段、三种响应形状与错误分类。
//!
//! 只回放固定 HTTP 响应，不需要任何真实密钥或网络。

use base64::Engine as _;
use lumen_core::models::{Provider, ProviderKind};
use lumen_llm::image::{generate_images, ImageRequest};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// 起一个只用一次的假服务器：读完请求后写入固定响应，回传原始请求文本。
async fn serve_once(response: String) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let port = listener.local_addr().expect("地址").port();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("接受连接");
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
        socket.write_all(response.as_bytes()).await.expect("写响应");
        socket.flush().await.ok();
        String::from_utf8_lossy(&raw).to_string()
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

fn request(prompt: &str, size: Option<&str>, count: u32) -> ImageRequest {
    ImageRequest {
        prompt: prompt.to_string(),
        size: size.map(str::to_string),
        count,
        ..Default::default()
    }
}

#[tokio::test]
async fn b64_response_is_decoded_and_request_is_well_formed() {
    let payload = b"fake-png-bytes".to_vec();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&payload);
    let (port, handle) = serve_once(json_response(&format!(
        r#"{{"data":[{{"b64_json":"{encoded}"}}]}}"#
    )))
    .await;

    let images = generate_images(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}/v1")),
        "img-model",
        request("一只橘猫", Some("512x512"), 2),
    )
    .await
    .expect("生成成功");

    assert_eq!(images.len(), 1);
    assert_eq!(images[0].bytes.as_deref(), Some(payload.as_slice()));
    assert_eq!(images[0].mime.as_deref(), Some("image/png"));
    assert!(images[0].url.is_none());

    let raw = handle.await.expect("服务器任务");
    assert!(
        raw.starts_with("POST /v1/images/generations "),
        "实际请求：{raw}"
    );
    let lower = raw.to_ascii_lowercase();
    assert!(
        lower.contains("authorization: bearer sk-test"),
        "缺少 Bearer 头：{raw}"
    );
    assert!(raw.contains("\"model\":\"img-model\""), "请求体：{raw}");
    assert!(raw.contains("\"prompt\":\"一只橘猫\""), "请求体：{raw}");
    assert!(raw.contains("\"n\":2"), "请求体：{raw}");
    assert!(raw.contains("\"size\":\"512x512\""), "请求体：{raw}");
    assert!(
        raw.contains("\"response_format\":\"b64_json\""),
        "请求体：{raw}"
    );
}

#[tokio::test]
async fn url_response_is_parsed() {
    let (port, handle) = serve_once(json_response(
        r#"{"data":[{"url":"https://cdn.test/a.png"}]}"#,
    ))
    .await;
    let images = generate_images(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}")),
        "img-model",
        request("猫", None, 1),
    )
    .await
    .expect("生成成功");

    assert_eq!(images.len(), 1);
    assert_eq!(images[0].url.as_deref(), Some("https://cdn.test/a.png"));
    assert!(images[0].bytes.is_none());
    let raw = handle.await.expect("服务器任务");
    // 没有 /v1 前缀的 base 不该被自动补 /v1，只补 /images/generations。
    assert!(
        raw.starts_with("POST /images/generations "),
        "实际请求：{raw}"
    );
}

#[tokio::test]
async fn aggregator_images_arrays_are_parsed_from_both_places() {
    let body =
        r#"{"images":["https://cdn.test/1.png"],"data":{"images":["https://cdn.test/2.png"]}}"#;
    let (port, _handle) = serve_once(json_response(body)).await;
    let images = generate_images(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}")),
        "img-model",
        request("猫", None, 1),
    )
    .await
    .expect("生成成功");

    let urls: Vec<&str> = images.iter().filter_map(|i| i.url.as_deref()).collect();
    assert_eq!(urls, ["https://cdn.test/1.png", "https://cdn.test/2.png"]);
}

#[tokio::test]
async fn base_already_ending_with_endpoint_is_not_doubled() {
    let (port, handle) = serve_once(json_response(
        r#"{"data":[{"url":"https://cdn.test/a.png"}]}"#,
    ))
    .await;
    generate_images(
        &provider(
            ProviderKind::OpenAi,
            format!("http://127.0.0.1:{port}/v1/images/generations"),
        ),
        "img-model",
        request("猫", None, 1),
    )
    .await
    .expect("生成成功");

    let raw = handle.await.expect("服务器任务");
    assert!(
        raw.starts_with("POST /v1/images/generations "),
        "实际请求：{raw}"
    );
}

#[tokio::test]
async fn empty_data_reports_missing_images() {
    let (port, _handle) = serve_once(json_response(r#"{"data":[]}"#)).await;
    let err = generate_images(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}")),
        "img-model",
        request("猫", None, 1),
    )
    .await
    .expect_err("没有图片必须报错");
    assert!(
        err.to_string().contains("图像生成响应里没有图片"),
        "错误文案：{err}"
    );
}

#[tokio::test]
async fn error_envelope_inside_200_is_surfaced() {
    let (port, _handle) = serve_once(json_response(
        r#"{"error":{"message":"Your request was rejected by the safety system"}}"#,
    ))
    .await;
    let err = generate_images(
        &provider(ProviderKind::OpenAi, format!("http://127.0.0.1:{port}")),
        "img-model",
        request("猫", None, 1),
    )
    .await
    .expect_err("error 信封必须报错");
    assert!(
        err.to_string().contains("rejected by the safety system"),
        "错误文案：{err}"
    );
}

#[tokio::test]
async fn non_openai_provider_is_config_error() {
    // 端口故意不可达：类别检查应该在发请求之前就拦住。
    let err = generate_images(
        &provider(ProviderKind::Anthropic, "http://127.0.0.1:1".into()),
        "claude-x",
        request("猫", None, 1),
    )
    .await
    .expect_err("非 OpenAI 兼容提供商必须报配置错误");
    assert_eq!(err.code(), "config_error");
    let text = err.to_string();
    assert!(text.contains("open_ai"), "错误文案：{text}");
}
