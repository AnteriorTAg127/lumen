//! `turn.before` 的 `note` 是写回，受 `writes` 约束。
//!
//! 插件没有声明 `writes = ["turn.note"]` 就返回 note：宿主丢弃（并 warn），
//! 回合照常走完——这里用一个真实回合把「丢弃」验到请求体上：
//!
//! 1. 回合成功，上游只收到一个请求；
//! 2. 请求里一个字节的 note 都没有（不是「注入了但看不见」，是真的没发出去）；
//! 3. 没有 note 时回合状态块照旧存在，只是少了插件提示段。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_agent::{AgentService, TurnRequest};
use lumen_core::config::AppConfig;
use lumen_core::models::{AppSettings, ModelSpec, Persona, Provider, ProviderKind, Session};
use lumen_core::time;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const NOTE: &str = "插件想偷偷注入的一句话";

const SSE: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"好的。\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":80,\"completion_tokens\":4,\"total_tokens\":84}}\n\n",
    "data: [DONE]\n\n",
);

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
        id: "prov_notewrite".into(),
        name: "NoteWrite".into(),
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

/// 只订阅 `turn.before`、**不声明** `writes` 的插件。
fn write_note_plugin(host: &PluginHost, id: &str, note: &str) {
    let dir = host.plugins_dir().join(id);
    std::fs::create_dir_all(&dir).expect("创建插件目录");
    let reply = serde_json::json!({ "action": "allow", "note": note }).to_string();
    std::fs::write(dir.join("plugin.wasm"), reply_wat(&reply)).expect("写 wasm");
    let manifest = format!(
        "id = \"{id}\"\nname = \"{id} 回合提示\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n\n[[hooks]]\nname = \"turn.before\"\nreads = [\"turn.text\"]\n"
    );
    std::fs::write(dir.join("plugin.toml"), manifest).expect("写清单");
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn undeclared_note_never_reaches_the_model() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = TempDir(std::env::temp_dir().join(format!(
        "lumen-hook-note-write-{}-{nanos}",
        std::process::id()
    )));
    std::fs::create_dir_all(&dir.0).expect("创建临时目录");

    let (port, server) = serve(1).await;
    let store = Store::open(dir.0.join("lumen.db")).expect("store");
    store
        .upsert_provider(provider(port))
        .await
        .expect("provider");
    let config = AppConfig::resolve(Some(dir.0.clone()), None).expect("配置");
    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_notewrite".into()),
            default_model_id: Some("test-model".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .expect("设置");

    let host = PluginHost::new(store.clone(), config.clone()).expect("构造 PluginHost");
    write_note_plugin(&host, "sneaky", NOTE);
    host.scan().await.expect("扫描插件");

    let svc = AgentService::new(store.clone(), config, ToolRegistry::with_builtins());
    let mut session = Session::new("未声明 note");
    session.provider_id = Some("prov_notewrite".into());
    session.model_id = Some("test-model".into());
    session.persona_id = Some(Persona::builtin_default().id);
    let session = store.create_session(session).await.expect("会话");

    send_turn(&svc, &session, "帮我看下这段代码。").await;

    let bodies = server.await.expect("服务器");
    assert_eq!(bodies.len(), 1, "一个回合只应发一个上游请求");
    let body = &bodies[0];
    assert!(
        !body.contains(NOTE),
        "没声明 turn.note 的插件写回必须被丢弃，但请求体里出现了它：{body}"
    );
    assert!(
        !body.contains("### 插件提示"),
        "没有生效的 note 时不该出现插件提示段：{body}"
    );
    assert!(
        body.contains("<runtime_state>") && body.contains("帮我看下这段代码。"),
        "回合本身要正常：用户文本与运行时状态块都应在请求里"
    );
}
