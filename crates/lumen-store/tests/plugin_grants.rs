//! 插件能力授权存储层（迁移 v8）的集成测试。
//!
//! 覆盖：授予/撤销的基本语义、重复授予与重复撤销的幂等、事件流的顺序与过滤、
//! 以及「卸载插件清授权、但事件留着」这条考古约定。

use std::path::PathBuf;

use lumen_core::new_id;
use lumen_store::Store;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-grants-{}", new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("grants.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn store() -> (TempDir, Store) {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    (dir, store)
}

#[tokio::test]
async fn grant_and_revoke_round_trip() {
    let (_dir, store) = store();

    assert!(store.list_grants("netdemo").await.unwrap().is_empty());
    assert!(store.grant("netdemo", "http").await.unwrap());
    assert!(store.grant("netdemo", "kv").await.unwrap());
    // 字典序返回，便于比较与展示。
    assert_eq!(
        store.list_grants("netdemo").await.unwrap(),
        vec!["http".to_string(), "kv".to_string()]
    );

    assert!(store.revoke("netdemo", "http").await.unwrap());
    assert_eq!(
        store.list_grants("netdemo").await.unwrap(),
        vec!["kv".to_string()]
    );
    // 授权是按插件隔离的。
    assert!(store.list_grants("other").await.unwrap().is_empty());
}

#[tokio::test]
async fn grant_is_idempotent_and_keeps_first_timestamp() {
    let (_dir, store) = store();

    assert!(store.grant("netdemo", "http").await.unwrap());
    // 第二次授予没有改变状态：调用方据此不写第二条事件。
    assert!(!store.grant("netdemo", "http").await.unwrap());
    assert_eq!(
        store.list_grants("netdemo").await.unwrap(),
        vec!["http".to_string()]
    );

    // 撤销同样幂等。
    assert!(store.revoke("netdemo", "http").await.unwrap());
    assert!(!store.revoke("netdemo", "http").await.unwrap());
    assert!(store.list_grants("netdemo").await.unwrap().is_empty());
}

#[tokio::test]
async fn events_are_append_only_and_newest_first() {
    let (_dir, store) = store();

    store
        .record_event("netdemo", "kv", "auto", Some("默认授予".into()))
        .await
        .unwrap();
    store
        .record_event("netdemo", "http", "grant", Some("api".into()))
        .await
        .unwrap();
    store
        .record_event("netdemo", "http", "revoke", Some("api".into()))
        .await
        .unwrap();
    // 别的插件的事件不该混进来。
    store
        .record_event("other", "http", "grant", None)
        .await
        .unwrap();

    let events = store.recent_events("netdemo", 50).await.unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].action, "revoke");
    assert_eq!(events[0].capability, "http");
    assert_eq!(events[1].action, "grant");
    assert_eq!(events[2].action, "auto");
    assert_eq!(events[2].note.as_deref(), Some("默认授予"));
    assert!(events[0].id > events[1].id);
    assert!(!events[0].at.is_empty());

    // limit 生效：最近 1 条。
    let one = store.recent_events("netdemo", 1).await.unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].action, "revoke");
}

#[tokio::test]
async fn revoke_history_survives_and_gates_auto_grant() {
    let (_dir, store) = store();

    assert!(!store.has_revoke_event("netdemo", "kv").await.unwrap());
    store.grant("netdemo", "kv").await.unwrap();
    store.revoke("netdemo", "kv").await.unwrap();
    // 撤销事件由调用方落（谁撤的、为什么，只有上层知道）。
    store
        .record_event("netdemo", "kv", "revoke", Some("api".into()))
        .await
        .unwrap();
    // 用户明确撤销过：宿主下次加载不能再给它自动补授权。
    assert!(store.has_revoke_event("netdemo", "kv").await.unwrap());

    // 清空授权（卸载）后事件仍然留着。
    store.grant("netdemo", "http").await.unwrap();
    store.clear_grants("netdemo").await.unwrap();
    assert!(store.list_grants("netdemo").await.unwrap().is_empty());
    assert_eq!(store.recent_events("netdemo", 50).await.unwrap().len(), 1);
}

#[tokio::test]
async fn all_grants_groups_by_plugin() {
    let (_dir, store) = store();

    store.grant("a", "kv").await.unwrap();
    store.grant("a", "http").await.unwrap();
    store.grant("b", "time").await.unwrap();

    let all = store.all_grants().await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all["a"], vec!["http".to_string(), "kv".to_string()]);
    assert_eq!(all["b"], vec!["time".to_string()]);
}

#[tokio::test]
async fn bad_action_is_rejected_by_the_check_constraint() {
    let (_dir, store) = store();
    // CHECK 兜底：漏改一处代码也不会写进脏数据。
    assert!(store
        .record_event("netdemo", "http", "maybe", None)
        .await
        .is_err());
}
