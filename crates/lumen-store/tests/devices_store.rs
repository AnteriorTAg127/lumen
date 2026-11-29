//! 协作与远程存储层（里程碑 F1）的集成测试：设备、配对码、审计、同步包与冲突。
//!
//! 每个用例用独立的临时 SQLite 文件，覆盖迁移 v5 的幂等性与关键约束。

use std::path::PathBuf;

use lumen_core::models::devices::{
    actions, Device, DeviceEvent, DeviceRole, DeviceScope, SyncBundle, SyncConflict,
};
use lumen_core::new_id;
use lumen_store::devices::{new_bundle_id, new_conflict_id, new_device_id, secret_hash};
use lumen_store::Store;
use serde_json::json;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-devices-{}", new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("devices.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn peer(id: &str, name: &str, scopes: Vec<DeviceScope>) -> Device {
    let now = "2026-11-28T00:00:00.000Z".to_string();
    Device {
        id: id.to_string(),
        name: name.to_string(),
        platform: "linux-x86_64".into(),
        role: DeviceRole::Peer,
        secret_hash: secret_hash("s3cret"),
        scopes,
        base_url: "http://127.0.0.1:7788".into(),
        last_seen_at: None,
        revoked_at: None,
        meta: json!({}),
        created_at: now.clone(),
        updated_at: now,
    }
}

fn conflict(session_id: &str, entity_id: &str) -> SyncConflict {
    SyncConflict {
        id: new_conflict_id(),
        session_id: session_id.to_string(),
        entity: "message".into(),
        entity_id: entity_id.to_string(),
        local: json!({"text": "本地版本"}),
        remote: json!({"text": "远端版本"}),
        resolution: "pending".into(),
        created_at: "2026-11-28T00:00:00.000Z".into(),
        resolved_at: None,
    }
}

#[tokio::test]
async fn self_device_is_created_once_and_keeps_role() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();

    let first = store
        .ensure_self_device("工作站", "linux-x86_64")
        .await
        .unwrap();
    assert_eq!(first.role, DeviceRole::SelfDevice);
    assert!(first.id.starts_with("dev_"));
    assert!(first.has_scope(DeviceScope::Admin));

    let second = store
        .ensure_self_device("另一个名字", "windows-x86_64")
        .await
        .unwrap();
    assert_eq!(second.id, first.id, "本机身份只应有一行");
    assert_eq!(second.name, "工作站", "重复 ensure 不应改名");

    let all = store.list_devices(false).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].role, DeviceRole::SelfDevice);
}

#[tokio::test]
async fn pairing_code_lifecycle_enforces_expiry_and_single_use() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();

    let code = store.create_pairing_code(600).await.unwrap();
    assert_eq!(code.code.len(), 6);
    assert!(code.code.chars().all(|c| ('2'..='9').contains(&c)));
    assert!(!code.is_consumed());

    // 错误尝试累加
    assert_eq!(store.bump_pairing_attempt(&code.code).await.unwrap(), 1);
    assert_eq!(store.bump_pairing_attempt(&code.code).await.unwrap(), 2);

    // 真实流程是「先登记设备，再把码标记为已用」（device_id 有外键）
    let claimed = store
        .insert_device(&peer(
            "dev_peer_1",
            "笔记本",
            vec![DeviceScope::Sync, DeviceScope::RemoteTools],
        ))
        .await
        .unwrap();
    store
        .consume_pairing_code(&code.code, &claimed.id)
        .await
        .unwrap();
    let used = store.pairing_code(&code.code).await.unwrap().unwrap();
    assert!(used.is_consumed());
    assert_eq!(used.device_id.as_deref(), Some("dev_peer_1"));

    let reused = store
        .consume_pairing_code(&code.code, "dev_peer_2")
        .await
        .unwrap_err();
    assert_eq!(reused.code(), "conflict");

    // 过期清理只删未使用的码
    let stale = store.create_pairing_code(60).await.unwrap();
    {
        let conn = rusqlite::Connection::open(dir.db()).unwrap();
        conn.execute(
            "UPDATE pairing_codes SET expires_at = '2020-01-01T00:00:00.000Z' WHERE code = ?1",
            [&stale.code],
        )
        .unwrap();
    }
    let removed = store.purge_pairing_codes().await.unwrap();
    assert_eq!(removed, 1);
    assert!(store.pairing_code(&stale.code).await.unwrap().is_none());
}

#[tokio::test]
async fn device_crud_scopes_and_revocation() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();

    let mut entry = peer(
        &new_device_id(),
        "笔记本",
        vec![DeviceScope::Sync, DeviceScope::RemoteTools],
    );
    entry.meta = json!({"remoteTools": ["fs_read", "shell"]});
    let saved = store.insert_device(&entry).await.unwrap();
    assert_eq!(saved.name, "笔记本");
    assert!(saved.remote_tools().contains(&"shell".to_string()));

    let duplicated = store.insert_device(&entry).await.unwrap_err();
    assert_eq!(duplicated.code(), "conflict");

    let renamed = store
        .update_device(
            &entry.id,
            Some("客厅笔记本"),
            Some(&[DeviceScope::Sync]),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "客厅笔记本");
    assert_eq!(renamed.scopes, vec![DeviceScope::Sync]);

    store.touch_device(&entry.id).await.unwrap();
    let touched = store.get_device(&entry.id).await.unwrap();
    assert!(touched.last_seen_at.is_some());

    let revoked = store.revoke_device(&entry.id).await.unwrap();
    assert!(revoked.revoked_at.is_some());
    assert!(revoked.scopes.is_empty());
    assert!(!revoked.is_active());

    // 撤销后默认列表不再出现，但 include_revoked 仍能看到
    let visible = store.list_devices(false).await.unwrap();
    assert!(visible.iter().all(|d| d.id != entry.id));
    let all = store.list_devices(true).await.unwrap();
    assert!(all.iter().any(|d| d.id == entry.id));

    // 本机行不允许被撤销
    let self_device = store
        .ensure_self_device("工作站", "linux-x86_64")
        .await
        .unwrap();
    let err = store.revoke_device(&self_device.id).await.unwrap_err();
    assert_eq!(err.code(), "not_found");

    store.delete_device(&entry.id).await.unwrap();
    let missing = store.get_device(&entry.id).await.unwrap_err();
    assert_eq!(missing.code(), "not_found");
}

#[tokio::test]
async fn device_events_are_filtered_and_ordered() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();

    store
        .log_device_event("dev_a", "in", actions::PAIR, "笔记本", "ok", "配对成功", 12)
        .await
        .unwrap();
    store
        .log_device_event("dev_a", "out", actions::SYNC_EXPORT, "s_1", "ok", "", 33)
        .await
        .unwrap();
    store
        .log_device_event(
            "dev_b",
            "in",
            actions::TOOL_CALL,
            "fs_read",
            "denied",
            "超出允许清单",
            3,
        )
        .await
        .unwrap();

    let only_a = store.list_device_events(Some("dev_a"), 10).await.unwrap();
    assert_eq!(only_a.len(), 2);
    assert!(only_a.iter().all(|e| e.device_id == "dev_a"));

    let all = store.list_device_events(None, 10).await.unwrap();
    assert_eq!(all.len(), 3);
    let denied: Vec<&DeviceEvent> = all.iter().filter(|e| e.status == "denied").collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].target, "fs_read");
}

#[tokio::test]
async fn sync_bundles_and_conflicts_roundtrip() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    let session = store
        .create_session(lumen_core::models::Session::new("同步测试"))
        .await
        .unwrap();

    let bundle = SyncBundle {
        id: new_bundle_id(),
        session_id: session.id.clone(),
        direction: "export".into(),
        peer_id: None,
        bytes: 2048,
        sha256: "ab".repeat(32),
        status: "ready".into(),
        message: None,
        created_at: "2026-11-28T00:00:00.000Z".into(),
    };
    store.insert_sync_bundle(&bundle).await.unwrap();
    store
        .update_sync_bundle(&bundle.id, "applied", Some("导入 12 条消息"))
        .await
        .unwrap();

    let bundles = store
        .list_sync_bundles(Some(&session.id), 10)
        .await
        .unwrap();
    assert_eq!(bundles.len(), 1);
    assert_eq!(bundles[0].status, "applied");
    assert_eq!(bundles[0].message.as_deref(), Some("导入 12 条消息"));

    let first = conflict(&session.id, "m_1");
    let second = conflict(&session.id, "m_2");
    store.insert_sync_conflict(&first).await.unwrap();
    store.insert_sync_conflict(&second).await.unwrap();
    assert_eq!(store.count_sync_conflicts(&session.id).await.unwrap(), 2);

    let resolved = store
        .resolve_sync_conflict(&first.id, "remote")
        .await
        .unwrap();
    assert_eq!(resolved.resolution, "remote");
    assert!(resolved.resolved_at.is_some());
    assert_eq!(store.count_sync_conflicts(&session.id).await.unwrap(), 1);

    let again = store
        .resolve_sync_conflict(&first.id, "local")
        .await
        .unwrap_err();
    assert_eq!(again.code(), "conflict");

    let bad = store
        .resolve_sync_conflict(&second.id, "maybe")
        .await
        .unwrap_err();
    assert_eq!(bad.code(), "bad_request");

    let pending = store
        .list_sync_conflicts(Some(&session.id), true)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].entity_id, "m_2");
}

#[test]
fn migration_reaches_v5_and_is_idempotent() {
    let dir = TempDir::new();
    {
        let store = Store::open(dir.db()).unwrap();
        drop(store);
    }
    let conn = rusqlite::Connection::open(dir.db()).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, lumen_store::schema::SCHEMA_VERSION);
    assert!(version >= 5);

    for table in [
        "devices",
        "pairing_codes",
        "sync_bundles",
        "sync_conflicts",
        "device_events",
    ] {
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "缺少表 {table}");
    }

    drop(conn);

    // 再开一次：迁移不该重复执行，也不该报错
    let _reopened = Store::open(dir.db()).unwrap();
    let conn = rusqlite::Connection::open(dir.db()).unwrap();
    let version_again: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version_again, lumen_store::schema::SCHEMA_VERSION);
}

#[tokio::test]
async fn resolve_sync_conflict_accepts_all_four_verdicts() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    let session = store
        .create_session(lumen_core::models::Session::new("冲突裁决"))
        .await
        .unwrap();
    for (index, verdict) in ["local", "remote", "merged", "dismissed"]
        .iter()
        .enumerate()
    {
        let item = conflict(&session.id, &format!("seq:{index}"));
        store.insert_sync_conflict(&item).await.unwrap();
        assert_eq!(store.count_sync_conflicts(&session.id).await.unwrap(), 1);
        let resolved = store
            .resolve_sync_conflict(&item.id, verdict)
            .await
            .unwrap();
        assert_eq!(resolved.resolution, *verdict);
        assert!(resolved.resolved_at.is_some());
        assert_eq!(store.count_sync_conflicts(&session.id).await.unwrap(), 0);
    }
    // 非法值仍然拒绝
    let item = conflict(&session.id, "seq:99");
    store.insert_sync_conflict(&item).await.unwrap();
    let err = store
        .resolve_sync_conflict(&item.id, "bogus")
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_request");
}

fn conflict_created_at(session_id: &str, entity_id: &str, created_at: &str) -> SyncConflict {
    let mut item = conflict(session_id, entity_id);
    item.created_at = created_at.to_string();
    item
}

/// 相对现在的 RFC3339 毫秒时间戳（UTC），用于构造「旧」与「新」的冲突行。
fn iso_ago(duration: chrono::Duration) -> String {
    (chrono::Utc::now() - duration).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test]
async fn prune_sync_conflicts_removes_only_old_resolved_rows() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    let session = store
        .create_session(lumen_core::models::Session::new("冲突清理"))
        .await
        .unwrap();

    let old_resolved =
        conflict_created_at(&session.id, "old", &iso_ago(chrono::Duration::days(10)));
    let fresh_resolved =
        conflict_created_at(&session.id, "fresh", &iso_ago(chrono::Duration::hours(2)));
    let old_pending =
        conflict_created_at(&session.id, "pending", &iso_ago(chrono::Duration::days(30)));
    for item in [&old_resolved, &fresh_resolved, &old_pending] {
        store.insert_sync_conflict(item).await.unwrap();
    }
    store
        .resolve_sync_conflict(&old_resolved.id, "dismissed")
        .await
        .unwrap();
    store
        .resolve_sync_conflict(&fresh_resolved.id, "local")
        .await
        .unwrap();
    assert_eq!(store.sync_conflict_stats().await.unwrap(), (1, 2));

    // 3 天前的阈值：只应删掉 10 天前那条已裁决。
    let removed = store.prune_sync_conflicts(3, true).await.unwrap();
    assert_eq!(removed, 1);
    assert_eq!(store.sync_conflict_stats().await.unwrap(), (1, 1));

    let rows = store.list_sync_conflicts(None, false).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.id == old_pending.id));
    assert!(rows.iter().any(|row| row.id == fresh_resolved.id));
    assert!(!rows.iter().any(|row| row.id == old_resolved.id));

    // keep_pending=false 也不会放开 pending：契约是「pending 永远保留」。
    assert_eq!(store.prune_sync_conflicts(3, false).await.unwrap(), 0);
    assert_eq!(store.sync_conflict_stats().await.unwrap(), (1, 1));
}

#[tokio::test]
async fn prune_sync_conflicts_zero_days_only_clears_older_than_one_hour() {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    let session = store
        .create_session(lumen_core::models::Session::new("冲突清理 0 天"))
        .await
        .unwrap();

    let ancient = conflict_created_at(&session.id, "ancient", &iso_ago(chrono::Duration::days(2)));
    let recent = conflict_created_at(
        &session.id,
        "recent",
        &iso_ago(chrono::Duration::minutes(30)),
    );
    let pending = conflict_created_at(&session.id, "pending", &iso_ago(chrono::Duration::days(2)));
    for item in [&ancient, &recent, &pending] {
        store.insert_sync_conflict(item).await.unwrap();
    }
    store
        .resolve_sync_conflict(&ancient.id, "remote")
        .await
        .unwrap();
    store
        .resolve_sync_conflict(&recent.id, "merged")
        .await
        .unwrap();
    assert_eq!(store.sync_conflict_stats().await.unwrap(), (1, 2));

    // `0` 不是「清空」：只清 1 小时前的已裁决，半小时前的裁决和 pending 都留着。
    let removed = store.prune_sync_conflicts(0, true).await.unwrap();
    assert_eq!(removed, 1);
    assert_eq!(store.sync_conflict_stats().await.unwrap(), (1, 1));
    let rows = store.list_sync_conflicts(None, false).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.id == recent.id));
    assert!(rows.iter().any(|row| row.id == pending.id));
    assert_eq!(store.prune_sync_conflicts(0, true).await.unwrap(), 0);
}
