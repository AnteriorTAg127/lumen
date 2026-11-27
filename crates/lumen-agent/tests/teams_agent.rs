use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lumen_agent::teams::{CreateRunRequest, TeamService};
use lumen_agent::ApprovalHub;
use lumen_core::config::AppConfig;
use lumen_core::events::ChatEvent;
use lumen_core::models::teams::{Run, RunSpec, RunStatus, TeamTask, TeamTaskStatus};
use lumen_core::models::{ProviderKind, Role};
use lumen_core::{ids, Error};
use lumen_store::teams::NewTask;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use tokio::sync::mpsc;

const SOURCE: &str = "export default async function (input) { return input; }";

struct Fixture {
    dir: PathBuf,
    service: Arc<TeamService>,
    store: Store,
    run: Run,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new(budget: i64, tools: Vec<String>) -> Self {
        let dir = std::env::temp_dir().join(format!("lumen-teams-agent-{}", ids::new_id()));
        let config = AppConfig::resolve(Some(dir.clone()), None).unwrap();
        let store = Store::open(config.db_path()).unwrap();
        let provider = store.get_provider("prov_mock").await.unwrap();
        assert_eq!(provider.kind, ProviderKind::Mock);
        assert!(provider.api_key.is_none());
        let service = TeamService::new(
            store.clone(),
            config,
            Arc::new(ToolRegistry::with_builtins()),
            Arc::new(ApprovalHub::new()),
        );
        let root = service
            .create_root_session("编排根会话", dir.to_str().unwrap())
            .await
            .unwrap();
        let workflow = service
            .create_workflow(&root.id, "工作流", SOURCE)
            .await
            .unwrap();
        let mut request = CreateRunRequest::new(&workflow.id);
        request.budget_microusd = budget;
        request.allowed_tools = tools;
        let run = service.create_run(&root.id, request).await.unwrap();
        assert_eq!(run.root_session_id, root.id);
        assert_eq!(run.status, RunStatus::Queued);
        Self {
            dir,
            service,
            store,
            run,
        }
    }

    async fn task(
        &self,
        title: &str,
        blocked_by: Vec<String>,
        write_scopes: Vec<String>,
    ) -> TeamTask {
        self.store
            .create_task(
                &self.run.root_session_id,
                "user",
                NewTask {
                    title: title.into(),
                    description: format!("执行任务：{title}"),
                    blocked_by,
                    write_scopes,
                },
            )
            .await
            .unwrap()
    }
}

async fn next_event(rx: &mut mpsc::Receiver<ChatEvent>, wanted: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = rx.recv().await {
            if let ChatEvent::SessionUpdated { session } = event {
                if session.meta["runEvent"]["kind"] == wanted {
                    return;
                }
            }
        }
        panic!("事件通道已关闭，未收到 {wanted}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mock_run_with_two_tasks_completes() {
    let fixture = Fixture::new(100_000, vec!["time_now".into()]).await;
    let a = fixture.task("现在几点", vec![], vec!["a".into()]).await;
    let b = fixture.task("任务乙", vec![], vec!["b".into()]).await;
    fixture
        .service
        .update_workflow(
            &fixture.run.root_session_id,
            fixture.run.workflow_id.as_deref().unwrap(),
            1,
            None,
            Some("export default async function () { return '新版'; }".into()),
        )
        .await
        .unwrap();
    let (tx, _rx) = mpsc::channel(256);
    let report = fixture
        .service
        .drive_run(&fixture.run.id, tx)
        .await
        .unwrap();
    assert_eq!(report.run.status, RunStatus::Completed);
    assert_eq!(report.run.round, 1);
    assert_eq!(report.tasks.completed, 2);
    assert!(matches!(report.run.spec, RunSpec::Workflow { ref source, .. } if source == SOURCE));
    assert!(report.run.spent_microusd >= 0);
    assert_eq!(report.run.reserved_microusd, 0);
    let teammates = fixture
        .store
        .list_teammates(&fixture.run.root_session_id)
        .await
        .unwrap();
    assert_eq!(teammates.len(), 2);
    let visible = fixture.store.visible_root_sessions().await.unwrap();
    assert_eq!(visible.len(), 1);
    for teammate in teammates {
        assert!(fixture
            .store
            .is_internal_session(&teammate.session_id)
            .await
            .unwrap());
        let messages = fixture
            .store
            .all_messages(&teammate.session_id)
            .await
            .unwrap();
        let message = messages
            .iter()
            .find(|message| message.role == Role::User)
            .unwrap();
        assert!(message.meta["taskId"] == a.id || message.meta["taskId"] == b.id);
        if message.meta["taskId"] == a.id {
            assert!(messages
                .iter()
                .any(|message| message.role == Role::Tool
                    && message.name.as_deref() == Some("time_now")));
        }
    }
    let status = fixture.service.status(&report.run.id).await.unwrap();
    assert!(status["run"]["result"].get("execution").is_none());
    let events = status["events"].as_array().unwrap();
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "run_started",
            "task_claimed",
            "task_claimed",
            "task_completed",
            "task_completed",
            "round_finished",
            "run_finished"
        ]
    );
    assert!(events
        .iter()
        .any(|event| event["payload"]["summary"] == "完成：现在几点，写范围 a"));
}

#[tokio::test]
async fn task_with_dependency_waits() {
    let fixture = Fixture::new(100_000, vec![]).await;
    let a = fixture.task("任务甲", vec![], vec![]).await;
    let b = fixture.task("任务乙", vec![a.id.clone()], vec![]).await;
    assert_eq!(b.status, TeamTaskStatus::Blocked);
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    let report = fixture
        .service
        .drive_run(&fixture.run.id, tx)
        .await
        .unwrap();
    assert_eq!(report.run.status, RunStatus::Completed);
    assert_eq!(report.run.round, 2);
    assert_eq!(report.tasks.completed, 2);
    let events = fixture
        .store
        .run_events_after(&report.run.id, 0)
        .await
        .unwrap();
    let claims: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "task_claimed")
        .collect();
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[0].payload["round"], 1);
    assert_eq!(claims[0].payload["task"]["id"], a.id);
    assert_eq!(claims[1].payload["round"], 2);
    assert_eq!(claims[1].payload["task"]["id"], b.id);
}

#[tokio::test]
async fn cancel_run_stops_and_marks_cancelled() {
    let fixture = Fixture::new(100_000, vec![]).await;
    let task = fixture.task("中止这个任务", vec![], vec![]).await;
    let (tx, mut rx) = mpsc::channel(128);
    let service = Arc::clone(&fixture.service);
    let id = fixture.run.id.clone();
    let drive = tokio::spawn(async move { service.drive_run(&id, tx).await });
    next_event(&mut rx, "task_claimed").await;
    fixture.service.cancel_run(&fixture.run.id).await.unwrap();
    let report = drive.await.unwrap().unwrap();
    assert_eq!(report.run.status, RunStatus::Cancelled);
    assert_eq!(report.run.reserved_microusd, 0);
    assert_eq!(
        fixture
            .store
            .get_task(&fixture.run.root_session_id, &task.id)
            .await
            .unwrap()
            .status,
        TeamTaskStatus::Cancelled
    );
    fixture.service.cancel_run(&fixture.run.id).await.unwrap();
    let events = fixture
        .store
        .run_events_after(&fixture.run.id, 0)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "run_finished")
            .count(),
        1
    );
}

#[tokio::test]
async fn duplicate_drive_run_conflicts() {
    let fixture = Fixture::new(100_000, vec![]).await;
    fixture.task("检查重复监督器", vec![], vec![]).await;
    let (tx, mut rx) = mpsc::channel(128);
    let service = Arc::clone(&fixture.service);
    let id = fixture.run.id.clone();
    let drive = tokio::spawn(async move { service.drive_run(&id, tx).await });
    next_event(&mut rx, "run_started").await;
    let (tx, _rx) = mpsc::channel(1);
    let error = fixture
        .service
        .drive_run(&fixture.run.id, tx)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Conflict(_)));
    assert_eq!(error.status_code(), 409);
    assert_eq!(
        drive.await.unwrap().unwrap().run.status,
        RunStatus::Completed
    );
}

#[tokio::test]
async fn budget_exhausted_fails_run() {
    let fixture = Fixture::new(1, vec![]).await;
    fixture.task("预算不足时保持待办", vec![], vec![]).await;
    let (tx, _rx) = mpsc::channel(16);
    let report = fixture
        .service
        .drive_run(&fixture.run.id, tx)
        .await
        .unwrap();
    assert_eq!(report.run.status, RunStatus::Failed);
    assert_eq!(report.run.reason_code.as_deref(), Some("budget_exhausted"));
    assert_eq!(report.run.spent_microusd, 0);
    assert_eq!(report.run.reserved_microusd, 0);
    assert_eq!(report.tasks.pending, 1);
    assert!(fixture
        .store
        .list_teammates(&fixture.run.root_session_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn overlapping_scopes_serialize_without_duplicate_sessions() {
    let fixture = Fixture::new(100_000, vec![]).await;
    fixture.task("任务甲", vec![], vec!["src".into()]).await;
    fixture
        .task("任务乙", vec![], vec!["src/lib.rs".into()])
        .await;
    let (tx, _rx) = mpsc::channel(1);
    let report = fixture
        .service
        .drive_run(&fixture.run.id, tx)
        .await
        .unwrap();
    assert_eq!(report.run.status, RunStatus::Completed);
    assert_eq!(report.run.round, 2);
    assert_eq!(
        fixture
            .store
            .list_teammates(&fixture.run.root_session_id)
            .await
            .unwrap()
            .len(),
        2
    );
}

/// 到期计划应当只生成一次运行，并推进 nextAt。
#[tokio::test]
async fn due_schedule_creates_run_once_and_advances() {
    let fixture = Fixture::new(1_000_000, vec!["time_now".to_owned()]).await;
    let root = fixture.run.root_session_id.clone();
    let workflow_id = fixture.run.workflow_id.clone().expect("工作流运行");
    let schedule = fixture
        .service
        .create_schedule(
            &root,
            lumen_store::orchestration::NewSchedule {
                workflow_id,
                cron: "*/5 * * * *".into(),
                timezone: "Asia/Shanghai".into(),
                input: serde_json::json!({}),
                next_at: "2020-01-01T00:00:00.000Z".into(),
            },
        )
        .await
        .unwrap();
    let tick = fixture.service.tick_schedules().await.unwrap();
    assert_eq!(tick.created.len(), 1, "到期计划应生成一次运行：{tick:?}");
    assert!(tick.failed.is_empty(), "不应有失败：{tick:?}");
    let updated = fixture
        .service
        .get_schedule(&root, &schedule.id)
        .await
        .unwrap();
    assert!(
        updated.next_at.as_str() > "2020-01-01T00:00:00.000Z",
        "nextAt 应前移，实际 {}",
        updated.next_at
    );
    // 再跑一次：同一次触发不应重复建运行（nextAt 已前移到未来）。
    let again = fixture.service.tick_schedules().await.unwrap();
    assert!(again.created.is_empty(), "重复调度不应再建运行：{again:?}");
}
