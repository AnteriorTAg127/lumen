//! 体检的契约：固定检查都在（`schedules.failing` 只在有失败任务时出现）、等级语义不被滥用、
//! `--json` 的形状能贴给脚本。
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
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::routes::doctor::{self, FixLevel, CHECK_IDS, FIX_IDS};
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_core::models::{AgentPreset, Session};
use lumen_mcp::McpManager;
use lumen_store::{
    DailyStats, NewScheduleRun, NewSessionSchedule, ScheduleRunOutcome, SessionSchedulePatch, Store,
};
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

/// 夹具里没有定时任务时 `schedules.failing` 与 `schedules.empty-streak` 整行不出现：
/// 固定检查剩 [`CHECK_IDS`] 去掉这两条。
fn fixed_ids_without_schedules() -> Vec<&'static str> {
    CHECK_IDS
        .iter()
        .copied()
        .filter(|id| *id != "schedules.failing" && *id != "schedules.empty-streak")
        .collect()
}

/// 一条定时任务（启用、每 10 分钟）。
fn new_schedule(session_id: &str, name: &str) -> NewSessionSchedule {
    NewSessionSchedule {
        session_id: session_id.to_owned(),
        name: name.to_owned(),
        prompt: format!("{name}：看看有没有新进展"),
        every_secs: 600,
        enabled: true,
    }
}

/// 造一条「最近一轮失败」的任务：`last_error` 由执行记账写进去（不是手改库）。
///
/// `ran_at` 显式给：`failing_session_schedules` 按 `updated_at DESC` 排，全部同一刻
/// 就等于按随机 id 排，测「只列前 5 个」时会飘。
async fn failing_schedule(
    store: &Store,
    session: &str,
    name: &str,
    error: &str,
    ran_at: &str,
) -> String {
    let schedule = store
        .create_session_schedule(new_schedule(session, name))
        .await
        .expect("create schedule");
    store
        .mark_session_schedule_run(
            &schedule.id,
            ran_at,
            "2026-01-01T00:10:00.000Z",
            Some(error),
        )
        .await
        .expect("mark failed run");
    schedule.id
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
    assert_eq!(
        ids,
        fixed_ids_without_schedules(),
        "没有定时任务时固定检查是 13 项：schedules.failing 与 schedules.empty-streak 都不出现"
    );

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

/// 0.94.0：数据目录所在文件系统（`flock` 在 NFS/CIFS 上不一定互斥）。
///
/// 这份仓库跑在什么盘上不由测试决定（CI 的 `/tmp` 可能就在网络盘上），所以**不钉具体的
/// fstype**，只钉四条恒成立的事：① 它在固定项里、位置紧挨 `data-dir` / `instance-lock`；
/// ② 等级只会是 `ok` 或 `warn`——网络盘上 Lumen 仍然能用，这一项不报 `fail`；
/// ③ `facts.fstype` 永远是一个非空字符串（非 Linux 是 `unknown`）、`facts.network` 是布尔；
/// ④ `level` 与 `facts.network` 自洽：只有在网络盘上才 `warn`。
#[tokio::test]
async fn data_dir_fs_check_is_fixed_and_never_worse_than_warn() {
    let (_dir, app, _store) = fixture().await;
    let body = get(&app, "/api/doctor").await;

    assert!(
        CHECK_IDS.contains(&"data.dir-fs"),
        "恒有答案的项必须在固定项里：{CHECK_IDS:?}"
    );
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    let position = ids
        .iter()
        .position(|id| *id == "data.dir-fs")
        .expect("checks 里没有 data.dir-fs");
    assert_eq!(ids[position - 1], "data-dir", "位置：{ids:?}");
    assert_eq!(ids[position + 1], "instance-lock", "位置：{ids:?}");

    let item = check(&body, "data.dir-fs");
    assert_ne!(item["level"], "fail", "网络盘也只报 warn：{item}");
    let level = item["level"].as_str().unwrap();
    let fstype = item["facts"]["fstype"]
        .as_str()
        .unwrap_or_else(|| panic!("facts.fstype 必须是字符串：{item}"));
    assert!(!fstype.is_empty(), "facts.fstype 不能是空串：{item}");
    let network = item["facts"]["network"]
        .as_bool()
        .unwrap_or_else(|| panic!("facts.network 必须是布尔：{item}"));
    assert_eq!(
        level,
        if network { "warn" } else { "ok" },
        "level 与 facts.network 必须自洽：{item}"
    );
    assert_eq!(item["fixable"], false, "搬数据目录是人的事：{item}");
    assert!(
        item.get("remedy").is_none(),
        "没有「按一下就能好」的动作，不该带 remedy：{item}"
    );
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
    assert_eq!(
        checks.len(),
        CHECK_IDS.len() - 2,
        "夹具里没有定时任务：schedules.failing 与 schedules.empty-streak 都不出现，所以是 13 行"
    );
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
    assert_eq!(
        checks.len(),
        CHECK_IDS.len() - 2,
        "夹具里没有定时任务：schedules.failing 与 schedules.empty-streak 都不出现，所以是 13 行"
    );
    for item in checks {
        let id = item["id"].as_str().unwrap();
        // 全绿：连这几项也不该挂 remedy——`ok` 的项没有要补的动作。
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

// ---------------------------------------------------------------------------
// 技能描述体检：`skills.thin-description`（0.83.0）
// ---------------------------------------------------------------------------
//
// 它**按需出现**：技能库为空时连行都不占，所以不在 `CHECK_IDS` 里；
// 上限是 `Warn`，永远不升 `Fail`（见 doctor.rs 里那三条取舍）。

/// 写一个描述可控的技能；`description` 为空时连 `description:` 行都不写
/// （回落到正文首行 `正文`，2 个字 → 必然 thin）。
fn write_skill_with(dir: &std::path::Path, name: &str, description: &str) {
    let root = dir.join("skills").join(name);
    std::fs::create_dir_all(&root).unwrap();
    let document = if description.is_empty() {
        format!("---\nname: {name}\n---\n\n正文\n")
    } else {
        format!("---\nname: {name}\ndescription: {description}\n---\n\n正文\n")
    };
    std::fs::write(root.join("SKILL.md"), document).unwrap();
}

#[tokio::test]
async fn three_thin_descriptions_are_one_warn_that_names_them() {
    let (dir, app, _store) = fixture().await;
    write_skill_with(&dir.0, "draft-doc", "起草文档"); // 4 字
    write_skill_with(&dir.0, "ocr", "把图片转成文字"); // 7 字
    write_skill_with(&dir.0, "standup", ""); // 回落「正文」= 2 字
    write_skill_with(&dir.0, "fine", "把会议记录整理成带负责人的待办清单"); // 17 字，不 thin

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "skills.thin-description");

    assert_eq!(item["level"], "warn", "短描述只是警告，不阻断使用：{item}");
    assert_eq!(
        item["fixable"], false,
        "改的是人写的描述，体检不代劳：{item}"
    );
    let detail = item["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("3 个技能的描述太短（< 12 字），模型难判断何时该用"),
        "{detail}"
    );
    // 按字符数升序：standup（2 字）在前，然后 draft-doc（4）、ocr（7）。
    assert!(
        detail.contains("standup（2 字）、draft-doc（4 字）、ocr（7 字）"),
        "detail 要按字符数升序给前 5 个：{detail}"
    );
    assert!(!detail.contains("fine"), "够长的技能不该被点名：{detail}");

    let remedy = item["remedy"].as_str().unwrap_or_default();
    assert!(
        remedy.contains("lumen skill show"),
        "remedy 要给现成命令：{remedy}"
    );
    assert!(
        remedy.contains("docs/features/skills.md"),
        "remedy 要指向写法说明：{remedy}"
    );
    assert!(
        remedy.contains("不阻断"),
        "要说清这只是警告，否则会被当成硬失败：{remedy}"
    );

    assert_eq!(item["facts"]["skills"], 4, "{item}");
    assert_eq!(item["facts"]["thin"], 3, "{item}");
    assert_eq!(item["facts"]["threshold"], 12, "{item}");
    assert_eq!(item["facts"]["items"][0]["name"], "standup", "{item}");
    assert_eq!(item["facts"]["items"][0]["chars"], 2, "{item}");

    // 全绿那一项不带 remedy 的规矩在这里同样成立的反面：非 ok 才带。
    assert!(
        check(&body, "sessions.skill-missing")["remedy"].is_null(),
        "别的项不该被带出 remedy"
    );
}

#[tokio::test]
async fn empty_skill_library_reports_no_thin_check_at_all() {
    let (_dir, app, _store) = fixture().await;
    let body = get(&app, "/api/doctor").await;

    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        fixed_ids_without_schedules(),
        "没有技能就没有诊断意义：不该多出技能那两项"
    );
    assert!(
        !ids.contains(&"skills.thin-description"),
        "空技能库不出现这一项"
    );
}

#[tokio::test]
async fn long_descriptions_turn_the_thin_check_green() {
    let (dir, app, _store) = fixture().await;
    write_skill_with(
        &dir.0,
        "standup",
        "把每天的站会记录整理成带负责人的待办清单",
    );
    write_skill_with(&dir.0, "ocr", "把扫描件和图片里的文字转成可检索的纯文本");

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "skills.thin-description");
    assert_eq!(item["level"], "ok", "{item}");
    assert!(
        item["detail"].as_str().unwrap().contains("描述都够长"),
        "{item}"
    );
    assert!(item["remedy"].is_null(), "ok 的项不带 remedy：{item}");
    assert_eq!(item["facts"]["thin"], 0, "{item}");
}

#[tokio::test]
async fn many_thin_descriptions_stay_warn_and_never_fail() {
    let (dir, app, _store) = fixture().await;
    // 8 个短描述：远超 `sessions.skill-missing` 的 4 个 warn 上限。
    for index in 0..8 {
        // 字数故意做成长短不一，验证「字符数升序、同分名字升序」的排序。
        let description = match index {
            0 => "甲乙丙丁戊", // 5 字
            1 => "甲乙丙丁戊", // 5 字，与上一个同分 → 按名字排
            2 => "甲",         // 1 字
            3 => "甲乙",       // 2 字
            _ => "甲乙丙",     // 3 字
        };
        write_skill_with(&dir.0, &format!("thin-{index}"), description);
    }

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "skills.thin-description");

    // 与 `sessions.skill-missing` 的 1–4 / ≥5 分级**不同**：8 个短描述也还是 warn。
    // 那边攒到 5 个是批量事故（整批导入丢了预设目录），这边攒到 8 条只是 8 段待补的
    // 文案，报 fail 只会把收尾的「全绿」结论拖脏，却换不来额外动作。
    assert_eq!(item["level"], "warn", "{item}");
    assert_eq!(check(&body, "sessions.skill-missing")["level"], "ok");

    let detail = item["detail"].as_str().unwrap();
    assert!(detail.starts_with("8 个技能的描述太短"), "{detail}");
    // 1 字、2 字、3 字…，只列前 5 个，其余用「还有 N 个」收尾。
    assert!(detail.contains("thin-2（1 字）"), "{detail}");
    assert!(
        detail.contains("（还有 3 个）"),
        "超过 5 个要收尾：{detail}"
    );
    assert_eq!(item["facts"]["thin"], 8, "{item}");
    assert_eq!(
        item["facts"]["items"].as_array().unwrap().len(),
        5,
        "facts 只带前 5 个：{item}"
    );

    let summary = &body["summary"];
    let total = summary["ok"].as_u64().unwrap()
        + summary["warn"].as_u64().unwrap()
        + summary["fail"].as_u64().unwrap();
    assert_eq!(
        total,
        body["checks"].as_array().unwrap().len() as u64,
        "summary 三项之和 = checks 条数（第 13 项也算进来）"
    );
}

/// 0.83.0：描述体检的两个出入口是同一个布尔。
///
/// `GET /api/skills` 的每项带 `thinDescription`（`GET /api/skills/{name}` 的 `summary`
/// 复用它），`GET /api/skills/drafts` 的每项也带——草稿允许空描述，所以候选列表里
/// 几乎全是 `true`，这个字段说的是「采纳前记得补一句什么时候该用它」。
/// 断言只钉 HTTP 形状，口径由 store 的单测负责。
#[tokio::test]
async fn skill_lists_carry_thin_description() {
    let (dir, app, _store) = fixture().await;

    write_skill_with(&dir.0, "ocr", "识别图片里的文字");
    write_skill_with(
        &dir.0,
        "release-notes",
        "把本版本的变更整理成给用户看的发布说明",
    );

    // 候选目录手工铺一份：文件名即身份，frontmatter 只做提示（description 空 → 回落正文首行）。
    let drafts = dir.0.join("skill-drafts");
    std::fs::create_dir_all(&drafts).unwrap();
    std::fs::write(
        drafts.join("half-baked.md"),
        "---\nname: half-baked\n---\n\n还没想好\n",
    )
    .unwrap();

    let list = get(&app, "/api/skills").await;
    let items = list["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 2, "{list}");
    let find = |name: &str| {
        items
            .iter()
            .find(|item| item["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("列表里没有 `{name}`：{list}"))
    };
    assert_eq!(find("ocr")["thinDescription"], json!(true), "{list}");
    assert_eq!(
        find("release-notes")["thinDescription"],
        json!(false),
        "{list}"
    );

    let detail = get(&app, "/api/skills/ocr").await;
    assert_eq!(
        detail["summary"]["thinDescription"],
        json!(true),
        "详情里的 summary 与列表同一份形状：{detail}"
    );

    let candidates = get(&app, "/api/skills/drafts").await;
    let items = candidates["items"].as_array().expect("items 是数组");
    assert_eq!(items.len(), 1, "{candidates}");
    assert_eq!(items[0]["thinDescription"], json!(true), "{candidates}");
    assert_eq!(
        items[0]["description"], "还没想好",
        "空 descrption 的草稿回落到正文首行：{candidates}"
    );

    // 同一个布尔驱动 doctor 的那一项：一个 thin、一个够长。
    let body = get(&app, "/api/doctor").await;
    let thin = check(&body, "skills.thin-description");
    assert_eq!(thin["facts"]["thin"], json!(1), "{thin}");
    assert_eq!(thin["level"], "warn", "{thin}");
}

// ---------------------------------------------------------------------------
// 14) skills.idle（冷技能）
// ---------------------------------------------------------------------------
//
// 「冷」= 台账四列（picked / searched / read / blocked）全是 0。注意 `skill_usage` 的
// `items` **只包含有过事件的技能**，所以这些用例都靠「库里有、台账里没有」来造冷技能，
// 而不是去插一行全 0：那一行在真实数据里根本不会出现（写侧一次只加一列，没有 0 增量）。

/// 一个从没露过面的技能 → `Warn`，`detail` 点名，而且不牵连有事件的技能。
#[tokio::test]
async fn one_idle_skill_is_a_warn_that_names_it() {
    let (dir, app, store) = fixture().await;
    write_skill_with(&dir.0, "idle-doc", "整理会议记录成待办"); // 9 字，够长，不 thin
    write_skill_with(&dir.0, "used-doc", "把图片转成可以搜索的文字"); // 12 字，够长

    // 只给 used-doc 造一次检索命中：docs 里出现的事件会让它「被看见」。
    store
        .bump_skill_usage(&[("used-doc", lumen_store::SkillUsageKind::Searched)])
        .await
        .unwrap();

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "skills.idle");

    assert_eq!(item["level"], "warn", "{item}");
    assert_eq!(item["fixable"], json!(false), "只报告：{item}");
    assert_eq!(item["facts"]["idle"], json!(1), "{item}");
    assert_eq!(item["facts"]["skills"], json!(2), "{item}");
    assert_eq!(item["facts"]["days"], json!(7), "{item}");

    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("idle-doc"), "detail 要点名：{detail}");
    assert!(
        !detail.contains("used-doc"),
        "有事件的技能不该被点名：{detail}"
    );

    // `remedy` 说的是那条「删掉 / 补一句什么时候该用 + 加白名单」的路，不是一句安慰。
    let remedy = item["remedy"].as_str().expect("冷技能有 remedy");
    assert!(remedy.contains("删掉"), "{remedy}");
    assert!(remedy.contains("什么时候该用"), "{remedy}");
    assert!(remedy.contains("白名单"), "{remedy}");

    // 顺序：紧跟在 skills.thin-description 之后。
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    let thin_at = ids
        .iter()
        .position(|id| *id == "skills.thin-description")
        .expect("两个技能够长，thin-description 仍然按需出现");
    assert_eq!(ids[thin_at + 1], "skills.idle", "{ids:?}");
}

/// 5 个及以上的冷技能 → `Fail`；第 6 个只在 `detail` 里以「等 N 个」出现。
#[tokio::test]
async fn five_idle_skills_are_a_fail() {
    let (dir, app, store) = fixture().await;
    for name in ["cold-a", "cold-b", "cold-c", "cold-d", "cold-e"] {
        write_skill_with(&dir.0, name, "把会议记录整理成带负责人的待办清单");
    }
    write_skill_with(&dir.0, "warm", "把会议记录整理成带负责人的待办清单");
    store
        .bump_skill_usage(&[("warm", lumen_store::SkillUsageKind::Read)])
        .await
        .unwrap();

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "skills.idle");
    assert_eq!(item["level"], "fail", "5 个冷技能算坏消息：{item}");
    assert_eq!(item["facts"]["idle"], json!(5), "{item}");
    let detail = item["detail"].as_str().unwrap();
    for name in ["cold-a", "cold-b", "cold-c", "cold-d", "cold-e"] {
        assert!(detail.contains(name), "detail 要列全 5 个：{detail}");
    }
    assert!(!detail.contains("等 5 个"), "刚好 5 个不补尾巴：{detail}");

    // 再加一个：仍然 fail，但名单只列前 5 个，「等 N 个」里的 N 是总数。
    write_skill_with(&dir.0, "cold-f", "把会议记录整理成带负责人的待办清单");
    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "skills.idle");
    assert_eq!(item["level"], "fail", "{item}");
    assert_eq!(item["facts"]["idle"], json!(6), "{item}");
    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("等 6 个"), "{detail}");
    assert!(!detail.contains("cold-f"), "只列前 5 个：{detail}");
}

/// 技能库为空 → 这一项**不出现**（不是 `Ok`）：与 `skills.thin-description` 同一条理由，
/// 「0 个技能的 0 个冷技能」没有任何可行动的信息，只会教人忽略体检。
#[tokio::test]
async fn empty_skill_library_has_no_idle_check() {
    let (_dir, app, _store) = fixture().await;
    let body = get(&app, "/api/doctor").await;
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        fixed_ids_without_schedules(),
        "空技能库时不该多出技能那两项"
    );
    assert!(
        !ids.contains(&"skills.idle"),
        "没有技能就没有冷技能：{ids:?}"
    );
}

// ---------------------------------------------------------------------------
// `schedules.failing`：定时任务一直在失败，体检要一眼看见
// ---------------------------------------------------------------------------

/// 一条失败任务 → `warn`，`detail` 点名是哪一条，`fixable: false` 且带 `remedy`。
///
/// `fail` 的门槛是 3 条（见下一个测试）：一条挂着可能只是那次 provider 502，
/// 值得说，但不值得让整个体检变红。
#[tokio::test]
async fn one_failing_schedule_is_a_warn_that_names_it() {
    let (_dir, app, store) = fixture().await;
    let session = store.create_session(Session::new("晨报")).await.unwrap().id;
    failing_schedule(
        &store,
        &session,
        "早上总结",
        "provider 401：invalid api key",
        "2026-01-01T00:01:00.000Z",
    )
    .await;

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "schedules.failing");
    assert_eq!(item["level"], "warn", "一条失败任务只 warn：{item}");
    assert_eq!(item["title"], "定时任务执行失败");
    assert_eq!(item["facts"]["failing"], 1, "{item}");
    assert_eq!(item["facts"]["items"][0]["name"], "早上总结", "{item}");
    assert_eq!(item["facts"]["items"][0]["sessionId"], session.as_str());
    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("早上总结"), "detail 要点名：{detail}");
    assert!(
        detail.contains("provider 401"),
        "detail 要带一眼错误：{detail}"
    );
    assert!(!detail.contains("等 1 个"), "只有一条不补尾巴：{detail}");

    // 位置：紧跟 `data.dir-fs`（CHECK_IDS 的第 3 项），不许乱插。
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids[1], "data.dir-fs", "{ids:?}");
    assert_eq!(ids[2], "schedules.failing", "{ids:?}");
    assert_eq!(ids[3], "instance-lock", "{ids:?}");
    assert_eq!(
        ids.len(),
        CHECK_IDS.len() - 1,
        "15 项定义里只有 schedules.empty-streak 不占行：{ids:?}"
    );

    assert_eq!(item["fixable"], false, "打不开的任务要人修：{item}");
    let remedy = item["remedy"].as_str().unwrap_or_default();
    assert!(remedy.contains("lumen schedule run <id>"), "{remedy}");
    assert!(remedy.contains("停用"), "{remedy}");
    let hint = item["hint"].as_str().unwrap();
    assert!(hint.contains("lumen schedule list"), "{hint}");
    assert!(hint.contains("/schedules"), "{hint}");
}

/// 三条及以上 → `fail`：每个 tick 都在烧 token 与配额，而用户以为它在干活。
///
/// `detail` 只列前 5 个，超过时补「等 N 个」——N 是总数，不是剩下的条数。
#[tokio::test]
async fn three_failing_schedules_are_a_fail() {
    let (_dir, app, store) = fixture().await;
    let session = store
        .create_session(Session::new("三条齐挂"))
        .await
        .unwrap()
        .id;
    // 时间戳递增：最早的那条（早报）在 6 条时就该被挤出前 5。
    for (index, name) in ["早报", "晚报", "周报"].iter().enumerate() {
        let ran_at = format!("2026-01-01T00:0{}:00.000Z", index + 1);
        failing_schedule(&store, &session, name, "provider 401", &ran_at).await;
    }

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "schedules.failing");
    assert_eq!(item["level"], "fail", "3 条就该当坏消息：{item}");
    assert_eq!(item["facts"]["failing"], 3, "{item}");
    let detail = item["detail"].as_str().unwrap();
    for name in ["早报", "晚报", "周报"] {
        assert!(detail.contains(name), "detail 要列全 3 个：{detail}");
    }
    assert!(!detail.contains("等 3 个"), "刚好 3 个不补尾巴：{detail}");

    // 6 条：仍然 fail，但名单只列前 5 个，「等 N 个」里的 N 是总数。
    for (index, name) in ["第四", "第五", "第六"].iter().enumerate() {
        let ran_at = format!("2026-01-01T00:0{}:00.000Z", index + 4);
        failing_schedule(&store, &session, name, "provider 401", &ran_at).await;
    }
    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "schedules.failing");
    assert_eq!(item["level"], "fail", "{item}");
    assert_eq!(item["facts"]["failing"], 6, "{item}");
    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("等 6 个"), "{detail}");
    assert!(detail.contains("第六"), "最新的一条必须在前 5：{detail}");
    assert!(!detail.contains("早报"), "最早那条被挤出前 5：{detail}");
}

/// 全部停用 → 这一项**不出现**（不是 `Ok`）。
///
/// 用户自己关掉的任务不是「一直在报错」，算进来只会让体检永远红着、然后被无视。
#[tokio::test]
async fn disabled_failing_schedules_leave_the_check_out() {
    let (_dir, app, store) = fixture().await;
    let session = store
        .create_session(Session::new("关掉了"))
        .await
        .unwrap()
        .id;
    let id = failing_schedule(
        &store,
        &session,
        "别跑了",
        "provider 401",
        "2026-01-01T00:01:00.000Z",
    )
    .await;
    store
        .update_session_schedule(
            &id,
            SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let body = get(&app, "/api/doctor").await;
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert!(
        !ids.contains(&"schedules.failing"),
        "停用的任务不算失败：{ids:?}"
    );
    assert_eq!(ids, fixed_ids_without_schedules(), "{ids:?}");

    // 重新启用就回来：这一项跟的是「启用 + 有错」，不是「曾经出过错」。
    store
        .update_session_schedule(
            &id,
            SessionSchedulePatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let body = get(&app, "/api/doctor").await;
    assert_eq!(check(&body, "schedules.failing")["level"], "warn");
}

// ---------------------------------------------------------------------------
// `schedules.empty-streak`：连着几轮都没产出，体检要一眼看见
// ---------------------------------------------------------------------------

/// 造一条「连续空产出」的任务：`rounds` 条 `outcome = 'empty'` 的运行记录。
///
/// 时间戳递增，`stop_reason` 默认 `tools`（最典型的空产出：一直在调工具，没总结）。
async fn empty_streak_schedule(
    store: &Store,
    session: &str,
    name: &str,
    rounds: usize,
    stop_reason: &str,
) -> String {
    let schedule = store
        .create_session_schedule(new_schedule(session, name))
        .await
        .expect("create schedule");
    for index in 0..rounds {
        let ran_at = format!("2026-01-01T00:{:02}:00.000Z", index + 1);
        store
            .record_schedule_run(NewScheduleRun {
                schedule_id: &schedule.id,
                ran_at: &ran_at,
                outcome: ScheduleRunOutcome::Empty,
                message_id: None,
                error: None,
                steps: 4,
                stop_reason: Some(stop_reason),
            })
            .await
            .expect("record empty run");
    }
    schedule.id
}

/// 样本不够时整行不出现：2 条 `empty` 可能只是刚建好的任务还没跑出东西，
/// 不值得占一行（判据在 store，`EMPTY_STREAK_MIN_RUNS = 3`）。
#[tokio::test]
async fn too_few_empty_rounds_leave_the_check_out() {
    let (_dir, app, store) = fixture().await;
    let session = store
        .create_session(Session::new("刚建好"))
        .await
        .unwrap()
        .id;
    empty_streak_schedule(&store, &session, "还没跑够", 2, "tools").await;

    let body = get(&app, "/api/doctor").await;
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert!(
        !ids.contains(&"schedules.empty-streak"),
        "2 条空产出样本不够，不算连续空产出：{ids:?}"
    );
    assert_eq!(ids, fixed_ids_without_schedules(), "{ids:?}");
}

/// 一个任务连续 3 轮没产出 → `warn`，`detail` 点名 + 轮数 + 停因标签，
/// `fixable: false` 且 `remedy` 指向 `lumen schedule runs <id>`。
#[tokio::test]
async fn one_empty_streak_is_a_warn_that_names_it() {
    let (_dir, app, store) = fixture().await;
    let session = store.create_session(Session::new("空转")).await.unwrap().id;
    empty_streak_schedule(&store, &session, "只调工具不总结", 3, "tools").await;

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "schedules.empty-streak");
    assert_eq!(item["level"], "warn", "一个任务只 warn：{item}");
    assert_eq!(item["title"], "定时任务连续空产出");
    assert_eq!(item["facts"]["streaks"], 1, "{item}");
    assert_eq!(item["facts"]["items"][0]["name"], "只调工具不总结");
    assert_eq!(item["facts"]["items"][0]["sessionId"], session.as_str());
    assert_eq!(item["facts"]["items"][0]["runs"], 3, "{item}");
    assert_eq!(
        item["facts"]["items"][0]["lastStopReason"], "tools",
        "{item}"
    );

    let detail = item["detail"].as_str().unwrap();
    assert!(detail.contains("只调工具不总结"), "detail 要点名：{detail}");
    assert!(
        detail.contains("连续 3 轮无产出"),
        "detail 要写清几轮：{detail}"
    );
    assert!(
        detail.contains("调完工具没总结"),
        "停因要翻成中文短标签：{detail}"
    );
    assert!(!detail.contains("等 1 个"), "只有一条不补尾巴：{detail}");

    // 位置：固定项的最后一项（`CHECK_IDS` 的第 15 项），技能两项在它后面。
    let ids: Vec<&str> = body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.last().copied(),
        Some("schedules.empty-streak"),
        "{ids:?}"
    );
    assert_eq!(ids.len(), CHECK_IDS.len() - 1, "{ids:?}");

    assert_eq!(item["fixable"], false, "改提示词是人的事：{item}");
    let remedy = item["remedy"].as_str().unwrap_or_default();
    assert!(remedy.contains("lumen schedule runs <id>"), "{remedy}");
    let hint = item["hint"].as_str().unwrap();
    for needle in [
        "max_steps",
        "max_turn_steps",
        "tools",
        "error",
        "schedules.failing",
    ] {
        assert!(hint.contains(needle), "hint 缺 `{needle}`：{hint}");
    }
}

/// 三条及以上 → `fail`：每个都在烧 token 而且永远不会自己好。
#[tokio::test]
async fn three_empty_streaks_are_a_fail() {
    let (_dir, app, store) = fixture().await;
    let session = store
        .create_session(Session::new("集体空转"))
        .await
        .unwrap()
        .id;
    for name in ["晨报", "晚报", "周报"] {
        empty_streak_schedule(&store, &session, name, 3, "max_steps").await;
    }

    let body = get(&app, "/api/doctor").await;
    let item = check(&body, "schedules.empty-streak");
    assert_eq!(item["level"], "fail", "3 个就该当坏消息：{item}");
    assert_eq!(item["facts"]["streaks"], 3, "{item}");
    let detail = item["detail"].as_str().unwrap();
    for name in ["晨报", "晚报", "周报"] {
        assert!(detail.contains(name), "detail 要列全 3 个：{detail}");
    }
    assert!(!detail.contains("等 3 个"), "刚好 3 个不补尾巴：{detail}");
    assert!(
        detail.contains("步数上限"),
        "max_steps 要翻成「步数上限」：{detail}"
    );
}
