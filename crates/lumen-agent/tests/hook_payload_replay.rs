//! 钩子试跑的取样：`--from-session` 重放的必须是模型当时给的那份 arguments，
//! 而且取样本身**不碰模型**。
//!
//! 这里起一个真的 `TcpListener` 当「模型端点」：本机配置里确实有一个指向它的
//! Provider（默认供应商也指向它），取样前后 `requests` 一直是 0——证明取样只读库。
//! 最后手动连一次，让计数器变成 1，说明这个探针不是死的。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use lumen_agent::hooks::{recent_tool_calls, sample, PayloadSource, SampleRequest};
use lumen_agent::AgentService;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_core::models::{
    AppSettings, Message, MessageStatus, ModelSpec, Persona, Provider, ProviderKind, Role, Session,
    ToolCall,
};
use lumen_plugins::HookPoint;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::json;

/// 一次 `time_now` 调用的真实参数（带时区与时区格式，空对象糊弄不过去）。
const ARGUMENTS: &str = r#"{"timezone":"Asia/Shanghai","format":"%H:%M"}"#;

#[tokio::test]
async fn from_session_replays_arguments_without_calling_the_model() {
    // 探针：任何连进来的 HTTP 请求都记一次。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            counter.fetch_add(1, Ordering::SeqCst);
            let _ =
                stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n");
        }
    });

    // 本机确实「能」调模型：默认供应商指向那个探针端点。
    let dir = std::env::temp_dir().join(format!("lumen-hook-replay-{}", ids::new_id()));
    let config = AppConfig::resolve(Some(dir.clone()), None).unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let provider = Provider {
        id: "prov_tripwire".into(),
        name: "探针".into(),
        kind: ProviderKind::OpenAi,
        base_url: format!("http://{endpoint}"),
        api_key: None,
        headers: BTreeMap::new(),
        enabled: true,
        models: vec![ModelSpec {
            id: "tripwire".into(),
            display_name: "探针".into(),
            ..ModelSpec::default()
        }],
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
    };
    store.upsert_provider(provider).await.unwrap();
    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_tripwire".into()),
            default_model_id: Some("tripwire".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            ..AppSettings::default()
        })
        .await
        .unwrap();
    // 服务对象在场：它有能力发请求，但取样这条路径根本不会拿起模型客户端。
    let _service = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());

    // 夹具历史：一条 user、一条带 `time_now` 调用的 assistant、一条换工具的 assistant。
    let session = store
        .create_session(Session::new("钩子重放夹具"))
        .await
        .unwrap();
    let mut seq = 0;
    let mut push = |role: Role, text: Option<&str>| {
        seq += 1;
        let mut message = Message::new(&session.id, seq, role);
        message.status = MessageStatus::Complete;
        if let Some(text) = text {
            message.parts = vec![lumen_core::models::ContentPart::text(text)];
        }
        message
    };
    store
        .insert_message(push(Role::User, Some("现在几点？")))
        .await
        .unwrap();
    let mut assistant = push(Role::Assistant, Some("我看看时间。"));
    assistant.tool_calls = vec![ToolCall {
        id: "call_time_now".into(),
        name: "time_now".into(),
        arguments: ARGUMENTS.into(),
    }];
    store.insert_message(assistant).await.unwrap();
    // 更新的另一次调用：证明「最近一次任意工具」和 `--tool` 挑的不是同一条。
    let mut newer = push(Role::Assistant, None);
    newer.tool_calls = vec![ToolCall {
        id: "call_other".into(),
        name: "shell".into(),
        arguments: r#"{"command":"date"}"#.into(),
    }];
    store.insert_message(newer).await.unwrap();

    // 1) 指定工具：取到的就是模型当时那句 arguments。
    let sampled = sample(
        Some(&store),
        HookPoint::ToolBefore,
        SampleRequest {
            from_session: Some(session.id.clone()),
            tool: Some("time_now".into()),
            ..SampleRequest::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(sampled.source, PayloadSource::Session);
    assert_eq!(sampled.payload["hook"], "tool.before");
    assert_eq!(sampled.payload["tool"], "time_now");
    assert_eq!(
        sampled.payload["arguments"],
        json!({"timezone":"Asia/Shanghai","format":"%H:%M"})
    );
    assert_eq!(
        sampled.payload["arguments"],
        serde_json::from_str::<serde_json::Value>(ARGUMENTS).unwrap()
    );
    assert_eq!(sampled.payload["sessionId"], session.id);
    assert!(sampled.note.contains("time_now"), "{}", sampled.note);
    assert!(sampled.note.contains("m00002"), "{}", sampled.note);

    // 2) 不指定工具：取最近一次（`shell`），而不是 `time_now`。
    let latest = sample(
        Some(&store),
        HookPoint::ToolBefore,
        SampleRequest {
            from_session: Some(session.id.clone()),
            ..SampleRequest::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(latest.payload["tool"], "shell");
    assert_eq!(latest.payload["arguments"], json!({"command":"date"}));

    // 3) 选择列表：按工具名去重、保留最新一次。
    let calls = recent_tool_calls(&store, &session.id, 5).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].tool, "shell");
    assert_eq!(calls[1].tool, "time_now");
    assert!(calls[1].preview().contains("Asia/Shanghai"));

    // 4) 整条路径一次模型请求都没发。
    assert_eq!(requests.load(Ordering::SeqCst), 0, "取样不该碰模型");

    // 5) 探针不是死的：手动连一次，计数器要动。
    drop(TcpStream::connect(endpoint).unwrap());
    for _ in 0..100 {
        if requests.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(requests.load(Ordering::SeqCst), 1, "探针应当记到这一次连接");
    let _ = std::fs::remove_dir_all(&dir);
}
