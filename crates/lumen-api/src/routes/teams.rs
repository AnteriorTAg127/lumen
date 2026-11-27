//! 多智能体编排 API。

use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::{
    extract::{
        rejection::{JsonRejection, PathRejection, QueryRejection},
        Path, Query, State,
    },
    http::header,
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use lumen_core::{
    events::ChatEvent,
    models::{teams::*, Session},
};
use lumen_store::{
    orchestration::NewSchedule,
    teams::{NewTask, TaskChange, TaskFilter},
    Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{
    error::{ApiError, ApiResult, IntoApi},
    sse,
    state::AppState,
    util,
};

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/workflows", get(list_workflows).post(create_workflow))
        .route("/workflows/{id}", get(get_workflow).patch(update_workflow))
        .route(
            "/schedules",
            get(list_schedules)
                .post(create_schedule)
                .patch(update_schedule),
        )
        .route("/teams/roots", post(create_root))
        .route("/teams/runs", get(list_runs).post(create_run))
        .route("/teams/runs/{id}", get(run_status))
        .route("/teams/runs/{id}/start", post(start_run))
        .route("/teams/runs/{id}/cancel", post(cancel_run))
        .route("/teams/runs/{id}/tasks", get(run_tasks))
        .route("/teams/runs/{id}/events", get(run_events))
        .route("/teams/runs/{id}/mailbox", get(run_mailbox))
        .route("/teams/tasks", get(list_tasks).post(create_task))
        .route("/teams/tasks/{id}", get(get_task).patch(update_task))
        .route(
            "/teams/tasks/{id}/dependencies",
            get(task_dependencies).post(add_dependency),
        )
        .route("/teams/tasks/conflicts", get(task_conflicts))
        .route("/teammates", get(list_teammates))
        .route("/teammates/{id}", get(get_teammate))
}

pub(super) fn query<T>(result: Result<Query<T>, QueryRejection>) -> ApiResult<T> {
    result
        .map(|Query(value)| value)
        .map_err(|error| ApiError::bad_request("查询参数无效").with_detail(error.body_text()))
}

pub(super) fn path<T>(result: Result<Path<T>, PathRejection>) -> ApiResult<T> {
    result
        .map(|Path(value)| value)
        .map_err(|error| ApiError::bad_request("路径参数无效").with_detail(error.body_text()))
}

pub(super) fn body<T>(result: Result<Json<T>, JsonRejection>) -> ApiResult<T> {
    result
        .map(|Json(value)| value)
        .map_err(|error| ApiError::bad_request("JSON 请求体无效").with_detail(error.body_text()))
}

fn root(query: Option<&str>, body: Option<&str>) -> ApiResult<Option<String>> {
    let query = query.map(|v| util::required(Some(v), "root")).transpose()?;
    let body = body
        .map(|v| util::required(Some(v), "rootSessionId"))
        .transpose()?;
    if let (Some(a), Some(b)) = (&query, &body) {
        if a != b {
            return Err(ApiError::bad_request("查询和请求体的根会话不一致"));
        }
    }
    Ok(query.or(body))
}

fn require_root(query: Option<&str>, body: Option<&str>) -> ApiResult<String> {
    root(query, body)?
        .ok_or_else(|| ApiError::bad_request("缺少根会话：请传 root 或 rootSessionId"))
}

/// Store 的单条读取需要根会话；路径中的全局唯一主键可解析所属根。
async fn detail_root(
    store: &Store,
    id: &str,
    root: Option<String>,
    resource: RootResource,
) -> ApiResult<String> {
    if let Some(root) = root {
        return Ok(root);
    }
    let (sql, label) = match resource {
        RootResource::Workflow => (
            "SELECT root_session_id FROM workflows WHERE id = ?1",
            "工作流",
        ),
        RootResource::Task => (
            "SELECT root_session_id FROM team_tasks WHERE id = ?1",
            "任务",
        ),
    };
    let id = id.to_owned();
    store
        .call(move |conn| {
            let mut stmt = conn
                .prepare(sql)
                .map_err(|_| lumen_core::Error::internal("准备根会话查询失败"))?;
            let mut rows = stmt
                .query([&id])
                .map_err(|_| lumen_core::Error::internal("查询根会话失败"))?;
            let row = rows
                .next()
                .map_err(|_| lumen_core::Error::internal("读取根会话失败"))?
                .ok_or_else(|| lumen_core::Error::not_found(format!("{label} {id}")))?;
            row.get(0)
                .map_err(|_| lumen_core::Error::internal("读取根会话标识失败"))
        })
        .await
        .api()
}

#[derive(Clone, Copy)]
enum RootResource {
    Workflow,
    Task,
}

#[derive(Deserialize)]
struct RootQuery {
    root: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRoot {
    title: String,
    workspace_dir: String,
}

async fn create_root(
    State(s): State<Arc<AppState>>,
    input: Result<Json<CreateRoot>, JsonRejection>,
) -> ApiResult<Json<Session>> {
    let input = body(input)?;
    let title = util::required(Some(&input.title), "title")?;
    let workspace = util::required(Some(&input.workspace_dir), "workspaceDir")?;
    let workspace = util::resolve_workspace(&s.config, Some(&workspace)).api()?;
    let workspace = workspace
        .to_str()
        .ok_or_else(|| ApiError::bad_request("工作区路径不是 UTF-8"))?;
    Ok(Json(
        s.teams.create_root_session(&title, workspace).await.api()?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateWorkflow {
    root_session_id: Option<String>,
    name: String,
    source: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateWorkflow {
    root_session_id: Option<String>,
    expected_revision: i64,
    name: Option<String>,
    source: Option<String>,
}

async fn list_workflows(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Workflow>>> {
    let root = require_root(query(q)?.root.as_deref(), None)?;
    Ok(Json(s.teams.list_workflows(&root).await.api()?))
}

async fn create_workflow(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<CreateWorkflow>, JsonRejection>,
) -> ApiResult<Json<Workflow>> {
    let input = body(input)?;
    let root = require_root(query(q)?.root.as_deref(), input.root_session_id.as_deref())?;
    Ok(Json(
        s.teams
            .create_workflow(&root, &input.name, &input.source)
            .await
            .api()?,
    ))
}

async fn get_workflow(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<Workflow>> {
    let id = path(id)?;
    let root = detail_root(
        &s.store,
        &id,
        root(query(q)?.root.as_deref(), None)?,
        RootResource::Workflow,
    )
    .await?;
    Ok(Json(s.teams.get_workflow(&root, &id).await.api()?))
}

fn revision(value: i64) -> ApiResult<i64> {
    if value < 1 {
        return Err(ApiError::bad_request("版本号必须为正整数"));
    }
    Ok(value)
}

async fn update_workflow(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<UpdateWorkflow>, JsonRejection>,
) -> ApiResult<Json<Workflow>> {
    let id = path(id)?;
    let input = body(input)?;
    let root = detail_root(
        &s.store,
        &id,
        root(query(q)?.root.as_deref(), input.root_session_id.as_deref())?,
        RootResource::Workflow,
    )
    .await?;
    Ok(Json(
        s.teams
            .update_workflow(
                &root,
                &id,
                revision(input.expected_revision)?,
                input.name,
                input.source,
            )
            .await
            .api()?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSchedule {
    root_session_id: Option<String>,
    workflow_id: String,
    cron: String,
    timezone: String,
    #[serde(default)]
    input: Value,
    next_at: String,
}

async fn list_schedules(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Schedule>>> {
    let root = require_root(query(q)?.root.as_deref(), None)?;
    Ok(Json(s.teams.list_schedules(&root).await.api()?))
}

async fn create_schedule(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<CreateSchedule>, JsonRejection>,
) -> ApiResult<Json<Schedule>> {
    let input = body(input)?;
    let root = require_root(query(q)?.root.as_deref(), input.root_session_id.as_deref())?;
    Ok(Json(
        s.teams
            .create_schedule(
                &root,
                NewSchedule {
                    workflow_id: input.workflow_id,
                    cron: input.cron,
                    timezone: input.timezone,
                    input: input.input,
                    next_at: input.next_at,
                },
            )
            .await
            .api()?,
    ))
}

async fn update_schedule(
    State(s): State<Arc<AppState>>,
    input: Result<Json<Schedule>, JsonRejection>,
) -> ApiResult<Json<Schedule>> {
    let input = body(input)?;
    revision(input.revision)?;
    Ok(Json(s.teams.update_schedule(input).await.api()?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRun {
    root_session_id: Option<String>,
    #[serde(flatten)]
    request: lumen_agent::teams::CreateRunRequest,
}

#[derive(Deserialize)]
struct RunQuery {
    root: Option<String>,
    status: Option<RunStatus>,
}

async fn create_run(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<CreateRun>, JsonRejection>,
) -> ApiResult<Json<Run>> {
    let CreateRun {
        root_session_id,
        mut request,
    } = body(input)?;
    let root = require_root(query(q)?.root.as_deref(), root_session_id.as_deref())?;
    request.workflow_id = util::required(Some(&request.workflow_id), "workflowId")?;
    if let Some(raw) = request.workspace_dir.as_deref() {
        let raw = util::required(Some(raw), "workspaceDir")?;
        let path = util::resolve_workspace(&s.config, Some(&raw)).api()?;
        request.workspace_dir = Some(
            path.into_os_string()
                .into_string()
                .map_err(|_| ApiError::bad_request("工作区路径不是 UTF-8"))?,
        );
    }
    Ok(Json(s.teams.create_run(&root, request).await.api()?))
}

async fn list_runs(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RunQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Run>>> {
    let q = query(q)?;
    let root = require_root(q.root.as_deref(), None)?;
    Ok(Json(s.teams.list_runs(&root, q.status).await.api()?))
}

async fn run_status(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let id = path(id)?;
    Ok(Json(s.teams.status(&id).await.api()?))
}

struct RunStream {
    state: Arc<AppState>,
    id: String,
}

impl Drop for RunStream {
    fn drop(&mut self) {
        self.state
            .team_streams
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.id);
    }
}

async fn start_run(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Response> {
    let id = path(id)?;
    // 先查持久记录，使未知 ID 在流建立前返回标准 HTTP 404。
    let run = s.store.get_run(&id).await.api()?;
    if !s
        .team_streams
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert(id.clone())
    {
        return Err(ApiError::conflict("运行已有编排事件流"));
    }
    let guard = RunStream { state: s, id };
    let (client, mut output) = mpsc::channel(128);
    tokio::spawn(drive_stream(guard, run, client));
    let stream = async_stream::stream! {
        loop {
            match tokio::time::timeout(Duration::from_secs(sse::HEARTBEAT_SECS), output.recv()).await {
                Ok(Some(frame)) => yield Ok::<_, std::convert::Infallible>(frame),
                Ok(None) => break,
                Err(_) => yield Ok(sse::event(&ChatEvent::Heartbeat)),
            }
        }
    };
    Ok((
        [
            (header::CACHE_CONTROL.as_str(), "no-cache, no-transform"),
            (header::CONNECTION.as_str(), "keep-alive"),
            ("x-accel-buffering", "no"),
        ],
        Sse::new(stream),
    )
        .into_response())
}

async fn drive_stream(guard: RunStream, run: Run, client: mpsc::Sender<Event>) {
    let state = &guard.state;
    if client.is_closed() {
        cancel_disconnected(&guard, std::future::ready(())).await;
        return;
    }
    let (tx, mut rx) = mpsc::channel(128);
    let mut drive = std::pin::pin!(state.teams.drive_run(&run.id, tx));
    let mut seen = HashSet::new();
    let outcome = loop {
        tokio::select! {
            result = &mut drive => break result,
            _ = client.closed() => {
                cancel_disconnected(&guard, drive).await;
                return;
            }
            Some(event) = rx.recv() => {
                if !forward_event(&client, event, &mut seen) {
                    cancel_disconnected(&guard, drive).await;
                    return;
                }
            }
        }
    };
    while let Some(event) = rx.recv().await {
        if !forward_event(&client, event, &mut seen) {
            return;
        }
    }
    // 监督器使用 try_send；通道满时从持久事件补齐未送达的开始/结束通知。
    if let Ok(events) = state.store.run_events_after(&run.id, 0).await {
        for event in events.into_iter().filter(is_lifecycle) {
            if seen.insert(event.seq) && client.send(run_event_frame(&event)).await.is_err() {
                return;
            }
        }
    }
    let (status, steps, error) = match outcome {
        Ok(report) => (report.run.status.as_str(), report.run.round, None),
        Err(err) => {
            let err = ApiError::from(err);
            let _ = client
                .send(sse::event(&ChatEvent::Error {
                    message: err.message(),
                    code: err.code().into(),
                }))
                .await;
            ("failed", 0, Some(err.message()))
        }
    };
    let terminal = ChatEvent::TurnFinished {
        trace_id: run.root_session_id.clone(),
        session_id: run.root_session_id,
        message_id: String::new(),
        status: status.into(),
        usage: None,
        error,
        steps,
    };
    let _ = client.send(sse::event(&terminal)).await;
}

async fn cancel_disconnected(guard: &RunStream, drive: impl std::future::Future) {
    // 监督器必须继续被轮询，才能响应 cancel_run 并提交终态。
    let (_, result) = tokio::join!(drive, guard.state.teams.cancel_run(&guard.id));
    if let Err(error) = result {
        tracing::warn!(run_id = %guard.id, %error, "断开编排流后停止运行失败");
    }
}

fn forward_event(client: &mpsc::Sender<Event>, event: ChatEvent, seen: &mut HashSet<i64>) -> bool {
    let run_event = match &event {
        ChatEvent::SessionUpdated { session } => session
            .meta
            .get("runEvent")
            .and_then(|value| serde_json::from_value::<RunEvent>(value.clone()).ok()),
        _ => None,
    };
    // 给生命周期事件预留输出容量；慢客户端只丢其他实时通知。
    if let Some(event) = run_event.filter(is_lifecycle) {
        if client.try_send(run_event_frame(&event)).is_ok() {
            seen.insert(event.seq);
        }
    }
    if client.capacity() > 2 {
        let _ = client.try_send(sse::event(&event));
    }
    !client.is_closed()
}

fn is_lifecycle(event: &RunEvent) -> bool {
    matches!(event.kind.as_str(), "run_started" | "run_finished")
}

fn run_event_frame(event: &RunEvent) -> Event {
    let kind = if event.kind == "run_started" {
        "runStarted"
    } else {
        "runFinished"
    };
    Event::default()
        .event(event.kind.as_str())
        .data(json!({"type":kind,"runEvent": event}).to_string())
}

async fn cancel_run(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let id = path(id)?;
    s.teams.cancel_run(&id).await.api()?;
    Ok(Json(json!({"ok": true})))
}

async fn run_tasks(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<Vec<TeamTask>>> {
    let id = path(id)?;
    let run = s.store.get_run(&id).await.api()?;
    Ok(Json(
        s.store
            .list_tasks(&run.root_session_id, TaskFilter::default())
            .await
            .api()?,
    ))
}

#[derive(Deserialize)]
struct Cursor {
    after: Option<i64>,
}

#[derive(Serialize)]
struct RunEvents {
    events: Vec<RunEvent>,
    mailbox: Vec<TeamMessage>,
}

async fn run_events(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<Cursor>, QueryRejection>,
) -> ApiResult<Json<RunEvents>> {
    let id = path(id)?;
    let after = query(q)?.after.unwrap_or(0);
    // 两次 Store 查询前固定共同的上界，避免并发插入跨过客户端的下一页游标。
    let key = id.clone();
    let upper: i64 = s
        .store
        .call(move |conn| {
            conn.query_row(
                "SELECT COALESCE(MAX(seq),0) FROM team_messages WHERE run_id=?1",
                [&key],
                |row| row.get(0),
            )
            .map_err(|_| lumen_core::Error::internal("读取运行事件游标失败"))
        })
        .await
        .api()?;
    let mut events = s.store.run_events_after(&id, after).await.api()?;
    events.retain(|event| event.seq <= upper && event.kind != "run_configured");
    let mut mailbox = s.store.mailbox_after(&id, after, 500).await.api()?;
    mailbox.retain(|message| message.seq <= upper);
    // 两类记录共享序号。截断信箱时，不返回越过本页的事件，以便客户端安全推进游标。
    if mailbox.len() == 500 {
        if let Some(last) = mailbox.last() {
            events.retain(|event| event.seq <= last.seq);
        }
    }
    Ok(Json(RunEvents { events, mailbox }))
}

async fn run_mailbox(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<Cursor>, QueryRejection>,
) -> ApiResult<Json<Vec<TeamMessage>>> {
    let id = path(id)?;
    Ok(Json(
        s.store
            .mailbox_after(&id, query(q)?.after.unwrap_or(0), 500)
            .await
            .api()?,
    ))
}

#[derive(Deserialize)]
struct TaskQuery {
    root: Option<String>,
    status: Option<TeamTaskStatus>,
    owner: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTask {
    root_session_id: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    blocked_by: Vec<String>,
    #[serde(default)]
    write_scopes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateTask {
    root_session_id: Option<String>,
    expected_revision: i64,
    #[serde(flatten)]
    action: TaskAction,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum TaskAction {
    Claim {
        owner: String,
    },
    Release,
    Complete,
    Block {
        #[serde(alias = "reason")]
        block_reason: String,
    },
    Unblock,
    Fail,
    Cancel,
    Edit {
        title: Option<String>,
        description: Option<String>,
        blocked_by: Option<Vec<String>>,
        write_scopes: Option<Vec<String>>,
    },
}

impl From<TaskAction> for TaskChange {
    fn from(action: TaskAction) -> Self {
        match action {
            TaskAction::Claim { owner } => Self::Claim { owner },
            TaskAction::Release => Self::Release,
            TaskAction::Complete => Self::Complete,
            TaskAction::Block { block_reason } => Self::Block {
                reason: block_reason,
            },
            TaskAction::Unblock => Self::Unblock,
            TaskAction::Fail => Self::Fail,
            TaskAction::Cancel => Self::Cancel,
            TaskAction::Edit {
                title,
                description,
                blocked_by,
                write_scopes,
            } => Self::Edit {
                title,
                description,
                blocked_by,
                write_scopes,
            },
        }
    }
}

const USER: &str = "user";

async fn list_tasks(
    State(s): State<Arc<AppState>>,
    q: Result<Query<TaskQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<TeamTask>>> {
    let q = query(q)?;
    let root = require_root(q.root.as_deref(), None)?;
    Ok(Json(
        s.store
            .list_tasks(
                &root,
                TaskFilter {
                    status: q.status,
                    owner: q.owner,
                },
            )
            .await
            .api()?,
    ))
}

async fn create_task(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<CreateTask>, JsonRejection>,
) -> ApiResult<Json<TeamTask>> {
    let input = body(input)?;
    let root = require_root(query(q)?.root.as_deref(), input.root_session_id.as_deref())?;
    Ok(Json(
        s.store
            .create_task(
                &root,
                USER,
                NewTask {
                    title: input.title,
                    description: input.description,
                    blocked_by: input.blocked_by,
                    write_scopes: input.write_scopes,
                },
            )
            .await
            .api()?,
    ))
}

async fn get_task(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<TeamTask>> {
    let id = path(id)?;
    let root = detail_root(
        &s.store,
        &id,
        root(query(q)?.root.as_deref(), None)?,
        RootResource::Task,
    )
    .await?;
    Ok(Json(s.store.get_task(&root, &id).await.api()?))
}

async fn update_task(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<UpdateTask>, JsonRejection>,
) -> ApiResult<Json<TeamTask>> {
    let id = path(id)?;
    let input = body(input)?;
    let root = detail_root(
        &s.store,
        &id,
        root(query(q)?.root.as_deref(), input.root_session_id.as_deref())?,
        RootResource::Task,
    )
    .await?;
    Ok(Json(
        s.store
            .update_task_status(
                &root,
                &id,
                revision(input.expected_revision)?,
                USER,
                input.action.into(),
            )
            .await
            .api()?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddDependency {
    root_session_id: Option<String>,
    blocked_by: String,
    expected_revision: i64,
}

async fn add_dependency(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<RootQuery>, QueryRejection>,
    input: Result<Json<AddDependency>, JsonRejection>,
) -> ApiResult<Json<TeamTask>> {
    let id = path(id)?;
    let input = body(input)?;
    let root = detail_root(
        &s.store,
        &id,
        root(query(q)?.root.as_deref(), input.root_session_id.as_deref())?,
        RootResource::Task,
    )
    .await?;
    Ok(Json(
        s.store
            .add_task_dependency(
                &root,
                &id,
                &input.blocked_by,
                revision(input.expected_revision)?,
                USER,
            )
            .await
            .api()?,
    ))
}

async fn task_dependencies(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<TaskDependency>>> {
    let id = path(id)?;
    let root = detail_root(
        &s.store,
        &id,
        root(query(q)?.root.as_deref(), None)?,
        RootResource::Task,
    )
    .await?;
    Ok(Json(s.store.list_task_deps(&root, &id).await.api()?))
}

async fn task_conflicts(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<ScopeConflict>>> {
    let root = require_root(query(q)?.root.as_deref(), None)?;
    Ok(Json(s.store.task_scope_conflicts(&root).await.api()?))
}

async fn list_teammates(
    State(s): State<Arc<AppState>>,
    q: Result<Query<RootQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Teammate>>> {
    let root = require_root(query(q)?.root.as_deref(), None)?;
    Ok(Json(s.store.list_teammates(&root).await.api()?))
}

async fn get_teammate(
    State(s): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<Teammate>> {
    let id = path(id)?;
    Ok(Json(s.store.get_teammate(&id).await.api()?))
}
