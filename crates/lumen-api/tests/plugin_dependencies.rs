//! 插件依赖在 HTTP 层的契约：
//!
//! - `POST /api/plugins/install-order` 给出「按什么顺序装」，缺依赖 / 成环时
//!   把原因写在 `errors` 里（此时 `order` 为空，先修问题再预览）；
//! - 装一个依赖没满足的插件：400、文案带缺失清单，**且刚装进去的目录被回滚删掉**，
//!   不能在插件目录里留下一个永远加载不了的半成品。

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
use lumen_plugins::{registry::RegistryIndex, PluginHost};
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "plugin-deps-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 能加载、但什么都不做的 wasm：依赖门禁在 wasm 之前，够用。
fn quiet_wat() -> String {
    r#"(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 0))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64) (i64.const 0)))"#
        .to_string()
}

/// 把仓库目录的插件扫成 `index.json`（install-order 读的就是它）。
fn build_index(repo: &Path) {
    let index = RegistryIndex::build(repo, None).unwrap();
    index.write(&repo.join("index.json")).unwrap();
}

/// 在 `root/<id>/` 写一个最小插件目录，返回目录路径。
fn write_plugin(root: &Path, id: &str, version: &str, deps: &[(&str, &str)]) -> PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nwasm = \"plugin.wasm\"\n"
    );
    if !deps.is_empty() {
        manifest.push_str("\n[dependencies]\n");
        for (key, constraint) in deps {
            manifest.push_str(&format!("{key} = \"{constraint}\"\n"));
        }
    }
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::write(dir.join("plugin.wasm"), quiet_wat()).unwrap();
    dir
}

/// 起一个空插件目录的实例，返回（临时根目录, app, 仓库源目录）。
async fn fixture() -> (TempDir, Router, PathBuf) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("lumen-plugin-deps-api-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
    plugins.scan().await.unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    let sources = dir.0.join("repo");
    std::fs::create_dir_all(&sources).unwrap();
    (dir, app, sources)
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

/// 干净的仓库：order 里 base 在 web 前面，missing / errors 都是空数组。
#[tokio::test]
async fn install_order_previews_dependency_first() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "base", "0.3.0", &[]);
    write_plugin(&repo, "web", "1.0.0", &[("base", ">=0.2.0")]);
    build_index(&repo);

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install-order",
        json!({ "repo": repo.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["order"], json!(["base", "web"]), "{body}");
    assert_eq!(body["missing"], json!([]), "{body}");
    assert_eq!(body["errors"], json!([]), "{body}");

    // 不带 repo：看本机已装的这批（这里一个都没装，两个数组都空）。
    let (status, body) = send(&app, "POST", "/api/plugins/install-order", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["order"], json!([]), "{body}");

    // 单个插件目录也能预览：依赖还没装就明说装不了，而不是给一个装不上的顺序。
    let web = repo.join("web");
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install-order",
        json!({ "repo": web.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["order"], json!([]), "{body}");
    assert!(
        body["missing"]
            .to_string()
            .contains("`web` 需要 base >=0.2.0"),
        "{body}"
    );

    // 依赖装好之后再预览同一个目录：order 就只剩它自己。
    let base = repo.join("base");
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install",
        json!({ "path": base.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install-order",
        json!({ "repo": web.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["order"], json!(["web"]), "{body}");
    assert_eq!(body["missing"], json!([]), "{body}");
    assert_eq!(body["errors"], json!([]), "{body}");
}

/// 仓库里有装不上的插件：order 为空，把「缺谁」和原因都说清楚。
#[tokio::test]
async fn install_order_reports_missing_dependency() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "web", "1.0.0", &[("ghost", "*")]);
    build_index(&repo);

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install-order",
        json!({ "repo": repo.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["order"], json!([]), "{body}");
    let missing = body["missing"].to_string();
    assert!(missing.contains("`web` 需要 ghost *"), "{body}");
    assert!(missing.contains("当前未安装"), "{body}");
    let errors = body["errors"].to_string();
    assert!(errors.contains("缺少依赖 `ghost *`"), "{body}");
}

/// 依赖没满足就装：400 + 缺失清单，且插件目录里不留残骸。
#[tokio::test]
async fn install_rejects_missing_dependency_and_rolls_back() {
    let (dir, app, repo) = fixture().await;
    let needy = write_plugin(&repo, "needy", "1.0.0", &[("base", ">=0.2.0")]);

    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install",
        json!({ "path": needy.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("缺少依赖"), "{body}");
    assert!(error.contains("base >=0.2.0"), "{body}");
    assert!(error.contains("已回滚安装"), "{body}");

    // 回滚到「装之前」：列表里没有它，插件目录里也没有它（不是只把记录删掉）。
    assert!(
        !dir.0.join("plugins").join("needy").exists(),
        "缺依赖被拒后，刚拷进插件目录的那份必须删掉"
    );
    let (status, body) = send(&app, "GET", "/api/plugins", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let plugins = body.as_array().expect("插件列表是数组");
    assert!(
        plugins.iter().all(|plugin| plugin["id"] != "needy"),
        "回滚后不该留下安装记录：{body}"
    );

    // 先装依赖，同一个插件就装得上了（证明拒绝只针对「真的缺」）。
    write_plugin(&repo, "base", "0.3.0", &[]);
    let base = repo.join("base");
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install",
        json!({ "path": base.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        &app,
        "POST",
        "/api/plugins/install",
        json!({ "path": needy.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "needy", "{body}");
    assert_eq!(body["status"], "loaded", "{body}");

    let (_, body) = send(&app, "GET", "/api/plugins", Value::Null).await;
    let needy_row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["id"] == "needy")
        .expect("装上了就该在列表里");
    assert_eq!(needy_row["status"], "loaded");
}

/// 目录已经在插件目录里、又缺依赖（手工拷进来的那种）：不加载，状态是 error。
#[tokio::test]
async fn scan_marks_plugin_with_missing_dependency_as_error() {
    let (dir, app, _repo) = fixture().await;
    let plugins_dir = dir.0.join("plugins");
    write_plugin(&plugins_dir, "needy", "1.0.0", &[("ghost", "*")]);

    let (status, body) = send(&app, "POST", "/api/plugins/scan", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = send(&app, "GET", "/api/plugins", Value::Null).await;
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["id"] == "needy")
        .expect("缺依赖的插件也要列出来，用户才知道为什么没生效");
    assert_eq!(row["status"], "error", "{row}");
    let last_error = row["lastError"].as_str().unwrap_or_default();
    assert!(last_error.contains("缺少依赖"), "{row}");
    assert!(last_error.contains("ghost *"), "{row}");
}

/// 本地仓库的市场列表：安装前要把能力、页面、钩子、工具数与依赖摊开。
#[tokio::test]
async fn market_index_exposes_capabilities_pages_and_hooks() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "base", "0.3.0", &[]);
    let netkit = repo.join("netkit");
    std::fs::create_dir_all(&netkit).unwrap();
    std::fs::write(
        netkit.join("plugin.toml"),
        r#"id = "netkit"
name = "联网工具箱"
version = "0.4.0"
wasm = "plugin.wasm"
min_lumen = "0.1.0"
permissions = ["http", "kv", "log"]

[[tools]]
name = "fetch_url"
description = "抓一个地址"

[[pages]]
name = "overview"
title = "概览"
entry = "overview.html"

[[pages]]
name = "stats"
title = "统计"
entry = "stats.html"

[[hooks]]
name = "tool.before"

[[hooks]]
name = "tool.after"

[dependencies]
base = ">=0.2.0"
"#,
    )
    .unwrap();
    std::fs::write(netkit.join("plugin.wasm"), quiet_wat()).unwrap();
    build_index(&repo);

    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/market?repo={}", repo.display()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let netkit = body["plugins"]
        .as_array()
        .expect("市场条目是数组")
        .iter()
        .find(|plugin| plugin["id"] == "netkit")
        .expect("仓库里的插件都要列出来");

    assert_eq!(netkit["permissions"], json!(["http", "kv", "log"]));
    assert_eq!(netkit["pages"], json!(["overview", "stats"]));
    assert_eq!(netkit["hooks"], json!(["tool.before", "tool.after"]));
    assert_eq!(netkit["tools"], json!(1), "工具只回数量：{netkit}");
    assert_eq!(netkit["dependencies"]["base"], ">=0.2.0");
    assert_eq!(netkit["minLumen"], "0.1.0");
    assert_eq!(netkit["compatible"], true);
    assert_eq!(netkit["installed"], false);
    assert_eq!(netkit["installedVersion"], Value::Null);
    assert_eq!(netkit["hasUpdate"], false);
    assert_eq!(
        netkit["sha256"].as_str().map(str::len),
        Some(64),
        "摘要字段不能因为加字段就丢：{netkit}"
    );
}

/// 市场条目的钩子详情：`hooks` 保持字符串数组（老契约），`hookDetails` 带声明面。
///
/// 「钩子 · 工具调用前（拦截）· 读工具名与参数」这一行就靠 `title` / `kind` /
/// `reads` 渲染；老插件没写这些字段时它们是缺省值，前端退回只显示名字。
#[tokio::test]
async fn market_entry_carries_hook_details() {
    let (_dir, app, repo) = fixture().await;
    let guarded = repo.join("guarded");
    std::fs::create_dir_all(&guarded).unwrap();
    std::fs::write(
        guarded.join("plugin.toml"),
        r#"id = "guarded"
name = "守卫"
version = "0.2.0"
wasm = "plugin.wasm"

[[hooks]]
name = "tool.before"
description = "工作目录之外的写入一律拒绝"
kind = "gate"
reads = ["tool.name", "tool.args"]
writes = []

[[hooks]]
name = "turn.before"
description = "给本轮补一句环境提示"
reads = ["turn.text"]
writes = ["turn.note"]
"#,
    )
    .unwrap();
    std::fs::write(guarded.join("plugin.wasm"), quiet_wat()).unwrap();
    build_index(&repo);

    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/market?repo={}", repo.display()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = body["plugins"]
        .as_array()
        .expect("市场条目是数组")
        .iter()
        .find(|plugin| plugin["id"] == "guarded")
        .expect("仓库里的插件都要列出来");

    // 老契约：`hooks` 还是字符串数组。
    assert_eq!(entry["hooks"], json!(["tool.before", "turn.before"]));

    let details = entry["hookDetails"].as_array().expect("hookDetails 是数组");
    assert_eq!(details.len(), 2, "{entry}");
    assert_eq!(
        details[0],
        json!({
            "name": "tool.before",
            "title": "工具调用前",
            "kind": "gate",
            "description": "工作目录之外的写入一律拒绝",
            "reads": ["tool.name", "tool.args"],
            "writes": [],
            // 声明了 reads 就有 enforced：宿主要按声明裁剪载荷。
            "enforced": true,
        }),
        "拦截型钩子要有 title / kind / description"
    );
    assert_eq!(details[1]["kind"], "notify", "没写 kind 按钩子点推导");
    assert_eq!(details[1]["writes"], json!(["turn.note"]));
    assert_eq!(
        details[1]["enforced"],
        json!(true),
        "写了 writes 也算受约束"
    );
    assert_eq!(details[1]["title"], "回合开始前");
}

/// `GET /api/plugins` 与 `GET /api/plugins/{id}/hooks` 也要带同样的声明面。
#[tokio::test]
async fn plugin_list_and_hooks_endpoint_carry_hook_details() {
    let (_dir, app, _repo) = fixture().await;
    let plugins_dir = _dir.0.join("plugins").join("guard");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::write(
        plugins_dir.join("plugin.toml"),
        r#"id = "guard"
name = "守卫"
version = "0.2.0"
wasm = "plugin.wasm"

[[hooks]]
name = "tool.before"
description = "工作目录之外的写入一律拒绝"
kind = "gate"
reads = ["tool.name", "tool.args"]
"#,
    )
    .unwrap();
    std::fs::write(plugins_dir.join("plugin.wasm"), quiet_wat()).unwrap();
    let (status, body) = send(&app, "POST", "/api/plugins/scan", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = send(&app, "GET", "/api/plugins", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = body
        .as_array()
        .expect("插件列表是数组")
        .iter()
        .find(|plugin| plugin["id"] == "guard")
        .expect("扫描过的插件要列出来");
    assert_eq!(row["hooks"], json!(["tool.before"]), "老契约不变：{row}");
    assert_eq!(row["hookDetails"][0]["kind"], "gate", "{row}");
    assert_eq!(
        row["hookDetails"][0]["description"],
        "工作目录之外的写入一律拒绝"
    );
    assert_eq!(
        row["hookDetails"][0]["reads"],
        json!(["tool.name", "tool.args"])
    );
    assert_eq!(
        row["hookDetails"][0]["enforced"],
        json!(true),
        "声明了 reads 的钩子要标受约束：{row}"
    );

    let (status, body) = send(&app, "GET", "/api/plugins/guard/hooks", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["hooks"][0]["name"], "tool.before");
    assert_eq!(
        body["hooks"][0]["label"], "工具调用前",
        "label 是 title 的旧名"
    );
    assert_eq!(body["hooks"][0]["title"], "工具调用前");
    assert_eq!(body["hooks"][0]["kind"], "gate");
    assert_eq!(body["hooks"][0]["writes"], json!([]));
}

/// `GET /api/plugins/market/plan`：先算账再动手——会装谁、谁已满足、谁挡住。
///
/// 挡路时也返回 200（原因在 `blocked` 里），前端要能拿它显示原因，
/// 而不是只收到一句 400。
#[tokio::test]
async fn market_plan_reports_order_and_blockers() {
    let (_dir, app, repo) = fixture().await;
    write_plugin(&repo, "base", "0.3.0", &[]);
    write_plugin(&repo, "web", "1.0.0", &[("base", ">=0.2.0")]);
    // 依赖一个仓库里没有的插件：这一条要落在 blocked.missing 里
    write_plugin(&repo, "kit", "0.3.0", &[("ghost", "*")]);
    build_index(&repo);
    let repo_arg = repo.to_string_lossy().to_string();

    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/market/plan?repo={repo_arg}&id=web"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["repo"], json!(repo_arg), "{body}");
    assert_eq!(body["id"], "web", "{body}");
    assert_eq!(body["order"], json!(["base", "web"]), "{body}");
    assert_eq!(body["already"], json!([]), "{body}");
    assert_eq!(body["install"][0]["id"], "base", "{body}");
    assert_eq!(body["install"][0]["version"], "0.3.0", "{body}");
    assert_eq!(
        body["install"][1]["dependencies"],
        json!({ "base": ">=0.2.0" }),
        "条目摘要要带依赖声明：{body}"
    );
    assert_eq!(body["blocked"]["versionIssues"], json!([]), "{body}");
    assert_eq!(body["blocked"]["missing"], json!([]), "{body}");
    assert_eq!(body["blocked"]["reason"], Value::Null, "{body}");

    // 缺依赖：200 + blocked 里给原因
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/plugins/market/plan?repo={repo_arg}&id=kit"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["blocked"]["missing"][0]["plugin"], "kit", "{body}");
    assert_eq!(
        body["blocked"]["missing"][0]["requirement"], "ghost *",
        "{body}"
    );
    let reason = body["blocked"]["reason"].as_str().expect("要有原因");
    assert!(reason.contains("仓库里没有"), "{reason}");
}
