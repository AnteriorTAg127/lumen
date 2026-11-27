//! 多智能体编排的执行器（B 线实现）。设计见 `docs/features/agent-teams.md`。

mod supervisor;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use lumen_core::config::AppConfig;
use lumen_core::models::teams::{
    Run, RunSpec, RunStatus, Schedule, TeamTask, TeamTaskStatus, Workflow,
};
use lumen_core::models::{ApprovalMode, Session};
use lumen_core::{Error, Result};
use lumen_llm::resolve_model;
use lumen_store::orchestration::{NewRun, NewSchedule};
use lumen_store::teams::TaskFilter;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ApprovalHub;
use supervisor::{ActiveRun, CONFIG_EVENT};

/// 启动已有根会话下的工作流。缺省配置沿用根会话或应用设置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CreateRunRequest {
    pub workflow_id: String,
    pub input: Value,
    pub workspace_dir: Option<String>,
    pub max_rounds: u32,
    pub budget_microusd: i64,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub persona_id: Option<String>,
    pub allowed_tools: Vec<String>,
    pub approval_mode: ApprovalMode,
}

impl Default for CreateRunRequest {
    fn default() -> Self {
        Self {
            workflow_id: String::new(),
            input: Value::Null,
            workspace_dir: None,
            max_rounds: 16,
            budget_microusd: 1_000_000,
            provider_id: None,
            model_id: None,
            persona_id: None,
            allowed_tools: Vec::new(),
            approval_mode: ApprovalMode::ReadOnly,
        }
    }
}

impl CreateRunRequest {
    pub fn new(workflow_id: impl Into<String>) -> Self {
        Self {
            workflow_id: workflow_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskStats {
    pub total: usize,
    pub pending: usize,
    pub in_progress: usize,
    pub completed: usize,
    pub blocked: usize,
    pub failed: usize,
    pub cancelled: usize,
}

impl From<&[TeamTask]> for TaskStats {
    fn from(tasks: &[TeamTask]) -> Self {
        let mut stats = Self {
            total: tasks.len(),
            ..Self::default()
        };
        for task in tasks {
            *match task.status {
                TeamTaskStatus::Pending => &mut stats.pending,
                TeamTaskStatus::InProgress => &mut stats.in_progress,
                TeamTaskStatus::Completed => &mut stats.completed,
                TeamTaskStatus::Blocked => &mut stats.blocked,
                TeamTaskStatus::Failed => &mut stats.failed,
                TeamTaskStatus::Cancelled => &mut stats.cancelled,
            } += 1;
        }
        stats
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReport {
    pub run: Run,
    pub tasks: TaskStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Execution {
    provider_id: String,
    model_id: String,
    persona_id: String,
    allowed_tools: Vec<String>,
    approval_mode: ApprovalMode,
}

pub struct TeamService {
    store: Store,
    config: AppConfig,
    registry: Arc<ToolRegistry>,
    approvals: Arc<ApprovalHub>,
    active: Mutex<ActiveRuns>,
    // 仅串行化认领、冲突检查和状态变更；不持锁等待模型或审批。
    changes: tokio::sync::Mutex<()>,
    execution_slots: tokio::sync::Semaphore,
}

#[derive(Default)]
struct ActiveRuns {
    ids: HashSet<String>,
    controls: HashMap<String, Arc<ActiveRun>>,
}

impl TeamService {
    pub fn new(
        store: Store,
        config: AppConfig,
        registry: Arc<ToolRegistry>,
        approvals: Arc<ApprovalHub>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            config,
            registry,
            approvals,
            active: Mutex::new(ActiveRuns::default()),
            changes: tokio::sync::Mutex::new(()),
            execution_slots: tokio::sync::Semaphore::new(supervisor::ROUND_WIDTH),
        })
    }

    pub async fn create_root_session(&self, title: &str, workspace_dir: &str) -> Result<Session> {
        let mut root = Session::new(title);
        root.workspace_dir = Some(canonical_workspace(workspace_dir)?);
        self.store.create_session(root).await
    }

    pub async fn create_workflow(&self, root: &str, name: &str, source: &str) -> Result<Workflow> {
        self.store.create_workflow(root, name, source).await
    }

    pub async fn get_workflow(&self, root: &str, id: &str) -> Result<Workflow> {
        self.store.get_workflow(root, id).await
    }

    pub async fn list_workflows(&self, root: &str) -> Result<Vec<Workflow>> {
        self.store.list_workflows(root).await
    }

    pub async fn update_workflow(
        &self,
        root: &str,
        id: &str,
        expected_revision: i64,
        name: Option<String>,
        source: Option<String>,
    ) -> Result<Workflow> {
        self.store
            .update_workflow(root, id, expected_revision, name, source)
            .await
    }

    pub async fn create_schedule(&self, root: &str, input: NewSchedule) -> Result<Schedule> {
        self.store.create_schedule(root, input).await
    }

    pub async fn get_schedule(&self, root: &str, id: &str) -> Result<Schedule> {
        self.store.get_schedule(root, id).await
    }

    pub async fn list_schedules(&self, root: &str) -> Result<Vec<Schedule>> {
        self.store.list_schedules(root).await
    }

    pub async fn update_schedule(&self, edit: Schedule) -> Result<Schedule> {
        self.store.update_schedule(edit).await
    }

    pub async fn create_run(&self, root: &str, request: CreateRunRequest) -> Result<Run> {
        if request.max_rounds == 0 || request.budget_microusd < 0 {
            return Err(Error::bad_request("运行轮次或预算不合法"));
        }
        if request.approval_mode != ApprovalMode::ReadOnly {
            return Err(Error::bad_request("工作流只允许只读审批模式"));
        }
        let _changes = self.changes.lock().await;
        let workflow = self.store.get_workflow(root, &request.workflow_id).await?;
        let mut session = self.store.get_session(root).await?;
        let workspace = match (&session.workspace_dir, &request.workspace_dir) {
            (Some(current), requested) => {
                let current = canonical_workspace(current)?;
                if let Some(requested) = requested {
                    if canonical_workspace(requested)? != current {
                        return Err(Error::bad_request("运行工作区必须与根会话一致"));
                    }
                }
                current
            }
            (None, Some(requested)) => canonical_workspace(requested)?,
            (None, None) => return Err(Error::bad_request("根会话未配置工作区")),
        };
        let settings = self.store.app_settings().await?;
        let provider_id = request
            .provider_id
            .or_else(|| session.provider_id.clone())
            .or(settings.default_provider_id)
            .ok_or_else(|| Error::bad_request("未配置提供商"))?;
        let provider = self.store.get_provider(&provider_id).await?;
        let model_id = request
            .model_id
            .or_else(|| session.model_id.clone())
            .or(settings.default_model_id)
            .unwrap_or_default();
        let model = resolve_model(&provider, &model_id)?;
        let persona = match request
            .persona_id
            .or_else(|| session.persona_id.clone())
            .or(settings.default_persona_id)
        {
            Some(id) => self.store.get_persona(&id).await?,
            None => self.store.default_persona().await?,
        };
        if session.workspace_dir.is_none() {
            session.workspace_dir = Some(workspace.clone());
            self.store.update_session(session).await?;
        }
        let execution = Execution {
            provider_id,
            model_id: model.id,
            persona_id: persona.id,
            allowed_tools: request.allowed_tools,
            approval_mode: request.approval_mode,
        };
        let run = self
            .store
            .create_run(NewRun {
                root_session_id: root.to_owned(),
                workflow_id: Some(workflow.id),
                schedule_id: None,
                scheduled_at: None,
                workspace_dir: workspace,
                spec: RunSpec::Workflow {
                    source: workflow.source,
                    workflow_revision: workflow.revision,
                    input: request.input,
                },
                max_rounds: request.max_rounds,
                budget_microusd: request.budget_microusd,
            })
            .await?;
        // Store 的初始结果不可写；在入队事件中存快照，启动时再转入内部运行结果。
        self.store
            .append_run_event(&run.id, CONFIG_EVENT, serde_json::to_value(execution)?)
            .await?;
        Ok(run)
    }

    pub async fn list_runs(&self, root: &str, status: Option<RunStatus>) -> Result<Vec<Run>> {
        Ok(self
            .store
            .list_runs(root, status)
            .await?
            .into_iter()
            .map(public_run)
            .collect())
    }

    pub async fn status(&self, run_id: &str) -> Result<Value> {
        let _changes = self.changes.lock().await;
        let run = self.store.get_run(run_id).await?;
        let report = self.report(run).await?;
        let seq = self.store.latest_run_event_seq(run_id).await?;
        let events: Vec<_> = self
            .store
            .run_events_after(run_id, seq.saturating_sub(50).max(0))
            .await?
            .into_iter()
            .filter(|event| event.kind != CONFIG_EVENT)
            .collect();
        Ok(json!({
            "run": report.run,
            "tasks": report.tasks,
            "budget": self.store.run_budget_summary(run_id).await?,
            "events": events,
        }))
    }

    async fn tasks(&self, root: &str) -> Result<Vec<TeamTask>> {
        self.store.list_tasks(root, TaskFilter::default()).await
    }

    async fn report(&self, run: Run) -> Result<RunReport> {
        let tasks = TaskStats::from(self.tasks(&run.root_session_id).await?.as_slice());
        Ok(RunReport {
            run: public_run(run),
            tasks,
        })
    }
}

fn public_run(mut run: Run) -> Run {
    if let Some(Value::Object(result)) = &mut run.result {
        result.remove("execution");
        if result.is_empty() {
            run.result = None;
        }
    }
    run
}

fn canonical_workspace(path: &str) -> Result<String> {
    let path = Path::new(path)
        .canonicalize()
        .map_err(|_| Error::bad_request("运行工作区不可用"))?;
    if !path.is_dir() {
        return Err(Error::bad_request("运行工作区必须为目录"));
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::bad_request("运行工作区不是 UTF-8"))
}
