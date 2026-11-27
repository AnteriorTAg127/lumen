//! 用本地假服务器验证真实 HTTP/SSE 路径（OpenAI 兼容 + Anthropic），不需要任何密钥。

use futures_util::StreamExt;
use lumen_core::models::{ContentPart, Message, ModelSpec, Provider, ProviderKind, Role};
use lumen_llm::{stream_chat, ChatRequest, StreamEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// 起一个只用一次的假服务器：读完请求（含 body）后写入固定响应。
async fn serve_once(response: String) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let port = listener.local_addr().expect("地址").port();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("接受连接");
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        // 读到 header 结束 + body 长度满足为止。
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

fn provider(kind: ProviderKind, port: u16) -> Provider {
    Provider {
        id: "prov_test".into(),
        name: "Test".into(),
        kind,
        base_url: format!("http://127.0.0.1:{port}"),
        api_key: Some("sk-test".into()),
        headers: Default::default(),
        enabled: true,
        models: vec![ModelSpec::new("test-model", "Test Model")],
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
    }
}

fn request(kind: ProviderKind, port: u16) -> ChatRequest {
    let provider = provider(kind, port);
    let mut msg = Message::new("s_test", 1, Role::User);
    msg.parts = vec![ContentPart::text("现在几点？")];
    ChatRequest {
        model: provider.models[0].clone(),
        provider,
        system: "你是 Lumen。".into(),
        messages: vec![msg],
        tools: Vec::new(),
        temperature: 0.7,
        top_p: 1.0,
        max_tokens: 0,
        enable_cache: false,
    }
}

fn sse(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}")
}

#[tokio::test]
async fn openai_compatible_stream_parses_text_tools_and_cache_usage() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"先看时间\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"现在是\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"下午三点。\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"time_now\",\"arguments\":\"{\\\"tz\\\"\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":\\\"UTC\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":30,\"prompt_tokens_details\":{\"cached_tokens\":96},\"completion_tokens_details\":{\"reasoning_tokens\":8}}}\n\n",
        "data: [DONE]\n\n",
    );
    let (port, handle) = serve_once(sse(body)).await;

    let mut stream = stream_chat(request(ProviderKind::OpenAi, port));
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_name = String::new();
    let mut tool_args = String::new();
    let mut usage = None;
    let mut finish = None;
    while let Some(event) = stream.next().await {
        match event.expect("事件解析失败") {
            StreamEvent::Text(delta) => text.push_str(&delta),
            StreamEvent::Reasoning(delta) => reasoning.push_str(&delta),
            StreamEvent::ToolCallStart { name, .. } => tool_name = name,
            StreamEvent::ToolCallArgs { delta, .. } => tool_args.push_str(&delta),
            StreamEvent::Usage(value) => usage = Some(value),
            StreamEvent::Finish { reason } => finish = Some(reason),
        }
    }

    assert_eq!(reasoning, "先看时间");
    assert_eq!(text, "现在是下午三点。");
    assert_eq!(tool_name, "time_now");
    assert_eq!(tool_args, "{\"tz\":\"UTC\"}");
    assert_eq!(finish.as_deref(), Some("tool_calls"));
    let usage = usage.expect("必须带 usage");
    assert_eq!(usage.prompt_tokens, 120);
    assert_eq!(usage.completion_tokens, 30);
    assert_eq!(usage.cached_tokens, 96);
    assert_eq!(usage.reasoning_tokens, 8);
    assert!(usage.cache_hit_rate() > 0.79 && usage.cache_hit_rate() < 0.81);

    let raw = handle.await.expect("服务器任务");
    assert!(
        raw.starts_with("POST /v1/chat/completions"),
        "实际请求：{raw}"
    );
    assert!(
        raw.contains("authorization: Bearer sk-test")
            || raw.contains("Authorization: Bearer sk-test")
    );
}

#[tokio::test]
async fn anthropic_stream_parses_cache_read_and_tool_use() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":80,\"cache_read_input_tokens\":64,\"cache_creation_input_tokens\":16}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"需要日历\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"我查一下。\"}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"time_now\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"tz\\\":\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"UTC\\\"}\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":26}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let (port, handle) = serve_once(sse(body)).await;

    let mut stream = stream_chat(request(ProviderKind::Anthropic, port));
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_args = String::new();
    let mut usage = None;
    let mut finish = None;
    while let Some(event) = stream.next().await {
        match event.expect("事件解析失败") {
            StreamEvent::Text(delta) => text.push_str(&delta),
            StreamEvent::Reasoning(delta) => reasoning.push_str(&delta),
            StreamEvent::ToolCallStart { name, .. } => assert_eq!(name, "time_now"),
            StreamEvent::ToolCallArgs { delta, .. } => tool_args.push_str(&delta),
            StreamEvent::Usage(value) => usage = Some(value),
            StreamEvent::Finish { reason } => finish = Some(reason),
        }
    }

    assert_eq!(reasoning, "需要日历");
    assert_eq!(text, "我查一下。");
    assert_eq!(tool_args, "{\"tz\":\"UTC\"}");
    assert_eq!(finish.as_deref(), Some("tool_calls"));
    let usage = usage.expect("必须带 usage");
    assert_eq!(usage.cached_tokens, 64);
    assert_eq!(usage.cache_write_tokens, 16);
    assert_eq!(usage.completion_tokens, 26);

    let raw = handle.await.expect("服务器任务");
    assert!(raw.starts_with("POST /v1/messages"), "实际请求：{raw}");
    assert!(raw.to_lowercase().contains("anthropic-version: 2023-06-01"));
}

#[tokio::test]
async fn provider_error_body_surfaces_as_stream_error() {
    let body = "{\"error\":{\"message\":\"余额不足\",\"type\":\"insufficient_quota\"}}";
    let response = format!(
        "HTTP/1.1 402 Payment Required\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let (port, _handle) = serve_once(response).await;

    let mut stream = stream_chat(request(ProviderKind::OpenAi, port));
    let mut message = String::new();
    while let Some(event) = stream.next().await {
        if let Err(error) = event {
            message = error.to_string();
            break;
        }
    }
    assert!(message.contains("余额不足"), "实际错误：{message}");
}
