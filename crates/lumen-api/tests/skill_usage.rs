//! 技能使用台账的只读窗口：`GET /api/skills/usage`。
//!
//! 契约重点：`days` 缺省 7、非整数与越界走**同一句** 400 文案（不静默 clamp）、
//! `since` 是 `今天 - (days - 1)` 的 UTC 日期、items 按「三列之和」降序且同分按
//! 技能名升序、`totals.skills` 是窗口里的**不同技能数**。
//!
//! 0.81.0 起每行多一个派生列 `unread = max(picked - read, 0)`，摘要多一份 `gaps`
//! （被挑中却没读过的复盘名单，最多 20 条）与 `totals.gaps`（全量计数，不受截断影响）。
//!
//! 0.82.0 起每行再多 `firstSeenAt`（首见登记，没有登记为 `null`），`gaps` 每条带
//! `kind`（`newcomer` / `stale`），`totals` 多一个 `newcomers`：
//! - `kind == "newcomer"`：首见日期前缀 `>= since`（窗口内才出现），**或没有登记**；
//! - `kind == "stale"`：首见在窗口之前——一直在清单里、一直被跳过。
//!
//! 「首见」由提示词装配写（`Store::touch_skill_seen`），这里用它当夹具；要造「窗口前就
//! 登记过」的行只能直改 `skill_registry`（没有公开接口能写历史时间）。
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

/// 直接往今天的台账里塞一行（`searched` 恒 0）：复盘只关心 `picked/read` 的关系，
/// 而「read 大于 picked」这种脏行没有任何公开写入口能造出来，只能直改库。
async fn insert_usage(store: &Store, skill: &'static str, picked: i64, read: i64) {
    let day = utc_day_before(0);
    let skill = skill.to_string();
    store
        .call_mut(move |conn| {
            conn.execute(
                "INSERT INTO skill_usage_daily(day, skill, picked, searched, read, last_at)
                 VALUES (?1, ?2, ?3, 0, ?4, '2026-01-01T00:00:00.000Z')",
                (&day, &skill, picked, read),
            )
            .map_err(|err| lumen_core::Error::internal(format!("插台账失败: {err}")))?;
            Ok(())
        })
        .await
        .unwrap();
}

/// 直接写一条「首见在某个历史时刻」的登记：`first_seen_at` 没有公开写入口（程序只写
/// 现在还活着的技能），要造窗口外的老技能只能直改表。
async fn insert_first_seen(store: &Store, skill: &'static str, first_seen_at: String) {
    store
        .call_mut(move |conn| {
            conn.execute(
                "INSERT INTO skill_registry(skill, first_seen_at, last_seen_at)
                 VALUES (?1, ?2, ?2)",
                (&skill, &first_seen_at),
            )
            .map_err(|err| lumen_core::Error::internal(format!("插首见失败: {err}")))?;
            Ok(())
        })
        .await
        .unwrap();
}

/// 往 `<data_dir>/skills/<name>/SKILL.md` 写一个真技能。
///
/// `thinDescription` 由 store 解析 frontmatter 时现算（trim 后 < 12 字符），测试不能
/// 自己塞假值——那样验证的就不是接口口径了。
fn write_skill(dir: &TempDir, name: &str, description: &str) {
    let root = dir.0.join("skills").join(name);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\n正文\n"),
    )
    .unwrap();
}

/// 首见表的全部行（按 skill 升序）：`(skill, first_seen_at, last_seen_at)`。
async fn registry_rows(store: &Store) -> Vec<(String, String, String)> {
    store
        .call(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT skill, first_seen_at, last_seen_at FROM skill_registry ORDER BY skill",
                )
                .map_err(|err| lumen_core::Error::internal(format!("读首见表失败: {err}")))?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .map_err(|err| lumen_core::Error::internal(format!("读首见表失败: {err}")))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(
                    row.map_err(|err| lumen_core::Error::internal(format!("读首见行失败: {err}")))?,
                );
            }
            Ok(out)
        })
        .await
        .unwrap()
}

/// ① 只 picked 不 read → 进 gaps，且 `unread == picked`。
#[tokio::test]
async fn picked_without_read_shows_up_in_gaps() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[
            ("never-read", SkillUsageKind::Picked),
            ("never-read", SkillUsageKind::Picked),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["unread"], json!(2), "{body}");
    assert_eq!(
        body["gaps"],
        json!([{
            "skill": "never-read",
            "picked": 2,
            "read": 0,
            "gap": 2,
            "kind": "newcomer",
            // 技能库里没有这个技能（只有台账）→ 未知按「不薄」。
            "thinDescription": false,
        }]),
        "{body}"
    );
    assert_eq!(body["totals"]["gaps"], json!(1), "{body}");
    // 没登记过首见 → newcomer（「还没轮到它」），不是 stale。
    assert_eq!(body["totals"]["newcomers"], json!(1), "{body}");
    assert_eq!(body["items"][0]["firstSeenAt"], Value::Null, "{body}");
    // 复盘名单里的技能一定也在 items 里：两份数据同源，不各算各的。
    assert_eq!(body["gaps"][0]["gap"], body["items"][0]["unread"], "{body}");
}

/// ② 挑 2 读 2 → 不在 gaps，但 `unread` 仍是 0（字段恒在，前端不用判 null）。
#[tokio::test]
async fn read_as_many_as_picked_is_not_a_gap() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[
            ("read-twice", SkillUsageKind::Picked),
            ("read-twice", SkillUsageKind::Picked),
            ("read-twice", SkillUsageKind::Read),
            ("read-twice", SkillUsageKind::Read),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["unread"], json!(0), "{body}");
    assert_eq!(body["gaps"], json!([]), "{body}");
    assert_eq!(body["totals"]["gaps"], json!(0), "{body}");
}

/// ②′ 0.89.0：被白名单挡掉的次数透到 `items[].blocked` 与 `totals.blocked`，
/// 且**不影响** `unread` / `gaps`（被挡掉的技能模型根本没看见，不算「挑中没读」）。
#[tokio::test]
async fn usage_carries_blocked() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[
            ("shut-out", SkillUsageKind::Blocked),
            ("shut-out", SkillUsageKind::Blocked),
            ("in-list", SkillUsageKind::Picked),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 每行都带 blocked：两行一起看，一真一零。
    let items = body["items"].as_array().expect("items 该是数组");
    let shut_out = items
        .iter()
        .find(|item| item["skill"] == json!("shut-out"))
        .expect("shut-out 这一行该在");
    assert_eq!(shut_out["blocked"], json!(2), "{body}");
    assert_eq!(shut_out["picked"], json!(0), "{body}");
    assert_eq!(shut_out["unread"], json!(0), "blocked 不进 unread：{body}");
    let in_list = items
        .iter()
        .find(|item| item["skill"] == json!("in-list"))
        .expect("in-list 这一行该在");
    assert_eq!(in_list["blocked"], json!(0), "{body}");
    // totals 是各行之和，与 items 同一次扫描。
    assert_eq!(body["totals"]["blocked"], json!(2), "{body}");
    assert_eq!(body["totals"]["picked"], json!(1), "{body}");
    // 复盘名单只认 picked/read：`blocked` 再大也不制造缺口——名单里只有 `in-list`
    // 那一条（挑中 1 读 0），`shut-out` 虽然被挡了 2 次也不进来。
    assert_eq!(
        body["gaps"],
        json!([{
            "skill": "in-list",
            "picked": 1,
            "read": 0,
            "gap": 1,
            "kind": "newcomer",
            "thinDescription": false,
        }]),
        "{body}"
    );
    assert_eq!(body["totals"]["gaps"], json!(1), "{body}");
    assert!(
        !body["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["skill"] == json!("shut-out")),
        "被挡掉的技能不该进 gaps：{body}"
    );
}

/// ③ `read > picked`（只可能来自被直改的库）→ `unread` 取 0，且不进 gaps。
///
/// 不做负数：负的「未读次数」既没法渲染，也会把 `totals.gaps` 和别的技能的缺口混着算。
#[tokio::test]
async fn read_above_picked_clamps_unread_to_zero() {
    let (_dir, app, store) = fixture().await;
    insert_usage(&store, "over-read", 1, 4).await;

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["picked"], json!(1), "{body}");
    assert_eq!(body["items"][0]["read"], json!(4), "{body}");
    assert_eq!(body["items"][0]["unread"], json!(0), "{body}");
    assert_eq!(body["gaps"], json!([]), "{body}");
    assert_eq!(body["totals"]["gaps"], json!(0), "{body}");
}

/// ④ 排序：`gap` 降序、同分按 `skill` 升序（不按 picked 或读入顺序）。
#[tokio::test]
async fn gaps_sort_by_gap_desc_then_skill_asc() {
    let (_dir, app, store) = fixture().await;
    // 插入顺序刻意打乱：结果必须由 (gap desc, skill asc) 决定。
    insert_usage(&store, "gap-b", 3, 0).await;
    insert_usage(&store, "gap-zeta", 5, 0).await;
    insert_usage(&store, "gap-a", 3, 0).await;
    // 有余量的行（读了一部分，缺口更小）排在后面。
    insert_usage(&store, "gap-mid", 4, 3).await;

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gaps = body["gaps"].as_array().unwrap();
    let order: Vec<&str> = gaps
        .iter()
        .map(|gap| gap["skill"].as_str().unwrap())
        .collect();
    assert_eq!(
        order,
        vec!["gap-zeta", "gap-a", "gap-b", "gap-mid"],
        "{body}"
    );
    let values: Vec<i64> = gaps
        .iter()
        .map(|gap| gap["gap"].as_i64().unwrap())
        .collect();
    assert_eq!(values, vec![5, 3, 3, 1], "{body}");
    // 每条都自洽：gap = picked - read。
    for gap in gaps {
        assert_eq!(
            gap["gap"].as_i64().unwrap(),
            gap["picked"].as_i64().unwrap() - gap["read"].as_i64().unwrap(),
            "{body}"
        );
    }
    assert_eq!(body["totals"]["gaps"], json!(4), "{body}");
}

/// ⑤ 21 个有缺口的技能：数组截到 20 条，`totals.gaps` 仍是 21。
///
/// 「有几个技能被冷落」和「先看哪 20 个」是两个问题——上限只该影响后者。
#[tokio::test]
async fn gaps_list_caps_at_twenty_but_totals_does_not() {
    let (_dir, app, store) = fixture().await;
    for index in 0..21 {
        // 名字补零，保证插入顺序 = 名字顺序 = 期望的截断顺序。
        let skill = format!("gap-{index:02}");
        let day = utc_day_before(0);
        store
            .call_mut(move |conn| {
                conn.execute(
                    "INSERT INTO skill_usage_daily(day, skill, picked, searched, read, last_at)
                     VALUES (?1, ?2, 1, 0, 0, '2026-01-01T00:00:00.000Z')",
                    (&day, &skill),
                )
                .map_err(|err| lumen_core::Error::internal(format!("插台账失败: {err}")))?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let (status, body) = get(&app, "/api/skills/usage?days=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gaps = body["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 20, "数组截到 20 条：{body}");
    assert_eq!(
        body["totals"]["gaps"],
        json!(21),
        "全量计数不受上限影响：{body}"
    );
    assert_eq!(body["totals"]["skills"], json!(21), "{body}");
    // 截断发生在排序之后：留下的是 gap-00…gap-19，gap-20 只体现在 totals 里。
    assert_eq!(gaps[0]["skill"], json!("gap-00"), "{body}");
    assert_eq!(gaps[19]["skill"], json!("gap-19"), "{body}");
    assert!(
        !gaps.iter().any(|gap| gap["skill"] == "gap-20"),
        "按名字升序，第 21 个被截掉：{body}"
    );
}

/// 空台账：`items`/`gaps` 空、`totals` 六个计数全 0、`since` 是今天减 6（缺省窗口 7 天）。
#[tokio::test]
async fn empty_ledger_has_expected_shape() {
    let (_dir, app, _store) = fixture().await;

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], json!(7), "{body}");
    // 缺省窗口是 7 天：起点 = 今天 - 6（含当天），UTC 日期。
    assert_eq!(body["since"], json!(utc_day_before(6)), "{body}");
    assert_eq!(body["items"], json!([]), "{body}");
    // 空台账的复盘名单是空数组，不是 null——前端不必分叉。
    assert_eq!(body["gaps"], json!([]), "{body}");
    assert_eq!(
        body["totals"],
        json!({ "picked": 0, "searched": 0, "read": 0, "blocked": 0, "skills": 0, "gaps": 0, "newcomers": 0, "thinGaps": 0 }),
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
    // picked == read：读了，不算缺口。
    assert_eq!(items[0]["unread"], json!(0), "{body}");
    // 八键齐全，一个不多一个不少：前端按固定列渲染（blocked 是 0.89.0 加的）。
    let keys: Vec<&String> = items[0].as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 8, "{body}");
    for key in [
        "skill",
        "picked",
        "searched",
        "read",
        "blocked",
        "unread",
        "lastAt",
        "firstSeenAt",
    ] {
        assert!(items[0].get(key).is_some(), "缺 {key}：{body}");
    }
    // 只 bump 台账、没 touch 首见 → firstSeenAt 是 null（不是空串、不是缺字段）。
    assert_eq!(items[0]["firstSeenAt"], Value::Null, "{body}");
    let last_at = items[0]["lastAt"].as_str().unwrap();
    assert!(
        chrono::DateTime::parse_from_rfc3339(last_at).is_ok(),
        "lastAt 不是 RFC3339：{last_at}"
    );
    assert!(last_at.ends_with('Z'), "lastAt 应是 UTC：{last_at}");
    assert_eq!(
        body["totals"],
        json!({ "picked": 2, "searched": 2, "read": 2, "blocked": 0, "skills": 1, "gaps": 0, "newcomers": 0, "thinGaps": 0 }),
        "{body}"
    );
    assert_eq!(body["gaps"], json!([]), "{body}");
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
        json!({ "picked": 0, "searched": 0, "read": 1, "blocked": 0, "skills": 1, "gaps": 0, "newcomers": 0, "thinGaps": 0 }),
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
        json!({ "picked": 9, "searched": 9, "read": 10, "blocked": 0, "skills": 2, "gaps": 0, "newcomers": 0, "thinGaps": 0 }),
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

/// 首见登记只写一次：第二次 `touch_skill_seen` 不动 `first_seen_at`，只刷新 `last_seen_at`。
#[tokio::test]
async fn touch_skill_seen_never_moves_first_seen() {
    let (_dir, _app, store) = fixture().await;
    // 先手工造一条「很久以前就登记过」的行：first == last == 2026-01-01。
    store
        .call_mut(|conn| {
            conn.execute(
                "INSERT INTO skill_registry(skill, first_seen_at, last_seen_at)
                 VALUES ('old-skill', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                [],
            )
            .map_err(|err| lumen_core::Error::internal(format!("插首见失败: {err}")))?;
            Ok(())
        })
        .await
        .unwrap();

    store.touch_skill_seen(&["old-skill"]).await.unwrap();
    let after_one = registry_rows(&store).await;
    assert_eq!(after_one.len(), 1, "{after_one:?}");
    assert_eq!(after_one[0].0, "old-skill");
    assert_eq!(
        after_one[0].1, "2026-01-01T00:00:00.000Z",
        "first_seen_at 不该被刷新"
    );
    assert!(
        after_one[0].2.as_str() > "2026-01-01T00:00:00.000Z",
        "last_seen_at 应被刷新到当前时间：{after_one:?}"
    );

    store.touch_skill_seen(&["old-skill"]).await.unwrap();
    let after_two = registry_rows(&store).await;
    assert_eq!(
        after_two[0].1, "2026-01-01T00:00:00.000Z",
        "第二次 touch 仍不能动 first_seen_at"
    );
    assert!(
        after_two[0].2 >= after_one[0].2,
        "last_seen_at 只前进不后退：{after_one:?} → {after_two:?}"
    );
}

/// ② 没登记首见的技能 → `kind == "newcomer"`、`firstSeenAt` 是 null。
#[tokio::test]
async fn unregistered_gap_is_newcomer_with_null_first_seen() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[("never-seen", SkillUsageKind::Picked)])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["firstSeenAt"], Value::Null, "{body}");
    assert_eq!(body["gaps"][0]["kind"], json!("newcomer"), "{body}");
    assert_eq!(body["totals"]["newcomers"], json!(1), "{body}");
    assert_eq!(body["totals"]["gaps"], json!(1), "{body}");
}

/// ③ 窗口内登记 + 被挑中没读 → newcomer（「新来的，还没轮到」）。
#[tokio::test]
async fn first_seen_inside_window_is_newcomer() {
    let (_dir, app, store) = fixture().await;
    // 今天才进候选清单（第一次进提示词），同时有一条 picked 没 read。
    store.touch_skill_seen(&["fresh-skill"]).await.unwrap();
    store
        .bump_skill_usage(&[("fresh-skill", SkillUsageKind::Picked)])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first_seen = body["items"][0]["firstSeenAt"].as_str().unwrap();
    assert_eq!(
        &first_seen[..10],
        utc_day_before(0),
        "首见应落在今天：{first_seen}"
    );
    assert_eq!(body["gaps"][0]["kind"], json!("newcomer"), "{body}");
    assert_eq!(body["totals"]["newcomers"], json!(1), "{body}");
}

/// ④ 窗口之前就登记过 + 被挑中没读 → stale（「一直在清单里、一直被跳过」）。
#[tokio::test]
async fn first_seen_before_window_is_stale() {
    let (_dir, app, store) = fixture().await;
    // 30 天前就登记过，7 天窗口装不下 → 老技能。
    let long_ago = format!("{}T00:00:00.000Z", utc_day_before(30));
    insert_first_seen(&store, "stale-skill", long_ago).await;
    store
        .bump_skill_usage(&[("stale-skill", SkillUsageKind::Picked)])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["items"][0]["firstSeenAt"],
        json!(format!("{}T00:00:00.000Z", utc_day_before(30))),
        "{body}"
    );
    assert_eq!(body["gaps"][0]["kind"], json!("stale"), "{body}");
    assert_eq!(body["totals"]["newcomers"], json!(0), "{body}");
    assert_eq!(body["totals"]["gaps"], json!(1), "{body}");
}

/// ⑤ `totals.newcomers` 是全量：21 个 newcomer 只截断数组（20 条），计数仍是 21。
#[tokio::test]
async fn totals_newcomers_counts_before_truncation() {
    let (_dir, app, store) = fixture().await;
    let names: Vec<String> = (0..21).map(|index| format!("new-{index:02}")).collect();
    let bumped: Vec<(&str, SkillUsageKind)> = names
        .iter()
        .map(|name| (name.as_str(), SkillUsageKind::Picked))
        .collect();
    store.bump_skill_usage(&bumped).await.unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gaps"].as_array().unwrap().len(), 20, "{body}");
    assert_eq!(body["totals"]["gaps"], json!(21), "{body}");
    assert_eq!(
        body["totals"]["newcomers"],
        json!(21),
        "全部没登记 → 21 个 newcomer，不受 20 条上限影响：{body}"
    );
}

/// ⑥ 非法技能名 touch 不报错、也不落行（与 `bump_skill_usage` 同口径）。
#[tokio::test]
async fn touch_skill_seen_skips_invalid_names() {
    let (_dir, _app, store) = fixture().await;
    let long_name = "a".repeat(65);
    store
        .touch_skill_seen(&["bad name", "", "Upper", long_name.as_str()])
        .await
        .unwrap();
    assert!(registry_rows(&store).await.is_empty(), "非法名不该落行");

    // 混入一个合法名：只有它被登记，且不因为同批里有脏名而整体失败。
    store
        .touch_skill_seen(&["good-name", "bad name"])
        .await
        .unwrap();
    let rows = registry_rows(&store).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "good-name");
}

// ---- 0.84.0：复盘里把「描述太短」这个已知原因标出来 ----
//
// `thinDescription` 由服务端算（`SkillStore::list()` 一次读 frontmatter），不是客户端
// 拿 description 自己量；这里造真技能文件，走的是和 `GET /api/skills` 同一条路径。

/// ① 薄描述的 gap 带 `thinDescription: true`，不薄的 false。
#[tokio::test]
async fn gaps_flag_thin_description() {
    let (dir, app, store) = fixture().await;
    // 4 字 vs 17 字：同一个 12 字门槛，两侧各取一个。
    write_skill(&dir, "thin-one", "起草文档");
    write_skill(&dir, "fat-one", "把会议记录整理成带负责人的待办清单");
    store
        .bump_skill_usage(&[
            ("thin-one", SkillUsageKind::Picked),
            ("thin-one", SkillUsageKind::Picked),
            ("fat-one", SkillUsageKind::Picked),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gaps = body["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 2, "{body}");

    let find = |name: &str| {
        gaps.iter()
            .find(|gap| gap["skill"] == name)
            .unwrap_or_else(|| panic!("缺 {name}：{body}"))
    };
    assert_eq!(find("thin-one")["thinDescription"], json!(true), "{body}");
    assert_eq!(find("fat-one")["thinDescription"], json!(false), "{body}");

    assert_eq!(body["totals"]["gaps"], json!(2), "{body}");
    assert_eq!(body["totals"]["thinGaps"], json!(1), "{body}");
}

/// ② 同 `gap` 时描述薄的排前面（薄 = 多一个已知原因），再按名字升序。
///
/// 不给这条规则，`a-fat` 会排在 `z-thin` 前面（名字升序）——那正是要钉住的差别。
#[tokio::test]
async fn thin_gap_sorts_before_fat_gap_with_same_gap() {
    let (dir, app, store) = fixture().await;
    write_skill(&dir, "z-thin", "起草");
    write_skill(&dir, "a-fat", "把会议记录整理成带负责人的待办清单");
    // gap 都是 3：排序只能由「薄在前」决定，不能由名字或插入顺序决定。
    store
        .bump_skill_usage(&[
            ("a-fat", SkillUsageKind::Picked),
            ("a-fat", SkillUsageKind::Picked),
            ("a-fat", SkillUsageKind::Picked),
            ("z-thin", SkillUsageKind::Picked),
            ("z-thin", SkillUsageKind::Picked),
            ("z-thin", SkillUsageKind::Picked),
        ])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gaps = body["gaps"].as_array().unwrap();
    let order: Vec<&str> = gaps
        .iter()
        .map(|gap| gap["skill"].as_str().unwrap())
        .collect();
    assert_eq!(order, vec!["z-thin", "a-fat"], "同 gap 薄描述在前：{body}");
    assert_eq!(gaps[0]["gap"], gaps[1]["gap"], "两条的缺口必须相同：{body}");
    assert_eq!(gaps[0]["thinDescription"], json!(true), "{body}");
    assert_eq!(gaps[1]["thinDescription"], json!(false), "{body}");
    assert_eq!(body["totals"]["thinGaps"], json!(1), "{body}");
}

/// ③ `totals.thinGaps` 在全量上算：21 个薄描述 gap → 数组 20 条而计数 21。
#[tokio::test]
async fn totals_thin_gaps_counts_before_truncation() {
    let (dir, app, store) = fixture().await;
    for index in 0..21 {
        let name = format!("thin-{index:02}");
        write_skill(&dir, &name, "起草");
        store
            .bump_skill_usage(&[(name.as_str(), SkillUsageKind::Picked)])
            .await
            .unwrap();
    }

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gaps = body["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 20, "数组截到 20 条：{body}");
    assert_eq!(
        body["totals"]["thinGaps"],
        json!(21),
        "全量计数不受 20 条上限影响：{body}"
    );
    assert_eq!(body["totals"]["gaps"], json!(21), "{body}");
    assert!(
        gaps.iter().all(|gap| gap["thinDescription"] == json!(true)),
        "留下的 20 条全是薄描述：{body}"
    );
}

/// ④ 技能目录不存在（只有台账、没有技能文件）→ 仍 200，薄判为 false。
///
/// 复盘不是体检：读不到技能库是「未知」，不该反过来断言描述有问题，更不该 500。
#[tokio::test]
async fn missing_skill_dir_still_200_and_not_thin() {
    let (_dir, app, store) = fixture().await;
    store
        .bump_skill_usage(&[("ghost", SkillUsageKind::Picked)])
        .await
        .unwrap();

    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gaps"][0]["skill"], json!("ghost"), "{body}");
    assert_eq!(
        body["gaps"][0]["thinDescription"],
        json!(false),
        "未知 = 不薄：{body}"
    );
    assert_eq!(body["totals"]["thinGaps"], json!(0), "{body}");
}

// ---- 0.85.0：只回薄缺口（thinOnly） ----
//
// 动机：`gaps` 最多 20 条，排序先看 `gap` 大小——「薄、但缺口小」的技能整批排在外面，
// 而页面每组只画 3 颗 chip，于是「薄缺口有 12 个」在页面上看起来像 3 个。开关只换名单：
// `totals` 是分母/健康度，不跟着视图跳变（否则「一共 N 个」会随点击缩水，像是数据丢了）。

/// ① 查询参数解析：`1`/`true`/`True` → true；`0`/`false`/缺省 → false；
/// 其它（`yes`/`2`/空串）→ 400，且文案只有一句。
///
/// 不做「非 0 即真」：`?thinOnly=yes` 被静默当成 true 时，页面以为筛过了，服务端其实
/// 没筛（或者反过来），两边永远对不上——布尔开关最典型的坑。
#[tokio::test]
async fn thin_only_query_parsing() {
    let (_dir, app, _store) = fixture().await;

    for value in ["1", "true", "True", "TRUE"] {
        let (status, body) = get(&app, &format!("/api/skills/usage?thinOnly={value}")).await;
        assert_eq!(status, StatusCode::OK, "thinOnly={value} → {body}");
        assert_eq!(
            body["thinOnly"],
            json!(true),
            "thinOnly={value} 应为真：{body}"
        );
    }

    for value in ["0", "false", "False", "FALSE"] {
        let (status, body) = get(&app, &format!("/api/skills/usage?thinOnly={value}")).await;
        assert_eq!(status, StatusCode::OK, "thinOnly={value} → {body}");
        assert_eq!(
            body["thinOnly"],
            json!(false),
            "thinOnly={value} 应为假：{body}"
        );
    }

    // 不带参数 = 0.84.0 的行为（全量名单），回显也必须是 false 而不是缺字段。
    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["thinOnly"], json!(false), "缺省应为假：{body}");

    // 与 days 并存互不干扰：两个参数各解析各的。
    let (status, body) = get(&app, "/api/skills/usage?days=1&thinOnly=true").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["days"], json!(1), "{body}");
    assert_eq!(body["thinOnly"], json!(true), "{body}");

    // 空值当「没勾选」：页面把未勾选的开关拼成 `?thinOnly=` 很常见，回 400 会被当成接口坏了。
    let (status, body) = get(&app, "/api/skills/usage?thinOnly=").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["thinOnly"], json!(false), "{body}");

    for value in ["yes", "2", "on"] {
        let uri = format!("/api/skills/usage?thinOnly={value}");
        let (status, body) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} → {body}");
        assert_eq!(
            body["error"],
            json!("thinOnly 只能是 1 / 0 / true / false（空值视为不筛选）"),
            "{uri} → {body}"
        );
        assert_eq!(body["code"], json!("bad_request"), "{uri} → {body}");
        assert!(body["detail"].is_null(), "{uri} → {body}");
    }
}

/// ② 回显 + 筛选口径：`thinOnly=1` 只换 `gaps[]`，`items` 与 `totals` 一字不差。
///
/// 「totals 不随筛选变」在这里用整对象相等钉住：只断言某几个键容易被将来的新字段
/// 漏掉，而整对象相等会把「顺手改了一个计数」立刻暴露出来。
#[tokio::test]
async fn thin_only_response_echoes_flag() {
    let (dir, app, store) = fixture().await;
    write_skill(&dir, "thin-alpha", "起草");
    write_skill(&dir, "thin-beta", "会议");
    write_skill(&dir, "fat-gamma", "把会议记录整理成带负责人的待办清单");
    // 缺口：thin-beta 3、thin-alpha 2、fat-gamma 1。三条都会被 20 条上限装下，
    // 所以筛选效果只能来自开关本身，不是截断的副产物。
    store
        .bump_skill_usage(&[
            ("thin-beta", SkillUsageKind::Picked),
            ("thin-beta", SkillUsageKind::Picked),
            ("thin-beta", SkillUsageKind::Picked),
            ("thin-alpha", SkillUsageKind::Picked),
            ("thin-alpha", SkillUsageKind::Picked),
            ("fat-gamma", SkillUsageKind::Picked),
        ])
        .await
        .unwrap();

    let (status, all) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all["thinOnly"], json!(false), "{all}");
    let names: Vec<&str> = all["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|gap| gap["skill"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["thin-beta", "thin-alpha", "fat-gamma"],
        "全量名单按 gap 降序：{all}"
    );

    let (status, only) = get(&app, "/api/skills/usage?thinOnly=1").await;
    assert_eq!(status, StatusCode::OK, "{only}");
    assert_eq!(only["thinOnly"], json!(true), "{only}");
    let names: Vec<&str> = only["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|gap| gap["skill"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["thin-beta", "thin-alpha"],
        "只留薄缺口，顺序不变：{only}"
    );
    assert!(
        only["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|gap| gap["thinDescription"] == json!(true)),
        "名单里不该混进不薄的条目：{only}"
    );

    // 账不跟着视图走：items 与 totals 两次响应完全一致。
    assert_eq!(only["items"], all["items"], "items 是台账本体，不筛");
    assert_eq!(only["totals"], all["totals"], "totals 是分母，不筛");
    assert_eq!(only["totals"]["gaps"], json!(3), "全量缺口数：{only}");
    assert_eq!(only["totals"]["thinGaps"], json!(2), "全量薄缺口数：{only}");
    assert_eq!(only["days"], all["days"], "{only}");
    assert_eq!(only["since"], all["since"], "{only}");
}

// ---- 0.86.0：名单翻页（limit / offset） ----

#[tokio::test]
async fn limit_and_offset_parsing() {
    let (_dir, app, store) = fixture().await;
    insert_usage(&store, "probe", 3, 0).await;

    // 缺省：limit 跟着视图走（全量 20、薄 50），offset 从 0 起。
    let (status, body) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], json!(20), "不传 limit 时用全量视图的上限");
    assert_eq!(body["offset"], json!(0), "不传 offset 从第一条起");
    assert_eq!(body["matched"], json!(1));

    let (status, body) = get(&app, "/api/skills/usage?thinOnly=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], json!(50), "薄视图的缺省上限更宽");
    assert_eq!(body["offset"], json!(0));

    // 边界：1 与 200 都收，且原样回显。
    let (status, body) = get(&app, "/api/skills/usage?limit=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], json!(1));
    assert_eq!(body["offset"], json!(0));
    let (status, body) = get(&app, "/api/skills/usage?limit=200&offset=0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], json!(200));
    assert_eq!(body["offset"], json!(0));

    // 400：非数字、负数、小数、空串一律拒，文案各自只有一条。
    for (uri, message) in [
        ("/api/skills/usage?limit=0", "limit 必须是 1–200 的整数"),
        ("/api/skills/usage?limit=201", "limit 必须是 1–200 的整数"),
        ("/api/skills/usage?limit=abc", "limit 必须是 1–200 的整数"),
        ("/api/skills/usage?limit=-1", "limit 必须是 1–200 的整数"),
        ("/api/skills/usage?limit=1.5", "limit 必须是 1–200 的整数"),
        ("/api/skills/usage?limit=", "limit 必须是 1–200 的整数"),
        ("/api/skills/usage?offset=-1", "offset 必须是 ≥0 的整数"),
        ("/api/skills/usage?offset=abc", "offset 必须是 ≥0 的整数"),
        ("/api/skills/usage?offset=1.5", "offset 必须是 ≥0 的整数"),
        ("/api/skills/usage?offset=", "offset 必须是 ≥0 的整数"),
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} 该被拒");
        assert_eq!(body["error"], json!(message), "{uri} 的文案");
        assert_eq!(body["code"], json!("bad_request"), "{uri} 的错误码");
        assert!(body["detail"].is_null(), "{uri} 不该带 detail");
    }

    // 越界的 offset 不是错误：回空名单而不是 400。
    let (status, body) = get(&app, "/api/skills/usage?offset=99").await;
    assert_eq!(status, StatusCode::OK, "offset 越界按空页处理");
    assert_eq!(body["gaps"], json!([]));
    assert_eq!(body["hasMore"], json!(false));
    assert_eq!(body["matched"], json!(1));
}

#[tokio::test]
async fn page_response_echoes_paging() {
    let (_dir, app, store) = fixture().await;
    // gap 依次 5..1，排序是 gap 降序，所以名单顺序就是 page-a..page-e。
    for (index, skill) in ["page-a", "page-b", "page-c", "page-d", "page-e"]
        .iter()
        .enumerate()
    {
        insert_usage(&store, skill, 5 - index as i64, 0).await;
    }

    let (status, whole) = get(&app, "/api/skills/usage").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(whole["matched"], json!(5));
    assert_eq!(whole["limit"], json!(20), "不传分页也回显缺省页长");
    assert_eq!(whole["offset"], json!(0));

    let (status, first) = get(&app, "/api/skills/usage?limit=2&offset=0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["limit"], json!(2));
    assert_eq!(first["offset"], json!(0));
    assert_eq!(first["matched"], json!(5));
    assert_eq!(first["hasMore"], json!(true));
    assert_eq!(first["gaps"].as_array().unwrap().len(), 2);
    assert_eq!(first["gaps"][0]["skill"], json!("page-a"));
    // totals / items / days 不随分页动。
    assert_eq!(
        first["totals"], whole["totals"],
        "分页只切 gaps[]，totals 是全量"
    );
    assert_eq!(first["items"], whole["items"]);
    assert_eq!(first["days"], whole["days"]);
    assert_eq!(first["thinOnly"], json!(false), "thinOnly 回显保留");

    let (status, second) = get(&app, "/api/skills/usage?limit=2&offset=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["offset"], json!(2));
    assert_eq!(second["gaps"][0]["skill"], json!("page-c"));
    assert_eq!(second["hasMore"], json!(true), "后面还有第五条");

    let (status, tail) = get(&app, "/api/skills/usage?limit=2&offset=4").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tail["gaps"].as_array().unwrap().len(), 1);
    assert_eq!(tail["hasMore"], json!(false), "最后一页 hasMore 收尾");

    // 三页拼起来 == 未分页的名单：同一份排序，不重不漏。
    let mut paged: Vec<String> = Vec::new();
    for offset in [0, 2, 4] {
        let (_status, body) =
            get(&app, &format!("/api/skills/usage?limit=2&offset={offset}")).await;
        for gap in body["gaps"].as_array().unwrap() {
            paged.push(gap["skill"].as_str().unwrap().to_string());
        }
    }
    let whole_names: Vec<String> = whole["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|gap| gap["skill"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(paged, whole_names, "翻页拼起来就是整份名单");

    // 越界 offset：200 + 空数组，不是错误。
    let (status, past) = get(&app, "/api/skills/usage?offset=30").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(past["gaps"], json!([]));
    assert_eq!(past["hasMore"], json!(false));
    assert_eq!(past["matched"], json!(5));
}
