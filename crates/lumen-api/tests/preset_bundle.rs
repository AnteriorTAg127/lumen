//! 「预设连同技能一起走」：`lumen-preset/2` 的导出与导入。
//!
//! 五条契约：
//! 1. 不带 `withSkills` 时导出与升级前一致——format 仍是 `/1`，不多出任何键
//!    （两次 GET 除 `exportedAt` 外逐字节相同）；
//! 2. `withSkills=1` 升到 `/2`：`skills` 按 `preset.skills` 顺序、只收确实存在的，
//!    缺失的名字进 `skillsOmitted`（全在时这个键不出现）；
//! 3. 导入 `/2` 先写技能再建预设；`rename` 之后 `preset.skills` 指向落地的新名字，
//!    导入完不会立刻出现 doctor 的 `sessions.skill-missing`；
//! 4. `skip` 保留本机正文、`overwrite` 覆盖正文，两者都保持原名，计数各自分开；
//! 5. 技能名不合法 / 正文为空 / 正文超 256 KiB → 400，消息里点名是哪个技能。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;

const TOKEN: &str = "preset-bundle-fixture";
/// `SkillStore::MAX_BYTES` 的同值副本：单文件 256 KiB。
const SKILL_MAX_BYTES: usize = 256 * 1024;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-preset-bundle-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn fixture() -> (TempDir, Router) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app)
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (status, raw) = send_raw(app, method, uri, body).await;
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

/// 导出是 `attachment` 下载，正文不一定被测试解析——原样拿字节。
async fn send_raw(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    (status, raw.to_vec())
}

/// 建一条预设，返回它的 id。
async fn seed_preset(app: &Router, name: &str, skills: &[&str]) -> String {
    let (status, created) = send(
        app,
        "POST",
        "/api/presets",
        Some(json!({
            "name": name,
            "modelId": "deepseek-v3",
            "skills": skills,
            "allowedTools": ["read_file"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建预设失败：{created}");
    created["preset"]["id"]
        .as_str()
        .expect("预设要有 id")
        .to_string()
}

/// 通过技能库接口落一个技能，返回磁盘上 `SKILL.md` 的原文（导出带的就是这份）。
async fn seed_skill(app: &Router, dir: &TempDir, name: &str, body: &str) -> String {
    let (status, saved) = send(
        app,
        "PUT",
        &format!("/api/skills/{name}"),
        Some(json!({ "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "写技能失败：{saved}");
    raw_skill(dir, name)
}

/// 直接读技能库里的文件：`read_raw` 交付的是原文，不是拼回来的。
fn raw_skill(dir: &TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.0.join("skills").join(name).join("SKILL.md")).unwrap()
}

/// 读技能当前的正文（接口返回的 `body`，不含 frontmatter）。
async fn skill_body(app: &Router, name: &str) -> String {
    let (status, skill) = send(app, "GET", &format!("/api/skills/{name}"), None).await;
    assert_eq!(status, StatusCode::OK, "技能 {name} 读不到：{skill}");
    skill["body"].as_str().unwrap_or_default().to_string()
}

fn parsed(raw: &[u8]) -> Value {
    serde_json::from_slice(raw).expect("导出正文应是 JSON")
}

/// 抹掉 `exportedAt` 那一行：两次 GET 之间它本来就会变，其余必须逐字节相同。
fn without_exported_at(raw: &[u8]) -> String {
    String::from_utf8(raw.to_vec())
        .unwrap()
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"exportedAt\""))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn export_without_with_skills_stays_byte_identical() {
    let (_dir, app) = fixture().await;
    seed_skill(&app, &_dir, "alpha-one", "alpha body").await;
    let id = seed_preset(&app, "只搬名字", &["alpha-one"]).await;

    let first = send_raw(&app, "GET", &format!("/api/presets/{id}/export"), None).await;
    let second = send_raw(&app, "GET", &format!("/api/presets/{id}/export"), None).await;
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(second.0, StatusCode::OK);
    assert_eq!(
        without_exported_at(&first.1),
        without_exported_at(&second.1),
        "两次导出除 exportedAt 外必须逐字节相同"
    );

    let body = parsed(&first.1);
    assert_eq!(body["format"], "lumen-preset/1");
    let keys = body
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(keys, vec!["exportedAt", "format", "preset"]);
    assert!(body.get("skills").is_none(), "默认导出不带技能正文");
    assert!(body.get("skillsOmitted").is_none());
    // 配方里不该出现实例字段。
    let preset = &body["preset"];
    assert!(preset.get("id").is_none());
    assert!(preset.get("createdAt").is_none());

    // `withSkills` 只认 1/true：0、true-ish 的别的值都退回 /1。
    for ignored in ["0", "false", "", "yes"] {
        let (status, raw) = send_raw(
            &app,
            "GET",
            &format!("/api/presets/{id}/export?withSkills={ignored}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            parsed(&raw)["format"],
            "lumen-preset/1",
            "withSkills={ignored}"
        );
    }
}

#[tokio::test]
async fn export_with_skills_bundles_content_and_omits_missing() {
    let (_dir, app) = fixture().await;
    let alpha = seed_skill(&app, &_dir, "alpha-one", "alpha body").await;
    let beta = seed_skill(&app, &_dir, "beta-two", "beta body").await;
    // 白名单里的 ghost 从来没落过盘：导出时降级到 skillsOmitted。
    let id = seed_preset(&app, "带技能导出", &["beta-two", "ghost", "alpha-one"]).await;

    let (status, raw) = send_raw(
        &app,
        "GET",
        &format!("/api/presets/{id}/export?withSkills=1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = parsed(&raw);
    assert_eq!(body["format"], "lumen-preset/2");

    let skills = body["skills"].as_array().expect("要带 skills 数组");
    let names = skills
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec!["beta-two", "alpha-one"],
        "顺序跟 preset.skills 一致"
    );
    assert_eq!(skills[0]["content"], beta.as_str());
    assert_eq!(skills[1]["content"], alpha.as_str());
    assert_eq!(
        body["skillsOmitted"],
        json!(["ghost"]),
        "缺失的名字要单独列出来"
    );
    // 预设本体仍然带着白名单名字（导出不改配方）。
    assert_eq!(
        body["preset"]["skills"],
        json!(["beta-two", "ghost", "alpha-one"])
    );

    // `true` 与 `1` 等价；全部存在时 skillsOmitted 整个键不出现。
    let (status, raw) = send_raw(
        &app,
        "GET",
        &format!("/api/presets/{id}/export?withSkills=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(parsed(&raw)["skillsOmitted"].is_array());

    let id2 = seed_preset(&app, "技能齐全", &["alpha-one"]).await;
    let (_, raw) = send_raw(
        &app,
        "GET",
        &format!("/api/presets/{id2}/export?withSkills=1"),
        None,
    )
    .await;
    let body = parsed(&raw);
    assert_eq!(body["skills"].as_array().unwrap().len(), 1);
    assert!(body.get("skillsOmitted").is_none(), "没有缺失就不要这个键");
}

#[tokio::test]
async fn import_v2_renames_and_rewires_whitelist() {
    let (_dir, app) = fixture().await;
    // 本机已有 alpha-one：rename 应该落到 alpha-one-2。
    let local = seed_skill(&app, &_dir, "alpha-one", "local body").await;

    let (status, imported) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "带技能导入", "modelId": "deepseek-v3", "skills": ["alpha-one", "fresh"] },
            "skills": [
                { "name": "alpha-one", "content": "imported body" },
                { "name": "fresh", "content": "fresh body" },
                { "name": "not-whitelisted", "content": "ignored body" },
            ],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "导入失败：{imported}");

    let stats = &imported["skills"];
    assert_eq!(stats["imported"], 1, "fresh 是新的：{stats}");
    assert_eq!(stats["renamed"], 1, "alpha-one 撞名后改号：{stats}");
    assert_eq!(stats["skipped"], 0);
    assert_eq!(stats["overwritten"], 0);
    assert_eq!(stats["ignored"], 1, "白名单外的条目只计数：{stats}");
    assert_eq!(stats["names"], json!(["alpha-one-2", "fresh"]));

    // 预设里的白名单已经指向落地的名字——否则导入完立刻是 skill-missing。
    let saved = &imported["preset"];
    assert_eq!(saved["skills"], json!(["alpha-one-2", "fresh"]));
    assert_eq!(
        skill_body(&app, "alpha-one-2").await.trim(),
        "imported body"
    );
    assert_eq!(
        skill_body(&app, "alpha-one").await.trim(),
        "local body",
        "rename 只动新名字，本机原有的 alpha-one 一字不改"
    );
    let _ = local;
    let (status, _) = send(&app, "GET", "/api/skills/not-whitelisted", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "白名单外的技能不该落地");
}

#[tokio::test]
async fn import_v2_skip_keeps_local_and_overwrite_replaces_it() {
    let (_dir, app) = fixture().await;
    seed_skill(&app, &_dir, "alpha-one", "local body").await;

    // skip：本机正文原样保留，白名单保持原名。
    let (status, imported) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "跳过技能", "skills": ["alpha-one"] },
            "skillConflict": "skip",
            "skills": [{ "name": "alpha-one", "content": "imported body" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "导入失败：{imported}");
    assert_eq!(imported["skills"]["skipped"], 1);
    assert_eq!(imported["skills"]["imported"], 0);
    assert_eq!(imported["skills"]["renamed"], 0);
    assert_eq!(imported["skills"]["names"], json!(["alpha-one"]));
    assert_eq!(imported["preset"]["skills"], json!(["alpha-one"]));
    assert_eq!(skill_body(&app, "alpha-one").await.trim(), "local body");

    // overwrite：同一个名字，正文换成包里的。
    let (status, imported) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "覆盖技能", "skills": ["alpha-one"] },
            "skillConflict": "overwrite",
            "skills": [{ "name": "alpha-one", "content": "overwritten body" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "导入失败：{imported}");
    assert_eq!(imported["skills"]["overwritten"], 1);
    assert_eq!(imported["skills"]["skipped"], 0);
    assert_eq!(imported["skills"]["names"], json!(["alpha-one"]));
    assert_eq!(imported["preset"]["skills"], json!(["alpha-one"]));
    assert_eq!(
        skill_body(&app, "alpha-one").await.trim(),
        "overwritten body"
    );
    // 改名策略没参与，本机也不该多出 alpha-one-2。
    let (status, _) = send(&app, "GET", "/api/skills/alpha-one-2", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn import_v2_rejects_bad_skill_with_name_in_message() {
    let (_dir, app) = fixture().await;

    // 名字不合法：消息里点名。
    let (status, error) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "坏名字", "skills": ["Bad Name"] },
            "skills": [{ "name": "Bad Name", "content": "x" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(
        error["error"]
            .as_str()
            .unwrap_or_default()
            .contains("Bad Name"),
        "错误里要点名技能：{error}"
    );

    // 正文为空。
    let (status, error) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "空正文", "skills": ["empty-one"] },
            "skills": [{ "name": "empty-one", "content": "   \n" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error["error"]
        .as_str()
        .unwrap_or_default()
        .contains("empty-one"));

    // 单个 SKILL.md 超 256 KiB。
    let (status, error) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "超大正文", "skills": ["huge-one"] },
            "skills": [{ "name": "huge-one", "content": "x".repeat(SKILL_MAX_BYTES + 1) }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error["error"]
        .as_str()
        .unwrap_or_default()
        .contains("huge-one"));

    // 校验是整包先做：一个坏条目不该让好技能先落地。
    let (status, _) = send(&app, "GET", "/api/skills/empty-one", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // 也没有留下半条预设。
    let (_, presets) = send(&app, "GET", "/api/presets", None).await;
    assert_eq!(presets["count"], 0, "不该留下半条预设：{presets}");
}

#[tokio::test]
async fn import_v1_reports_zero_skill_stats() {
    let (_dir, app) = fixture().await;
    seed_skill(&app, &_dir, "alpha-one", "alpha body").await;

    // `/1` 即使塞了 skills 也不读：旧格式的语义就是只搬名字。
    let (status, imported) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/1",
            "preset": { "name": "旧格式", "skills": ["alpha-one"] },
            "skills": [{ "name": "alpha-2", "content": "x" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "导入失败：{imported}");
    assert_eq!(
        imported["skills"],
        json!({
            "imported": 0,
            "renamed": 0,
            "skipped": 0,
            "overwritten": 0,
            "ignored": 0,
            "names": [],
        })
    );
    assert_eq!(imported["preset"]["skills"], json!(["alpha-one"]));
    let (status, _) = send(&app, "GET", "/api/skills/alpha-2", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 未知 format 也要点出两个可选值。
    let (status, error) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({ "format": "lumen-preset/9", "preset": { "name": "x" } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    let message = error["error"].as_str().unwrap_or_default();
    assert!(message.contains("lumen-preset/2"), "{error}");
    // 非法的 skillConflict 也是 400，而不是静默退回 rename。
    let (status, error) = send(
        &app,
        "POST",
        "/api/presets/import",
        Some(json!({
            "format": "lumen-preset/2",
            "preset": { "name": "坏策略", "skills": [] },
            "skillConflict": "merge",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error["error"]
        .as_str()
        .unwrap_or_default()
        .contains("merge"));
}
