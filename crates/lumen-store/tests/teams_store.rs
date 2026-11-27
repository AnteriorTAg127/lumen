//! Integration tests for milestone B's persistence contract.

use std::path::PathBuf;

use lumen_core::models::{teams::*, ApprovalMode, Message, Role, Session};
use lumen_core::new_id;
use lumen_store::orchestration::{NewRun, NewSchedule, RunUpdate};
use lumen_store::teams::{NewTask, NewTeamMessage, NewTeammate, TaskChange, TaskFilter};
use lumen_store::{SessionFilter, Store};
use rusqlite::Connection;
use serde_json::json;

#[path = "../src/migrate_v2.rs"]
mod migrate_v2;

const TABLES: [&str; 8] = [
    "runs",
    "schedules",
    "task_dependencies",
    "task_events",
    "team_messages",
    "team_tasks",
    "teammates",
    "workflows",
];

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-teams-{}", new_id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn team_tables(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name IN (
        'runs','schedules','task_dependencies','task_events','team_messages','team_tasks','teammates','workflows') ORDER BY name")
        .unwrap().query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

#[test]
fn migrate_v1_to_team_schema_and_replay() {
    let dir = TempDir::new();
    let v1 = dir.0.join("v1.sqlite");
    let v1_sql = include_str!("../src/schema.rs")
        .split_once("const SCHEMA_V1: &str = r#\"")
        .unwrap()
        .1
        .split_once("\"#;")
        .unwrap()
        .0;
    let conn = Connection::open(&v1).unwrap();
    conn.execute_batch(v1_sql).unwrap();
    conn.execute_batch("PRAGMA user_version=1;
        INSERT INTO sessions(id,title,created_at,updated_at) VALUES ('old','现有会话','2026-11-28T00:00:00.000Z','2026-11-28T00:00:00.000Z');
        INSERT INTO messages(id,session_id,seq,role,created_at,updated_at) VALUES ('old-m','old',1,'user','2026-11-28T00:00:00.000Z','2026-11-28T00:00:00.000Z');
        INSERT INTO settings(key,value,updated_at) VALUES ('test_v1','123','2026-11-28T00:00:00.000Z');").unwrap();
    assert_eq!(version(&conn), 1);
    assert!(team_tables(&conn).is_empty());
    for _ in 0..2 {
        drop(Store::open(&v1).unwrap());
        assert_eq!(version(&conn), lumen_store::schema::SCHEMA_VERSION);
        assert_eq!(team_tables(&conn), TABLES);
        let existing: (String, i64, String) = conn
            .query_row(
                "SELECT s.title,m.seq,c.value FROM sessions s JOIN messages m ON m.session_id=s.id
             JOIN settings c ON c.key='test_v1' WHERE s.id='old'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(existing, ("现有会话".into(), 1, "123".into()));
    }
    eprintln!(
        "v1 → v{} → reopen: {:?}",
        version(&conn),
        team_tables(&conn)
    );

    let mut isolated = Connection::open_in_memory().unwrap();
    isolated.execute_batch(v1_sql).unwrap();
    isolated.pragma_update(None, "user_version", 1).unwrap();
    let tx = isolated.transaction().unwrap();
    tx.execute_batch(migrate_v2::SQL).unwrap();
    assert_eq!(version(&tx), 1, "B SQL does not write PRAGMA");
    tx.pragma_update(None, "user_version", 2).unwrap();
    tx.commit().unwrap();
    isolated.execute_batch(migrate_v2::SQL).unwrap();
    assert_eq!(version(&isolated), 2);
    assert_eq!(team_tables(&isolated), TABLES);
    eprintln!(
        "isolated v1 → v2 → SQL replay: {:?}",
        team_tables(&isolated)
    );

    let empty = dir.0.join("empty.sqlite");
    drop(Store::open(&empty).unwrap());
    let empty = Connection::open(&empty).unwrap();
    assert_eq!(version(&empty), lumen_store::schema::SCHEMA_VERSION);
    assert_eq!(team_tables(&empty), TABLES);
}

async fn setup() -> (TempDir, Store, Session) {
    let dir = TempDir::new();
    let store = Store::open(dir.0.join("store.sqlite")).unwrap();
    let mut root = Session::new("公开会话");
    root.workspace_dir = Some(dir.0.to_str().unwrap().into());
    let root = store.create_session(root).await.unwrap();
    (dir, store, root)
}

async fn new_run(store: &Store, root: &Session, budget: i64) -> Run {
    store
        .create_run(NewRun {
            root_session_id: root.id.clone(),
            workflow_id: None,
            schedule_id: None,
            scheduled_at: None,
            workspace_dir: root.workspace_dir.clone().unwrap(),
            spec: RunSpec::Teammate {
                prompt: "task".into(),
                opts: AgentOptions::default(),
            },
            max_rounds: 1,
            budget_microusd: budget,
        })
        .await
        .unwrap()
}

fn teammate_input(run: &Run, name: &str) -> NewTeammate {
    NewTeammate {
        run_id: run.id.clone(),
        parent_id: None,
        name: name.into(),
        description: "测试".into(),
        task_excerpt: "整理   中文任务".into(),
        provider_id: "prov_mock".into(),
        model_id: "mock".into(),
        allowed_tools: vec![],
        approval_mode: ApprovalMode::ReadOnly,
    }
}

async fn task(store: &Store, root: &Session, title: &str) -> TeamTask {
    store
        .create_task(
            &root.id,
            "user",
            NewTask {
                title: title.into(),
                ..NewTask::default()
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn claim_cas_records_once_and_unblocks_dependents() {
    let (_dir, store, root) = setup().await;
    let a = task(&store, &root, "任务 A").await;
    let b = task(&store, &root, "任务 B").await;
    let b = store
        .add_task_dependency(&root.id, &b.id, &a.id, b.revision, "user")
        .await
        .unwrap();
    assert_eq!(b.status, TeamTaskStatus::Blocked);
    assert_eq!(b.blocked_by, std::slice::from_ref(&a.id));
    let deps = store.list_task_deps(&root.id, &b.id).await.unwrap();
    assert_eq!((&deps[0].task_id, &deps[0].blocked_by), (&b.id, &a.id));
    assert_eq!(
        store
            .list_tasks(
                &root.id,
                TaskFilter {
                    status: Some(TeamTaskStatus::Blocked),
                    owner: None
                }
            )
            .await
            .unwrap(),
        std::slice::from_ref(&b)
    );
    let cycle = store
        .add_task_dependency(&root.id, &a.id, &b.id, a.revision, "user")
        .await
        .unwrap_err();
    assert_eq!(cycle.status_code(), 400);
    let other = store
        .create_session(Session::new("another root"))
        .await
        .unwrap();
    let other = task(&store, &other, "其他根任务").await;
    assert_eq!(
        store
            .add_task_dependency(&root.id, &a.id, &other.id, a.revision, "user")
            .await
            .unwrap_err()
            .status_code(),
        404
    );

    let run = new_run(&store, &root, 20).await;
    let owner = store
        .create_teammate_with_session(teammate_input(&run, "队友"))
        .await
        .unwrap()
        .0
        .id;
    let initial_events = store.task_events_after(&root.id, 0, 100).await.unwrap();
    assert_eq!(initial_events.len(), 3);
    let before = initial_events.last().unwrap().seq;
    let workers: Vec<_> = (0..32)
        .map(|_| {
            let (store, root, id, owner, revision) = (
                store.clone(),
                root.id.clone(),
                a.id.clone(),
                owner.clone(),
                a.revision,
            );
            tokio::spawn(async move {
                store
                    .update_task_status(
                        &root,
                        &id,
                        revision,
                        &owner,
                        TaskChange::Claim {
                            owner: owner.clone(),
                        },
                    )
                    .await
            })
        })
        .collect();
    let mut found = Vec::new();
    for worker in workers {
        match worker.await.unwrap() {
            Ok(task) => found.push(task),
            Err(error) => assert_eq!(error.status_code(), 409),
        }
    }
    assert_eq!(found.len(), 1);
    let claimed = &found[0];
    assert_eq!(
        (claimed.status, claimed.revision, claimed.owner.as_deref()),
        (TeamTaskStatus::InProgress, 2, Some(owner.as_str()))
    );
    let events = store
        .task_events_after(&root.id, before, 100)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, "claim");
    assert_eq!(events[0].before_state, Some(a));
    assert_eq!(events[0].after_state, *claimed);
    let completed = store
        .update_task_status(
            &root.id,
            &claimed.id,
            claimed.revision,
            &owner,
            TaskChange::Complete,
        )
        .await
        .unwrap();
    assert_eq!(completed.owner, Some(owner));
    let dependent = store.get_task(&root.id, &b.id).await.unwrap();
    assert_eq!(
        (dependent.status, dependent.revision),
        (TeamTaskStatus::Pending, b.revision + 1)
    );
    assert_eq!(dependent.blocked_by, [completed.id]);
    let changes = store
        .task_events_after(&root.id, events[0].seq, 100)
        .await
        .unwrap();
    assert_eq!(
        changes
            .iter()
            .map(|e| e.action.as_str())
            .collect::<Vec<_>>(),
        ["complete", "dependency_completed"]
    );
    assert_eq!(changes[1].after_state, dependent);
}

#[tokio::test]
async fn teammate_session_is_atomic_unique_and_hidden() {
    let (_dir, store, root) = setup().await;
    let run = new_run(&store, &root, 20).await;
    let input = teammate_input(&run, "审阅者");
    let (t, s) = store
        .create_teammate_with_session(input.clone())
        .await
        .unwrap();
    assert_eq!(t.session_id, s.id);
    assert_eq!(t.root_session_id, root.id);
    assert_eq!(s.title, "审阅者 · 整理 中文任务");
    assert_eq!(s.workspace_dir, Some(run.workspace_dir));
    assert_eq!(s.parent_session_id, None);
    assert_eq!(store.get_session(&s.id).await.unwrap().title, s.title);
    assert_eq!(store.get_teammate(&t.id).await.unwrap(), t);
    assert_eq!(store.list_teammates(&root.id).await.unwrap(), [t]);
    assert_eq!(
        store
            .create_teammate_with_session(input)
            .await
            .unwrap_err()
            .status_code(),
        409
    );
    let c = Connection::open(store.path()).unwrap();
    let count: i64 = c
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        count, 2,
        "failed teammate insert must roll back its session"
    );
    let code = c.execute("INSERT INTO teammates SELECT 'other',root_session_id,run_id,parent_id,session_id,'new',description,status,
        provider_id,model_id,allowed_tools,approval_mode,created_at,updated_at FROM teammates", []).unwrap_err();
    assert_eq!(
        code.sqlite_error().unwrap().extended_code,
        rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    );
    assert!(store.is_internal_session(&s.id).await.unwrap());
    assert!(!store.is_internal_session(&root.id).await.unwrap());
    assert_eq!(store.visible_root_sessions().await.unwrap()[0].id, root.id);
    let filter = SessionFilter {
        query: Some("审阅者".into()),
        ..SessionFilter::default()
    };
    assert!(store
        .list_sessions_with_visibility(filter.clone(), true)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .list_sessions_with_visibility(filter, false)
            .await
            .unwrap()[0]
            .id,
        s.id
    );
    assert!(store.visible_messages(&s.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn run_transitions_and_events_after_are_ordered() {
    let (_dir, store, root) = setup().await;
    let run = new_run(&store, &root, 20).await;
    assert_eq!((run.status, run.round), (RunStatus::Queued, 0));
    assert_eq!(store.latest_run_event_seq(&run.id).await.unwrap(), 0);
    let report = Some(json!({"summary":"done"}));
    assert_eq!(
        store
            .finish_run(&run.id, RunStatus::Completed, report.clone(), None)
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    let started = store
        .update_run(
            &run.id,
            RunUpdate {
                expected_status: RunStatus::Queued,
                expected_round: 0,
                status: RunStatus::Running,
                round: 0,
                result: None,
                reason_code: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(started.status, RunStatus::Running);
    let other = new_run(&store, &root, 10).await;
    let e1 = store
        .append_run_event(&run.id, "started", json!({"step":1}))
        .await
        .unwrap();
    let unrelated = store
        .append_run_event(&other.id, "other", json!(null))
        .await
        .unwrap();
    let e2 = store
        .append_run_event(&run.id, "notice", json!({"step":2}))
        .await
        .unwrap();
    assert!(e1.seq < unrelated.seq && unrelated.seq < e2.seq);
    assert_eq!(e2.kind, "notice");
    assert_eq!(e2.payload, json!({"step":2}));
    assert_eq!(store.latest_run_event_seq(&run.id).await.unwrap(), e2.seq);
    assert_eq!(
        store.run_events_after(&run.id, e1.seq).await.unwrap(),
        std::slice::from_ref(&e2)
    );
    assert!(store
        .run_events_after(&run.id, e2.seq)
        .await
        .unwrap()
        .is_empty());
    let ended = store
        .finish_run(&run.id, RunStatus::Completed, report.clone(), None)
        .await
        .unwrap();
    assert_eq!((ended.status, ended.result), (RunStatus::Completed, report));
    assert_eq!(
        store
            .list_runs(&root.id, Some(RunStatus::Completed))
            .await
            .unwrap()[0]
            .id,
        run.id
    );
    let err = store
        .update_run(
            &run.id,
            RunUpdate {
                expected_status: RunStatus::Completed,
                expected_round: 0,
                status: RunStatus::Running,
                round: 0,
                result: None,
                reason_code: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.status_code(), 400);
}

#[tokio::test]
async fn mailbox_deduplicates_conflicts_and_marks_delivery() {
    let (_dir, store, root) = setup().await;
    let run = new_run(&store, &root, 20).await;
    let (t, _) = store
        .create_teammate_with_session(teammate_input(&run, "队友"))
        .await
        .unwrap();
    let input = NewTeamMessage {
        sender_id: None,
        recipient_id: Some(t.id),
        client_message_id: "client-1".into(),
        text: "执行任务".into(),
    };
    let first = store.post_mailbox(&run.id, input.clone()).await.unwrap();
    assert_eq!(
        store.post_mailbox(&run.id, input.clone()).await.unwrap(),
        first
    );
    assert_eq!(
        store
            .post_mailbox(
                &run.id,
                NewTeamMessage {
                    text: "different".into(),
                    ..input.clone()
                }
            )
            .await
            .unwrap_err()
            .status_code(),
        409
    );
    let event = store
        .append_run_event(&run.id, "event", json!(1))
        .await
        .unwrap();
    assert!(event.seq > first.seq);
    assert_eq!(
        store.pending_mailbox(&run.id).await.unwrap(),
        std::slice::from_ref(&first)
    );
    let delivered = store
        .mark_mailbox_delivered(&run.id, first.seq)
        .await
        .unwrap();
    assert_eq!(
        delivered.delivered_at.as_deref(),
        Some(delivered.updated_at.as_str())
    );
    assert_eq!(
        store
            .mark_mailbox_delivered(&run.id, first.seq)
            .await
            .unwrap(),
        delivered
    );
    assert_eq!(store.post_mailbox(&run.id, input).await.unwrap(), delivered);
    assert!(store.pending_mailbox(&run.id).await.unwrap().is_empty());
    assert_eq!(
        store.mailbox_after(&run.id, 0, 10).await.unwrap(),
        [delivered]
    );
}

#[tokio::test]
async fn budget_reserves_and_settles_once() {
    let (_dir, store, root) = setup().await;
    let run = new_run(&store, &root, 100).await;
    let (a, b, c) = tokio::join!(
        store.reserve_budget(&run.id, 40),
        store.reserve_budget(&run.id, 40),
        store.reserve_budget(&run.id, 40)
    );
    assert_eq!(
        [a.unwrap(), b.unwrap(), c.unwrap()]
            .into_iter()
            .filter(|v| *v)
            .count(),
        2
    );
    let summary = store.run_budget_summary(&run.id).await.unwrap();
    assert_eq!(
        (
            summary.spent_microusd,
            summary.reserved_microusd,
            summary.available_microusd
        ),
        (0, 80, 20)
    );
    assert!(!store.reserve_budget(&run.id, 21).await.unwrap());
    let summary = store
        .settle_budget_reservation(&run.id, 40, 15)
        .await
        .unwrap();
    assert_eq!(
        (
            summary.spent_microusd,
            summary.reserved_microusd,
            summary.available_microusd
        ),
        (15, 40, 45)
    );
    assert!(store.reserve_budget(&run.id, 45).await.unwrap());
    let summary = store.settle_budget(&run.id, 20).await.unwrap();
    assert_eq!(
        (
            summary.spent_microusd,
            summary.reserved_microusd,
            summary.available_microusd
        ),
        (35, 0, 65)
    );
    assert_eq!(
        store
            .settle_budget(&run.id, 20)
            .await
            .unwrap_err()
            .status_code(),
        400
    );
    assert_eq!(store.run_budget_summary(&run.id).await.unwrap(), summary);
}

#[tokio::test]
async fn scheduled_run_snapshots_and_deduplicates_timestamp() {
    let (_dir, store, root) = setup().await;
    let wf = store
        .create_workflow(
            &root.id,
            "workflow",
            "export default async (input) => input",
        )
        .await
        .unwrap();
    let schedule = store
        .create_schedule(
            &root.id,
            NewSchedule {
                workflow_id: wf.id.clone(),
                cron: "0 2 * * *".into(),
                timezone: "Asia/Shanghai".into(),
                input: json!({"k":"v"}),
                next_at: "2026-11-28T02:00:00+08:00".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(schedule.next_at, "2026-11-27T18:00:00.000Z");
    let input = NewRun {
        root_session_id: root.id,
        workflow_id: Some(wf.id),
        schedule_id: Some(schedule.id),
        scheduled_at: Some(schedule.next_at.clone()),
        workspace_dir: root.workspace_dir.unwrap(),
        max_rounds: 1,
        budget_microusd: 100,
        spec: RunSpec::Workflow {
            source: wf.source,
            workflow_revision: wf.revision,
            input: schedule.input,
        },
    };
    let run = store.create_run(input.clone()).await.unwrap();
    assert_eq!(run.scheduled_at, Some(schedule.next_at));
    assert_eq!(store.get_run(&run.id).await.unwrap().spec, input.spec);
    let cancelled = store
        .finish_run(&run.id, RunStatus::Cancelled, None, None)
        .await
        .unwrap();
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert_eq!(
        store.create_run(input).await.unwrap_err().status_code(),
        409
    );
}

#[tokio::test]
async fn v1_fixture_message_is_readable_by_store() {
    let (_dir, store, root) = setup().await;
    let msg = Message::new(&root.id, 1, Role::User);
    assert_eq!(store.insert_message(msg.clone()).await.unwrap().id, msg.id);
    assert_eq!(store.visible_messages(&root.id).await.unwrap()[0].seq, 1);
}

#[tokio::test]
async fn paths_compare_components_without_authorizing_write() {
    let (dir, store, root) = setup().await;
    let other_dir = TempDir::new();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other_dir.0, dir.0.join("escape")).unwrap();
    #[cfg(not(unix))]
    let _ = (&dir, &other_dir);
    let run = new_run(&store, &root, 100).await;
    let owner = store
        .create_teammate_with_session(teammate_input(&run, "worker"))
        .await
        .unwrap()
        .0
        .id;
    let inputs = [
        ("prefix", "./src/a"),
        ("distinct", "src/ab"),
        ("child", "src/a/new.txt"),
    ];
    let mut claimed = Vec::new();
    for (title, scope) in inputs {
        let a = store
            .create_task(
                &root.id,
                "user",
                NewTask {
                    title: title.into(),
                    write_scopes: vec![scope.into()],
                    ..NewTask::default()
                },
            )
            .await
            .unwrap();
        claimed.push(
            store
                .update_task_status(
                    &root.id,
                    &a.id,
                    a.revision,
                    &owner,
                    TaskChange::Claim {
                        owner: owner.clone(),
                    },
                )
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        claimed[0].write_scopes,
        [std::path::Path::new("src").join("a").to_str().unwrap()]
    );
    assert!(claimed
        .iter()
        .all(|t| t.status == TeamTaskStatus::InProgress));
    let conflicts = store.task_scope_conflicts(&root.id).await.unwrap();
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts.iter().any(|c| c.task_id == claimed[0].id
        && c.other_task_id.as_deref() == Some(claimed[2].id.as_str())));
    assert!(conflicts.iter().all(|c| c.task_id != claimed[1].id));
    #[cfg(unix)]
    {
        let err = store
            .create_task(
                &root.id,
                "user",
                NewTask {
                    title: "escape".into(),
                    write_scopes: vec!["escape/file".into()],
                    ..NewTask::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.status_code(), 400);
    }
}
