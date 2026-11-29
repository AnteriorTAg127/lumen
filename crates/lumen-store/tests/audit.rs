//! 统一审批日志（`approval_events`，迁移 v9）的存储层测试。
//!
//! 覆盖：写入与倒序读回、按 kind 过滤、按 session 过滤、保留策略的裁剪语义、
//! 聚合视图（按对象 / 按天补 0 / action 过滤同时作用于按天）。裁剪用 3 条记录
//! 验证「留最近 N 条」，不真写 5000 行。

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

#[tokio::test]
async fn rollup_groups_by_subject_and_sorts_by_volume() {
    let (_dir, store) = store().await;
    for event in [
        NewAuditEvent::new("tool", "shell", "allow"),
        NewAuditEvent::new("tool", "shell", "deny"),
        NewAuditEvent::new("tool", "shell", "always"),
        NewAuditEvent::new("plugin", "demo:http", "grant"),
        NewAuditEvent::new("plugin", "demo:http", "auto").actor("system"),
        NewAuditEvent::new("tool", "alpha", "allow"),
        NewAuditEvent::new("tool", "zeta", "deny"),
    ] {
        store.record_audit(event).await.unwrap();
    }

    let rollup = store.audit_rollup(AuditFilter::new(100)).await.unwrap();
    let subjects: Vec<&str> = rollup
        .by_subject
        .iter()
        .map(|bucket| bucket.subject.as_str())
        .collect();
    assert_eq!(
        subjects,
        ["shell", "demo:http", "alpha", "zeta"],
        "先按总动作数倒序，同数按 subject 升序"
    );

    let shell = &rollup.by_subject[0];
    assert_eq!(shell.kind, "tool");
    assert_eq!(
        (shell.allow, shell.deny, shell.always),
        (1, 1, 1),
        "六类动作各自计数"
    );
    assert_eq!(
        (shell.grant, shell.revoke, shell.auto),
        (0, 0, 0),
        "没有的动作是 0"
    );
    let expected_last = all(&store)
        .await
        .into_iter()
        .filter(|row| row.subject == "shell")
        .map(|row| row.at)
        .max()
        .unwrap();
    assert_eq!(shell.last_at, expected_last, "last_at 是对象的最后一条时间");

    let http = &rollup.by_subject[1];
    assert_eq!(http.kind, "plugin");
    assert_eq!((http.grant, http.auto), (1, 1));
    assert_eq!(rollup.totals.total, 7);
    assert_eq!(
        (
            rollup.totals.allow,
            rollup.totals.deny,
            rollup.totals.always,
            rollup.totals.grant,
            rollup.totals.revoke,
            rollup.totals.auto
        ),
        (2, 2, 1, 1, 0, 1)
    );
    assert!(rollup.totals.first_at.is_some() && rollup.totals.last_at.is_some());
}

#[tokio::test]
async fn rollup_fills_days_without_events() {
    let (_dir, store) = store().await;
    for subject in ["shell", "fs_write", "http"] {
        store
            .record_audit(NewAuditEvent::new("tool", subject, "allow"))
            .await
            .unwrap();
    }

    let mut filter = AuditFilter::new(100);
    filter.days = 7;
    let rollup = store.audit_rollup(filter).await.unwrap();
    assert_eq!(rollup.by_day.len(), 7, "窗口内每天一根柱，缺的补 0");
    assert_eq!(rollup.by_day.iter().map(|day| day.count).sum::<i64>(), 3);
    assert_eq!(
        rollup.by_day.iter().filter(|day| day.count == 0).count(),
        6,
        "今天之外没有事件，六天都是 0"
    );
    assert!(
        rollup.by_day.iter().all(|day| day.day.len() == 10),
        "day 是 YYYY-MM-DD"
    );
}

#[tokio::test]
async fn rollup_action_filter_also_filters_by_day() {
    let (_dir, store) = store().await;
    store
        .record_audit(NewAuditEvent::new("tool", "shell", "allow"))
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("tool", "fs_write", "allow"))
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("tool", "shell", "deny"))
        .await
        .unwrap();

    let mut filter = AuditFilter::new(100);
    filter.action = Some("deny".into());
    filter.days = 7;
    let rollup = store.audit_rollup(filter).await.unwrap();
    assert_eq!(rollup.totals.total, 1);
    assert_eq!(rollup.totals.deny, 1);
    assert_eq!(rollup.by_subject.len(), 1, "过滤后只剩 shell");
    assert_eq!(rollup.by_subject[0].subject, "shell");
    assert_eq!(rollup.by_subject[0].deny, 1);
    assert_eq!(
        rollup.by_day.iter().map(|day| day.count).sum::<i64>(),
        1,
        "by_day 也按 action 过滤后的集合算"
    );
    assert_eq!(rollup.by_day.last().unwrap().deny, 1);
}

/// 会话标题是 join 出来的派生字段：有会话时带标题，会话删了历史仍在、
/// 标题回落到 `None`（所以 `approval_events` 不能加外键）。
#[tokio::test]
async fn join_brings_session_title_and_keeps_history_after_delete() {
    let (_dir, store) = store().await;
    let session = store
        .create_session(lumen_core::models::Session::new("审批日志联调"))
        .await
        .unwrap();
    let saved = store
        .record_audit(NewAuditEvent::new("tool", "shell", "deny").session(&session.id))
        .await
        .unwrap();

    let rows = all(&store).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id.as_deref(), Some(session.id.as_str()));
    assert_eq!(rows[0].session_title.as_deref(), Some("审批日志联调"));

    let one = store.audit_event(saved.id).await.unwrap().unwrap();
    assert_eq!(one.session_title.as_deref(), Some("审批日志联调"));

    store.delete_session(&session.id).await.unwrap();
    let rows = all(&store).await;
    assert_eq!(rows.len(), 1, "会话删除后审批历史仍在（没有外键级联）");
    assert_eq!(rows[0].session_id.as_deref(), Some(session.id.as_str()));
    assert_eq!(rows[0].session_title, None, "join 不到会话时标题为空");
    assert_eq!(
        store
            .audit_event(saved.id)
            .await
            .unwrap()
            .unwrap()
            .session_title,
        None
    );
}

/// `metaView` 只认识已知键；类型不对或未知的键进 `raw_keys`，坏 JSON 只置
/// `raw_invalid`，原始字符串一个字节都不改。
#[test]
fn meta_view_parses_known_keys_and_keeps_the_rest() {
    use lumen_store::audit::AuditMetaView;

    let tool = AuditMetaView::from_meta(Some(
        r#"{"tool":"shell","callId":"call-1","approvalId":"apr-1","mode":42,"arguments":{"cmd":"echo hi"},"extra":true}"#,
    ));
    assert_eq!(tool.tool.as_deref(), Some("shell"));
    assert_eq!(tool.call_id.as_deref(), Some("call-1"));
    assert_eq!(tool.approval_id.as_deref(), Some("apr-1"));
    assert_eq!(tool.mode, None, "类型不对的 mode 不当字符串硬读");
    assert_eq!(
        tool.arguments_preview.as_deref(),
        Some(r#"{"cmd":"echo hi"}"#)
    );
    assert_eq!(tool.raw_keys, ["extra", "mode"], "未知键与坏类型都保留");
    assert!(!tool.raw_invalid);

    let truncated = AuditMetaView::from_meta(Some(
        r#"{"tool":"shell","argumentsBytes":2048,"argumentsTruncated":true}"#,
    ));
    assert_eq!(
        truncated.arguments_preview.as_deref(),
        Some("{…} 2048 字节（已截断）")
    );

    let plugin = AuditMetaView::from_meta(Some(
        r#"{"pluginId":"demo","capability":"http","source":"cli"}"#,
    ));
    assert_eq!(plugin.capability.as_deref(), Some("http"));
    assert_eq!(plugin.plugin_id.as_deref(), Some("demo"));
    assert_eq!(plugin.granted_at_note.as_deref(), Some("CLI 授权"));
    assert_eq!(
        plugin.summary("plugin").as_deref(),
        Some("能力 http · demo")
    );

    let broken = AuditMetaView::from_meta(Some("not-json"));
    assert!(broken.raw_invalid, "解析失败不丢 meta，只是无法结构化");
    assert!(broken.tool.is_none() && broken.raw_keys.is_empty());
    assert_eq!(
        AuditMetaView::from_meta(Some("  ")),
        AuditMetaView::default(),
        "空 meta 不报错"
    );
}

/// 游标按 id 降序翻页：上一页最后一条的 id 是下一页的 `id < cursor`，
/// 各页并起来正好是全集，既不重复也不漏。
#[tokio::test]
async fn cursor_pages_are_disjoint_and_complete() {
    let (_dir, store) = store().await;
    let mut expected = Vec::new();
    for index in 0..7 {
        let saved = store
            .record_audit(NewAuditEvent::new("tool", format!("tool-{index}"), "allow"))
            .await
            .unwrap();
        expected.push(saved.id);
    }
    expected.reverse();

    let mut filter = AuditFilter::new(3);
    let mut cursor = None;
    let mut seen = Vec::new();
    let mut pages = Vec::new();
    loop {
        filter.cursor = cursor;
        let page = store.list_audit_page(filter.clone()).await.unwrap();
        assert_eq!(page.total, 7, "total 不随游标缩小");
        pages.push(page.items.len());
        seen.extend(page.items.iter().map(|event| event.id));
        match page.next_cursor {
            Some(next) => {
                assert!(Some(next) < cursor.or(Some(i64::MAX)), "游标严格下降");
                cursor = Some(next);
            }
            None => break,
        }
    }

    assert_eq!(pages, [3, 3, 1]);
    assert_eq!(seen, expected, "并起来正好是全部 7 条，顺序不变");
    let unique: std::collections::BTreeSet<_> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "没有重复行");
    assert_eq!(seen.len(), 7, "没有漏行");
}

/// `--total` 只读 `AuditPage.total`，而 CLI 为了少取数据把 `limit` 设成 1。
/// 所以「limit 与 cursor 都不影响 total、但过滤条件影响」是存储层的硬约定：
/// 一旦 total 跟着游标缩水，`lumen audit --total` 会给出比列表少得多的数。
#[tokio::test]
async fn total_ignores_limit_and_cursor_but_honours_filters() {
    let (_dir, store) = store().await;
    for index in 0..5 {
        let kind = if index < 3 { "plugin" } else { "tool" };
        store
            .record_audit(NewAuditEvent::new(
                kind,
                format!("subject-{index}"),
                "grant",
            ))
            .await
            .unwrap();
    }

    let mut filter = AuditFilter::new(1);
    let page = store.list_audit_page(filter.clone()).await.unwrap();
    assert_eq!(page.items.len(), 1, "limit=1 只回一条");
    assert_eq!(page.total, 5, "但 total 是全量");

    filter.limit = 100;
    assert_eq!(
        store.list_audit_page(filter.clone()).await.unwrap().total,
        5,
        "limit 不影响 total"
    );

    filter.limit = 2;
    let first = store.list_audit_page(filter.clone()).await.unwrap();
    assert!(first.next_cursor.is_some(), "还有第二页");
    filter.cursor = first.next_cursor;
    let second = store.list_audit_page(filter.clone()).await.unwrap();
    assert_eq!(second.items.len(), 2);
    assert_eq!(second.total, 5, "翻到第二页 total 仍是全量");
    assert!(
        second
            .items
            .iter()
            .all(|event| filter.cursor.is_some_and(|cursor| event.id < cursor)),
        "第二页只含 id < cursor 的行"
    );

    filter.cursor = None;
    filter.kind = Some("plugin".to_string());
    assert_eq!(
        store.list_audit_page(filter).await.unwrap().total,
        3,
        "--total --kind plugin 数的是过滤后的 3 条"
    );
}
