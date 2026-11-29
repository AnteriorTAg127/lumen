//! 钩子试跑的**取样**契约：
//!
//! - `payload` 显式 JSON 优先（`source = "payload"`）；
//! - `fromSessionId` 从消息里重放真实 arguments（`source = "session"`），预览脱敏；
//! - `fromAuditId` 从 `approval_events.meta.arguments` 重建（`source = "audit"`）；
//! - 两种来源同时给 → 400「只能选一种取样方式」；
//! - 没给来源 → `source = "default"`（老的写死载荷）。

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{
    config::AppConfig,
    ids,
    models::{Message, MessageStatus, Role, Session, ToolCall},
};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::{NewAuditEvent, Store};
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "hook-try-payload-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

async fn fixture_app() -> (TempDir, Store, Router) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-hook-payload-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    let plugin_dir = config.plugins_dir.join("fixture");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.wasm"),
        reply_wat(r#"{"action":"deny","reason":"夹具拒绝"}"#),
    )
    .unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "id = \"fixture\"\nname = \"夹具\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n\n[[hooks]]\nname = \"tool.before\"\n",
    )
    .unwrap();

    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(
        store.clone(),
        config,
        agent,
        plugins,
        mcp,
    )));
    (dir, store, app)
}

async fn send(app: &Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

const ARGUMENTS: &str = r#"{"timezone":"Asia/Shanghai","api_key":"sk-live-abcdef123456"}"#;

/// 一条真会话：user 一句话 + 一条带 `time_now` 调用的 assistant。
async fn seed_session(store: &Store) -> Session {
    let session = store
        .create_session(Session::new("取样夹具"))
        .await
        .unwrap();
    let mut user = Message::new(&session.id, 1, Role::User);
    user.status = MessageStatus::Complete;
    store.insert_message(user).await.unwrap();
    let mut assistant = Message::new(&session.id, 2, Role::Assistant);
    assistant.status = MessageStatus::Complete;
    assistant.tool_calls = vec![ToolCall {
        id: "call_time_now".into(),
        name: "time_now".into(),
        arguments: ARGUMENTS.into(),
    }];
    store.insert_message(assistant).await.unwrap();
    session
}

#[tokio::test]
async fn hook_try_samples_real_payload_and_redacts_it() {
    let (_dir, store, app) = fixture_app().await;
    let session = seed_session(&store).await;
    let audit = store
        .record_audit(
            NewAuditEvent::new("tool", "time_now", "deny")
                .session(&session.id)
                .meta(
                    json!({
                        "tool": "time_now",
                        "callId": "call_audit",
                        "mode": "ask",
                        "arguments": {"timezone": "UTC", "note": "来自审计"},
                    })
                    .to_string(),
                ),
        )
        .await
        .unwrap();

    // 1) 会话取样：拿到的是历史里那句 arguments（含脱敏）。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        &json!({"fromSessionId": session.id, "toolName": "time_now"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "session");
    let preview = body["payloadPreview"].as_str().unwrap_or_default();
    assert!(preview.contains("Asia/Shanghai"), "{preview}");
    // `api_key` 这种键名直接整份打码（字段级规则）。
    assert!(preview.contains("\"api_key\":\"••••\""), "{preview}");
    assert!(!preview.contains("abcdef123456"), "{preview}");
    assert!(
        body["payloadNote"]
            .as_str()
            .unwrap_or_default()
            .contains("time_now"),
        "{body}"
    );

    // 2) 审计取样：参数从 meta 里重建。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        &json!({"fromAuditId": audit.id}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "audit");
    let preview = body["payloadPreview"].as_str().unwrap_or_default();
    assert!(preview.contains("来自审计"), "{preview}");
    assert!(preview.contains("\"timezone\":\"UTC\""), "{preview}");

    // 3) 手填 JSON 优先：同一份请求里不可能同时给两种来源（见 4），
    //    所以「优先」体现在给了 payload 时不再用默认的 time_now / 空对象。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        &json!({"payload": {
            "hook": "tool.before",
            "tool": "manual_tool",
            "arguments": {
                "token": "supersecret",
                "city": "杭州",
                // 字符串里的 `key=` / `sk-`：文本级规则，保留结构只打码值。
                "url": "https://api.test/v1?key=sk-live-abcdef123456&trace=1",
            },
            "sessionId": "sess_manual",
        }})
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "payload");
    let preview = body["payloadPreview"].as_str().unwrap_or_default();
    assert!(preview.contains("manual_tool"), "{preview}");
    assert!(preview.contains("杭州"), "{preview}");
    assert!(preview.contains("••••"), "{preview}");
    assert!(!preview.contains("supersecret"), "{preview}");
    assert!(preview.contains("key=••••"), "{preview}");
    assert!(!preview.contains("abcdef123456"), "{preview}");
    assert!(preview.contains("trace=1"), "{preview}");

    // 4) 两种来源同时给：400，文案说清只能选一种。
    for body in [
        json!({"payload": {"hook": "tool.before"}, "fromSessionId": session.id}),
        json!({"fromSessionId": session.id, "fromAuditId": audit.id}),
        json!({"payload": {"hook": "tool.before"}, "fromAuditId": audit.id}),
    ] {
        let (status, resp) = send(
            &app,
            "POST",
            "/api/plugins/fixture/hooks/tool.before/try",
            &body.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{resp}");
        assert!(
            resp["error"]
                .as_str()
                .unwrap_or_default()
                .contains("只能选一种取样方式"),
            "{resp}"
        );
    }

    // 5) 不给来源：退回默认载荷，但仍标明 source。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "default");
    assert!(
        body["payloadPreview"]
            .as_str()
            .unwrap_or_default()
            .contains("time_now"),
        "{body}"
    );

    // 6) 取样选择列表：只读消息表，给出工具名与脱敏预览。
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/hook-calls?sessionId={}", session.id),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["calls"][0]["tool"], "time_now");
    assert_eq!(body["calls"][0]["messageSeq"], 2);
    let preview = body["calls"][0]["preview"].as_str().unwrap_or_default();
    assert!(preview.contains("Asia/Shanghai"), "{preview}");
    assert!(!preview.contains("abcdef123456"), "{preview}");

    // 7) 没有这条会话的消息：400，提示先真跑一次。
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/fixture/hooks/tool.before/try",
        &json!({"fromSessionId": "sess_missing"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("还没有消息"),
        "{body}"
    );
}
