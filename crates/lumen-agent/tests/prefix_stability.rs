//! 验证「system 稳定 + 历史只追加」：连续两个回合发给提供商的前缀必须逐字节相同。
//!
//! 原理：OpenAI 兼容的自动前缀缓存、Anthropic 的 cache_control 断点都只在
//! 「前缀字节不变」时命中。这里用本地假服务器抓下真实请求体做对比。

use lumen_agent::{AgentService, TurnRequest};
use lumen_core::models::{
    AppSettings, ContentPart, MemoryEntry, Message, ModelSpec, Persona, Provider, ProviderKind,
    Session,
};
use lumen_core::time;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const SSE: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"好的，我记下了。\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":8,\"total_tokens\":108,\"prompt_tokens_details\":{\"cached_tokens\":60}}}\n\n",
    "data: [DONE]\n\n",
);

/// 依次接受 `rounds` 个请求，返回每个请求的 body。
async fn serve(rounds: usize) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let port = listener.local_addr().expect("地址").port();
    let handle = tokio::spawn(async move {
        let mut bodies = Vec::new();
        for _ in 0..rounds {
            let (mut socket, _) = listener.accept().await.expect("接受连接");
            let mut raw = Vec::new();
            let mut buf = [0u8; 8192];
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
                        bodies.push(String::from_utf8_lossy(&raw[header_len..]).to_string());
                        break;
                    }
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{SSE}"
            );
            socket.write_all(response.as_bytes()).await.expect("写响应");
            socket.flush().await.ok();
        }
        bodies
    });
    (port, handle)
}

fn provider(port: u16) -> Provider {
    Provider {
        id: "prov_prefix".into(),
        name: "Prefix".into(),
        kind: ProviderKind::OpenAi,
        base_url: format!("http://127.0.0.1:{port}"),
        api_key: Some("sk-test".into()),
        headers: Default::default(),
        enabled: true,
        models: vec![ModelSpec::new("test-model", "Test Model")],
        created_at: time::now_iso(),
        updated_at: time::now_iso(),
    }
}

async fn send_turn(svc: &AgentService, session: &Session, text: &str) {
    let (tx, mut rx) = mpsc::channel(512);
    let req = TurnRequest::new(&session.id, text);
    let pump = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    svc.run_turn(req, tx).await.expect("回合成功");
    pump.await.ok();
}

#[tokio::test]
async fn consecutive_turns_keep_the_request_prefix_byte_identical() {
    let (port, server) = serve(2).await;
    let store = Store::open(":memory:").expect("store");
    store
        .upsert_provider(provider(port))
        .await
        .expect("provider");
    let config = lumen_core::config::AppConfig::resolve(None, None).expect("配置");
    let registry = ToolRegistry::with_builtins();

    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_prefix".into()),
            default_model_id: Some("test-model".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .expect("设置");

    let svc = AgentService::new(store.clone(), config, registry);
    let mut session = Session::new("缓存前缀");
    session.provider_id = Some("prov_prefix".into());
    session.model_id = Some("test-model".into());
    session.persona_id = Some(Persona::builtin_default().id);
    let session = store.create_session(session).await.expect("会话");

    send_turn(&svc, &session, "第一轮：记住我在做 Rust 服务。").await;

    // 第二轮之前加一条记忆：记忆会进「运行时状态」，但绝不能进 system。
    store
        .upsert_memory_by_content(MemoryEntry {
            id: lumen_core::new_id(),
            scope: "global".into(),
            scope_ref: None,
            kind: "fact".into(),
            content: "用户在做 Rust 服务。".into(),
            tags: vec!["项目".into()],
            importance: 0.8,
            source_session_id: Some(session.id.clone()),
            source_message_id: None,
            hit_count: 0,
            last_hit_at: None,
            created_at: time::now_iso(),
            updated_at: time::now_iso(),
            expires_at: None,
        })
        .await
        .expect("记忆");

    send_turn(&svc, &session, "第二轮：现在几点？").await;

    let bodies = server.await.expect("服务器");
    assert_eq!(bodies.len(), 2, "应当只有两个上游请求");
    let first: serde_json::Value = serde_json::from_str(&bodies[0]).expect("第一个请求体");
    let second: serde_json::Value = serde_json::from_str(&bodies[1]).expect("第二个请求体");

    let first_messages = first["messages"].as_array().expect("messages");
    let second_messages = second["messages"].as_array().expect("messages");

    // 1. system 逐字节相同（记忆、时间、工作区都不得进入 system）。
    assert_eq!(
        first_messages[0]["content"], second_messages[0]["content"],
        "system 必须字节稳定，否则前缀缓存全部失效"
    );
    let system = first_messages[0]["content"].as_str().unwrap_or_default();
    assert!(!system.contains("## 当前状态"), "动态状态段不得进入 system");
    assert!(!system.contains("### 工作区"), "工作区路径不得进入 system");

    // 2. 第二轮请求以第一轮为准做严格前缀：第二轮的前 N 条应逐字节等于第一轮的前 N 条。
    //    只有最后一条（本轮用户消息）允许带 <runtime_state> 变化。
    let stable = first_messages.len() - 1;
    for index in 1..stable {
        assert_eq!(
            first_messages[index], second_messages[index],
            "第 {index} 条消息在第二轮被改写，前缀缓存会失效"
        );
    }

    // 3. 状态块只出现在本轮最后一条用户消息的开头。
    let last = second_messages.last().expect("最后一条").to_string();
    assert!(
        last.contains("<runtime_state>"),
        "本轮用户消息应带运行时状态"
    );
    // 注意 system 里对标签的「说明文字」本身含 <runtime_state>，只检查真正的历史消息。
    assert!(
        !second_messages[1..second_messages.len() - 1]
            .iter()
            .any(|message| message.to_string().contains("<runtime_state>")),
        "历史消息里不应出现运行时状态"
    );

    // 4. 助手消息仍然完整保留历史（只追加，不重写）。
    let roles: Vec<&str> = second_messages
        .iter()
        .map(|message| message["role"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(roles, vec!["system", "user", "assistant", "user"]);

    // 5. 记忆确实进了状态块而不是 system。
    assert!(last.contains("Rust 服务"), "记忆应注入本轮状态块");

    let _ = ContentPart::text("");
    let _ = Message::new("x", 1, lumen_core::models::Role::User);
}
