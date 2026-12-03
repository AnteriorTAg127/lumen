//! 技能使用台账的只读窗口：`GET /api/skills/usage`。
//!
//! 契约重点：`days` 缺省 7、非整数与越界走**同一句** 400 文案（不静默 clamp）、
//! `since` 是 `今天 - (days - 1)` 的 UTC 日期、items 按「三列之和」降序且同分按
//! 技能名升序、`totals.skills` 是窗口里的**不同技能数**。
//!
//! 写入侧没有 HTTP 入口（台账由程序写、不是用户写），所以这里直接用
//! [`Store::bump_skill_usage`] 当夹具；「历史那天」的行没有公开写接口，只能对
//! 测试库直接插一条——这正是要验证的窗口边界（`days = 1` 只看今天）。
//!
//! 表与写入语义的单测在 store 侧；这里只验证 HTTP 把它暴露得对不对。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::{SkillUsageKind, Store};
use lumen_tools::ToolRegistry;

const TOKEN: &str = "skill-usage-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-skill-usage-api-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `(临时数据目录, router, store)`：store 也返回一份，测试要往里写台账。
async fn fixture() -> (TempDir, Router, Store) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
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

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

/// 往前 `days` 天的 UTC 日期（`0` 就是今天）。
fn utc_day_before(days: i64) -> String {
    let date = Utc::now().date_naive() - Duration::days(days);
    date.format("%Y-%m-%d").to_string()
}

/// 空台账：`items` 空、`totals` 四键全 0、`since` 是今天减 6（缺省窗口 7 天）。
#[tokio::test]
async fn empty_ledger_has_expected_shape() {
    let (_dir, app, _store) = fixture().await;

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], json!(7), "{body}");
    // 缺省窗口是 7 天：起点 = 今天 - 6（含当天），UTC 日期。
    assert_eq!(body["since"], json!(utc_day_before(6)), "{body}");
    assert_eq!(body["items"], json!([]), "{body}");
    assert_eq!(
        body["totals"],
        json!({ "picked": 0, "searched": 0, "read": 0, "skills": 0 }),
        "{body}"
    );
}

/// 三种 kind 各 2 次：计数正确、`lastAt` 是 ISO 时间、`totals.skills` 数的是技能数。
#[tokio::test]
async fn bump_counts_each_kind() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[
            ("alpha", SkillUsageKind::Picked),
            ("alpha", SkillUsageKind::Picked),
            ("alpha", SkillUsageKind::Searched),
            ("alpha", SkillUsageKind::Searched),
            ("alpha", SkillUsageKind::Read),
            ("alpha", SkillUsageKind::Read),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["skill"], json!("alpha"), "{body}");
    assert_eq!(items[0]["picked"], json!(2), "{body}");
    assert_eq!(items[0]["searched"], json!(2), "{body}");
    assert_eq!(items[0]["read"], json!(2), "{body}");
    // 五键齐全，一个不多一个不少：前端按固定列渲染。
    let keys: Vec<&String> = items[0].as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 5, "{body}");
    for key in ["skill", "picked", "searched", "read", "lastAt"] {
        assert!(items[0].get(key).is_some(), "缺 {key}：{body}");
    }
    let last_at = items[0]["lastAt"].as_str().unwrap();
    assert!(
        chrono::DateTime::parse_from_rfc3339(last_at).is_ok(),
        "lastAt 不是 RFC3339：{last_at}"
    );
    assert!(last_at.ends_with('Z'), "lastAt 应是 UTC：{last_at}");
    assert_eq!(
        body["totals"],
        json!({ "picked": 2, "searched": 2, "read": 2, "skills": 1 }),
        "{body}"
    );
}

/// 同一天两次 bump 是**累加**不是覆盖（`REPLACE INTO` 会在这里丢数）。
#[tokio::test]
async fn same_day_bumps_accumulate() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[("beta", SkillUsageKind::Picked)])
        .await
        .unwrap();
    store
        .bump_skill_usage(&[("beta", SkillUsageKind::Picked)])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage?days=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["picked"], json!(2), "同日应累加：{body}");
    assert_eq!(body["totals"]["picked"], json!(2), "{body}");
    assert_eq!(body["since"], json!(utc_day_before(0)), "{body}");
}

/// `days = 1` 只看今天：昨天那行不进窗口，7 天窗口才进。
///
/// 历史行没有公开写入口（台账是程序写的），只能直接插测试库——这恰好也是
/// 「窗口是 SQL 的 `day >= since` 决定，而不是行程里临时过滤」的证据。
#[tokio::test]
async fn days_one_only_sees_today() {
    let (_dir, app, store) = fixture().await;
    let yesterday = utc_day_before(1);
    store
        .call_mut(move |conn| {
            conn.execute(
                "INSERT INTO skill_usage_daily(day, skill, picked, searched, read, last_at)
                 VALUES (?1, 'old-skill', 9, 9, 9, '2026-01-01T00:00:00.000Z')",
                [yesterday.as_str()],
            )
            .map_err(|err| lumen_core::Error::internal(format!("插历史台账失败: {err}")))?;
            Ok(())
        })
        .await
        .unwrap();
    store
        .bump_skill_usage(&[("today-skill", SkillUsageKind::Read)])
        .await
        .unwrap();

    let (status, one) = get(&app, "/api/skills/usage?days=1").await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["days"], json!(1), "{one}");
    assert_eq!(one["since"], json!(utc_day_before(0)), "{one}");
    let names: Vec<&str> = one["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["skill"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["today-skill"], "{one}");
    assert_eq!(
        one["totals"],
        json!({ "picked": 0, "searched": 0, "read": 1, "skills": 1 }),
        "{one}"
    );

    // 7 天窗口把昨天那行也收进来：老技能排在前面（三列之和 27 > 1）。
    let (status, week) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{week}");
    assert_eq!(week["since"], json!(utc_day_before(6)), "{week}");
    let names: Vec<&str> = week["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["skill"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["old-skill", "today-skill"], "{week}");
    assert_eq!(
        week["totals"],
        json!({ "picked": 9, "searched": 9, "read": 10, "skills": 2 }),
        "{week}"
    );
}

/// 非法 `days`（0 / 999 / abc / 小数 / 空串）一律 400，且文案完全一致。
#[tokio::test]
async fn invalid_days_is_rejected_with_one_message() {
    let (_dir, app, _store) = fixture().await;

    for uri in [
        "/api/skills/usage?days=0",
        "/api/skills/usage?days=999",
        "/api/skills/usage?days=abc",
        "/api/skills/usage?days=1.5",
        "/api/skills/usage?days=-1",
        "/api/skills/usage?days=",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} → {body}");
        assert_eq!(body["error"], json!("days 必须是 1–365 的整数"), "{uri}");
        assert_eq!(body["code"], json!("bad_request"), "{uri} → {body}");
        assert!(body["detail"].is_null(), "{uri} → {body}");
    }

    // 边界合法：1 与 365 都 200，且 `days` 原样回显（不 clamp）。
    for days in [1, 365] {
        let (status, body) = get(&app, &format!("/api/skills/usage?days={days}")).await;
        assert_eq!(status, StatusCode::OK, "days={days} → {body}");
        assert_eq!(body["days"], json!(days), "days={days} → {body}");
        assert_eq!(body["since"], json!(utc_day_before(days - 1)), "{body}");
    }
}

/// 脏技能名（含空白 / 超长 / 大写）跳过而不报错：台账是旁路观测，不该拖垮调用点。
#[tokio::test]
async fn invalid_skill_names_are_skipped() {
    let (_dir, app, store) = fixture().await;
    let long_name = "a".repeat(65);
    store
        .bump_skill_usage(&[
            ("bad name", SkillUsageKind::Picked),
            ("", SkillUsageKind::Picked),
            ("Upper", SkillUsageKind::Picked),
            (long_name.as_str(), SkillUsageKind::Picked),
            ("good-name", SkillUsageKind::Picked),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["skill"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["good-name"], "{body}");
    assert_eq!(body["totals"]["picked"], json!(1), "{body}");
}
