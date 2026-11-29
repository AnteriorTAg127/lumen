//! 斜杠指令在回合层的集成测试：命中指令时**一个 provider 请求都不发**。
//!
//! 夹具：
//! - 一个真 WASM（WAT）插件：`[[tools]] hello_greet` + `[[commands]] hello`；
//! - 一个会数连接的「mock provider」：每收到一个 `/chat/completions` 就 +1 并回一段 SSE。
//!
//! 断言：
//! 1. `/hello 世界` 结束时计数器仍是 0（模型链路完全没被触碰），助手消息里是插件输出；
//! 2. 这次回合落了一条 `usage`（tokens 全 0、provider/model 都是 `plugin-command`）；
//! 3. `/unknown 你好` 没命中指令 → 计数器 +1，助手消息是模型回复。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

use lumen_agent::{AgentService, TurnRequest};
use lumen_core::config::AppConfig;
use lumen_core::events::ChatEvent;
use lumen_core::models::{ModelRef, ModelSpec, Provider, ProviderKind, Session};
use lumen_core::time;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;

const GOOD: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"模型回复\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":3,\"total_tokens\":11}}\n\n",
    "data: [DONE]\n\n",
);

struct Env {
    dir: std::path::PathBuf,
    /// 强引用必须活着：宿主只登记 `Weak`，服务器进程里由 `AppState` 持有。
    host: Arc<PluginHost>,
    svc: AgentService,
    session: Session,
    model: ModelRef,
    requests: Arc<AtomicUsize>,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 插件 WAT：「`lumen_invoke` 一律返回同一段 JSON」。
fn reply_wat(reply: &str) -> String {
    let bytes = reply.as_bytes();
    let data: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 2048) "{data}")
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.extend_i32_u (i32.const {})))))"#,
        bytes.len()
    )
}

/// 后台「mock provider」：每接受一个请求就计数 +1，并回一段正常 SSE。
async fn mock_provider(counter: Arc<AtomicUsize>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            // 读掉请求头（不解析内容，够让 reqwest 拿到响应即可）。
            let mut buf = vec![0u8; 8192];
            let _ = timeout(Duration::from_secs(5), stream.read(&mut buf)).await;
            let body = GOOD;
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });
    addr
}

async fn env() -> Env {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "lumen-agent-plugin-commands-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config = AppConfig::resolve(Some(dir.clone()), None).unwrap();
    let store = Store::open(config.db_path()).unwrap();

    // 插件夹具：一个工具 + 一条指向它的指令。
    let host = PluginHost::new(store.clone(), config.clone()).unwrap();
    let plugin_dir = host.plugins_dir().join("hello");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        r#"id = "hello"
name = "Hello"
version = "0.1.0"
wasm = "plugin.wasm"

[[tools]]
name = "hello_greet"
description = "打个招呼"

[[commands]]
name = "hello"
description = "打个招呼"
tool = "hello_greet"
"#,
    )
    .unwrap();
    std::fs::write(
        plugin_dir.join("plugin.wasm"),
        reply_wat(&json!({ "message": "你好，世界" }).to_string()),
    )
    .unwrap();
    host.scan().await.unwrap();

    let session = store
        .create_session(Session::new("Instruction fixture"))
        .await
        .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let addr = mock_provider(requests.clone()).await;

    let ts = time::now_iso();
    let model = ModelSpec {
        max_output: 256,
        price_in: 1.0,
        price_out: 1.0,
        ..ModelSpec::new("hello-model", "mock")
    };
    let reference = ModelRef {
        provider_id: "mock".into(),
        model_id: model.id.clone(),
    };
    store
        .upsert_provider(Provider {
            id: "mock".into(),
            name: "mock".into(),
            kind: ProviderKind::OpenAi,
            base_url: format!("http://{addr}/v1"),
            api_key: Some("fixture-key".into()),
            headers: Default::default(),
            enabled: true,
            models: vec![model],
            created_at: ts.clone(),
            updated_at: ts,
        })
        .await
        .unwrap();

    Env {
        dir,
        host,
        svc: AgentService::new(store, config, ToolRegistry::with_builtins()),
        session,
        model: reference,
        requests,
    }
}

impl Env {
    fn request(&self, text: &str) -> TurnRequest {
        let mut req = TurnRequest::new(&self.session.id, text);
        req.provider_id = Some(self.model.provider_id.clone());
        req.model_id = Some(self.model.model_id.clone());
        req
    }

    async fn turn(&self, text: &str) -> (lumen_agent::TurnOutcome, Vec<ChatEvent>) {
        let (tx, mut rx) = mpsc::channel(256);
        let outcome = self.svc.run_turn(self.request(text), tx).await.unwrap();
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        (outcome, events)
    }
}

#[tokio::test]
async fn instruction_runs_the_plugin_without_touching_the_provider() {
    let env = env().await;
    // 指令确实注册在宿主上（否则这条测试会退化成「走模型」而误报）。
    assert_eq!(
        env.host
            .commands()
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["hello"]
    );

    let (outcome, events) = env.turn("/hello 世界").await;
    // 事件序列与普通回合同形：TurnStarted → MessageCreated(用户) → MessageCreated(助手)
    // → TextDelta → MessageUpdated → Usage → ContextUpdated → TurnFinished。
    assert!(matches!(
        events.first(),
        Some(ChatEvent::TurnStarted { .. })
    ));
    assert!(matches!(
        events.last(),
        Some(ChatEvent::TurnFinished { status, .. }) if status == "complete"
    ));
    let created = events
        .iter()
        .filter(|event| matches!(event, ChatEvent::MessageCreated { .. }))
        .count();
    assert_eq!(created, 2, "只应有用户与助手两条 MessageCreated");
    assert!(
        !events.iter().any(|event| matches!(
            event,
            ChatEvent::ToolStarted { .. } | ChatEvent::ToolFinished { .. }
        )),
        "指令不经过工具循环，不应有工具事件"
    );

    // 关键证据：整个回合一次 provider 请求都没发。
    assert_eq!(
        env.requests.load(Ordering::SeqCst),
        0,
        "/hello 竟然请求了模型"
    );

    // 助手消息里是插件输出，不是模型回复。
    let message = env
        .svc
        .store
        .get_message(&outcome.message_id)
        .await
        .unwrap();
    assert_eq!(message.role, lumen_core::models::Role::Assistant);
    assert!(message.text().contains("你好，世界"), "{}", message.text());
    assert!(!message.text().contains("模型回复"));

    // 零用量账：tokens 全 0、成本 0、provider/model 都是 plugin-command。
    assert_eq!(outcome.usage.prompt_tokens, 0);
    assert_eq!(outcome.usage.completion_tokens, 0);
    assert_eq!(outcome.usage.total_tokens, 0);
    assert_eq!(outcome.usage.cost_usd, 0.0);
    assert!(events.iter().any(|event| matches!(
        event,
        ChatEvent::Usage { usage, .. } if usage.total_tokens == 0
    )));
    let overview = env.svc.store.usage_overview(7).await.unwrap();
    assert_eq!(overview.requests, 1, "应落一条 usage，统计不出现空窗");
    assert_eq!(overview.prompt_tokens, 0);

    // 用户消息也照常落库（指令不是「不进历史」的旁路）。
    let messages = env.svc.store.all_messages(&env.session.id).await.unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].text(), "/hello 世界");
}

#[tokio::test]
async fn unknown_instruction_falls_through_to_the_model() {
    let env = env().await;

    let (outcome, _events) = env.turn("/unknown 你好").await;
    assert_eq!(
        env.requests.load(Ordering::SeqCst),
        1,
        "未命中的 `/unknown` 必须走模型"
    );
    let message = env
        .svc
        .store
        .get_message(&outcome.message_id)
        .await
        .unwrap();
    assert!(message.text().contains("模型回复"), "{}", message.text());
    assert!(outcome.usage.prompt_tokens > 0);
}

#[tokio::test]
async fn plain_text_with_slash_usage_still_reaches_the_model() {
    let env = env().await;
    // 行内出现 `/` 不算指令：只有开头第一段才是。
    let (outcome, _events) = env.turn("路径是 /api/commands 吗").await;
    assert_eq!(env.requests.load(Ordering::SeqCst), 1);
    let message = env
        .svc
        .store
        .get_message(&outcome.message_id)
        .await
        .unwrap();
    assert!(message.text().contains("模型回复"));
}
