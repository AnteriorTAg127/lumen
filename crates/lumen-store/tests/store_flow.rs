//! 存储层端到端测试：会话 / 消息 / 上下文块 / 记忆 / 用量 / 待办 / 分支。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_core::models::{
    ContentPart, ContextBlock, MemoryEntry, Message, ProviderKind, Role, Session, TodoStatus, Usage,
};
use lumen_store::Store;

/// 同一进程里的并行用例也会走到这里。Windows 的系统时钟粒度是 15 ms 级，
/// 两次 `SystemTime::now()` 很容易拿到同一串纳秒值——目录一样、两个 Store 打同一份
/// 数据库，第二个在 `PRAGMA journal_mode = WAL` 上直接吃 SQLITE_LOCKED
/// （"database is locked"，忙等超时对它无效）。所以再串一个进程内自增号。
static NEXT_DB: AtomicU64 = AtomicU64::new(0);

fn temp_db() -> (PathBuf, Store) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let serial = NEXT_DB.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lumen-store-test-{}-{}-{}",
        std::process::id(),
        nanos,
        serial
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("lumen.db");
    let store = Store::open(&db).expect("open store");
    (dir, store)
}

fn text_msg(session: &str, seq: i64, role: Role, text: &str) -> Message {
    let mut m = Message::new(session, seq, role);
    m.parts.push(ContentPart::Text {
        text: text.to_string(),
    });
    m.token_estimate = m.estimate_tokens();
    m
}

#[tokio::test]
async fn defaults_are_seeded() {
    let (_dir, store) = temp_db();
    let providers = store.list_providers().await.unwrap();
    assert_eq!(providers.len(), 1, "应自带一个 Mock 提供商");
    assert_eq!(providers[0].kind, ProviderKind::Mock);
    assert!(!providers[0].models.is_empty());

    let personas = store.list_personas().await.unwrap();
    assert!(!personas.is_empty());
    assert!(personas.iter().any(|p| p.is_default));

    let settings = store.app_settings().await.unwrap();
    assert!(settings.default_provider_id.is_some());
    assert!(settings.auto_compact_threshold > 0.0);
}

#[tokio::test]
async fn session_message_and_context_flow() {
    let (_dir, store) = temp_db();
    let session = store
        .create_session(Session::new("测试会话"))
        .await
        .unwrap();
    assert!(session.id.len() > 3);

    for i in 1..=6 {
        let role = if i % 2 == 0 {
            Role::Assistant
        } else {
            Role::User
        };
        let msg = text_msg(&session.id, i, role, &format!("第 {i} 条消息：你好，Lumen"));
        store.insert_message(msg).await.unwrap();
    }
    let visible = store.visible_messages(&session.id).await.unwrap();
    assert_eq!(visible.len(), 6);
    let total = store.visible_token_total(&session.id).await.unwrap();
    assert!(total > 0, "token 估算应大于 0");

    let ordinal = store.next_block_ordinal(&session.id).await.unwrap();
    assert_eq!(ordinal, 1);
    let now = lumen_core::time::now_iso();
    let block = ContextBlock {
        id: lumen_core::new_id(),
        session_id: session.id.clone(),
        ordinal,
        level: 1,
        title: "早期对话".into(),
        summary: "用户在打招呼，确立了测试目标。".into(),
        start_seq: 1,
        end_seq: 3,
        token_estimate: 30,
        source_count: 3,
        parent_block_id: None,
        active: true,
        origin: "manual".into(),
        created_at: now.clone(),
        updated_at: now,
    };
    let stored_block = store.insert_block(block).await.unwrap();
    store
        .mark_messages_folded(&session.id, 1, 3, &stored_block.id)
        .await
        .unwrap();

    assert_eq!(store.visible_messages(&session.id).await.unwrap().len(), 3);
    assert_eq!(store.all_messages(&session.id).await.unwrap().len(), 6);

    let found = store.find_block_by_ref(&session.id, "b1").await.unwrap();
    assert!(found.is_some(), "b1 应可按引用找到");
    let block = found.unwrap();
    assert_eq!(block.source_count, 3);

    let hits = store
        .search_context(&session.id, "打招呼", 10)
        .await
        .unwrap();
    assert!(!hits.is_empty(), "应能在摘要中搜到内容");

    store.remove_block_and_unfold(&block.id).await.unwrap();
    assert_eq!(store.visible_messages(&session.id).await.unwrap().len(), 6);
    assert!(store
        .list_blocks(&session.id, true)
        .await
        .unwrap()
        .is_empty());

    let msg_hits = store.search_messages("Lumen", 10).await.unwrap();
    assert!(!msg_hits.is_empty());
}

#[tokio::test]
async fn memory_roundtrip_and_dedupe() {
    let (_dir, store) = temp_db();
    let now = lumen_core::time::now_iso();
    let entry = MemoryEntry {
        id: lumen_core::new_id(),
        scope: "global".into(),
        scope_ref: None,
        kind: "preference".into(),
        content: "用户偏好简洁的中文回答".into(),
        tags: vec!["偏好".into()],
        importance: 0.8,
        source_session_id: None,
        source_message_id: None,
        hit_count: 0,
        last_hit_at: None,
        created_at: now.clone(),
        updated_at: now.clone(),
        expires_at: None,
    };
    let saved = store.insert_memory(entry).await.unwrap();
    assert_eq!(store.count_memory().await.unwrap(), 1);

    let hits = store.search_memory("简洁", None, true, 5).await.unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].score > 0.0);

    let mut dup = saved.clone();
    dup.id = lumen_core::new_id();
    dup.content = "用户偏好简洁的中文回答。".into();
    store.upsert_memory_by_content(dup).await.unwrap();
    assert_eq!(store.count_memory().await.unwrap(), 1);

    store.delete_memory(&saved.id).await.unwrap();
    assert_eq!(store.count_memory().await.unwrap(), 0);
}

#[tokio::test]
async fn usage_and_todos_and_fork() {
    let (_dir, store) = temp_db();
    let session = store
        .create_session(Session::new("用量会话"))
        .await
        .unwrap();
    let msg = text_msg(&session.id, 1, Role::User, "你好");
    let msg = store.insert_message(msg).await.unwrap();

    let usage = Usage {
        prompt_tokens: 1000,
        cached_tokens: 600,
        completion_tokens: 200,
        total_tokens: 1200,
        ttft_ms: Some(120),
        duration_ms: Some(2000),
        tokens_per_sec: Some(100.0),
        cost_usd: 0.0012,
        ..Default::default()
    };
    let event = store
        .new_usage_event(
            &session.id,
            Some(msg.id.clone()),
            "prov_mock",
            "lumen-mock",
            &usage,
        )
        .await;
    store.insert_usage_event(event).await.unwrap();

    let stats = store
        .session_stats(&session.id, 1200, 32768, 7)
        .await
        .unwrap();
    assert_eq!(stats.requests, 1);
    assert_eq!(stats.prompt_tokens, 1000);
    assert!((stats.cache_hit_rate - 0.6).abs() < 1e-6);
    assert_eq!(stats.timeline.len(), 7, "时间线应补齐 7 天");

    let overview = store.usage_overview(7).await.unwrap();
    assert_eq!(overview.requests, 1);
    assert_eq!(overview.by_model.len(), 1);

    store
        .replace_todos(
            &session.id,
            &[
                ("写测试".to_string(), TodoStatus::Completed),
                ("接前端".to_string(), TodoStatus::InProgress),
            ],
        )
        .await
        .unwrap();
    let todos = store.list_todos(&session.id).await.unwrap();
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[1].status, TodoStatus::InProgress);
    assert_eq!(todos[1].position, 1);

    let forked = store.fork_session(&session.id, Some(1)).await.unwrap();
    assert_ne!(forked.id, session.id);
    assert_eq!(store.all_messages(&forked.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn similar_memories_merge_into_one_entry() {
    let store = lumen_store::Store::open(":memory:").expect("store");
    let first = lumen_core::models::MemoryEntry {
        id: lumen_core::new_id(),
        scope: "session".into(),
        scope_ref: Some("s_merge".into()),
        kind: "task".into(),
        content: "电玩小子 今天下午会折腾服务器，部署 MiniMax H3 模型。".into(),
        tags: vec!["部署".into()],
        importance: 0.6,
        source_session_id: Some("s_merge".into()),
        source_message_id: None,
        hit_count: 0,
        last_hit_at: None,
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
        expires_at: None,
    };
    let stored = store.upsert_memory_by_content(first).await.expect("first");

    // 换一种说法、换了 scope，也应合并成同一条。
    let second = lumen_core::models::MemoryEntry {
        id: lumen_core::new_id(),
        scope: "global".into(),
        scope_ref: None,
        kind: "task".into(),
        content: "电玩小子计划今天下午折腾服务器，部署 Mini Max H3 模型。".into(),
        tags: vec!["服务器".into()],
        importance: 0.8,
        source_session_id: Some("s_merge".into()),
        source_message_id: None,
        hit_count: 0,
        last_hit_at: None,
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
        expires_at: None,
    };
    let merged = store.upsert_memory_by_content(second).await.expect("merge");

    assert_eq!(merged.id, stored.id);
    assert_eq!(merged.scope, "global");
    assert_eq!(merged.scope_ref, None);
    assert!((merged.importance - 0.8).abs() < f64::EPSILON);
    assert!(merged.tags.contains(&"部署".to_string()));
    assert!(merged.tags.contains(&"服务器".to_string()));

    // 不相干的内容不能被误合并。
    let unrelated = lumen_core::models::MemoryEntry {
        id: lumen_core::new_id(),
        scope: "global".into(),
        scope_ref: None,
        kind: "preference".into(),
        content: "用户偏好深色主题和等宽字体。".into(),
        tags: vec!["界面".into()],
        importance: 0.7,
        source_session_id: Some("s_merge".into()),
        source_message_id: None,
        hit_count: 0,
        last_hit_at: None,
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
        expires_at: None,
    };
    store
        .upsert_memory_by_content(unrelated)
        .await
        .expect("unrelated");

    let all = store
        .list_memory(lumen_store::MemoryFilter::default())
        .await
        .expect("list");
    assert_eq!(all.len(), 2);
}
