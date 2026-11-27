use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use lumen_core::events::ChatEvent;
use lumen_core::models::teams::{
    Run, RunSpec, RunStatus, TeamTask, TeamTaskStatus, Teammate, TeammateStatus,
};
use lumen_core::models::{
    ApprovalMode, MessageStatus, ModelSpec, ProviderKind, Role, Session, ToolSource,
};
use lumen_core::{Error, Result};
use lumen_store::orchestration::RunUpdate;
use lumen_store::teams::{NewTeammate, TaskChange};
use lumen_tools::ToolRegistry;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};

use crate::{AgentService, TurnOutcome, TurnRequest};

use super::{canonical_workspace, Execution, RunReport, TeamService};

pub(super) const CONFIG_EVENT: &str = "run_configured";
pub(super) const ROUND_WIDTH: usize = 4;
const TURN_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct ActiveRun {
    cancel: Arc<AtomicBool>,
    changed: Notify,
    done: AtomicBool,
    finished: Notify,
}

impl ActiveRun {
    fn request_stop(&self) {
        self.cancel.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    async fn stopping(&self) {
        loop {
            let notified = self.changed.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    async fn wait_finished(&self) {
        loop {
            let notified = self.finished.notified();
            if self.done.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

struct DriveGuard<'a> {
    service: &'a TeamService,
    run_id: &'a str,
    control: Arc<ActiveRun>,
}

impl Drop for DriveGuard<'_> {
    fn drop(&mut self) {
        let mut active = self.service.active.lock();
        active.ids.remove(self.run_id);
        active.controls.remove(self.run_id);
        self.control.done.store(true, Ordering::Release);
        self.control.finished.notify_waiters();
    }
}

struct Supervisor<'a> {
    service: &'a TeamService,
    control: &'a ActiveRun,
    root: Session,
    sink: mpsc::Sender<ChatEvent>,
}

struct Work {
    task: TeamTask,
    teammate: Teammate,
    session: Session,
    reserved: i64,
}

#[derive(Deserialize)]
struct TaskResult {
    status: TaskResultStatus,
    summary: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaskResultStatus {
    Completed,
    Failed,
}

impl TeamService {
    /// 推进运行。持久事件是权威记录，断开的订阅不会中止执行。
    pub async fn drive_run(
        &self,
        run_id: &str,
        sink: mpsc::Sender<ChatEvent>,
    ) -> Result<RunReport> {
        let control = Arc::new(ActiveRun::default());
        {
            let mut active = self.active.lock();
            if !active.ids.insert(run_id.to_owned()) {
                return Err(Error::conflict("运行已有监督器"));
            }
            active
                .controls
                .insert(run_id.to_owned(), Arc::clone(&control));
        }
        let _guard = DriveGuard {
            service: self,
            run_id,
            control: Arc::clone(&control),
        };
        let changes = self.changes.lock().await;
        let run = self.store.get_run(run_id).await?;
        let root = self.store.get_session(&run.root_session_id).await?;
        let supervisor = Supervisor {
            service: self,
            control: &control,
            root,
            sink,
        };
        if run.status.is_terminal() {
            return self.report(run).await;
        }
        if control.is_cancelled() {
            return supervisor
                .finish(run, RunStatus::Cancelled, Some("cancelled"))
                .await;
        }
        if run.status == RunStatus::Running {
            // 未提交的副作用不可安全重放。中断的运行不自动重启。
            self.cleanup(&run, false).await?;
            return supervisor
                .finish(run, RunStatus::Failed, Some("interrupted"))
                .await;
        }
        let events = self.store.run_events_after(run_id, 0).await?;
        let config = events
            .into_iter()
            .find(|event| event.kind == CONFIG_EVENT)
            .ok_or_else(|| Error::conflict("运行缺少执行配置"))?;
        let execution: Execution = serde_json::from_value(config.payload)?;
        let run = update(
            self,
            &run,
            RunStatus::Running,
            0,
            Some(json!({ "execution": execution })),
            None,
        )
        .await?;
        supervisor
            .event(&run, "run_started", json!({"round": 0}))
            .await?;
        drop(changes);
        match supervisor.run(run_id, &execution).await {
            Ok(report) => Ok(report),
            Err(error) => {
                // 基础设施失败也结束运行，原错误仍返回给调用方。
                let _changes = self.changes.lock().await;
                let run = self.store.get_run(run_id).await?;
                if !run.status.is_terminal() {
                    let cancelled = control.is_cancelled();
                    self.cleanup(&run, cancelled).await?;
                    if cancelled {
                        return supervisor
                            .finish(run, RunStatus::Cancelled, Some("cancelled"))
                            .await;
                    }
                    supervisor
                        .finish(run, RunStatus::Failed, Some("supervisor_error"))
                        .await?;
                }
                Err(error)
            }
        }
    }

    /// 幂等停止。等待监督器处理进行中的回合后，再确认持久终态。
    pub async fn cancel_run(&self, run_id: &str) -> Result<()> {
        let control = self.active.lock().controls.get(run_id).cloned();
        if let Some(control) = control {
            control.request_stop();
            let run = self.store.get_run(run_id).await?;
            for teammate in self.run_teammates(&run).await? {
                self.approvals.cancel_session(&teammate.session_id);
            }
            control.wait_finished().await;
        }
        let _changes = self.changes.lock().await;
        let run = self.store.get_run(run_id).await?;
        if !run.status.is_terminal() {
            self.cleanup(&run, true).await?;
            let stats = super::TaskStats::from(self.tasks(&run.root_session_id).await?.as_slice());
            let mut result = run.result.clone().unwrap_or_else(|| json!({}));
            result["tasks"] = serde_json::to_value(stats)?;
            let run = update(
                self,
                &run,
                RunStatus::Cancelled,
                run.round,
                Some(result),
                Some("cancelled"),
            )
            .await?;
            self.store
                .append_run_event(
                    run_id,
                    "run_finished",
                    json!({"run": super::public_run(run)}),
                )
                .await?;
        }
        Ok(())
    }

    async fn run_teammates(&self, run: &Run) -> Result<Vec<Teammate>> {
        Ok(self
            .store
            .list_teammates(&run.root_session_id)
            .await?
            .into_iter()
            .filter(|teammate| teammate.run_id == run.id)
            .collect())
    }

    async fn cleanup(&self, run: &Run, cancelled: bool) -> Result<()> {
        for teammate in self.run_teammates(run).await? {
            if teammate.status != TeammateStatus::Running {
                continue;
            }
            self.approvals.cancel_session(&teammate.session_id);
            self.close_streams(&teammate.session_id, cancelled).await?;
            for task in self
                .store
                .list_tasks(
                    &run.root_session_id,
                    lumen_store::teams::TaskFilter {
                        status: Some(TeamTaskStatus::InProgress),
                        owner: Some(teammate.id.clone()),
                    },
                )
                .await?
            {
                self.change_task(
                    &task,
                    if cancelled {
                        TaskChange::Cancel
                    } else {
                        TaskChange::Fail
                    },
                )
                .await?;
            }
            self.store
                .update_teammate_status(
                    &teammate.id,
                    if cancelled {
                        TeammateStatus::Inactive
                    } else {
                        TeammateStatus::Failed
                    },
                )
                .await?;
        }
        if run.reserved_microusd > 0 {
            // 账本只保存聚合预占；无法确认费用的中断回合按预占计费。
            self.store
                .settle_budget(&run.id, if cancelled { 0 } else { run.reserved_microusd })
                .await?;
        }
        Ok(())
    }

    async fn close_streams(&self, session_id: &str, cancelled: bool) -> Result<()> {
        for mut message in self.store.all_messages(session_id).await? {
            if message.status == MessageStatus::Streaming {
                message.status = if cancelled {
                    MessageStatus::Cancelled
                } else {
                    MessageStatus::Error
                };
                message.error = (!cancelled).then(|| "队友回合中断".to_owned());
                self.store.update_message(message).await?;
            }
        }
        Ok(())
    }

    async fn change_task(&self, task: &TeamTask, change: TaskChange) -> Result<TeamTask> {
        let mut current = task.clone();
        for attempt in 1..=3 {
            let update = self
                .store
                .update_task_status(
                    &current.root_session_id,
                    &current.id,
                    current.revision,
                    "system",
                    change.clone(),
                )
                .await;
            match update {
                Err(err @ Error::Conflict(_)) if attempt < 3 => {
                    let latest = self
                        .store
                        .get_task(&current.root_session_id, &current.id)
                        .await?;
                    // 只重试版本冲突，不夺取已被另一个操作者重新认领的任务。
                    if latest.revision == current.revision
                        || latest.status != task.status
                        || latest.owner != task.owner
                    {
                        return Err(err);
                    }
                    current = latest;
                }
                outcome => return outcome,
            }
        }
        unreachable!("最后一次 CAS 必定返回")
    }
}

impl Supervisor<'_> {
    async fn run(&self, id: &str, execution: &Execution) -> Result<RunReport> {
        let service = self.service;
        let provider = service.store.get_provider(&execution.provider_id).await?;
        let model = provider
            .model(&execution.model_id)
            .ok_or_else(|| Error::bad_request("运行快照中的模型已不可用"))?;
        let persona = service.store.get_persona(&execution.persona_id).await?;
        let settings = service.store.app_settings().await?;
        // 现有普通回合没有逐模型调用闸门；先一次预占整个工具循环的上界。
        let reservation = estimate_budget(model, persona.max_tokens, settings.max_turn_steps);
        let mut no_progress = 0;
        loop {
            let changes = service.changes.lock().await;
            let run = service.store.get_run(id).await?;
            if self.control.is_cancelled() {
                service.cleanup(&run, true).await?;
                return self
                    .finish(run, RunStatus::Cancelled, Some("cancelled"))
                    .await;
            }
            let current_root = service.store.get_session(&run.root_session_id).await?;
            if !matches!(current_root.workspace_dir.as_deref().map(canonical_workspace), Some(Ok(path)) if path == run.workspace_dir)
                || !matches!(canonical_workspace(&run.workspace_dir), Ok(path) if path == run.workspace_dir)
            {
                return self
                    .finish(run, RunStatus::Failed, Some("workspace_unavailable"))
                    .await;
            }
            let tasks = service.tasks(&run.root_session_id).await?;
            if tasks
                .iter()
                .all(|task| task.status == TeamTaskStatus::Completed)
            {
                return self.finish(run, RunStatus::Completed, None).await;
            }
            if tasks
                .iter()
                .any(|task| task.status == TeamTaskStatus::Failed)
            {
                return self
                    .finish(run, RunStatus::Failed, Some("task_failed"))
                    .await;
            }
            if run.round >= run.max_rounds {
                return self
                    .finish(run, RunStatus::Failed, Some("round_limit"))
                    .await;
            }
            let mut work = Vec::new();
            let mut budget_exhausted = false;
            let round = run.round + 1;
            // 快照本轮就绪集：本轮完成的依赖仅在下一轮生效。
            for task in tasks
                .into_iter()
                .filter(|task| task.status == TeamTaskStatus::Pending)
            {
                if work.len() == service.round_width() || self.control.is_cancelled() {
                    break;
                }
                if !service.store.reserve_budget(id, reservation).await? {
                    // 现有并行预占可能会退还余额；等当轮结算，再判断是否耗尽。
                    budget_exhausted = work.is_empty();
                    break;
                }
                if let Some(next) = self.claim(&run, task, execution, reservation).await? {
                    self.event(
                        &run,
                        "task_claimed",
                        json!({"round": round,"task": next.task,"teammateId": next.teammate.id}),
                    )
                    .await?;
                    work.push(next);
                } else {
                    service.store.release_budget(id, reservation).await?;
                }
            }
            if budget_exhausted {
                let run = service.store.get_run(id).await?;
                return self
                    .finish(run, RunStatus::Failed, Some("budget_exhausted"))
                    .await;
            }
            drop(changes);

            let ran_tasks = !work.is_empty();
            let results =
                join_all(work.into_iter().map(|item| {
                    self.execute(&run, item, provider.kind == ProviderKind::Mock, round)
                }))
                .await;
            for result in results {
                result?;
            }

            let _changes = service.changes.lock().await;
            let run = service.store.get_run(id).await?;
            let advanced = update(
                service,
                &run,
                RunStatus::Running,
                round,
                run.result.clone(),
                None,
            )
            .await?;
            let stats =
                super::TaskStats::from(service.tasks(&run.root_session_id).await?.as_slice());
            self.event(
                &advanced,
                "round_finished",
                json!({"round": round,"tasks": stats}),
            )
            .await?;
            if self.control.is_cancelled() {
                return self
                    .finish(advanced, RunStatus::Cancelled, Some("cancelled"))
                    .await;
            }
            if ran_tasks {
                no_progress = 0;
            } else {
                no_progress += 1;
            }
            if no_progress >= 3 {
                return self
                    .finish(advanced, RunStatus::Failed, Some("tasks_blocked"))
                    .await;
            }
            drop(_changes);
            if !ran_tasks {
                tokio::select! {
                    _ = self.control.stopping() => {},
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {},
                }
            }
        }
    }

    async fn claim(
        &self,
        run: &Run,
        task: TeamTask,
        execution: &Execution,
        reserved: i64,
    ) -> Result<Option<Work>> {
        let service = self.service;
        // 只复用本次运行内未启用、且与该任务绑定的子会话。
        let marker = format!("任务 {}", task.id);
        let previous = service
            .run_teammates(run)
            .await?
            .into_iter()
            .find(|teammate| {
                teammate.description == marker && teammate.status == TeammateStatus::Inactive
            });
        let (teammate, mut session) = if let Some(previous) = previous {
            let teammate = service
                .store
                .update_teammate_status(&previous.id, TeammateStatus::Running)
                .await?;
            let session = service.store.get_session(&teammate.session_id).await?;
            (teammate, session)
        } else {
            service
                .store
                .create_teammate_with_session(NewTeammate {
                    run_id: run.id.clone(),
                    parent_id: None,
                    name: format!("任务队友 {}", task.id),
                    description: marker,
                    task_excerpt: task.title.clone(),
                    provider_id: execution.provider_id.clone(),
                    model_id: execution.model_id.clone(),
                    allowed_tools: execution.allowed_tools.clone(),
                    approval_mode: execution.approval_mode,
                })
                .await?
        };
        let task = match service
            .change_task(
                &task,
                TaskChange::Claim {
                    owner: teammate.id.clone(),
                },
            )
            .await
        {
            Ok(task) => task,
            Err(error @ Error::Conflict(_)) => {
                let current = service
                    .store
                    .get_task(&task.root_session_id, &task.id)
                    .await?;
                if current.status == TeamTaskStatus::Pending {
                    return Err(error);
                }
                service
                    .store
                    .update_teammate_status(&teammate.id, TeammateStatus::Inactive)
                    .await?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if service
            .store
            .task_scope_conflicts(&run.root_session_id)
            .await?
            .iter()
            .any(|conflict| conflict.task_id == task.id)
        {
            service.change_task(&task, TaskChange::Release).await?;
            service
                .store
                .update_teammate_status(&teammate.id, TeammateStatus::Inactive)
                .await?;
            return Ok(None);
        }
        if session.persona_id.as_ref() != Some(&execution.persona_id) {
            session.persona_id = Some(execution.persona_id.clone());
            session = service.store.update_session(session).await?;
        }
        Ok(Some(Work {
            task,
            teammate,
            session,
            reserved,
        }))
    }

    async fn execute(&self, run: &Run, work: Work, mock: bool, round: u32) -> Result<()> {
        let service = self.service;
        let mut registry = ToolRegistry::new();
        // 同时过滤展示与实际调用，空白名单不回退为全部工具。
        for name in &work.teammate.allowed_tools {
            if let Some(tool) = service.registry.get(name) {
                let spec = tool.spec();
                if matches!(spec.source, ToolSource::Builtin)
                    && spec.read_only
                    && matches!(
                        name.as_str(),
                        "fs_read" | "fs_list" | "fs_glob" | "fs_grep" | "time_now"
                    )
                {
                    registry.register(tool);
                }
            }
        }
        let agent = AgentService {
            store: service.store.clone(),
            config: service.config.clone(),
            registry,
            approvals: Arc::clone(&service.approvals),
            knowledge: Arc::new(std::sync::OnceLock::new()),
        };
        let scopes = if work.task.write_scopes.is_empty() {
            "（无）".to_owned()
        } else {
            work.task.write_scopes.join("、")
        };
        let input = match &run.spec {
            RunSpec::Workflow { input, .. } if !input.is_null() => format!("\n运行输入：{input}"),
            _ => String::new(),
        };
        let mut request = TurnRequest::new(&work.session.id, format!(
            "【任务 {}】{}\n\n{}\n写范围：{scopes}{input}\n完成后只返回 JSON：{{\"status\":\"completed\" 或 \"failed\",\"summary\":\"简明结论\"}}。",
            work.task.id, work.task.title, work.task.description,
        ));
        request.provider_id = Some(work.teammate.provider_id.clone());
        request.model_id = Some(work.teammate.model_id.clone());
        request.persona_id = work.session.persona_id.clone();
        request.approval_mode = if work.teammate.approval_mode == ApprovalMode::Auto {
            ApprovalMode::ReadOnly
        } else {
            work.teammate.approval_mode
        };
        request.cancel = Some(Arc::clone(&self.control.cancel));
        let result = tokio::select! {
            biased;
            _ = self.control.stopping() => Ok(None),
            permit = service.execution_slots.acquire() => {
                let _permit = permit.map_err(|_| Error::internal("编排执行槽已关闭"))?;
                self.turn(&agent, request, run, &work).await
            }
        };
        let _changes = service.changes.lock().await;
        let cancelled =
            self.control.is_cancelled() || matches!(&result, Ok(Some(outcome)) if outcome.canceled);
        let (actual, budget_overrun, status, summary) = match result {
            Ok(Some(outcome)) if !cancelled => {
                let actual = (outcome.usage.cost_usd * 1_000_000.0).round() as i64;
                let overrun = actual > work.reserved;
                let message = service.store.get_message(&outcome.message_id).await?;
                let report = if message.status != MessageStatus::Complete {
                    TaskResult {
                        status: TaskResultStatus::Failed,
                        summary: "队友消息未成功完成".into(),
                    }
                } else if overrun {
                    TaskResult {
                        status: TaskResultStatus::Failed,
                        summary: "实际费用超过预占上界".into(),
                    }
                } else if mock {
                    TaskResult {
                        status: TaskResultStatus::Completed,
                        summary: format!("完成：{}，写范围 {scopes}", work.task.title),
                    }
                } else {
                    parse_report(&message.text()).unwrap_or_else(|| TaskResult {
                        status: TaskResultStatus::Failed,
                        summary: "队友未返回有效的结构化报告".into(),
                    })
                };
                (
                    actual.max(0).min(work.reserved),
                    overrun,
                    Some(report.status),
                    report.summary,
                )
            }
            Ok(Some(outcome)) => (
                (outcome.usage.cost_usd * 1_000_000.0)
                    .round()
                    .clamp(0.0, work.reserved as f64) as i64,
                false,
                None,
                "运行已取消".into(),
            ),
            Ok(None) => (0, false, None, "运行已取消".into()),
            Err(error) => (
                work.reserved,
                false,
                Some(TaskResultStatus::Failed),
                error.to_string(),
            ),
        };
        if cancelled || status.is_none() {
            service.approvals.cancel_session(&work.session.id);
            service.close_streams(&work.session.id, true).await?;
        }
        service
            .store
            .settle_budget_reservation(&run.id, work.reserved, actual)
            .await?;
        let (change, teammate_status, kind) = match status {
            _ if cancelled => (
                TaskChange::Cancel,
                TeammateStatus::Inactive,
                "task_cancelled",
            ),
            Some(TaskResultStatus::Completed) => (
                TaskChange::Complete,
                TeammateStatus::Inactive,
                "task_completed",
            ),
            _ => (TaskChange::Fail, TeammateStatus::Failed, "task_failed"),
        };
        let task = service.change_task(&work.task, change).await?;
        service
            .store
            .update_teammate_status(&work.teammate.id, teammate_status)
            .await?;
        self.event(run, kind, json!({"round": round,"task": task,"teammateId": work.teammate.id,"summary": summary,"costMicrousd": actual,"budgetOverrun": budget_overrun})).await
    }

    async fn turn(
        &self,
        agent: &AgentService,
        request: TurnRequest,
        run: &Run,
        work: &Work,
    ) -> Result<Option<TurnOutcome>> {
        let (tx, mut rx) = mpsc::channel(64);
        let turn = agent.run_turn(request, tx);
        tokio::pin!(turn);
        let outcome = tokio::time::timeout(TURN_TIMEOUT, async {
            loop {
                tokio::select! {
                    biased;
                    _ = self.control.stopping() => return Ok(None),
                    Some(event) = rx.recv() => self.turn_event(run, work, event).await?,
                    outcome = &mut turn => return outcome.map(Some),
                }
            }
        })
        .await;
        while let Ok(event) = rx.try_recv() {
            self.turn_event(run, work, event).await?;
        }
        match outcome {
            Ok(outcome) => outcome,
            Err(_) => {
                self.service.approvals.cancel_session(&work.session.id);
                self.service.close_streams(&work.session.id, false).await?;
                Err(Error::provider("队友回合超时"))
            }
        }
    }

    async fn turn_event(&self, run: &Run, work: &Work, mut event: ChatEvent) -> Result<()> {
        if let ChatEvent::TurnStarted {
            user_message: Some(message),
            ..
        } = &mut event
        {
            message.meta =
                json!({"runId": run.id,"taskId": work.task.id,"teammateId": work.teammate.id});
            self.service.store.update_message(message.clone()).await?;
        } else if let ChatEvent::MessageCreated { message } = &mut event {
            if message.role == Role::User {
                message.meta =
                    json!({"runId": run.id,"taskId": work.task.id,"teammateId": work.teammate.id});
                self.service.store.update_message(message.clone()).await?;
            }
        }
        // 文本/推理增量只在持久层有价值：逐帧包一层 SessionUpdated 会把 SSE 灌爆
        // （一趟三任务的运行能产出几百帧）。这里只转发结构性事件。
        if !matches!(
            event.name(),
            "turn_started"
                | "turn_finished"
                | "message_created"
                | "tool_started"
                | "tool_finished"
                | "approval_required"
                | "approval_resolved"
                | "error"
        ) {
            return Ok(());
        }
        let mut session = work.session.clone();
        session.meta = json!({"runId": run.id,"teammateId": work.teammate.id,"taskId": work.task.id,"event": event});
        let _ = self.sink.try_send(ChatEvent::SessionUpdated { session });
        Ok(())
    }

    async fn event(&self, run: &Run, kind: &str, payload: Value) -> Result<()> {
        let event = self
            .service
            .store
            .append_run_event(&run.id, kind, payload)
            .await?;
        let mut session = self.root.clone();
        session.meta = json!({"runId": run.id,"status": run.status,"runEvent": event});
        let _ = self.sink.try_send(ChatEvent::SessionUpdated { session });
        Ok(())
    }

    async fn finish(&self, run: Run, status: RunStatus, reason: Option<&str>) -> Result<RunReport> {
        let tasks =
            super::TaskStats::from(self.service.tasks(&run.root_session_id).await?.as_slice());
        let mut result = run.result.clone().unwrap_or_else(|| json!({}));
        result["tasks"] = serde_json::to_value(&tasks)?;
        let run = update(self.service, &run, status, run.round, Some(result), reason).await?;
        self.event(
            &run,
            "run_finished",
            json!({"run": super::public_run(run.clone())}),
        )
        .await?;
        Ok(RunReport {
            run: super::public_run(run),
            tasks,
        })
    }
}

async fn update(
    service: &TeamService,
    run: &Run,
    status: RunStatus,
    round: u32,
    result: Option<Value>,
    reason: Option<&str>,
) -> Result<Run> {
    service
        .store
        .update_run(
            &run.id,
            RunUpdate {
                expected_status: run.status,
                expected_round: run.round,
                status,
                round,
                result,
                reason_code: reason.map(str::to_owned),
            },
        )
        .await
}

fn parse_report(text: &str) -> Option<TaskResult> {
    let text = text.trim();
    let body = text
        .strip_prefix("```json")
        .and_then(|text| text.strip_suffix("```"))
        .unwrap_or(text);
    let report: TaskResult = serde_json::from_str(body).ok()?;
    (!report.summary.trim().is_empty() && report.summary.len() <= 8192).then_some(report)
}

fn estimate_budget(model: &ModelSpec, persona_output: u32, steps: u32) -> i64 {
    let input_price = model
        .price_in
        .max(model.price_cache_read)
        .max(model.price_cache_write);
    let output = persona_output.max(model.max_output);
    let per_call =
        f64::from(model.context_window) * input_price + f64::from(output) * model.price_out;
    if per_call.is_finite() && per_call > 0.0 {
        (per_call * f64::from(steps.clamp(1, 64))).ceil() as i64
    } else {
        2000
    }
}
