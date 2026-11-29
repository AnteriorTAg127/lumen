//! 配置面板的 HTTP 契约（9 种 kind，外加 AstrBot 的 `dict` / `list` 别名）：
//!
//! - `GET /plugins/{id}/config` 除了 `kind` 还要给出各 kind 的上限元数据
//!   （`min` / `max` / `maxChars` / `maxBytes` / `options`），前端才能渲染出带边界的控件；
//! - `PUT` 与清单里的 `check` 共用一套规则，400 的文案直接指到字段名；
//! - `file` 的校验需要插件目录，路由必须把真实目录传进去，否则 `../lumen.db` 就漏了；
//! - `dict` / `list` 是 `json` 的受限别名：`kind` 原样回传（不改写成 `json`），
//!   但顶层形态各只收一种，`maxBytes` 与 `json` 共用。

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

/// AstrBot `_conf_schema.json` 原样抄过来的清单：`dict` 带 `max_bytes`、`list` 用缺省上限。
fn write_alias_plugin(plugins_dir: &Path, id: &str) -> PathBuf {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "AstrBot"
version = "0.1.0"
wasm = "plugin.wasm"

[[config]]
key = "limits"
kind = "dict"
max_bytes = 96

[[config]]
key = "tags"
kind = "list"
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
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
    write_alias_plugin(&config.plugins_dir, "astrbot");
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

#[tokio::test]
async fn astrbot_dict_and_list_keep_their_kind_over_http() {
    let (_dir, app) = fixture().await;

    let (status, view) = send(&app, "GET", "/api/plugins/astrbot/config", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["fields"].as_array().unwrap().len(), 2, "{view}");
    // `kind` 原样回 `dict` / `list`：前端据此写「dict（AstrBot 兼容写法）」而不是显示成 `json`。
    assert_eq!(field(&view, "limits")["kind"], json!("dict"));
    assert_eq!(field(&view, "tags")["kind"], json!("list"));
    // `max_bytes` 与 `json` 共用：显式声明用声明的，没声明给缺省 16 KiB。
    assert_eq!(field(&view, "limits")["maxBytes"], json!(96));
    assert_eq!(
        field(&view, "tags")["maxBytes"],
        json!(16 * 1024),
        "缺省上限与 json 一致"
    );
    assert!(field(&view, "limits")["maxChars"].is_null(), "{view}");
    // 默认值：dict → `{}`、list → `[]`。
    assert_eq!(view["values"]["limits"], json!({}));
    assert_eq!(view["values"]["tags"], json!([]));

    // dict 收到数组：400，文案与清单校验、前端实时校验同一句。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/astrbot/config",
        json!({"values": {"limits": [1, 2]}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"],
        json!("配置项 `limits` 需要 dict（JSON 对象），收到数组")
    );

    // list 收到对象：同样 400。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/astrbot/config",
        json!({"values": {"tags": {"a": 1}}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"],
        json!("配置项 `tags` 需要 list（JSON 数组），收到对象")
    );

    // max_bytes 对别名同样生效（96 字节，塞不下）。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/astrbot/config",
        json!({"values": {"limits": {"k": "x".repeat(120)}}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("超过上限 96"),
        "{body}"
    );

    // 合法保存后回读：对象进对象、数组进数组。
    let (status, body) = send(
        &app,
        "PUT",
        "/api/plugins/astrbot/config",
        json!({"values": {"limits": {"min": 1, "max": 5}, "tags": ["a", "b"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["values"]["limits"], json!({"min": 1, "max": 5}));
    assert_eq!(body["values"]["tags"], json!(["a", "b"]));

    let (status, view) = send(&app, "GET", "/api/plugins/astrbot/config", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["values"]["limits"], json!({"min": 1, "max": 5}));
    assert_eq!(view["values"]["tags"], json!(["a", "b"]));
    assert_eq!(
        field(&view, "limits")["kind"],
        json!("dict"),
        "回读时 kind 不变"
    );
}
