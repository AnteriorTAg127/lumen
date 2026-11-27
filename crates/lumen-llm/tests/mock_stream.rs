//! Mock 提供商流式行为测试：不需要任何密钥，验证事件顺序与工具调用。

use futures_util::StreamExt;
use lumen_core::models::{ContentPart, Message, ModelSpec, Provider, ProviderKind, Role, ToolSpec};
use lumen_llm::{stream_chat, ChatRequest, StreamEvent};

fn mock_provider() -> Provider {
    Provider {
        id: "prov_mock".into(),
        name: "Mock".into(),
        kind: ProviderKind::Mock,
        base_url: "mock://local".into(),
        api_key: None,
        headers: Default::default(),
        enabled: true,
        models: vec![ModelSpec::new("lumen-mock", "Lumen Mock")],
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
    }
}

fn user_message(text: &str) -> Message {
    let mut msg = Message::new("s_test", 1, Role::User);
    msg.parts = vec![ContentPart::text(text)];
    msg
}

fn request(text: &str, tools: Vec<ToolSpec>) -> ChatRequest {
    let provider = mock_provider();
    ChatRequest {
        model: provider.models[0].clone(),
        provider,
        system: "你是 Lumen。".into(),
        messages: vec![user_message(text)],
        tools,
        temperature: 0.7,
        top_p: 1.0,
        max_tokens: 0,
        enable_cache: false,
    }
}

fn time_tool() -> ToolSpec {
    ToolSpec {
        name: "time_now".into(),
        description: "返回当前时间".into(),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
        read_only: true,
        dangerous: false,
        source: Default::default(),
    }
}

async fn collect(req: ChatRequest) -> Vec<StreamEvent> {
    let mut stream = stream_chat(req);
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("mock 流不应报错"));
    }
    events
}

#[tokio::test]
async fn mock_streams_reasoning_text_and_usage() {
    let events = collect(request("你好，介绍一下你自己", vec![])).await;

    let reasoning = events
        .iter()
        .filter(|e| matches!(e, StreamEvent::Reasoning(_)))
        .count();
    assert!(reasoning > 0, "应流式输出思维链");

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("Mock"),
        "正文应说明自己是 Mock 提供商: {text}"
    );
    assert!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Text(_)))
            .count()
            > 3,
        "正文应分多个增量块流式输出"
    );

    let usage = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::Usage(u) => Some(u.clone()),
            _ => None,
        })
        .expect("必须返回 usage");
    assert!(matches!(
        &events[events.len() - 3..],
        [StreamEvent::UsageSnapshot(snapshot), StreamEvent::Usage(_), StreamEvent::Finish { .. }]
            if snapshot.total_tokens == usage.total_tokens
    ));
    assert!(usage.prompt_tokens > 0);
    assert!(usage.completion_tokens > 0);
    assert!(usage.total_tokens >= usage.prompt_tokens + usage.completion_tokens);

    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish { reason }) if reason == "stop"
    ));
}

#[tokio::test]
async fn mock_calls_time_tool_when_available() {
    let events = collect(request("现在几点了？", vec![time_tool()])).await;

    let start = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::ToolCallStart { name, id, .. } => Some((name.clone(), id.clone())),
            _ => None,
        })
        .expect("应发起 time_now 工具调用");
    assert_eq!(start.0, "time_now");
    assert!(!start.1.is_empty());

    let args: String = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolCallArgs { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(args.trim(), "{}");

    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish { reason }) if reason == "tool_calls"
    ));
}

#[tokio::test]
async fn mock_skips_tool_call_without_tool_spec() {
    let events = collect(request("现在几点了？", vec![])).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, StreamEvent::ToolCallStart { .. })),
        "没有声明工具时不应尝试调用"
    );
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish { reason }) if reason == "stop"
    ));
}

#[tokio::test]
async fn mock_saves_memory_when_tool_present() {
    let tool = ToolSpec {
        name: "memory_save".into(),
        description: "保存记忆".into(),
        parameters: serde_json::json!({"type": "object", "properties": {"content": {"type": "string"}}}),
        read_only: false,
        dangerous: false,
        source: Default::default(),
    };
    let events = collect(request("请记住：我偏好深色主题", vec![tool])).await;
    let name = events
        .iter()
        .find_map(|e| match e {
            StreamEvent::ToolCallStart { name, .. } => Some(name.clone()),
            _ => None,
        })
        .expect("应调用 memory_save");
    assert_eq!(name, "memory_save");
}

#[tokio::test]
async fn mock_calls_plugin_tool_with_extracted_name() {
    let tool = ToolSpec {
        name: "hello_greet".into(),
        description: "插件打招呼".into(),
        parameters: serde_json::json!({"type": "object", "properties": {"name": {"type": "string"}}}),
        read_only: true,
        dangerous: false,
        source: Default::default(),
    };
    let events = collect(request("用 hello_greet 向 YG 打个招呼", vec![tool])).await;
    let args = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolCallArgs { delta, .. } => Some(delta.clone()),
            _ => None,
        })
        .collect::<String>();
    assert_eq!(args, "{\"name\":\"YG\"}");
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish { reason }) if reason == "tool_calls"
    ));
}

#[tokio::test]
async fn mock_calls_shell_tool_with_explicit_command() {
    let shell = ToolSpec {
        name: "shell".into(),
        description: "执行命令".into(),
        parameters: serde_json::json!({"type": "object"}),
        read_only: false,
        dangerous: true,
        source: Default::default(),
    };
    let mut req = request("跑个命令：echo lumen-approval", vec![shell]);
    req.max_tokens = 0;
    let mut stream = stream_chat(req);
    let mut name = String::new();
    let mut args = String::new();
    while let Some(event) = stream.next().await {
        match event.expect("事件") {
            StreamEvent::ToolCallStart { name: n, .. } => name = n,
            StreamEvent::ToolCallArgs { delta, .. } => args.push_str(&delta),
            _ => {}
        }
    }
    assert_eq!(name, "shell");
    assert_eq!(args, "{\"command\":\"echo lumen-approval\"}");
}

#[tokio::test]
async fn mock_calls_fs_write_with_path_and_content() {
    let tool = ToolSpec {
        name: "fs_write".into(),
        description: "写文件".into(),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
        read_only: false,
        dangerous: true,
        source: Default::default(),
    };
    let events = collect(request("帮我写个文件 notes/demo.md", vec![tool])).await;

    let mut name = String::new();
    let mut args = String::new();
    for event in &events {
        match event {
            StreamEvent::ToolCallStart {
                name: tool_name, ..
            } => name = tool_name.clone(),
            StreamEvent::ToolCallArgs { delta, .. } => args.push_str(delta),
            _ => {}
        }
    }
    assert_eq!(name, "fs_write");
    let parsed: serde_json::Value = serde_json::from_str(&args).expect("参数是合法 JSON");
    assert_eq!(parsed["path"], "notes/demo.md");
    assert!(parsed["content"]
        .as_str()
        .unwrap_or_default()
        .contains("Mock"));
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Finish { reason }) if reason == "tool_calls"
    ));
}
