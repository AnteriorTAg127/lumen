//! 页面动作令牌存储层：插入 / 读回 / CAS 裁决 / 账本列表 / 容量清理。
//!
//! 这些用例钉住的是 API 层依赖的四个事实：
//! 1. `get` 不做过滤——「没发过 / 已裁决 / 已过期」由调用方分辨；
//! 2. `resolve` 是 CAS，第二次一定拿到 `false`（并发双裁决只有一个赢家）；
//! 3. `list` 只列还能裁决的，顺序 `created_at ASC`；
//! 4. 插入时先清过期/已裁决的，清完还满就挤掉最老的一条（容量是软上限）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Duration, SecondsFormat, Utc};
use lumen_store::{NewPageActionToken, Store};
use serde_json::json;

static NEXT_DB: AtomicU64 = AtomicU64::new(0);

fn temp_db() -> (PathBuf, Store) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let serial = NEXT_DB.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lumen-page-actions-store-{}-{}-{}",
        std::process::id(),
        nanos,
        serial
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("lumen.db");
    let store = Store::open(&db).expect("open store");
    (dir, store)
}

fn stamp(offset_secs: i64) -> String {
    (Utc::now() + Duration::seconds(offset_secs)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `created_offset` 为正表示「更晚发出」；`expires_offset` 为负表示「已经过期」。
fn token(id: &str, created_offset: i64, expires_offset: i64) -> NewPageActionToken {
    NewPageActionToken {
        id: id.to_string(),
        plugin_id: "demo".to_string(),
        page: "main".to_string(),
        tool: "demo_write".to_string(),
        args: json!({ "count": 1 }),
        session_id: None,
        created_at: stamp(created_offset),
        expires_at: stamp(expires_offset),
    }
}

#[tokio::test]
async fn insert_and_get_roundtrip() {
    let (_dir, store) = temp_db();
    store
        .insert_page_action_token(token("pa_one", 0, 120), 50)
        .await
        .unwrap();

    let read = store
        .get_page_action_token("pa_one")
        .await
        .unwrap()
        .expect("刚插入的令牌必须能读回");
    assert_eq!(read.id, "pa_one");
    assert_eq!(read.plugin_id, "demo");
    assert_eq!(read.page, "main");
    assert_eq!(read.tool, "demo_write");
    assert_eq!(read.args, json!({ "count": 1 }), "args 走 JSON 列往返");
    assert_eq!(read.session_id, None, "没带会话就是 NULL，不伪造成空串");
    assert!(read.resolved_at.is_none());
    assert!(read.resolution.is_none());
    assert!(!read.is_expired());

    // 没发过就是 None——API 层据此回 400。
    assert!(store
        .get_page_action_token("pa_missing")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn resolve_is_compare_and_set() {
    let (_dir, store) = temp_db();
    store
        .insert_page_action_token(token("pa_cas", 0, 120), 50)
        .await
        .unwrap();

    assert!(store
        .resolve_page_action_token("pa_cas", "allow")
        .await
        .unwrap());
    // 第二次一定输：这就是「同一令牌裁决两次，第二次 410」的存储层保证。
    assert!(!store
        .resolve_page_action_token("pa_cas", "deny")
        .await
        .unwrap());
    // 不存在的 id 也一样拿到 false，而不是报错。
    assert!(!store
        .resolve_page_action_token("pa_missing", "allow")
        .await
        .unwrap());

    let read = store
        .get_page_action_token("pa_cas")
        .await
        .unwrap()
        .unwrap();
    assert!(read.resolved_at.is_some(), "裁决时刻要落库");
    assert_eq!(read.resolution.as_deref(), Some("allow"), "先赢的那次定调");
}

#[tokio::test]
async fn list_filters_resolved_and_expired_and_orders_by_created() {
    let (_dir, store) = temp_db();
    // 故意乱序插入；同时埋一条已裁决、一条已过期。
    store
        .insert_page_action_token(token("pa_second", 5, 120), 50)
        .await
        .unwrap();
    store
        .insert_page_action_token(token("pa_expired", 6, -5), 50)
        .await
        .unwrap();
    store
        .insert_page_action_token(token("pa_first", 1, 120), 50)
        .await
        .unwrap();
    store
        .insert_page_action_token(token("pa_resolved", 2, 120), 50)
        .await
        .unwrap();
    assert!(store
        .resolve_page_action_token("pa_resolved", "deny")
        .await
        .unwrap());

    let listed = store.list_page_action_tokens().await.unwrap();
    let ids: Vec<&str> = listed.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        ["pa_first", "pa_second"],
        "只列还能裁决的，且按 created_at 升序"
    );
    assert!(listed.iter().all(|row| !row.is_expired()));
    assert!(listed.iter().all(|row| row.resolved_at.is_none()));
}

#[tokio::test]
async fn capacity_cleans_expired_then_evicts_oldest() {
    let (_dir, store) = temp_db();
    // 容量按 2 条算：一条过期、两条活着，已经超了。
    store
        .insert_page_action_token(token("pa_expired", -10, -5), 2)
        .await
        .unwrap();
    store
        .insert_page_action_token(token("pa_old", -8, 120), 2)
        .await
        .unwrap();
    store
        .insert_page_action_token(token("pa_new", -6, 120), 2)
        .await
        .unwrap();

    // 插入第四条：过期行先被清掉，剩下的已经到上限 → 挤掉最老的 `pa_old`。
    store
        .insert_page_action_token(token("pa_latest", 0, 120), 2)
        .await
        .unwrap();

    let mut ids: Vec<String> = store
        .list_page_action_tokens()
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        ["pa_latest", "pa_new"],
        "过期行被清理、最老的活令牌被挤掉，容量保持 2"
    );
    // 被挤掉的是真删：再查就是 None（旧 confirm 因此回 400「没发过」，与旧实现一致）。
    assert!(store
        .get_page_action_token("pa_old")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .get_page_action_token("pa_expired")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn expire_helper_moves_row_out_of_the_ledger() {
    let (_dir, store) = temp_db();
    store
        .insert_page_action_token(token("pa_doomed", 0, 120), 50)
        .await
        .unwrap();
    assert_eq!(store.list_page_action_tokens().await.unwrap().len(), 1);

    assert!(store
        .expire_page_action_token_for_test("pa_doomed")
        .await
        .unwrap());
    assert!(!store
        .expire_page_action_token_for_test("pa_missing")
        .await
        .unwrap());

    let read = store
        .get_page_action_token("pa_doomed")
        .await
        .unwrap()
        .expect("过期行仍然读得到：API 要靠它回 410 而不是 400");
    assert!(read.is_expired());
    assert!(
        store.list_page_action_tokens().await.unwrap().is_empty(),
        "过期行不进账本"
    );
}
