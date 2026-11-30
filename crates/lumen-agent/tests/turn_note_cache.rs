//! 插件提示（`turn.before` 的 `note`）不得动前缀：system 与历史消息必须逐字节稳定。
//!
//! 场景：三轮对话，每轮之前换一份插件返回值（note 文本不同，其中还有一轮换成 deny）。
//! 断言：
//! 1. 三次请求的 system 完全相同，且 system 里没有插件提示段；
//! 2. 第 2、3 轮请求里「本轮之前的历史消息」与上一轮逐条相同（严格的请求前缀）；
//! 3. note 只出现在**最后一条消息**的 `<runtime_state>` 里，历史消息里一个字都不留；
//! 4. note 追加在动态段末尾（工作区之后）。
//!
//! 这条测试就是「前缀缓存不回归」的守门人：谁把 note 拼进 system 或历史消息，它先红。

use std::path::{Path, PathBuf};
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
        id: "prov_turnnote".into(),
        name: "TurnNote".into(),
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

/// 一个「`lumen_invoke` 固定返回同一段文本」的 WAT 插件。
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

/// 往宿主插件目录写一个只订阅 `turn.before` 的插件（覆盖写 + 重新扫描即换 note）。
fn write_turn_plugin(host: &PluginHost, id: &str, note_json: &str) {
    let dir = host.plugins_dir().join(id);
    std::fs::create_dir_all(&dir).expect("创建插件目录");
    std::fs::write(dir.join("plugin.wasm"), reply_wat(note_json)).expect("写 wasm");
    let manifest = format!(
        "id = \"{id}\"\nname = \"{id} 回合提示\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n\n[[hooks]]\nname = \"turn.before\"\nwrites = [\"turn.note\"]\n"
    );
    std::fs::write(dir.join("plugin.toml"), manifest).expect("写清单");
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 取出最后一条消息里 `<runtime_state>` 的正文。
fn runtime_state(message: &serde_json::Value) -> String {
    let text = message.to_string();
    let Some(start) = text.find("<runtime_state>") else {
        return String::new();
    };
    let rest = &text[start..];
    let Some(end) = rest.find("</runtime_state>") else {
        return String::new();
    };
    rest[..end].to_string()
}

#[tokio::test]
async fn plugin_notes_never_touch_the_system_prompt_or_history() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = TempDir(std::env::temp_dir().join(format!(
        "lumen-turn-note-cache-{}-{nanos}",
        std::process::id()
    )));
    std::fs::create_dir_all(&dir.0).expect("创建临时目录");

    let (port, server) = serve(3).await;
    let store = Store::open(dir.0.join("lumen.db")).expect("store");
    store
        .upsert_provider(provider(port))
        .await
        .expect("provider");
    let config = AppConfig::resolve(Some(dir.0.clone()), None).expect("配置");
    let registry = ToolRegistry::with_builtins();

    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_turnnote".into()),
            default_model_id: Some("test-model".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .expect("设置");

    // 插件宿主与 agent 共用同一个 store / data dir：宿主登记为 current_host，
    // turn 侧 `collect_turn_notes` 才找得到它。
    let host = PluginHost::new(store.clone(), config.clone()).expect("构造 PluginHost");
    write_turn_plugin(
        &host,
        "tip",
        r#"{"action":"allow","note":"第一轮提示：示例用 Rust"}"#,
    );
    host.scan().await.expect("扫描插件");

    let svc = AgentService::new(store.clone(), config, registry);
    let mut session = Session::new("插件提示缓存");
    session.provider_id = Some("prov_turnnote".into());
    session.model_id = Some("test-model".into());
    session.persona_id = Some(Persona::builtin_default().id);
    let session = store.create_session(session).await.expect("会话");

    send_turn(&svc, &session, "第一轮：记住我在做 Rust 服务。").await;

    // 第二轮：换 note（同一个插件 id，返回值不同）。
    write_turn_plugin(
        &host,
        "tip",
        r#"{"action":"allow","note":"第二轮提示：回答短一点"}"#,
    );
    host.scan().await.expect("重新扫描插件");
    send_turn(&svc, &session, "第二轮：现在几点？").await;

    // 第三轮：插件改成 deny——本轮不该有任何插件提示。
    write_turn_plugin(&host, "tip", r#"{"action":"deny","note":"第三轮别注入"}"#);
    host.scan().await.expect("重新扫描插件");
    send_turn(&svc, &session, "第三轮：继续。").await;

    let bodies = server.await.expect("服务器");
    assert_eq!(bodies.len(), 3, "三个回合应当各发一个上游请求");
    let rounds: Vec<serde_json::Value> = bodies
        .iter()
        .map(|body| serde_json::from_str(body).expect("请求体是 JSON"))
        .collect();
    let messages: Vec<&Vec<serde_json::Value>> = rounds
        .iter()
        .map(|round| round["messages"].as_array().expect("messages"))
        .collect();
    let (first, second, third) = (messages[0], messages[1], messages[2]);

    // 1. system 三次逐字节相同，且不含插件提示（否则每轮 note 变化都会废掉 system 缓存）。
    assert_eq!(
        first[0]["content"], second[0]["content"],
        "system 必须字节稳定，否则前缀缓存全部失效"
    );
    assert_eq!(
        second[0]["content"], third[0]["content"],
        "system 必须字节稳定，否则前缀缓存全部失效"
    );
    let system = first[0]["content"].as_str().unwrap_or_default();
    assert!(
        !system.contains("### 插件提示") && !system.contains("第一轮提示"),
        "插件提示绝不能进 system"
    );

    // 2. 第二轮的历史消息（除最后一条外）与第一轮逐条相同。
    for index in 0..first.len() - 1 {
        assert_eq!(
            first[index], second[index],
            "第 {index} 条消息在第二轮被改写，前缀缓存会失效"
        );
    }
    //    第三轮同理：它要以前两轮为严格前缀，而第二轮内部已经换了 note。
    for index in 0..second.len() - 1 {
        assert_eq!(
            second[index], third[index],
            "第 {index} 条消息在第三轮被改写，前缀缓存会失效"
        );
    }

    // 3. note 只出现在最后一条消息的 <runtime_state> 里。
    let first_state = runtime_state(first.last().expect("最后一条"));
    assert!(
        first_state.contains("### 插件提示")
            && first_state.contains("[tip] 第一轮提示：示例用 Rust"),
        "第一轮的 note 应进本轮动态段：{first_state}"
    );
    let second_state = runtime_state(second.last().expect("最后一条"));
    assert!(
        second_state.contains("[tip] 第二轮提示：回答短一点"),
        "第二轮的 note 应进本轮动态段：{second_state}"
    );
    assert!(
        !second_state.contains("第一轮提示"),
        "上一轮的 note 不得残留进本轮状态：{second_state}"
    );
    //    deny 的一轮：整段不出现，连标题都不留。
    let third_state = runtime_state(third.last().expect("最后一条"));
    assert!(
        !third_state.contains("### 插件提示") && !third_state.contains("第三轮别注入"),
        "deny 的 note 必须被忽略：{third_state}"
    );

    //    历史消息里（第 1 条到倒数第 2 条）一个字都不能有。
    for message in &second[1..second.len() - 1] {
        let text = message.to_string();
        assert!(
            !text.contains("### 插件提示") && !text.contains("第一轮提示"),
            "插件提示不得写进历史消息：{text}"
        );
    }

    // 4. 追加在动态段末尾：工作区之后（顺序固定，字节才稳定）。
    let workspace = first_state.find("### 工作区").expect("动态段应有工作区");
    let notes_at = first_state
        .find("### 插件提示")
        .expect("动态段应有插件提示");
    assert!(
        notes_at > workspace,
        "插件提示应追加在动态段末尾（工作区之后）：{first_state}"
    );

    assert!(Path::new(host.plugins_dir()).exists());
}
