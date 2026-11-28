//! 用本地假服务器验证远程模型列表拉取（OpenAI 兼容 / Anthropic / Gemini / Mock）。
//!
//! 只回放固定 HTTP 响应，不需要任何真实密钥或网络。

use lumen_core::error::FailureKind;
use lumen_core::models::{Provider, ProviderKind};
use lumen_core::Error;
use lumen_llm::{discover_models, DiscoveredModel};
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

fn ids(models: &[DiscoveredModel]) -> Vec<&str> {
    models.iter().map(|model| model.id.as_str()).collect()
}

#[tokio::test]
async fn openai_list_uses_bearer_and_parses_metadata() {
    let body = r#"{"object":"list","data":[
        {"id":"gpt-x","owned_by":"openai","context_length":400000},
        {"id":"gpt-y","owned_by":"openai","display_name":"GPT Y"}
    ]}"#;
    let (port, handle) = serve_once(json_response(body)).await;

    let models = discover_models(&provider(
        ProviderKind::OpenAi,
        format!("http://127.0.0.1:{port}"),
    ))
    .await
    .expect("拉取成功");

    assert_eq!(ids(&models), ["gpt-x", "gpt-y"]);
    assert_eq!(models[0].display_name, "gpt-x");
    assert_eq!(models[0].context_window, Some(400_000));
    assert_eq!(models[0].owned_by.as_deref(), Some("openai"));
    assert_eq!(models[1].display_name, "GPT Y");

    let raw = handle.await.expect("服务器任务");
    assert!(raw.starts_with("GET /v1/models "), "实际请求：{raw}");
    assert!(
        raw.to_ascii_lowercase()
            .contains("authorization: bearer sk-test"),
        "缺少 Bearer 头：{raw}"
    );
}

#[tokio::test]
async fn openai_base_with_v1_does_not_double_prefix() {
    let (port, handle) = serve_once(json_response(r#"{"data":[{"id":"a"}]}"#)).await;
    let models = discover_models(&provider(
        ProviderKind::OpenAi,
        format!("http://127.0.0.1:{port}/v1"),
    ))
    .await
    .expect("拉取成功");
    assert_eq!(ids(&models), ["a"]);
    let raw = handle.await.expect("服务器任务");
    assert!(raw.starts_with("GET /v1/models "), "实际请求：{raw}");
}

#[tokio::test]
async fn anthropic_list_sends_version_and_api_key() {
    let body = r#"{"data":[
        {"type":"model","id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5"},
        {"type":"model","id":"claude-haiku-4-5","display_name":"Claude Haiku 4.5"}
    ],"has_more":false}"#;
    let (port, handle) = serve_once(json_response(body)).await;

    let models = discover_models(&provider(
        ProviderKind::Anthropic,
        format!("http://127.0.0.1:{port}"),
    ))
    .await
    .expect("拉取成功");
    assert_eq!(ids(&models), ["claude-sonnet-4-5", "claude-haiku-4-5"]);
    assert_eq!(models[0].display_name, "Claude Sonnet 4.5");

    let raw = handle.await.expect("服务器任务");
    assert!(
        raw.starts_with("GET /v1/models?limit=1000 "),
        "实际请求：{raw}"
    );
    let lower = raw.to_ascii_lowercase();
    assert!(
        lower.contains("anthropic-version: 2023-06-01"),
        "缺少版本头：{raw}"
    );
    assert!(
        lower.contains("x-api-key: sk-test"),
        "缺少 x-api-key：{raw}"
    );
}

#[tokio::test]
async fn gemini_list_strips_models_prefix_and_keeps_limits() {
    let body = r#"{"models":[
        {"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro","inputTokenLimit":1048576,"outputTokenLimit":65536,"supportedGenerationMethods":["generateContent","countTokens"]},
        {"name":"models/text-embedding-004","displayName":"Text Embedding","inputTokenLimit":2048,"supportedGenerationMethods":["embedContent"]}
    ]}"#;
    let (port, handle) = serve_once(json_response(body)).await;

    let models = discover_models(&provider(
        ProviderKind::Gemini,
        format!("http://127.0.0.1:{port}/v1beta"),
    ))
    .await
    .expect("拉取成功");
    assert_eq!(ids(&models), ["gemini-2.5-pro"], "embedding 模型应被过滤");
    assert_eq!(models[0].display_name, "Gemini 2.5 Pro");
    assert_eq!(models[0].context_window, Some(1_048_576));
    assert_eq!(models[0].max_output, Some(65_536));

    let raw = handle.await.expect("服务器任务");
    assert!(raw.starts_with("GET /v1beta/models "), "实际请求：{raw}");
    assert!(
        raw.to_ascii_lowercase().contains("x-goog-api-key: sk-test"),
        "缺少 x-goog-api-key：{raw}"
    );
}

#[tokio::test]
async fn mock_provider_does_not_touch_network() {
    let models = discover_models(&provider(ProviderKind::Mock, "mock://local".into()))
        .await
        .expect("Mock 永远成功");
    assert_eq!(ids(&models), ["lumen-mock"]);
    assert_eq!(models[0].context_window, Some(32_768));
}

#[tokio::test]
async fn unauthorized_reports_upstream_message() {
    let body = r#"{"error":{"message":"Incorrect API key provided: sk-test","type":"invalid_request_error"}}"#;
    let response = format!(
        "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let (port, _handle) = serve_once(response).await;

    let err = discover_models(&provider(
        ProviderKind::OpenAi,
        format!("http://127.0.0.1:{port}"),
    ))
    .await
    .expect_err("401 必须报错");
    match err {
        Error::Upstream(failure) => {
            assert_eq!(failure.kind, FailureKind::Auth);
            assert_eq!(failure.status, Some(401));
            assert!(
                failure.message.contains("Incorrect API key provided"),
                "错误文案：{}",
                failure.message
            );
        }
        other => panic!("期望上游鉴权失败，实际 {other:?}"),
    }
}

#[tokio::test]
async fn malformed_body_is_protocol_error() {
    let (port, _handle) = serve_once(json_response(r#"{"object":"list"}"#)).await;
    let err = discover_models(&provider(
        ProviderKind::OpenAi,
        format!("http://127.0.0.1:{port}"),
    ))
    .await
    .expect_err("缺少 data 必须报错");
    assert!(err.to_string().contains("缺少 data"), "错误文案：{err}");
}
