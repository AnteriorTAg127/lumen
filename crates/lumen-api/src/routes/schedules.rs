//! 会话定时任务（Schedules）：CRUD + 手动置到期。
//!
//! 这一组接口是 `session_schedules` 表的门面。**执行不在这里发生**——本文件
//! 只有一次数据库写，没有一次模型调用。原因有两个：
//!
//! - 一轮对话动辄几十秒到几分钟，放进 HTTP 请求里必然撞超时，客户端重试还会
//!   把同一件事做两遍；
//! - 「手动触发」如果自己跑一遍执行逻辑，就会和调度器的 tick 形成两条代码路径，
//!   早晚在「`runs` 怎么涨」「`last_error` 谁写」上分叉。
//!
//! 所以 `POST /api/schedules/{id}/run` 只把 `next_run_at` 拉到 `now`，返回
//! `{ "due": true, "schedule": … }`；下一轮 tick（默认 30 秒内）会像对待任何
//! 到期任务一样把它领走。用户看到的效果是「点了就排上」，而不是「点了就等」。
//!
//! 校验全在 store 里（`lumen-store::session_schedules`），这里只做 JSON 形状与
//! `enabled` 的缺省值——这样 `lumen schedule add` 和 `curl` 走的是同一套规则。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_store::{NewSessionSchedule, SessionSchedule, SessionSchedulePatch};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    // 挂 `/session-schedules` 而不是 `/schedules`：后者已经被 0.94.0 的编排计划占了
    // （`crates/lumen-api/src/routes/teams.rs:43`，GET/POST/PATCH 三条，语义是
    // 「到点跑 workflow」，要 rootSessionId + workflowId + cron）。axum 的 matchit
    // 不允许同一路径同一方法挂两个 handler，会直接
    // `Overlapping method route. Handler for GET /schedules already exists` panic——
    // 这不是启动报错，是任何一次 `router()` 调用都炸，所以两条资源必须分开。
    // 表名 `session_schedules` 与之一致，改起来不用两边对表。
    Router::new()
        .route(
            "/session-schedules",
            get(list_schedules).post(create_schedule),
        )
        .route(
            "/session-schedules/{id}",
            get(get_schedule)
                .patch(update_schedule)
                .delete(delete_schedule),
        )
        // 静态尾段写在 `{id}` 之后也不会被吃掉：matchit 按段数匹配，`{id}/run`
        // 和 `{id}` 是两个不同的形状。
        .route("/session-schedules/{id}/run", post(run_schedule))
}

/// `GET /api/session-schedules?session=<id>`
#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    /// 空串视同「不过滤」，和 store 侧 `list_session_schedules` 的归一一致。
    #[serde(default)]
    pub session: Option<String>,
}

/// `POST /api/session-schedules` 的请求体。`enabled` 缺省为 `true`——建的时候不启用
/// 是少数派，让多数派少写一个字段。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewScheduleBody {
    pub session_id: String,
    pub name: String,
    pub prompt: String,
    pub every_secs: i64,
    #[serde(default)]
    pub enabled: Option<bool>,
}

async fn list_schedules(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let items = state
        .store
        .list_session_schedules(query.session.as_deref())
        .await
        .api()?;
    let count = items.len();
    Ok(Json(json!({ "items": items, "count": count })))
}

async fn create_schedule(
    State(state): State<Arc<AppState>>,
    Json(input): Json<NewScheduleBody>,
) -> ApiResult<(StatusCode, Json<SessionSchedule>)> {
    let schedule = state
        .store
        .create_session_schedule(NewSessionSchedule {
            session_id: input.session_id,
            name: input.name,
            prompt: input.prompt,
            every_secs: input.every_secs,
            enabled: input.enabled.unwrap_or(true),
        })
        .await
        .api()?;
    Ok((StatusCode::CREATED, Json(schedule)))
}

async fn get_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<SessionSchedule>> {
    let schedule = state.store.get_session_schedule(&id).await.api()?;
    Ok(Json(schedule))
}

/// `PATCH /api/session-schedules/{id}`：请求体直接就是 store 的 `SessionSchedulePatch`，
/// 字段名 camelCase，缺省即「不动」，所以没有第二份 DTO 要维护。
async fn update_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(patch): Json<SessionSchedulePatch>,
) -> ApiResult<Json<SessionSchedule>> {
    let schedule = state
        .store
        .update_session_schedule(&id, patch)
        .await
        .api()?;
    Ok(Json(schedule))
}

async fn delete_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    state.store.delete_session_schedule(&id).await.api()?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session-schedules/{id}/run`：只置到期，不执行。
///
/// `due: true` 是给客户端的确认信号（「已排到下一轮 tick」），不是「已经跑完了」；
/// `schedule.runs` 因此还是旧值——它只由调度器在真正跑完之后加一。
async fn run_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let schedule = state.store.mark_session_schedule_due(&id).await.api()?;
    Ok(Json(json!({ "due": true, "schedule": schedule })))
}
