//! Integration tests for milestone E, using independent real SQLite connections.

use std::path::PathBuf;

use chrono::{Duration, Utc};
use lumen_core::{models::Session, new_id};
use lumen_store::*;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};

#[path = "../src/migrate_v2.rs"]
mod migrate_v2;
#[path = "../src/migrate_v3.rs"]
mod migrate_v3;
#[path = "../src/migrate_v4.rs"]
mod migrate_v4;

const TABLES: [&str; 8] = [
    "routing_rules",
    "budgets",
    "provider_health",
    "prompt_templates",
    "prompt_bindings",
    "traces",
    "trace_spans",
    "llm_attempts",
];
const DAY: &str = "2026-11-28";
const MONTH: &str = "2026-11";
const OLD: &str = "2026-01-01T00:00:00.000Z";

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-cost-{}", new_id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn db(&self) -> PathBuf {
        self.0.join("test.sqlite")
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn setup() -> (TempDir, Store, Session) {
    let dir = TempDir::new();
    let store = Store::open(dir.db()).unwrap();
    let session = store
        .create_session(Session::new("成本测试"))
        .await
        .unwrap();
    (dir, store, session)
}

fn sql_version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

#[test]
fn migration_from_v1_v2_v3_is_idempotent() {
    let v1 = include_str!("../src/schema.rs")
        .split_once("const SCHEMA_V1: &str = r#\"")
        .unwrap()
        .1
        .split_once("\"#;")
        .unwrap()
        .0;
    for version in 1..=3 {
        let dir = TempDir::new();
        let conn = Connection::open(dir.db()).unwrap();
        conn.execute_batch(v1).unwrap();
        conn.execute("INSERT INTO sessions(id,title,created_at,updated_at) VALUES ('old','existing session',?1,?1)",[OLD]).unwrap();
        if version >= 2 {
            conn.execute_batch(migrate_v2::SQL).unwrap();
        }
        if version >= 3 {
            conn.execute_batch(migrate_v3::SQL).unwrap();
        }
        conn.pragma_update(None, "user_version", version).unwrap();
        if version == 3 {
            // A conflicting fixture forces a late v4 index DDL to fail after earlier tables were created.
            conn.execute("CREATE TABLE llm_attempts (id TEXT PRIMARY KEY)", [])
                .unwrap();
            assert!(Store::open(dir.db()).is_err());
            assert_eq!(sql_version(&conn), 3);
            let rolled_back: bool = conn
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='routing_rules')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(rolled_back);
            conn.execute("DROP TABLE llm_attempts", []).unwrap();
        }
        for _ in 0..2 {
            drop(Store::open(dir.db()).unwrap());
            assert_eq!(sql_version(&conn), lumen_store::schema::SCHEMA_VERSION);
            for table in TABLES {
                assert!(
                    conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                        [table],
                        |r| r.get::<_, bool>(0)
                    )
                    .unwrap(),
                    "{table}"
                );
            }
            let indexes: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_schema WHERE type='index' AND name GLOB 'idx_e_*'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(indexes, 21);
            let title: String = conn
                .query_row("SELECT title FROM sessions WHERE id='old'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(title, "existing session");
        }
        conn.execute_batch(migrate_v4::SQL).unwrap();
        conn.execute_batch(migrate_v4::SQL).unwrap();
    }
}

fn target() -> ModelRef {
    "prov_mock/lumen-mock".parse().unwrap()
}

#[tokio::test]
async fn routing_rule_roundtrip_and_validation() {
    let (_dir, store, session) = setup().await;
    let draft = NewRoutingRule {
        name: "rule".into(),
        enabled: true,
        priority: 100,
        session_id: Some(session.id),
        persona_id: None,
        task_tags: vec!["z-tag".into(), "aa".into(), "aa".into()],
        min_input_tokens: Some(1),
        max_input_tokens: Some(30),
        max_attempt_microusd: Some(12),
        strategy: RoutingStrategy {
            primary: target(),
            fallbacks: vec![],
            tool_loop: None,
            final_answer: None,
        },
    };
    let rule = store.create_routing_rule(draft.clone()).await.unwrap();
    assert_eq!(rule.task_tags, vec!["aa", "z-tag"]);
    assert_eq!(store.get_routing_rule(&rule.id).await.unwrap(), rule);
    let mut updated = rule.clone();
    updated.priority = 777;
    updated.created_at.clear();
    let updated = store.update_routing_rule(updated).await.unwrap();
    assert_eq!(updated.created_at, rule.created_at);
    assert_eq!(store.list_routing_rules().await.unwrap(), [updated]);
    let mut invalid = draft.clone();
    invalid.task_tags.push("Bad/Tag".into());
    assert_eq!(
        store
            .create_routing_rule(invalid)
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    let mut invalid = draft.clone();
    invalid.strategy.primary.provider_id = "missing".into();
    assert_eq!(
        store
            .create_routing_rule(invalid)
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    let mut invalid = draft;
    invalid.strategy.fallbacks = vec![target(); 3];
    assert_eq!(
        store
            .create_routing_rule(invalid)
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    assert!(store.delete_routing_rule(&rule.id).await.unwrap());
}

fn budget(scope: BudgetScope, session: Option<&str>, limit: i64, action: BudgetAction) -> Budget {
    Budget {
        id: String::new(),
        scope,
        session_id: session.map(str::to_owned),
        enabled: true,
        limit_microusd: None,
        limit_tokens: Some(limit),
        warn_percent: 80,
        action,
        created_at: String::new(),
        updated_at: String::new(),
    }
}
fn quote(tokens: i64) -> AttemptQuote {
    AttemptQuote {
        tokens,
        microusd: tokens * 2,
    }
}
fn req(id: &str, session: &str, tokens: i64) -> AdmissionRequest {
    AdmissionRequest {
        attempt_id: id.into(),
        session_id: session.into(),
        day_key: DAY.into(),
        month_key: MONTH.into(),
        quote: quote(tokens),
    }
}
fn ctx(turn: Option<&str>) -> AttemptContext {
    AttemptContext {
        turn_id: turn.map(str::to_owned),
        provider_id: "prov_mock".into(),
        model_id: "lumen-mock".into(),
        step: 1,
        phase: "answer".into(),
        retry_of: None,
    }
}
fn now_window() -> chrono::DateTime<Utc> {
    "2026-11-28T04:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn budget_admission_blocks_and_settles() {
    let (_dir, store, session) = setup().await;
    store
        .upsert_budget(budget(BudgetScope::Day, None, 100, BudgetAction::Block))
        .await
        .unwrap();
    assert_eq!(
        store
            .admit_attempt(req("a", &session.id, 70))
            .await
            .unwrap(),
        Admission::Allow
    );
    assert!(matches!(
        store
            .admit_attempt(req("b", &session.id, 40))
            .await
            .unwrap(),
        Admission::BlockBudget { .. }
    ));
    assert_eq!(
        store
            .list_attempts(AttemptFilter::default())
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(store.mark_dispatched("a").await.unwrap());
    assert!(!store.mark_dispatched("a").await.unwrap());
    assert!(!store.release_attempt("a").await.unwrap());
    assert!(store
        .settle_attempt("a", quote(20), BillSource::Reported, Some("ok"), None)
        .await
        .unwrap());
    assert!(!store
        .settle_attempt("a", quote(90), BillSource::Estimated, None, None)
        .await
        .unwrap());
    assert_eq!(
        store
            .admit_attempt(req("b", &session.id, 40))
            .await
            .unwrap(),
        Admission::Allow
    );
    assert_eq!(
        store
            .budget_status(now_window(), &session.id)
            .await
            .unwrap()[0]
            .spent_tokens,
        60
    );
    assert!(store.release_attempt("b").await.unwrap());
    assert_eq!(
        store
            .budget_status(now_window(), &session.id)
            .await
            .unwrap()[0]
            .spent_tokens,
        20
    );
}

#[tokio::test]
async fn budget_downgrade_action_and_warn_threshold() {
    let (_dir, store, session) = setup().await;
    store
        .upsert_budget(budget(BudgetScope::Day, None, 100, BudgetAction::Downgrade))
        .await
        .unwrap();
    assert_eq!(
        store
            .admit_attempt(req("a", &session.id, 80))
            .await
            .unwrap(),
        Admission::Warn
    );
    assert_eq!(
        store
            .admit_attempt(req("b", &session.id, 30))
            .await
            .unwrap(),
        Admission::Downgrade
    );
    let status = &store
        .budget_status(now_window(), &session.id)
        .await
        .unwrap()[0];
    assert_eq!(status.percent_tokens, Some(80.0));
    assert!(status.warn);
    assert!(!status.exceeded);
    store
        .upsert_budget(budget(
            BudgetScope::Session,
            Some(&session.id),
            100,
            BudgetAction::Block,
        ))
        .await
        .unwrap();
    assert!(matches!(
        store
            .admit_attempt(req("c", &session.id, 30))
            .await
            .unwrap(),
        Admission::BlockBudget { .. }
    ));
    store
        .upsert_budget(budget(BudgetScope::Day, None, 100, BudgetAction::Warn))
        .await
        .unwrap();
    store
        .upsert_budget(budget(
            BudgetScope::Session,
            Some(&session.id),
            100,
            BudgetAction::Warn,
        ))
        .await
        .unwrap();
    assert_eq!(
        store
            .admit_attempt(req("d", &session.id, 30))
            .await
            .unwrap(),
        Admission::Warn
    );
    assert!(
        store
            .budget_status(now_window(), &session.id)
            .await
            .unwrap()[0]
            .exceeded
    );
}

#[tokio::test]
async fn reserved_attempts_recovered_after_crash() {
    let (dir, store, session) = setup().await;
    for id in ["stale", "recent", "dispatched"] {
        store.admit_attempt(req(id, &session.id, 10)).await.unwrap();
    }
    store.mark_dispatched("dispatched").await.unwrap();
    store
        .update_attempt_usage("dispatched", quote(15), json!({"tokens":15}))
        .await
        .unwrap();
    let conn = Connection::open(dir.db()).unwrap();
    conn.execute(
        "UPDATE llm_attempts SET created_at=?1,updated_at=?1 WHERE id='stale'",
        [OLD],
    )
    .unwrap();
    assert_eq!(store.recover_inflight(Utc::now()).await.unwrap(), 2);
    assert_eq!(store.recover_inflight(Utc::now()).await.unwrap(), 0);
    let rows = store.list_attempts(AttemptFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 2);
    let d = rows.iter().find(|x| x.id == "dispatched").unwrap();
    assert_eq!(d.used_tokens, 15);
    assert_eq!(d.used_microusd, 30);
    assert_eq!(d.bill_source, Some(BillSource::Estimated));
    assert_eq!(d.phase_state, AttemptPhase::Settled);
    assert!(rows
        .iter()
        .any(|x| x.id == "recent" && x.phase_state == AttemptPhase::Reserved));
}

fn var(name: &str, kind: VarType, required: bool) -> PromptVariable {
    PromptVariable {
        name: name.into(),
        kind,
        required,
        default: None,
    }
}
fn template(
    name: &str,
    version: i64,
    content: &str,
    variables: Vec<PromptVariable>,
) -> PromptTemplate {
    PromptTemplate {
        name: name.into(),
        version,
        content: content.into(),
        variables,
        enabled: true,
        created_at: String::new(),
        updated_at: String::new(),
    }
}
fn vars(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[tokio::test]
async fn prompt_template_render_and_validation() {
    let (_dir, store, _) = setup().await;
    let t = template(
        "hello",
        0,
        "Hi {{user}}: {{count}} ({{session_id}})",
        vec![
            var("user", VarType::String, true),
            var("count", VarType::Integer, true),
            var("session_id", VarType::String, true),
        ],
    );
    let t = store.create_template(t).await.unwrap();
    let sys = vars(json!({"session_id":"trusted"}));
    assert_eq!(
        render_with_system(&t, &vars(json!({"user":"Alice","count":2})), &sys).unwrap(),
        "Hi Alice: 2 (trusted)"
    );
    for input in [
        json!({"count":2}),
        json!({"user":"Alice","count":2,"extra":true}),
        json!({"user":"Alice","count":"2"}),
        json!({"user":"Alice","count":2,"session_id":"forged"}),
        json!({"user":"A".repeat(4097),"count":2}),
    ] {
        assert_eq!(
            render_with_system(&t, &vars(input), &sys)
                .unwrap_err()
                .status_code(),
            400
        );
    }
    assert_eq!(
        store
            .create_template(template("bad", 0, "{{user}}", vec![]))
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    assert_eq!(
        store
            .create_template(template("bad", 0, "{{bad name}}", vec![]))
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    assert_eq!(
        store
            .create_template(template("bad", 0, &"X".repeat(65_537), vec![]))
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    let repeated = template(
        "repeat",
        1,
        &"{{user}}".repeat(17),
        vec![var("user", VarType::String, true)],
    );
    assert_eq!(
        render(&repeated, &vars(json!({"user":"X".repeat(4096)})))
            .unwrap_err()
            .status_code(),
        400
    );
}

#[tokio::test]
async fn prompt_release_canary_bucket_is_stable() {
    let (_dir, store, session) = setup().await;
    for v in 1..=2 {
        store
            .create_template(template("hello", v, "hi", vec![]))
            .await
            .unwrap();
    }
    assert_eq!(
        store.release_of("hello").await.unwrap(),
        PromptRelease::default()
    );
    let a = store
        .set_release(
            "hello",
            PromptRelease {
                stable_version: 1,
                canary_version: Some(2),
                canary_percent: 0,
                revision: 0,
            },
            0,
        )
        .await
        .unwrap();
    assert_eq!(a.revision, 1);
    assert_eq!(prompt_bucket("hello", "session-1"), 1684);
    let b = PromptRelease {
        canary_percent: 100,
        ..a.clone()
    };
    assert_eq!(
        store
            .set_release("hello", b.clone(), 0)
            .await
            .unwrap_err()
            .status_code(),
        409
    );
    let b = store.set_release("hello", b, 1).await.unwrap();
    for _ in 0..10 {
        assert_eq!(prompt_bucket("hello", "session-1"), 1684);
    }
    for id in ["session-1", "session-2", &session.id] {
        assert_eq!(release_version("hello", id, &a), 1);
        assert_eq!(release_version("hello", id, &b), 2);
    }
    let mid = PromptRelease {
        canary_percent: 17,
        ..b
    };
    assert_eq!(release_version("hello", "session-1", &mid), 2);
}

#[tokio::test]
async fn prompt_binding_session_and_persona_are_exclusive() {
    let (_dir, store, session) = setup().await;
    for v in 1..=2 {
        store
            .create_template(template("hello", v, "hi", vec![]))
            .await
            .unwrap();
    }
    for (sid, pid) in [
        (Some(session.id.as_str()), Some("persona_default")),
        (None, None),
    ] {
        assert_eq!(
            store
                .bind(sid, pid, "hello", Some(1), Map::new())
                .await
                .unwrap_err()
                .status_code(),
            400
        );
    }
    let bp = store
        .bind(None, Some("persona_default"), "hello", Some(1), Map::new())
        .await
        .unwrap();
    let bs = store
        .bind(Some(&session.id), None, "hello", Some(2), Map::new())
        .await
        .unwrap();
    let (binding, t) = store
        .resolve_binding(&session.id, Some("persona_default"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(binding, bs);
    assert_eq!(t.version, 2);
    store.unbind(&bs.id).await.unwrap();
    let (binding, t) = store
        .resolve_binding(&session.id, Some("persona_default"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(binding, bp);
    assert_eq!(t.version, 1);
}

#[tokio::test]
async fn template_delete_blocked_while_referenced() {
    let (_dir, store, session) = setup().await;
    for v in 1..=3 {
        store
            .create_template(template("hello", v, "hi", vec![]))
            .await
            .unwrap();
    }
    let binding = store
        .bind(Some(&session.id), None, "hello", Some(1), Map::new())
        .await
        .unwrap();
    assert_eq!(
        store
            .delete_template("hello", 1)
            .await
            .unwrap_err()
            .status_code(),
        409
    );
    assert_eq!(
        store
            .publish_template("hello", 1, false)
            .await
            .unwrap_err()
            .status_code(),
        409
    );
    store
        .set_release(
            "hello",
            PromptRelease {
                stable_version: 2,
                canary_version: Some(3),
                canary_percent: 0,
                revision: 0,
            },
            0,
        )
        .await
        .unwrap();
    for version in [2, 3] {
        assert_eq!(
            store
                .delete_template("hello", version)
                .await
                .unwrap_err()
                .status_code(),
            409
        );
    }
    store.unbind(&binding.id).await.unwrap();
    store.delete_template("hello", 1).await.unwrap();
}

fn span(id: &str, parent: Option<&str>, offset: i64) -> TraceSpan {
    TraceSpan {
        id: id.into(),
        trace_id: "trace".into(),
        parent_id: parent.map(str::to_owned),
        name: "db.persist".into(),
        start_offset_ms: offset,
        duration_ms: 5,
        status: "ok".into(),
        attrs: json!({"records":1}),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[tokio::test]
async fn trace_spans_roundtrip_and_ordering() {
    let (dir, store, session) = setup().await;
    store
        .create_trace("trace", &session.id, TraceStatus::Queued)
        .await
        .unwrap();
    store.mark_trace_running("trace").await.unwrap();
    store
        .append_spans(
            "trace",
            &[
                span("child", Some("parent"), 5),
                span("z", None, 5),
                span("parent", None, 0),
            ],
        )
        .await
        .unwrap();
    let spans = store.spans_of("trace").await.unwrap();
    assert_eq!(
        spans.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["parent", "child", "z"]
    );
    assert_eq!(spans[1].parent_id.as_deref(), Some("parent"));
    assert_eq!(spans[1].attrs, json!({"records":1}));
    store
        .finish_trace(
            "trace",
            TraceStatus::Complete,
            10,
            None,
            json!({"done":true}),
        )
        .await
        .unwrap();
    assert_eq!(store.slowest_traces(1).await.unwrap()[0].id, "trace");
    store.delete_trace("trace").await.unwrap();
    assert_eq!(
        store.get_trace("trace").await.unwrap_err().status_code(),
        404
    );
    let conn = Connection::open(dir.db()).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn trace_purge_keeps_recent() {
    let (dir, store, session) = setup().await;
    for id in ["old", "recent", "running", "queued"] {
        store
            .create_trace(id, &session.id, TraceStatus::Queued)
            .await
            .unwrap();
    }
    store.mark_trace_running("running").await.unwrap();
    for id in ["old", "recent"] {
        store
            .finish_trace(id, TraceStatus::Complete, 10, None, json!({}))
            .await
            .unwrap();
    }
    let conn = Connection::open(dir.db()).unwrap();
    conn.execute("UPDATE traces SET finished_at=?1 WHERE id='old'", [OLD])
        .unwrap();
    conn.execute("UPDATE traces SET created_at=?1 WHERE id='running'", [OLD])
        .unwrap();
    assert_eq!(store.purge_traces(Utc::now()).await.unwrap(), 1);
    assert_eq!(
        store
            .list_traces(TraceFilter::default())
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(store.recover_orphaned_traces().await.unwrap(), 2);
    assert_eq!(store.recover_orphaned_traces().await.unwrap(), 0);
    for id in ["running", "queued"] {
        let trace = store.get_trace(id).await.unwrap();
        assert_eq!(trace.status, TraceStatus::Error);
        assert_eq!(trace.error_code.as_deref(), Some("process_interrupted"));
    }
}

#[tokio::test]
async fn attempts_ledger_filters() {
    let (_dir, store, session) = setup().await;
    let other = store.create_session(Session::new("另一个")).await.unwrap();
    for (id, sid, turn) in [
        ("a", &session.id, "t1"),
        ("b", &session.id, "t2"),
        ("c", &other.id, "t1"),
    ] {
        let (decision, ticket) = store
            .admit_provider_attempt(req(id, sid, 5), ctx(Some(turn)), 0)
            .await
            .unwrap();
        assert_eq!(decision, Admission::Allow);
        assert!(ticket.is_some());
        store.mark_dispatched(id).await.unwrap();
        store
            .settle_attempt_with_usage(
                id,
                quote(3),
                BillSource::Reported,
                Some("ok"),
                None,
                json!({"input":3}),
            )
            .await
            .unwrap();
    }
    let rows = store
        .list_attempts(AttemptFilter {
            turn_id: Some("t1".into()),
            session_id: None,
            limit: 0,
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|r| r.model_id == "lumen-mock" && r.usage == json!({"input":3})));
    let rows = store
        .list_attempts(AttemptFilter {
            turn_id: Some("t1".into()),
            session_id: Some(session.id.clone()),
            limit: 1,
        })
        .await
        .unwrap();
    assert_eq!(rows[0].id, "a");
    assert_eq!(store.get_attempt("a").await.unwrap(), rows[0]);
    assert!(matches!(store.get_attempt("missing").await,
        Err(lumen_core::Error::NotFound(message)) if message == "尝试记录不存在：missing"));
    store.delete_session(&session.id).await.unwrap();
    let rows = store
        .list_attempts(AttemptFilter {
            session_id: Some(session.id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
}

#[tokio::test]
async fn budget_partial_unique_indexes() {
    let (dir, store, session) = setup().await;
    for (scope, sid) in [
        (BudgetScope::Day, None),
        (BudgetScope::Month, None),
        (BudgetScope::Session, Some(session.id.as_str())),
    ] {
        let old = store
            .upsert_budget(budget(scope, sid, 100, BudgetAction::Block))
            .await
            .unwrap();
        let new = store
            .upsert_budget(budget(scope, sid, 200, BudgetAction::Warn))
            .await
            .unwrap();
        assert_eq!(old.id, new.id);
        assert_eq!(new.limit_tokens, Some(200));
        let conn = Connection::open(dir.db()).unwrap();
        let insert=conn.execute("INSERT INTO budgets(id,scope,session_id,enabled,limit_tokens,action,created_at,updated_at)
            VALUES('duplicate',?1,?2,1,50,'block',?3,?3)",params![scope.as_str(),sid,OLD]);
        assert_eq!(
            insert.unwrap_err().sqlite_error().unwrap().extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        );
    }
    assert_eq!(store.list_budgets().await.unwrap().len(), 3);
}

#[tokio::test]
async fn concurrent_admissions_never_exceed_limit() {
    let (dir, store, session) = setup().await;
    let second = Store::open(dir.db()).unwrap();
    store
        .upsert_budget(budget(BudgetScope::Day, None, 100, BudgetAction::Block))
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        store.admit_attempt(req("a", &session.id, 60)),
        second.admit_attempt(req("b", &session.id, 60))
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    assert_eq!(
        outcomes.iter().filter(|a| **a == Admission::Allow).count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|a| matches!(a, Admission::BlockBudget { .. }))
            .count(),
        1
    );
    assert_eq!(
        store
            .budget_status(now_window(), &session.id)
            .await
            .unwrap()[0]
            .spent_tokens,
        60
    );
}

#[tokio::test]
async fn circuit_probe_is_atomic_and_stale_generations_are_ignored() {
    let (dir, store, session) = setup().await;
    let second = Store::open(dir.db()).unwrap();
    let mut tickets = Vec::new();
    for id in ["a", "b", "c", "stale"] {
        let (_, ticket) = store
            .admit_provider_attempt(req(id, &session.id, 5), ctx(None), 0)
            .await
            .unwrap();
        tickets.push(ticket.unwrap());
        assert!(store.mark_dispatched(id).await.unwrap());
    }
    let failure = HealthVerdict {
        retryable: true,
        dispatched: true,
        success: false,
        canceled: false,
    };
    for t in &tickets[..3] {
        assert!(store
            .report_health(t.clone(), failure.clone(), 10)
            .await
            .unwrap());
    }
    let opened = store
        .get_provider_health("prov_mock")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.state, HealthState::Open);
    assert!(!store
        .report_health(tickets[3].clone(), failure.clone(), 20)
        .await
        .unwrap());
    assert_eq!(
        store
            .admit_provider_attempt(req("skipped", &session.id, 5), ctx(None), 20)
            .await
            .unwrap()
            .0,
        Admission::SkipCircuit
    );
    let at = opened.open_until_ms.unwrap();
    assert_eq!(second.recover_provider_health(at - 1).await.unwrap(), 0);
    assert_eq!(
        second.recover_provider("prov_mock", at - 1).await.unwrap(),
        opened
    );
    store
        .upsert_budget(budget(BudgetScope::Day, None, 15, BudgetAction::Block))
        .await
        .unwrap();
    assert!(matches!(
        store
            .admit_provider_attempt(req("over", &session.id, 5), ctx(None), at)
            .await
            .unwrap()
            .0,
        Admission::BlockBudget { .. }
    ));
    assert_eq!(
        store
            .get_provider_health("prov_mock")
            .await
            .unwrap()
            .unwrap()
            .state,
        HealthState::Open
    );
    store
        .upsert_budget(budget(BudgetScope::Day, None, 50, BudgetAction::Block))
        .await
        .unwrap();
    assert_eq!(store.recover_provider_health(at).await.unwrap(), 1);
    let ready = second.recover_provider("prov_mock", at).await.unwrap();
    assert_eq!(ready.state, HealthState::HalfOpen);
    assert_eq!(ready.generation, opened.generation + 1);
    assert_eq!(ready.probe_attempt_id, None);
    let (a, b) = tokio::join!(
        store.admit_provider_attempt(req("probe-a", &session.id, 5), ctx(None), at),
        second.admit_provider_attempt(req("probe-b", &session.id, 5), ctx(None), at)
    );
    let rows = [a.unwrap(), b.unwrap()];
    assert_eq!(
        rows.iter()
            .filter(|r| r.0 == Admission::SkipCircuit)
            .count(),
        1
    );
    let ticket = rows.into_iter().find_map(|r| r.1).unwrap();
    assert!(ticket.is_probe);
    assert_eq!(ticket.generation, ready.generation);
    let held = second
        .get_provider_health("prov_mock")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        held.probe_attempt_id.as_deref(),
        Some(ticket.attempt_id.as_str())
    );
    assert_eq!(
        second.recover_provider_health(at + 60_000).await.unwrap(),
        0
    );
    assert_eq!(
        second
            .recover_provider("prov_mock", at + 60_000)
            .await
            .unwrap(),
        held
    );
    store.mark_dispatched(&ticket.attempt_id).await.unwrap();
    store
        .report_health(
            ticket,
            HealthVerdict {
                retryable: false,
                dispatched: true,
                success: true,
                canceled: false,
            },
            at,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get_provider_health("prov_mock")
            .await
            .unwrap()
            .unwrap()
            .state,
        HealthState::Closed
    );
    assert_eq!(
        store
            .list_attempts(AttemptFilter::default())
            .await
            .unwrap()
            .len(),
        5
    );
}

#[tokio::test]
async fn recover_single_provider_and_reclaim_orphaned_probe() {
    let (dir, store, session) = setup().await;
    assert!(matches!(store.recover_provider("missing", 100).await,
        Err(lumen_core::Error::NotFound(message)) if message == "提供商不存在：missing"));
    assert_eq!(
        store
            .recover_provider("prov_mock", 100)
            .await
            .unwrap()
            .state,
        HealthState::Closed
    );
    let mut other = store.get_provider("prov_mock").await.unwrap();
    other.id = "prov_other".into();
    store.upsert_provider(other).await.unwrap();
    store.recover_provider("prov_other", 100).await.unwrap();
    Connection::open(dir.db())
        .unwrap()
        .execute(
            "UPDATE provider_health SET state='open',open_until_ms=100",
            [],
        )
        .unwrap();

    let ready = store.recover_provider("prov_mock", 100).await.unwrap();
    assert_eq!(ready.state, HealthState::HalfOpen);
    assert_eq!(ready.generation, 1);
    assert_eq!(
        store
            .get_provider_health("prov_other")
            .await
            .unwrap()
            .unwrap()
            .state,
        HealthState::Open
    );
    assert_eq!(store.recover_provider_health(100).await.unwrap(), 1);
    let (_, ticket) = store
        .admit_provider_attempt(req("orphan", &session.id, 5), ctx(None), 100)
        .await
        .unwrap();
    assert!(ticket.unwrap().is_probe);
    assert_eq!(
        store.recover_orphaned_provider_probes(100).await.unwrap(),
        1
    );
    let reopened = store
        .get_provider_health("prov_mock")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.state, HealthState::Open);
    assert_eq!(reopened.open_until_ms, Some(30_100));
    assert_eq!(reopened.generation, 2);
    assert_eq!(reopened.probe_attempt_id, None);
    let unclaimed = store
        .get_provider_health("prov_other")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unclaimed.state, HealthState::HalfOpen);
    assert_eq!(unclaimed.probe_attempt_id, None);
}

#[tokio::test]
async fn trace_spans_are_capped_without_losing_error_or_parent() {
    let (_dir, store, session) = setup().await;
    store
        .create_trace("trace", &session.id, TraceStatus::Running)
        .await
        .unwrap();
    let mut spans: Vec<_> = (0..600)
        .map(|i| span(&format!("s{i:03}"), None, i))
        .collect();
    spans[300].status = "error".into();
    spans[300].parent_id = Some("s299".into());
    store.append_spans("trace", &spans).await.unwrap();
    let kept = store.spans_of("trace").await.unwrap();
    assert_eq!(kept.len(), 512);
    for id in ["s000", "s299", "s300", "s599"] {
        assert!(kept.iter().any(|s| s.id == id));
    }
    let finished = store
        .finish_trace(
            "trace",
            TraceStatus::Error,
            600,
            Some("fail"),
            json!({"k":"v"}),
        )
        .await
        .unwrap();
    assert_eq!(finished.summary, json!({"k":"v","truncated":true}));
    assert_eq!(
        store
            .purge_traces(Utc::now() + Duration::days(31))
            .await
            .unwrap(),
        1
    );
}
