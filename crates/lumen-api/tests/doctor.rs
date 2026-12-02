//! 体检的契约：十二项都在、等级语义不被滥用、`--json` 的形状能贴给脚本。
//!
//! 全部只靠响应正文断言——用户拿到的就是这个 JSON，CLI 的 `--json` 原样打它。
//!
//! `--fix` 那截走的是 `report_with_fixes`（`GET /api/doctor` 永远不修东西），
//! 钉三件事：只认三件安全动作、`--dry-run` 一个字节都不改、一个动作失败不牵连另外两个。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::Utc;
use serde_json::Value;
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::routes::doctor::{self, FixLevel, CHECK_IDS, FIX_IDS};
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_core::models::{AgentPreset, Session};
use lumen_mcp::McpManager;
use lumen_store::{DailyStats, Store};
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
    assert_eq!(ids, CHECK_IDS, "十二项检查，顺序固定");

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

    // 不带 `--fix`：`fixes` / `fixesNote` **连键都不出现**（脚本按「有就是修过」判断）。
    assert!(
        body.get("fixes").is_none(),
        "没有 --fix 不该有 fixes：{body}"
    );
    assert!(
        body.get("fixesNote").is_none(),
        "没有 --fix 不该有 fixesNote：{body}"
    );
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

// ---------------------------------------------------------------------------
// `--fix`：只做三件安全动作
// ---------------------------------------------------------------------------

/// `--fix` 只需要 config + store（`report_with_fixes` 不经过 HTTP 层）。
async fn fix_setup() -> (TempDir, AppConfig, Store) {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-doctor-fix-{}", ids::new_id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    (dir, config, store)
}

fn fix_by<'a>(report: &'a doctor::Report, id: &str) -> &'a doctor::Fix {
    report
        .fixes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|item| item.id == id)
        .unwrap_or_else(|| panic!("fixes 里没有 `{id}`：{:?}", report.fixes))
}

/// 把 mtime 拨到 `secs_ago` 秒之前：`--fix` 判「超过 1 小时」只认这个。
fn age_file(path: &std::path::Path, secs_ago: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(secs_ago))
        .unwrap();
}

fn stats_row(day: &str) -> DailyStats {
    DailyStats {
        plugin_id: "demo".into(),
        day: day.into(),
        calls: 1,
        failures: 0,
        hook_runs: 0,
        hook_denials: 0,
        timeouts: 0,
        total_micros: 0,
        max_micros: 0,
        last_error: None,
        updated_at: String::new(),
    }
}

/// `days` 天前的 UTC 日期（`YYYY-MM-DD`），与台账里 `day` 的写法一致。
fn day_before(days: i64) -> String {
    (Utc::now() - chrono::Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

/// 建一个「该修」的数据目录：两个超龄 `.tmp`（一个在 `history/<id>/` 里）、
/// 一个还在写的 `.tmp`、一个普通文件、一行 100 天前的台账、一行今天的台账。
fn seed_plugin_config(config: &AppConfig) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let pc = config.data_dir.join("plugin-config");
    let history = pc.join("history").join("demo");
    std::fs::create_dir_all(&history).unwrap();
    let stale_root = pc.join("config-a.tmp");
    let stale_nested = history.join("snapshot-1.tmp");
    let fresh = pc.join("config-b.tmp");
    let plain = pc.join("config.json");
    for path in [&stale_root, &stale_nested, &fresh, &plain] {
        std::fs::write(path, b"x").unwrap();
    }
    age_file(&stale_root, 7200);
    age_file(&stale_nested, 7200);
    (stale_root, stale_nested, fresh, plain)
}

#[tokio::test]
async fn fix_creates_exports_dir_without_files() {
    let (_dir, config, store) = fix_setup().await;
    let exports = config.data_dir.join("exports");
    assert!(!exports.exists());

    let report = doctor::report_with_fixes(&store, &config, &[], false).await;
    let fixes = report.fixes.as_ref().expect("--fix 一定带 fixes");
    let ids: Vec<&str> = fixes.iter().map(|item| item.id).collect();
    assert_eq!(ids, FIX_IDS, "三个动作，顺序固定");
    assert!(
        report.fixes_note.unwrap().contains("不重跑检查"),
        "报告必须写清「修完不重跑检查」"
    );

    let backup = fix_by(&report, "backup-dir");
    assert_eq!(backup.level, FixLevel::Done, "{backup:?}");
    assert_eq!(backup.facts["path"], exports.to_string_lossy().as_ref());
    assert!(exports.is_dir());
    assert_eq!(
        std::fs::read_dir(&exports).unwrap().count(),
        0,
        "只建目录：不生成空 tar、不留占位文件"
    );

    // 检查是**修复前**跑的：`backup` 项仍然是「没有 exports/」的 warn，不许看起来像修好了。
    let backup_check = report
        .checks
        .iter()
        .find(|item| item.id == "backup")
        .unwrap();
    assert_eq!(
        backup_check.level,
        doctor::Level::Warn,
        "修完不重跑检查：{backup_check:?}"
    );

    // 第二次：目录已经在了 → skipped，不重复建。
    let again = doctor::report_with_fixes(&store, &config, &[], false).await;
    assert_eq!(fix_by(&again, "backup-dir").level, FixLevel::Skipped);
    assert_eq!(std::fs::read_dir(&exports).unwrap().count(), 0);
}

#[tokio::test]
async fn dry_run_reports_plan_and_touches_nothing() {
    let (_dir, config, store) = fix_setup().await;
    let (stale_root, stale_nested, fresh, plain) = seed_plugin_config(&config);
    let exports = config.data_dir.join("exports");
    store
        .upsert_plugin_stats_daily(&stats_row(&day_before(100)))
        .await
        .unwrap();
    store
        .upsert_plugin_stats_daily(&stats_row(&day_before(0)))
        .await
        .unwrap();

    let report = doctor::report_with_fixes(&store, &config, &[], true).await;
    for item in report.fixes.as_ref().unwrap() {
        assert_ne!(
            item.level,
            FixLevel::Done,
            "dry-run 一个字节都不许改：{item:?}"
        );
        assert_ne!(
            item.level,
            FixLevel::Failed,
            "dry-run 里没有「修失败」这回事：{item:?}"
        );
        assert_eq!(item.facts["dryRun"], true, "{item:?}");
    }

    let tmp = fix_by(&report, "tmp-cleanup");
    assert_eq!(tmp.level, FixLevel::Skipped);
    assert_eq!(
        tmp.facts["wouldRemove"], 2,
        "根目录与 history/ 各一个：{tmp:?}"
    );
    assert_eq!(tmp.facts["removed"], 0);
    assert_eq!(tmp.facts["kept"], 1, "还在写的那一个不算残留：{tmp:?}");

    let prune = fix_by(&report, "prune-stats");
    assert_eq!(prune.level, FixLevel::Skipped);
    assert_eq!(prune.facts["keepDays"], 90);
    assert_eq!(prune.facts["wouldRemove"], 1);
    assert_eq!(prune.facts["removed"], 0);

    assert!(!exports.exists(), "dry-run 不许建 exports/");
    for path in [&stale_root, &stale_nested, &fresh, &plain] {
        assert!(path.exists(), "dry-run 不许删文件：{}", path.display());
    }
    assert_eq!(
        store
            .list_plugin_stats_daily(365, None)
            .await
            .unwrap()
            .len(),
        2,
        "dry-run 不许删台账行"
    );
}

#[tokio::test]
async fn fix_removes_only_stale_tmp_and_prunes_old_rows() {
    let (_dir, config, store) = fix_setup().await;
    let (stale_root, stale_nested, fresh, plain) = seed_plugin_config(&config);
    store
        .upsert_plugin_stats_daily(&stats_row(&day_before(100)))
        .await
        .unwrap();
    store
        .upsert_plugin_stats_daily(&stats_row(&day_before(0)))
        .await
        .unwrap();

    let report = doctor::report_with_fixes(&store, &config, &[], false).await;

    let tmp = fix_by(&report, "tmp-cleanup");
    assert_eq!(tmp.level, FixLevel::Done, "{tmp:?}");
    assert_eq!(tmp.facts["removed"], 2);
    assert!(!stale_root.exists(), "超过 1 小时的 .tmp 该删");
    assert!(!stale_nested.exists(), "history/ 里的残留也在范围内");
    assert!(fresh.exists(), "还在写的 .tmp 不能删");
    assert!(plain.exists(), "只删 .tmp，别的东西一个都不碰");

    let prune = fix_by(&report, "prune-stats");
    assert_eq!(prune.level, FixLevel::Done, "{prune:?}");
    assert_eq!(prune.facts["removed"], 1);
    let rows = store.list_plugin_stats_daily(365, None).await.unwrap();
    assert_eq!(rows.len(), 1, "只留最近 90 天：{rows:?}");
    assert_eq!(rows[0].day, day_before(0));

    // 三件事都做完了：再跑一次什么都不用做，报告仍是三条。
    let again = doctor::report_with_fixes(&store, &config, &[], false).await;
    assert_eq!(fix_by(&again, "tmp-cleanup").level, FixLevel::Skipped);
    assert_eq!(fix_by(&again, "prune-stats").level, FixLevel::Skipped);
    assert_eq!(fix_by(&again, "backup-dir").level, FixLevel::Skipped);
}

#[tokio::test]
async fn one_failed_fix_does_not_stop_the_others() {
    let (_dir, config, store) = fix_setup().await;
    // exports 被一个同名普通文件占住：建目录必然失败。
    std::fs::write(config.data_dir.join("exports"), b"not a dir").unwrap();
    let stale = config.data_dir.join("plugin-config").join("stale.tmp");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, b"x").unwrap();
    age_file(&stale, 7200);

    let report = doctor::report_with_fixes(&store, &config, &[], false).await;

    let backup = fix_by(&report, "backup-dir");
    assert_eq!(backup.level, FixLevel::Failed, "{backup:?}");
    assert!(
        !backup.facts["error"].as_str().unwrap().is_empty(),
        "{backup:?}"
    );
    // 失败只报不中断：后面两个照做。
    assert_eq!(fix_by(&report, "tmp-cleanup").level, FixLevel::Done);
    assert!(!stale.exists());
    assert_eq!(fix_by(&report, "prune-stats").level, FixLevel::Skipped);
}

// ---------------------------------------------------------------------------
// 会话侧的外部引用：`meta.presetId` / `meta.skills`（0.73.0 的两项）
// ---------------------------------------------------------------------------

/// 造一个会话，只关心它的 `meta`。
async fn session_with_meta(store: &Store, title: &str, meta: Value) {
    let mut session = Session::new(title);
    session.meta = meta;
    store.create_session(session).await.unwrap();
}

/// 在数据目录里放一个「技能」：`<data>/skills/<name>/SKILL.md`。
fn write_skill(dir: &std::path::Path, name: &str) {
    let root = dir.join("skills").join(name);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("SKILL.md"), "---\nname: x\n---\n正文\n").unwrap();
}

#[tokio::test]
async fn dead_preset_reference_warns_and_names_the_preset() {
    let (_dir, app, store) = fixture().await;
    session_with_meta(
        &store,
        "引用了删掉的预设",
        serde_json::json!({ "presetId": "pres_dead00000001", "presetName": "深度研究" }),
    )
    .await;

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "sessions.preset-missing");
    assert_eq!(item["level"], "warn", "1 个悬空引用是 warn：{item}");
    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("深度研究"), "detail 要点名预设：{detail}");
    assert!(detail.starts_with("1 个会话引用了已删除的预设"), "{detail}");
    assert_eq!(item["fixable"], false, "只报告、不自动修：{item}");
    assert_eq!(item["facts"]["missingSessions"], 1);
    assert_eq!(item["facts"]["presets"][0]["name"], "深度研究");
    // 技能那项不该被这件事带成非 ok。
    assert_eq!(check(&body, "sessions.skill-missing")["level"], "ok");
}

#[tokio::test]
async fn skill_references_scale_from_warn_to_fail() {
    let (dir, app, store) = fixture().await;
    // `pdf` 是真技能：它不该被算成缺失。
    write_skill(&dir.0, "pdf");
    for index in 0..4 {
        session_with_meta(
            &store,
            &format!("缺技能 {index}"),
            serde_json::json!({ "skills": ["pdf", "ocr"] }),
        )
        .await;
    }

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "sessions.skill-missing");
    assert_eq!(item["level"], "warn", "4 个会话是 warn：{item}");
    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("ocr（4）"), "按名字聚合计数：{detail}");
    assert!(
        !detail.contains("pdf"),
        "存在的技能不该出现在 detail 里：{detail}"
    );

    // 第 5 个：跨过阈值 → fail。
    session_with_meta(&store, "缺技能 5", serde_json::json!({ "skills": ["ocr"] })).await;
    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "sessions.skill-missing");
    assert_eq!(item["level"], "fail", "5 个会话是 fail：{item}");
    assert_eq!(item["facts"]["missingSessions"], 5);
}

#[tokio::test]
async fn consistent_references_stay_ok() {
    let (dir, app, store) = fixture().await;
    let preset = AgentPreset::new("深度研究");
    let preset_id = preset.id.clone();
    store.create_preset(preset).await.unwrap();
    write_skill(&dir.0, "pdf");
    session_with_meta(
        &store,
        "两边都指着还在的东西",
        serde_json::json!({ "presetId": preset_id, "presetName": "深度研究", "skills": ["pdf"] }),
    )
    .await;
    // 没写 presetId / skills 的会话不该凭空报 warn。
    session_with_meta(&store, "什么都没引用", serde_json::json!({})).await;
    session_with_meta(&store, "meta 是数组", serde_json::json!([1, 2, 3])).await;
    session_with_meta(
        &store,
        "skills 不是数组",
        serde_json::json!({ "skills": "pdf" }),
    )
    .await;

    let body = get(&app, "/api/doctor").await;
    for id in ["sessions.preset-missing", "sessions.skill-missing"] {
        let item = check(&body, id);
        assert_eq!(item["level"], "ok", "全一致时必须是 ok：{item}");
        assert_eq!(item["facts"]["missingSessions"], 0, "{item}");
        assert_eq!(item["facts"]["groups"], 0, "{item}");
        assert_eq!(item["fixable"], false, "{item}");
    }
}

// ---------------------------------------------------------------------------
// `remedy`：只在真有一键动作的项上出现
// ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_references_carry_an_actionable_remedy() {
    let (dir, app, store) = fixture().await;
    write_skill(&dir.0, "pdf");
    // 一个会话同时踩两项：预设没了、技能也缺一个。
    session_with_meta(
        &store,
        "两边都缺",
        serde_json::json!({
            "presetId": "pres_dead00000001",
            "presetName": "深度研究",
            "skills": ["pdf", "ocr"],
        }),
    )
    .await;

    let body = get(&app, "/api/doctor").await;

    let item = check(&body, "sessions.preset-missing");
    assert_eq!(item["level"], "warn", "{item}");
    let remedy = item["remedy"].as_str().unwrap_or_default();
    // 两条路都得写出来：重新套一个预设、或者把指着的 id 清掉。
    assert!(
        remedy.contains("套用预设"),
        "remedy 要说清怎么重新选：{remedy}"
    );
    assert!(
        remedy.contains("meta.presetId"),
        "remedy 要点名要清哪个键：{remedy}"
    );

    let item = check(&body, "sessions.skill-missing");
    assert_eq!(item["level"], "warn", "{item}");
    let remedy = item["remedy"].as_str().unwrap_or_default();
    // 路一：从别的机器导出带正文的预设包；路二：在 /skills 按同名新建。
    assert!(remedy.contains("withSkills=1"), "{remedy}");
    assert!(remedy.contains("lumen-preset/2"), "{remedy}");
    assert!(remedy.contains("/skills"), "{remedy}");
    assert!(
        remedy.contains("名字必须完全一致"),
        "白名单存的是名字，这条必须说清：{remedy}"
    );
}

#[tokio::test]
async fn only_broken_reference_checks_show_up_with_a_remedy() {
    let (_dir, app, _store) = fixture().await;
    let body = get(&app, "/api/doctor").await;
    let checks = body["checks"].as_array().unwrap();
    assert_eq!(checks.len(), CHECK_IDS.len());
    for item in checks {
        let id = item["id"].as_str().unwrap();
        // 十二条全绿：连这两项也不该挂 remedy——`ok` 的项没有要补的动作。
        assert!(
            item.get("remedy").is_none(),
            "`{id}` 是 {}，不该带 remedy：{}",
            item["level"],
            item["remedy"]
        );
    }
}

// ---------------------------------------------------------------------------
// `--fix` 的第四件产物：`exports/skills-missing.md`
// ---------------------------------------------------------------------------

/// 与 CLI `--fix` 同一个调用顺序：先体检（顺带修三件），再落清单。
async fn fix_and_note(config: &AppConfig, store: &Store, dry_run: bool) -> Option<String> {
    let plugins = store.list_plugins().await.unwrap();
    let report = doctor::report_with_fixes(store, config, &plugins, dry_run).await;
    doctor::write_missing_skills_md(store, config, &report, dry_run).await
}

fn checklist_path(config: &AppConfig) -> PathBuf {
    config.data_dir.join("exports").join("skills-missing.md")
}

#[tokio::test]
async fn fix_writes_one_checklist_and_keeps_it_after_the_gap_closes() {
    let (_dir, config, store) = fix_setup().await;
    write_skill(&config.data_dir, "pdf");
    session_with_meta(
        &store,
        "缺一个的会话",
        serde_json::json!({ "skills": ["pdf", "ocr"] }),
    )
    .await;
    session_with_meta(
        &store,
        "缺两个的会话",
        serde_json::json!({ "skills": ["ocr", "sheet"] }),
    )
    .await;

    let note = fix_and_note(&config, &store, false).await.unwrap();
    let path = checklist_path(&config);
    assert!(
        note.contains(path.to_string_lossy().as_ref()),
        "提示里要有落地的路径：{note}"
    );
    assert!(note.contains("2 个会话 · 3 个技能"), "{note}");

    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.starts_with("# 缺失技能清单\n"), "{body}");
    assert!(body.contains("| 会话 | 标题 | 缺失技能 |"), "{body}");
    // 会话 id 与标题（`Session::new` 造的标题就是它）都要能对上号。
    assert!(
        body.contains("缺一个的会话") && body.contains("缺两个的会话"),
        "{body}"
    );
    assert!(body.contains("ocr") && body.contains("sheet"), "{body}");
    assert!(!body.contains("pdf"), "还在的技能不该被列进来：{body}");
    // 末尾那两条补救路线：与 `remedy` 是同一段话。
    assert!(
        body.contains("withSkills=1") && body.contains("/skills"),
        "{body}"
    );
    assert!(
        body.contains("## 两条补救路线（挑一条）"),
        "清单末尾要有照抄的命令：{body}"
    );
    let rows = body
        .lines()
        .filter(|line| {
            line.starts_with("| ") && !line.starts_with("| ---") && !line.starts_with("| 会话")
        })
        .count();
    assert_eq!(rows, 2, "两个会话两行：{body}");

    // 同一天再 `--fix` 一次：覆盖同一份，不堆文件也不追加行。
    let again = fix_and_note(&config, &store, false).await.unwrap();
    assert!(again.contains("已写入"), "{again}");
    let files: Vec<String> = std::fs::read_dir(config.data_dir.join("exports"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files, vec!["skills-missing.md".to_string()], "{files:?}");
    let body = std::fs::read_to_string(&path).unwrap();
    let rows = body
        .lines()
        .filter(|line| {
            line.starts_with("| ") && !line.starts_with("| ---") && !line.starts_with("| 会话")
        })
        .count();
    assert_eq!(rows, 2, "覆盖而不是追加：{body}");

    // 缺口补上之后：不再产提示，但旧清单留在原处（删不删是人的决定）。
    write_skill(&config.data_dir, "ocr");
    write_skill(&config.data_dir, "sheet");
    let closed = fix_and_note(&config, &store, false).await;
    assert_eq!(closed, None, "没有缺失项就不该有提示");
    assert!(path.exists(), "没有缺失项也不该删旧清单");
}

#[tokio::test]
async fn dry_run_never_writes_the_checklist() {
    let (_dir, config, store) = fix_setup().await;
    session_with_meta(
        &store,
        "缺技能的会话",
        serde_json::json!({ "skills": ["ocr"] }),
    )
    .await;

    let note = fix_and_note(&config, &store, true).await.unwrap();
    assert!(note.contains("--dry-run"), "{note}");
    assert!(
        !checklist_path(&config).exists(),
        "--dry-run 一个字节都不落盘"
    );
}

#[tokio::test]
async fn checklist_write_failure_only_warns() {
    let (_dir, config, store) = fix_setup().await;
    session_with_meta(
        &store,
        "缺技能的会话",
        serde_json::json!({ "skills": ["ocr"] }),
    )
    .await;
    // `exports` 被一个普通文件占住：与 `one_failed_fix_does_not_stop_the_others` 同一手法。
    std::fs::write(config.data_dir.join("exports"), b"x").unwrap();

    let note = fix_and_note(&config, &store, false).await.unwrap();
    assert!(note.contains("写不进"), "{note}");
    assert!(note.contains("不影响退出码"), "{note}");
}

#[tokio::test]
async fn checklist_escapes_text_that_would_break_the_table() {
    let (_dir, config, store) = fix_setup().await;
    // 白名单存的是用户写的字符串：带竖线、换行的名字也得老老实实待在格子里。
    session_with_meta(
        &store,
        "标题里有 | 竖线",
        serde_json::json!({ "skills": ["oc|r", "li\nne"] }),
    )
    .await;
    fix_and_note(&config, &store, false).await.unwrap();

    let body = std::fs::read_to_string(checklist_path(&config)).unwrap();
    assert!(body.contains("oc\\|r"), "{body}");
    assert!(body.contains("标题里有 \\| 竖线"), "{body}");
    // 表头 + 分隔行 + 一行数据：没有多出来的行。
    let table_lines = body.lines().filter(|line| line.starts_with('|')).count();
    assert_eq!(table_lines, 3, "{body}");
}
