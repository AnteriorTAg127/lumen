//! 统一审批日志（`approval_events`，迁移 v9）的存储层测试。
//!
//! 覆盖：写入与倒序读回、按 kind 过滤、按 session 过滤、保留策略的裁剪语义。
//! 裁剪用 3 条记录验证「留最近 N 条」，不真写 5000 行。

use std::path::PathBuf;

use lumen_core::new_id;
use lumen_store::{AuditFilter, NewAuditEvent, Store};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-audit-{}", new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("audit.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn store() -> (TempDir, Store) {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    (dir, store)
}

async fn all(store: &Store) -> Vec<lumen_core::models::ApprovalEvent> {
    store.list_audit(AuditFilter::new(100)).await.unwrap()
}

#[tokio::test]
async fn record_and_list_round_trip() {
    let (_dir, store) = store().await;
    let saved = store
        .record_audit(
            NewAuditEvent::new("tool", "shell", "deny")
                .session("sess-1")
                .note("拒绝（含审批超时或主动停止）")
                .meta(r#"{"tool":"shell","callId":"call-1"}"#),
        )
        .await
        .unwrap();
    assert!(saved.id > 0);
    assert_eq!(saved.kind, "tool");
    assert_eq!(saved.actor, "user", "actor 默认是 user");
    assert!(
        saved.at.contains('T') && saved.at.ends_with('Z'),
        "at 是 ISO-8601 UTC"
    );

    let rows = all(&store).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, saved.id);
    assert_eq!(rows[0].subject, "shell");
    assert_eq!(rows[0].action, "deny");
    assert_eq!(rows[0].session_id.as_deref(), Some("sess-1"));
    assert!(rows[0].meta.as_deref().unwrap().contains("call-1"));
}

#[tokio::test]
async fn list_is_newest_first() {
    let (_dir, store) = store().await;
    for subject in ["fs_write", "shell", "http"] {
        store
            .record_audit(NewAuditEvent::new("tool", subject, "allow"))
            .await
            .unwrap();
    }
    let rows = all(&store).await;
    let subjects: Vec<&str> = rows.iter().map(|row| row.subject.as_str()).collect();
    assert_eq!(subjects, ["http", "shell", "fs_write"], "按 id 倒序");
}

#[tokio::test]
async fn filters_by_kind_and_subject() {
    let (_dir, store) = store().await;
    store
        .record_audit(NewAuditEvent::new("tool", "shell", "always"))
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("plugin", "demo:http", "grant").note("页面授权"))
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("plugin", "demo:http", "auto").actor("system"))
        .await
        .unwrap();

    let mut filter = AuditFilter::new(100);
    filter.kind = Some("plugin".into());
    let plugins = store.list_audit(filter).await.unwrap();
    assert_eq!(plugins.len(), 2);
    assert!(plugins.iter().all(|row| row.kind == "plugin"));
    assert_eq!(plugins[0].action, "auto");
    assert_eq!(plugins[0].actor, "system", "auto 授予记 system");

    let mut filter = AuditFilter::new(100);
    filter.kind = Some("tool".into());
    assert_eq!(store.list_audit(filter).await.unwrap().len(), 1);

    let mut filter = AuditFilter::new(100);
    filter.subject = Some("demo:http".into());
    assert_eq!(store.list_audit(filter).await.unwrap().len(), 2);

    let mut filter = AuditFilter::new(100);
    filter.subject = Some("nope".into());
    assert!(store.list_audit(filter).await.unwrap().is_empty());
}

#[tokio::test]
async fn filters_by_session() {
    let (_dir, store) = store().await;
    store
        .record_audit(NewAuditEvent::new("tool", "shell", "allow").session("sess-a"))
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("tool", "fs_write", "deny").session("sess-a"))
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("tool", "shell", "deny").session("sess-b"))
        .await
        .unwrap();

    let mut filter = AuditFilter::new(100);
    filter.session_id = Some("sess-a".into());
    let rows = store.list_audit(filter).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|row| row.session_id.as_deref() == Some("sess-a")));

    let mut filter = AuditFilter::new(100);
    filter.session_id = Some("sess-missing".into());
    assert!(store.list_audit(filter).await.unwrap().is_empty());
}

#[tokio::test]
async fn limit_is_clamped_to_at_least_one() {
    let (_dir, store) = store().await;
    for subject in ["a", "b"] {
        store
            .record_audit(NewAuditEvent::new("tool", subject, "allow"))
            .await
            .unwrap();
    }
    assert_eq!(
        store.list_audit(AuditFilter::new(0)).await.unwrap().len(),
        1
    );
    assert_eq!(
        store.list_audit(AuditFilter::new(10)).await.unwrap().len(),
        2
    );
}

#[tokio::test]
async fn trim_keeps_most_recent() {
    let (_dir, store) = store().await;
    let mut ids = Vec::new();
    for subject in ["first", "second", "third"] {
        let saved = store
            .record_audit(NewAuditEvent::new("tool", subject, "allow"))
            .await
            .unwrap();
        ids.push(saved.id);
    }
    assert_eq!(store.trim_audit(2).await.unwrap(), 1);
    let rows = all(&store).await;
    let kept: Vec<i64> = rows.iter().map(|row| row.id).collect();
    assert_eq!(kept, [ids[2], ids[1]], "留最新的两条，最早的一条被删");

    assert_eq!(store.trim_audit(0).await.unwrap(), 0, "retain <= 0 不删");
    assert_eq!(all(&store).await.len(), 2);
}
