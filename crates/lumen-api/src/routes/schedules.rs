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
use lumen_store::{
    NewSessionSchedule, SessionSchedule, SessionSchedulePatch, RECOVERY_ATTEMPTS_DEFAULT,
    RECOVERY_ATTEMPTS_LIMIT_MAX, SCHEDULE_INSIGHTS_DAYS_DEFAULT, SCHEDULE_INSIGHTS_DAYS_MAX,
    SCHEDULE_INSIGHTS_DAYS_MIN, SCHEDULE_RUNS_LIMIT_MAX,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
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
        // 0.108.0：跨任务停因透视。**必须排在 `{id}` 之前**：`insights` 与
        // `{id}` 是同一个形状（单段），matchit 虽然优先静态段，但把静态路由写在
        // 参数路由后面是在赌实现细节；写在前面则读代码的人一眼看到「这里有两条
        // 同形状的路由，静态那条先生效」。它没有 id、没有 `limit`：问的是「所有
        // 任务合起来卡在哪」，不是「某一条怎么坏的」。
        .route("/session-schedules/insights", get(schedule_insights))
        .route(
            "/session-schedules/{id}",
            get(get_schedule)
                .patch(update_schedule)
                .delete(delete_schedule),
        )
        // 静态尾段写在 `{id}` 之后也不会被吃掉：matchit 按段数匹配，`{id}/run`
        // 和 `{id}` 是两个不同的形状。
        .route("/session-schedules/{id}/run", post(run_schedule))
        // 0.102.0：恢复被自动暂停的任务。**没有 `/pause`**——暂停是调度器的判断
        // （连续空产出），人想停就是 `PATCH enabled=false`（已有）。恢复则必须有
        // 一条独立路径：它要同时做「启用」和「清掉自动暂停的原因」，让 PATCH 兼着做
        // 会让「我关掉的」与「系统替我关的」两条语义在同一个字段上打架。
        .route("/session-schedules/{id}/resume", post(resume_schedule))
        // 0.99.0：运行历史。读的是 `session_schedule_runs`（一行一轮），不是
        // `session_schedules` 上的汇总列——后者只有「最近一次」，说不清「最近 30
        // 轮里几次空产出」。
        .route("/session-schedules/{id}/runs", get(list_runs))
        // 0.105.0：恢复尝试时间线。只读「带结论的那几轮」（`verdict IS NOT NULL`），
        // 外加一句**纯算出来**的趋势建议。放在 `/runs` 旁边而不是并进它：`/runs`
        // 回答「这个任务跑过什么」，`/attempts` 回答「我改提示词到底有没有用」，
        // 两个问题的时间窗与条数完全不同（一个 200，一个 50）。
        .route("/session-schedules/{id}/attempts", get(list_attempts))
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

/// `GET /api/session-schedules/{id}/runs?limit=20` 的查询参数。
///
/// `limit` 收成字符串而不是 `i64`：交给 axum 的 Query 反序列化时，`?limit=abc`
/// 会被框架拒成一段英文的提取失败，文案与本接口的 400 对不上。自己 parse，非法值
/// 走**同一句**中文。
#[derive(Debug, Default, Deserialize)]
pub struct RunsQuery {
    #[serde(default)]
    pub limit: Option<String>,
}

/// 不带 `limit` 时读多少轮。20 和 `/api/skills/usage` 的默认页长同一个量级：
/// 列表页一屏就能显示完，真要翻更多再显式传。
const RUNS_DEFAULT_LIMIT: i64 = 20;

/// `limit` 的解析：缺省 20，显式值只接受 1–`SCHEDULE_RUNS_LIMIT_MAX`（200）。
///
/// 空串、非数字、小数、`0`、`201`、`-1` 一律 400，**不静默 clamp**：分页参数必须
/// 响亮地错。`limit=0` 尤其要拒——它看起来像「不要数据」，实际语义不明，客户端
/// 拿到空数组只会以为是「还没跑过」。
fn parse_runs_limit(text: Option<&str>) -> ApiResult<i64> {
    match text {
        None => Ok(RUNS_DEFAULT_LIMIT),
        Some(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|limit| (1..=SCHEDULE_RUNS_LIMIT_MAX).contains(limit))
            .ok_or_else(|| ApiError::bad_request("limit 必须是 1–200 的整数")),
    }
}

/// `GET /api/session-schedules/{id}/runs`：这一条任务的最近若干轮，最新在前。
///
/// 返回 `{ "count": n, "items": [ … ] }`，与列表接口同一个形状（`count` 是**本次
/// 返回的条数**，不是历史总数——历史被 50 条上限剪过，报一个「总数」只会让人以为
/// 能翻页）。
///
/// 任务不存在 → 404，而不是空数组：删掉的任务再查历史，回 `{count:0,items:[]}` 会被
/// 误读成「任务还在，只是最近没跑过」。limit 的 400 排在 404 之前：请求本身不合法时，
/// 先谈它是怎么写的，而不是去库里找有没有这条任务。
async fn list_runs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<RunsQuery>,
) -> ApiResult<Json<Value>> {
    let limit = parse_runs_limit(query.limit.as_deref())?;
    state.store.get_session_schedule(&id).await.api()?;
    let items = state.store.list_schedule_runs(&id, limit).await.api()?;
    let count = items.len();
    Ok(Json(json!({ "count": count, "items": items })))
}

/// `GET /api/session-schedules/{id}/attempts` 的查询串：只认 `limit`。
#[derive(Debug, Default, Deserialize)]
pub struct AttemptsQuery {
    #[serde(default)]
    pub limit: Option<String>,
}

/// `limit` 的解析：缺省 10，显式值只接受 1–`RECOVERY_ATTEMPTS_LIMIT_MAX`（50）。
///
/// 和 [`parse_runs_limit`] 同一个纪律：空串、非数字、小数、`0`、`51`、`-1` 一律 400，
/// 不静默 clamp。上限 50 比运行历史的 200 小得多，因为这里读的是「改动后的结论」，
/// 一次有效的复盘连十次都嫌多。
fn parse_attempts_limit(text: Option<&str>) -> ApiResult<i64> {
    match text {
        None => Ok(RECOVERY_ATTEMPTS_DEFAULT),
        Some(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|limit| (1..=RECOVERY_ATTEMPTS_LIMIT_MAX).contains(limit))
            .ok_or_else(|| ApiError::bad_request("limit 必须是 1–50 的整数")),
    }
}

/// `GET /api/session-schedules/{id}/attempts`：恢复后的对比时间线 + 趋势判读 + 版本战绩。
///
/// 返回 `{ "items": [ … ], "trend": { … }, "versions": [ … ] }`（`versions` 是
/// 0.106.0 加的）。三块**同源**：全由 `recovery_report(id, limit)` 一次给出，所以
/// `items[i].promptIndex` 一定能在 `versions[].index` 里找到对应项——
/// 它就是「这一轮跑的时候用的是哪一版提示词」。`trend.latest` 仍等于 `items[0]`：
/// 两者都按「最新在前」取第一条，`limit` 只决定看得见多少条，不改变「最新一条是谁」。
/// `trend.latest` 在没有任何恢复尝试时是 `null`，`trend.advice` 是空串（不是「无结论」
/// 的另一种说法，见 store）。
///
/// `versions` 不受 `limit` 影响：版本数由提示词历史决定（最多 20 行 + 当前一版），
/// 战绩也是**全量**统计。翻页只该改变「看见几条时间线」，不该改变「第 2 版赢过几次」。
///
/// 任务不存在 → 404 而不是空数组：空数组会被读成「这个任务从没恢复过」。`limit` 的
/// 400 **排在 404 之前**——请求本身不合法时先谈它怎么写的，而不是去库里找有没有这条。
async fn list_attempts(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<AttemptsQuery>,
) -> ApiResult<Json<Value>> {
    let limit = parse_attempts_limit(query.limit.as_deref())?;
    let report = state
        .store
        .recovery_report(&id, limit)
        .await
        .api()?
        // 400 已在上面给过；走到这里说明请求合法，那就只剩「库里没这条」一种可能。
        .ok_or_else(|| ApiError::not_found(format!("定时任务 {id} 不存在")))?;
    Ok(Json(json!({
        "items": report.items,
        "trend": report.trend,
        "versions": report.versions,
    })))
}

/// `GET /api/session-schedules/insights` 的查询串：只认 `days`。
///
/// 与 `limit` 一样收成字符串：`?days=abc` 交给 axum 的提取器会变成一段英文的
/// 反序列化失败，文案和本接口的 400 对不上。**不开放 `limit`**：透视的排序与
/// 条数由停因的种类决定（最多 7 类），翻页没有意义。
#[derive(Debug, Default, Deserialize)]
pub struct InsightsQuery {
    #[serde(default)]
    pub days: Option<String>,
}

/// `days` 的解析：缺省 30，显式值只接受 1–365 的整数。
///
/// 和 [`parse_runs_limit`] / [`parse_attempts_limit`] 同一个纪律：空串、非数字、
/// 小数、`0`、`366`、`-1` 一律 400，不静默 clamp。窗口是个会改变结论的参数
/// （30 天与 365 天看到的「主要停因」可以完全不同），悄悄改成 30 天等于替用户
/// 回答了一个他没问的问题。
fn parse_insights_days(text: Option<&str>) -> ApiResult<i64> {
    match text {
        None => Ok(SCHEDULE_INSIGHTS_DAYS_DEFAULT),
        Some(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|days| (SCHEDULE_INSIGHTS_DAYS_MIN..=SCHEDULE_INSIGHTS_DAYS_MAX).contains(days))
            .ok_or_else(|| ApiError::bad_request("days 必须是 1–365 的整数")),
    }
}

/// `GET /api/session-schedules/insights?days=30`：跨任务的停因透视（0.108.0）。
///
/// 返回 `{ days, since, runs, tasks, byStopReason: [ … ], advice: [ … ] }`。
/// 与 `/runs`、`/attempts` 的差别不只是范围：那两条回答「**这个**任务跑过什么」，
/// 这条回答「**我那几条**任务是不是都卡在同一个地方」——按停因聚合，而不是按时
/// 间排列。
///
/// `byStopReason` 是**全量**的（不受任何参数截断），排序 `runs` 降序、`reason`
/// 升序，NULL 桶（`reason: null`）排最后但**一定在**：`stop_reason IS NULL` 是
/// 0.100.0 之前的行，丢掉它们会让 `runs` 与「各桶之和」对不上，而「数据比行为少」
/// 恰恰是读这份回执时最该知道的事。
///
/// 没有任务、或窗口内一轮都没跑过：仍是 200，`runs: 0`、`tasks: 0`、空数组，
/// `advice` 是一句「没有明显集中的停因」。空窗口不是错误——它是「这段时间真的
/// 没跑」，和「接口坏了」必须能分开。
async fn schedule_insights(
    State(state): State<Arc<AppState>>,
    Query(query): Query<InsightsQuery>,
) -> ApiResult<Json<Value>> {
    let days = parse_insights_days(query.days.as_deref())?;
    let insights = state.store.schedule_insights(days).await.api()?;
    // 直接整体序列化：`ScheduleInsights` 已经是 camelCase 的回执形状，在这里再
    // 一句 `json!` 手抄一遍字段名，就是给「加了字段忘了抄」留门。
    Ok(Json(json!(insights)))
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

/// `POST /api/session-schedules/{id}/resume`：恢复被自动暂停的任务（0.102.0）。
///
/// 与「用户点开始」同一条路径：`enabled = 1` + `paused_reason = NULL`，返回更新后的
/// 整行。**不动 `nextRunAt`**：`nextRunAt` 已经过去（自动暂停多发生在一串失败之后）
/// 就由下一轮 tick 立刻领走，没到点就保持原节奏——恢复不是「重置周期」。
async fn resume_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<SessionSchedule>> {
    let schedule = state.store.resume_session_schedule(&id).await.api()?;
    Ok(Json(schedule))
}
