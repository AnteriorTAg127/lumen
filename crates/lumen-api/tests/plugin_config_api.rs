//! 配置面板的 HTTP 契约（9 种 kind）：
//!
//! - `GET /plugins/{id}/config` 除了 `kind` 还要给出各 kind 的上限元数据
//!   （`min` / `max` / `maxChars` / `maxBytes` / `options`），前端才能渲染出带边界的控件；
//! - `PUT` 与清单里的 `check` 共用一套规则，400 的文案直接指到字段名；
//! - `file` 的校验需要插件目录，路由必须把真实目录传进去，否则 `../lumen.db` 就漏了。

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "plugin-config-api-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

/// 一个声明了全部 9 种 kind 的插件，外加 file 字段要引用的模板文件。
fn write_plugin(plugins_dir: &Path, id: &str) -> PathBuf {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "Kinds"
version = "0.1.0"
wasm = "plugin.wasm"

[[config]]
key = "api_key"
kind = "string"
secret = true

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]

[[config]]
key = "timeout"
kind = "number"
default = 15

[[config]]
key = "prompt"
kind = "text"
max_chars = 200

[[config]]
key = "retries"
kind = "int"
min = 1
max = 5

[[config]]
key = "ratio"
kind = "float"
min = 0.0
max = 1.0

[[config]]
key = "enabled"
kind = "boolean"

[[config]]
key = "hosts"
kind = "json"
max_bytes = 128

[[config]]
key = "template"
kind = "file"
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
    std::fs::write(dir.join("templates/hello.tpl"), "hi {{name}}").unwrap();
    dir
}

async fn fixture() -> (TempDir, Router) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-config-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    write_plugin(&config.plugins_dir, "kinds");
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app)
}

async fn send(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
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

fn field<'a>(view: &'a Value, key: &str) -> &'a Value {
    view["fields"]
        .as_array()
        .and_then(|fields| fields.iter().find(|field| field["key"] == json!(key)))
        .unwrap_or_else(|| panic!("字段 `{key}` 不在 fields 里：{view}"))
}

#[tokio::test]
async fn config_view_exposes_limits_and_put_stays_behind_them() {
    let (_dir, app) = fixture().await;

    let (status, view) = send(&app, "GET", "/api/plugins/kinds/config", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["fields"].as_array().unwrap().len(), 9, "{view}");

    // 每种 kind 的边界元数据都得露出来，前端才有 min/max/step 可用。
    assert_eq!(field(&view, "retries")["kind"], json!("int"));
    assert_eq!(field(&view, "retries")["min"], json!(1));
    assert_eq!(field(&view, "retries")["max"], json!(5));
    assert_eq!(field(&view, "ratio")["kind"], json!("float"));
    assert_eq!(field(&view, "ratio")["max"], json!(1.0));
    assert_eq!(field(&view, "prompt")["kind"], json!("text"));
    assert_eq!(field(&view, "prompt")["maxChars"], json!(200));
    assert_eq!(field(&view, "hosts")["kind"], json!("json"));
    assert_eq!(field(&view, "hosts")["maxBytes"], json!(128));
    assert_eq!(field(&view, "mode")["options"], json!(["fast", "thorough"]));
    // 没声明上限的 kind 不该冒出 0 之类的假值。
    assert!(field(&view, "mode")["maxChars"].is_null(), "{view}");
    assert!(field(&view, "timeout")["min"].is_null(), "{view}");
    // secret 字段：元数据在，值不回显。
    assert_eq!(field(&view, "api_key")["secret"], json!(true));
    assert!(view["values"]["api_key"].is_null(), "secret 不回显：{view}");

    // 非法 int：1.5 不是整数（1.0 也不行，serde 里只有 i64）。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/kinds/config",
        json!({"values": {"retries": 1.5}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let text = body["error"].as_str().unwrap();
    assert_eq!(text, "配置项 `retries` 需要整数，收到浮点数");

    // 非法 file：清单校验拿不到目录就没法判，所以路由必须把插件目录传进来。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/kinds/config",
        json!({"values": {"template": "../lumen.db"}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("不能包含 `..`"),
        "{body}"
    );

    // 合法的一组值：int 范围内、float 收整数、json 收对象、file 指向真实文件。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/kinds/config",
        json!({"values": {
            "retries": 3,
            "ratio": 1,
            "hosts": {"a": ["b"]},
            "template": "templates/hello.tpl",
            "prompt": "第一行\n第二行"
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["values"]["retries"], json!(3));
    assert_eq!(body["values"]["ratio"], json!(1.0), "整数输入按 f64 存");
    assert_eq!(body["values"]["hosts"], json!({"a": ["b"]}));
    assert_eq!(body["values"]["template"], json!("templates/hello.tpl"));

    // 回读：换行原样保留（text 不再是单行）。
    let (status, view) = send(&app, "GET", "/api/plugins/kinds/config", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["values"]["prompt"], json!("第一行\n第二行"));
    assert_eq!(view["values"]["retries"], json!(3));
    assert_eq!(view["fields"][3]["hasValue"], json!(true), "{view}");
}
