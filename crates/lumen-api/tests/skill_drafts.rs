//! 候选技能（draft）的五条路由：列表 / 写入 / 详情 / 采纳 / 丢弃。
//!
//! 契约重点：候选不进技能清单，只有 `/promote`（由人触发）之后才出现在
//! `GET /api/skills` 里，并且同名技能已存在时默认 409 而不是悄悄覆盖。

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

const TOKEN: &str = "skill-drafts-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-skill-drafts-api-{}", ids::new_id()));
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
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn create_list_read_and_delete_draft() {
    let (_dir, app) = fixture().await;

    // 空库：count 0，不是错误。
    let (status, empty) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["count"], 0);
    assert!(empty["items"].as_array().unwrap().is_empty());

    let (status, created) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "release-notes",
            "description": "整理发版说明：按提交历史",
            "body": "## 步骤\n\n1. 拉提交\n2. 归类\n",
            "sourceSession": "s_test",
            "proposedBy": "session:s_test",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["name"], "release-notes");
    assert_eq!(created["description"], "整理发版说明：按提交历史");
    assert_eq!(created["proposedBy"], "session:s_test");
    assert_eq!(created["sourceSession"], "s_test");
    assert!(created["bytes"].as_u64().unwrap() > 0);
    assert!(created["proposedAt"].as_str().unwrap().ends_with('Z'));

    // 候选还在候选目录里，技能清单里没有。
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 1);
    assert_eq!(drafts["items"][0]["name"], "release-notes");
    let (_, skills) = send(&app, "GET", "/api/skills", None).await;
    assert!(
        skills["items"].as_array().unwrap().is_empty(),
        "候选不该出现在技能清单里：{skills}"
    );

    // 详情是 `{...summary, body}`，path 不在里面（候选是单文件）。
    let (status, detail) = send(&app, "GET", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["name"], "release-notes");
    assert_eq!(detail["proposedBy"], "session:s_test");
    assert!(
        detail["body"].as_str().unwrap().contains("## 步骤"),
        "{detail}"
    );

    // 覆盖同名候选：仍是 200，count 不变。
    let (status, updated) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "release-notes",
            "description": "改过的说明",
            "body": "改过的正文",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["description"], "改过的说明");
    assert_eq!(updated["proposedBy"], "api", "缺省提议者记为 api");
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 1);

    // 丢弃。
    let (status, deleted) = send(&app, "DELETE", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["name"], "release-notes");
    let (status, _) = send(&app, "DELETE", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, "GET", "/api/skills/drafts/release-notes", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn promote_puts_draft_into_skill_list() {
    let (_dir, app) = fixture().await;
    send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "tidy-up",
            "description": "收拾工作区",
            "body": "先看 git status，再删临时文件。",
            "proposedBy": "agent",
        })),
    )
    .await;

    let (status, promoted) = send(
        &app,
        "POST",
        "/api/skills/drafts/tidy-up/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    assert_eq!(promoted["promoted"], true);
    // skill 的形状与 GET /api/skills/{name} 一致：summary/frontmatter/body。
    assert_eq!(promoted["skill"]["summary"]["name"], "tidy-up");
    assert_eq!(promoted["skill"]["summary"]["description"], "收拾工作区");
    assert_eq!(promoted["skill"]["frontmatter"]["enabled"], "true");
    assert!(promoted["skill"]["body"]
        .as_str()
        .unwrap()
        .contains("先看 git status"));

    // 采纳后：技能清单里有、候选列表里没有、候选文件也被删掉。
    let (_, skills) = send(&app, "GET", "/api/skills", None).await;
    let names: Vec<&str> = skills["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["tidy-up"]);
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 0);

    // 技能详情可读，正文与候选一致。
    let (status, skill) = send(&app, "GET", "/api/skills/tidy-up", None).await;
    assert_eq!(status, StatusCode::OK, "{skill}");
    assert!(skill["body"].as_str().unwrap().contains("临时文件"));
}

#[tokio::test]
async fn draft_name_taken_by_skill_is_conflict() {
    let (_dir, app) = fixture().await;
    let (status, _) = send(
        &app,
        "PUT",
        "/api/skills/already-there",
        Some(json!({ "description": "真技能", "body": "正文" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({ "name": "already-there", "body": "候选正文" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict");
    assert!(
        body["error"].as_str().unwrap().contains("skill_write"),
        "{body}"
    );
}

#[tokio::test]
async fn promote_conflict_then_overwrite() {
    let (_dir, app) = fixture().await;
    // 先提候选，再让真技能用同一名字出现（模型另写了同名技能）。
    send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({ "name": "same-name", "description": "候选说明", "body": "候选正文" })),
    )
    .await;
    let (status, _) = send(
        &app,
        "PUT",
        "/api/skills/same-name",
        Some(json!({ "description": "旧技能", "body": "旧正文" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 不带 overwrite：409，且技能与候选都没被动过。
    let (status, body) = send(
        &app,
        "POST",
        "/api/skills/drafts/same-name/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("overwrite"));
    let (_, skill) = send(&app, "GET", "/api/skills/same-name", None).await;
    assert_eq!(skill["summary"]["description"], "旧技能");

    // 带 overwrite：覆盖，候选消失。
    let (status, promoted) = send(
        &app,
        "POST",
        "/api/skills/drafts/same-name/promote",
        Some(json!({ "overwrite": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    let (_, skill) = send(&app, "GET", "/api/skills/same-name", None).await;
    assert_eq!(skill["summary"]["description"], "候选说明");
    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(drafts["count"], 0);
}

#[tokio::test]
async fn invalid_name_is_bad_request_and_missing_is_not_found() {
    let (_dir, app) = fixture().await;

    let (status, body) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({ "name": "Bad Name", "body": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "bad_request");

    let (status, _) = send(&app, "GET", "/api/skills/drafts/Bad%20Name", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, "DELETE", "/api/skills/drafts/Bad%20Name", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &app,
        "POST",
        "/api/skills/drafts/Bad%20Name/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = send(&app, "GET", "/api/skills/drafts/missing-one", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
    let (status, _) = send(
        &app,
        "POST",
        "/api/skills/drafts/missing-one/promote",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 沉睡分档与批量清理：`bucket` 过滤、`purge` 的 dryRun/真删与入参校验。
// 改 `updated-at` 用直接写文件（frontmatter 是扁平文本），不引额外依赖。
// ---------------------------------------------------------------------------

fn draft_path(dir: &TempDir, name: &str) -> PathBuf {
    dir.0.join("skill-drafts").join(format!("{name}.md"))
}

/// 把候选 frontmatter 里的 `updated-at:` 改成 `days` 天前。
fn backdate(dir: &TempDir, name: &str, days: i64) {
    let path = draft_path(dir, name);
    let text = std::fs::read_to_string(&path).unwrap();
    let stamp = chrono::Utc::now() - chrono::TimeDelta::try_days(days).unwrap();
    let line = format!(
        "updated-at: {}",
        stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let mut replaced = false;
    let mut out = String::new();
    for current in text.lines() {
        if current.starts_with("updated-at:") {
            out.push_str(&line);
            replaced = true;
        } else {
            out.push_str(current);
        }
        out.push('\n');
    }
    assert!(replaced, "候选 {name} 缺少 updated-at 行");
    std::fs::write(&path, out).unwrap();
}

async fn create_draft(app: &Router, name: &str) {
    let (status, body) = send(
        app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": name,
            "description": format!("{name} 的说明"),
            "body": "正文\n",
            "proposedBy": "session:s_test",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn bucket_query_filters_drafts() {
    let (dir, app) = fixture().await;
    for name in ["keep-fresh", "half-stale", "deep-sleeping"] {
        create_draft(&app, name).await;
    }
    backdate(&dir, "half-stale", 12);
    backdate(&dir, "deep-sleeping", 45);

    let (status, all) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["count"], 3, "不带 bucket 就是全部");
    // 两条响应里的条目都带 ageDays/bucket，大小写是 camelCase。
    assert!(all["items"][0]["bucket"].as_str().is_some());
    assert!(all["items"][0]["ageDays"].is_number());

    let (status, fresh) = send(&app, "GET", "/api/skills/drafts?bucket=fresh", None).await;
    assert_eq!(status, StatusCode::OK, "{fresh}");
    assert_eq!(fresh["count"], 1);
    assert_eq!(fresh["items"][0]["name"], "keep-fresh");
    assert_eq!(fresh["items"][0]["bucket"], "fresh");
    assert_eq!(fresh["items"][0]["ageDays"], 0);

    let (status, stale) = send(&app, "GET", "/api/skills/drafts?bucket=stale", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stale["count"], 1);
    assert_eq!(stale["items"][0]["name"], "half-stale");

    // 大小写不敏感。
    let (status, sleeping) = send(&app, "GET", "/api/skills/drafts?bucket=SLEEPING", None).await;
    assert_eq!(status, StatusCode::OK, "{sleeping}");
    assert_eq!(sleeping["count"], 1);
    assert_eq!(sleeping["items"][0]["name"], "deep-sleeping");

    // 详情也带同样两个字段。
    let (status, one) = send(&app, "GET", "/api/skills/drafts/deep-sleeping", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["bucket"], "sleeping");
    assert_eq!(one["ageDays"], 45);
}

#[tokio::test]
async fn bucket_query_rejects_unknown_value() {
    let (_dir, app) = fixture().await;
    let (status, body) = send(&app, "GET", "/api/skills/drafts?bucket=zombie", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body.to_string();
    assert!(message.contains("fresh / stale / sleeping"), "{message}");

    // 空值当作没传，不清空列表也不算错。
    let (status, body) = send(&app, "GET", "/api/skills/drafts?bucket=", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn purge_dry_run_reports_then_real_purge_deletes() {
    let (dir, app) = fixture().await;
    for name in ["old-a", "old-b", "young"] {
        create_draft(&app, name).await;
    }
    backdate(&dir, "old-a", 40);
    backdate(&dir, "old-b", 90);

    let (status, report) = send(
        &app,
        "POST",
        "/api/skills/drafts/purge",
        Some(json!({ "olderThanDays": 30, "dryRun": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["matched"], 2);
    assert_eq!(report["deleted"], 0, "dryRun 不删");
    assert_eq!(report["names"], json!(["old-b", "old-a"]));
    let (_, listed) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(listed["count"], 3, "dryRun 后候选仍在");

    // 闭区间：阈值正好 30 只命中 30 天及更老的；这里两条都超了。
    let (status, report) = send(
        &app,
        "POST",
        "/api/skills/drafts/purge",
        Some(json!({ "olderThanDays": 30 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["matched"], 2);
    assert_eq!(report["deleted"], 2);
    let (_, listed) = send(&app, "GET", "/api/skills/drafts", None).await;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["items"][0]["name"], "young");
    assert!(!draft_path(&dir, "old-a").exists());
    assert!(!draft_path(&dir, "old-b").exists());
    assert!(draft_path(&dir, "young").exists());

    // 再来一次是空操作，不是错误。
    let (status, report) = send(
        &app,
        "POST",
        "/api/skills/drafts/purge",
        Some(json!({ "olderThanDays": 30 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (report["matched"].clone(), report["deleted"].clone()),
        (json!(0), json!(0))
    );
}

#[tokio::test]
async fn purge_rejects_missing_or_out_of_range_days() {
    let (_dir, app) = fixture().await;
    let cases = [
        json!({}),                        // 缺 olderThanDays：不许悄悄用默认值
        json!({ "dryRun": true }),        // 同上
        json!({ "olderThanDays": 0 }),    // 下界
        json!({ "olderThanDays": -3 }),   // 负数
        json!({ "olderThanDays": 3651 }), // 上界
        json!({ "olderThanDays": 30.5 }), // 非整数
        json!({ "olderThanDays": "30" }), // 非数字
        json!({ "olderThanDays": null }), // 明确给 null 也不行
    ];
    for body in cases {
        let (status, response) =
            send(&app, "POST", "/api/skills/drafts/purge", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} 应 400：{response}");
        let message = response.to_string();
        assert!(
            message.contains("olderThanDays 需要 1–3650 的整数"),
            "{message}"
        );
    }

    // 边界值本身是合法入参。
    for days in [1, 3650] {
        let (status, response) = send(
            &app,
            "POST",
            "/api/skills/drafts/purge",
            Some(json!({ "olderThanDays": days, "dryRun": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{days} 应合法：{response}");
        assert_eq!(response["matched"], 0);
    }

    // 非对象 body 也是 400（缺字段），不是 500。
    let (status, _) = send(&app, "POST", "/api/skills/drafts/purge", Some(json!([30]))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// 0.88.0：字数是一等字段，三个入口（列表 / 详情 / 候选）都带，且与 `thinDescription` 同源。
///
/// 只钉 HTTP 形状与同源关系（`descriptionChars < 12 == thinDescription`）；口径本身由
/// store 的 `description_chars_matches_thin_flag` 负责，这里不重复数一遍。
#[tokio::test]
async fn list_carries_description_chars() {
    let (_dir, app) = fixture().await;

    // 两条真技能：4 字（薄）、27 字（不薄），阈值两侧。
    for (name, description) in [
        ("short-smoke", "起草文档"),
        (
            "release-notes",
            "把一次发布整理成给人看的变更摘要，写清影响面与回滚方式",
        ),
    ] {
        let (status, created) = send(
            &app,
            "PUT",
            &format!("/api/skills/{name}"),
            Some(json!({ "description": description, "body": "## 步骤\n1. 读一遍。\n" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name}: {created}");
        // PUT 的响应里 `summary` 也是 SkillSummary，字数字段立刻可见。
        assert_eq!(
            created["skill"]["summary"]["descriptionChars"],
            json!(description.chars().count()),
            "{name}: {created}"
        );
    }

    // 列表：每项都带，且布尔与字数一致。
    let (status, body) = send(&app, "GET", "/api/skills", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items 是数组").clone();
    assert_eq!(items.len(), 2, "{body}");
    let mut seen = Vec::new();
    for item in &items {
        let chars = item["descriptionChars"]
            .as_u64()
            .unwrap_or_else(|| panic!("缺 descriptionChars：{item}"));
        let thin = item["thinDescription"].as_bool().expect("thinDescription");
        assert_eq!(
            chars < 12,
            thin,
            "字数与布尔必须同源：{} → {chars} 字 / thin={thin}",
            item["name"]
        );
        seen.push((item["name"].as_str().unwrap().to_string(), chars, thin));
    }
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("release-notes".to_string(), 27, false),
            ("short-smoke".to_string(), 4, true),
        ],
        "{body}"
    );

    // 详情：`{...summary, body}`，同一个字段名。
    let (status, detail) = send(&app, "GET", "/api/skills/short-smoke", None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["summary"]["descriptionChars"], json!(4), "{detail}");
    assert_eq!(
        detail["summary"]["thinDescription"],
        json!(true),
        "{detail}"
    );

    // 候选：DraftSummary 同样带（camelCase 手写 json，别指望自动出现）。
    let (status, created) = send(
        &app,
        "POST",
        "/api/skills/drafts",
        Some(json!({
            "name": "meeting-notes",
            "description": "整理会议记录",
            "body": "## 步骤\n1. 记结论。\n",
            "proposedBy": "session:s_test",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["descriptionChars"], json!(6), "{created}");
    assert_eq!(created["thinDescription"], json!(true), "{created}");

    let (_, drafts) = send(&app, "GET", "/api/skills/drafts", None).await;
    let first = &drafts["items"][0];
    assert_eq!(first["name"], "meeting-notes", "{drafts}");
    assert_eq!(first["descriptionChars"], json!(6), "{drafts}");
    assert_eq!(first["thinDescription"], json!(true), "{drafts}");
}
