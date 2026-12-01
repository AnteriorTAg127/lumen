//! 体检的契约：十项都在、等级语义不被滥用、`--json` 的形状能贴给脚本。
//!
//! 全部只靠响应正文断言——用户拿到的就是这个 JSON，CLI 的 `--json` 原样打它。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::routes::doctor::CHECK_IDS;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;

const TOKEN: &str = "doctor-fixture";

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

/// 一个申请了 `http` 的插件：`http` 不是默认能力，所以它加载期一定会停在 `blocked`。
fn write_http_plugin(plugins_dir: &std::path::Path, id: &str) {
    let dir = plugins_dir.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"id = "{id}"
name = "Net Demo"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = ["http"]
"#
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
}

async fn fixture() -> (TempDir, Router, Store) {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-doctor-{}", ids::new_id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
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
    (dir, app, store)
}

async fn get(app: &Router, uri: &str) -> Value {
    let request = Request::builder()
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    let body = String::from_utf8(raw.to_vec()).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap_or_else(|err| panic!("不是 JSON：{err}\n{body}"))
}

fn check<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["checks"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"].as_str() == Some(id)))
        .unwrap_or_else(|| panic!("checks 里没有 `{id}`：{}", body["checks"]))
}

#[tokio::test]
async fn default_instance_has_no_fail() {
    let (dir, app, _store) = fixture().await;
    let body = get(&app, "/api/doctor").await;

    let ids: Vec<&str> = body["checks"]
        .as_array()
        .expect("checks 是数组")
        .iter()
        .map(|item| item["id"].as_str().expect("id 是字符串"))
        .collect();
    assert_eq!(ids, CHECK_IDS, "十项检查，顺序固定");

    for item in body["checks"].as_array().unwrap() {
        assert_ne!(
            item["level"],
            Value::from("fail"),
            "刚建好的实例不该有 fail：{item}"
        );
        assert!(
            item["facts"].is_object(),
            "facts 必须是对象：{}",
            item["id"]
        );
    }

    // 新鲜数据目录：库版本自洽、数据目录可写、没有插件申请 http。
    assert_eq!(check(&body, "database")["level"], "ok");
    assert_eq!(check(&body, "data-dir")["level"], "ok");
    assert_eq!(check(&body, "plugin-grants")["level"], "ok");

    // 探针文件必须删干净：体检不许在数据目录里留东西。
    let leftovers: Vec<String> = std::fs::read_dir(&dir.0)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".doctor-"))
        .collect();
    assert!(leftovers.is_empty(), "留下了探针文件：{leftovers:?}");
}

#[tokio::test]
async fn bumped_user_version_makes_database_fail() {
    let (_dir, app, store) = fixture().await;
    store
        .call(|conn| {
            conn.execute_batch("PRAGMA user_version = 999")
                .map_err(|err| lumen_core::Error::internal(err.to_string()))?;
            Ok(())
        })
        .await
        .unwrap();

    let body = get(&app, "/api/doctor").await;
    let database = check(&body, "database");
    assert_eq!(database["level"], "fail", "{database}");
    assert_eq!(database["facts"]["schemaVersion"], 999);
    assert!(
        database["detail"].as_str().unwrap().contains("999"),
        "detail 要带真实版本：{database}"
    );
    assert!(
        body["summary"]["fail"].as_u64().unwrap() >= 1,
        "汇总里 fail 至少 1：{}",
        body["summary"]
    );
}

#[tokio::test]
async fn ungranted_http_plugin_warns_on_grants() {
    let (_dir, app, store) = fixture().await;
    let data_dir = PathBuf::from(&_dir.0);
    // 直接建插件目录再扫一遍：与「用户刚拖进来一个插件」同一条路径。
    let plugins_dir = data_dir.join("plugins");
    write_http_plugin(&plugins_dir, "netdemo");
    let config = AppConfig::resolve(Some(data_dir), None).unwrap();
    let host = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    host.scan().await.unwrap();

    let body = get(&app, "/api/doctor").await;
    let grants = check(&body, "plugin-grants");
    assert_eq!(grants["level"], "warn", "{grants}");
    assert_eq!(grants["facts"]["httpRequested"], 1);
    assert_eq!(grants["facts"]["httpPending"][0], "netdemo");
    assert!(
        grants["hint"].as_str().unwrap().contains("plugin grant"),
        "hint 要给出具体命令：{grants}"
    );

    // 同一个插件在 `plugins` 项里是 blocked（不是 fail：实例还能用）。
    let plugins = check(&body, "plugins");
    assert_eq!(plugins["level"], "warn", "{plugins}");
    assert_eq!(plugins["facts"]["blocked"][0]["id"], "netdemo");
}

#[tokio::test]
async fn json_shape_is_stable() {
    let (_dir, app, _store) = fixture().await;
    let body = get(&app, "/api/doctor").await;

    assert_eq!(body["version"], lumen_api::VERSION);
    assert!(
        body["generatedAt"].as_str().unwrap().ends_with('Z'),
        "generatedAt 是 UTC：{}",
        body["generatedAt"]
    );

    let checks = body["checks"].as_array().unwrap();
    assert_eq!(checks.len(), CHECK_IDS.len());
    for item in checks {
        for key in ["id", "level", "title", "detail", "hint", "facts"] {
            assert!(!item[key].is_null(), "{} 缺字段 {key}", item["id"]);
        }
        assert!(
            !item["hint"].as_str().unwrap().trim().is_empty(),
            "{} 的 hint 不能为空（没有可操作建议就别加这项）",
            item["id"]
        );
        assert!(
            !item["detail"].as_str().unwrap().trim().is_empty(),
            "{} 的 detail 不能为空",
            item["id"]
        );
        assert!(
            ["ok", "warn", "fail"].contains(&item["level"].as_str().unwrap()),
            "等级只有三档：{}",
            item["level"]
        );
    }

    // summary 三项相加必须等于 checks.len()：贴到工单里不会被问「怎么少了一项」。
    let summary = &body["summary"];
    let total = summary["ok"].as_u64().unwrap()
        + summary["warn"].as_u64().unwrap()
        + summary["fail"].as_u64().unwrap();
    assert_eq!(total, checks.len() as u64, "{summary}");
}

/// Windows 没有 POSIX 权限位：只读目录得用 ACL，本测试只在 unix 上跑。
#[cfg(unix)]
#[tokio::test]
async fn unwritable_data_dir_is_a_fail() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, app, _store) = fixture().await;
    let path = dir.0.clone();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o555)).unwrap();

    let body = get(&app, "/api/doctor").await;
    let data_dir = check(&body, "data-dir");
    assert_eq!(
        data_dir["level"], "fail",
        "写不进数据目录就是「现在就坏了」，不能降级成 warn：{data_dir}"
    );
    assert!(
        data_dir["facts"]["error"]
            .as_str()
            .unwrap()
            .contains("denied")
            || !data_dir["facts"]["error"].as_str().unwrap().is_empty(),
        "fail 要带系统给的原话：{data_dir}"
    );

    // 恢复权限，TempDir 的 Drop 才删得掉这个目录。
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
