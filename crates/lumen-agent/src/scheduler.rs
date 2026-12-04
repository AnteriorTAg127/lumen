//! 会话定时任务的调度器：把「到期」变成「真的跑一轮对话」。
//!
//! 分工：`lumen-store::session_schedules` 是唯一事实来源，`lumen-api` 只做 CRUD 与
//! 「把 `next_run_at` 拉到 now」的手动触发，**执行只发生在这里**。`POST
//! /api/session-schedules/{id}/run` 与 tick 走同一条执行路径，所以 `runs` 怎么涨、
//! `last_error` 谁写，只有一种口径。
//!
//! 三条硬约束：
//!
//! - **单 tick 最多领 4 条**（[`DUE_LIMIT`]）。领多了只会让后面全部迟到，而用户在
//!   UI 上分不清「排队中」和「卡住了」。
//! - **同一时刻最多 2 个回合**（[`MAX_CONCURRENT`]）。拿不到名额就**跳过本 tick**，
//!   不排队：排队等于把任务越堆越多，最后一拥而上把提供商打到限流。
//! - **先跑后记**。回合结束才写 `last_run_at` / `next_run_at` / `runs`。
//!
//! 先跑后记的代价写清楚：进程若在回合中途被杀，这一条仍是「到期」状态，下一 tick
//! （15 秒后）会立刻重跑一次——用户会看到同一个提示词进了两次对话。反过来「先标记
//! 再跑」在回合失败时会把 `runs` 加两次（一次标记、一次真正的重试），而且
//! `next_run_at` 已经前移，这一轮就再也不会被重试。两害相权，选前者：多跑一轮看得见、
//! 可解释；少跑一轮或计数翻倍则要查库才发现。
//!
//! 关于宿主：这里的 `state` 不是 `lumen_api::AppState`——`lumen-api` 依赖本 crate，
//! 反向依赖会成环。所以只要求实现 [`ScheduleHost`]，由 `lumen-server` 用一层薄包装
//! 把 `AppState` 接进来（`store` / `agent` / 回合登记三条能力）。

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{Duration as ChronoDuration, SecondsFormat};
use lumen_core::events::ChatEvent;
use lumen_core::models::Role;
use lumen_core::{time, Error, Result};
use lumen_store::{SessionSchedule, SessionSchedulePatch, Store};
use tokio::sync::mpsc;

use crate::{AgentService, TurnRequest};

/// tick 周期：15 秒。
///
/// 比 1 分钟的最短调度间隔小，才谈得上「每分钟跑一次」不漂移；再密就只是空转
/// sqlite（每条 tick 一次 `SELECT ... WHERE next_run_at <= ?`，代价小但没意义）。
pub const TICK: Duration = Duration::from_secs(15);

/// 单 tick 最多领几条。store 侧还有上限 32 的兜底，这里是我们自己的预算。
pub const DUE_LIMIT: i64 = 4;

/// 同时最多几个回合在跑。
pub const MAX_CONCURRENT: usize = 2;

/// 调度器需要的宿主能力。
///
/// 只抽这五个：读库、跑回合、以及和 HTTP 回合共用的「这个会话正在跑吗 / 登记 /
/// 收尾」。`begin_turn` 这层登记不能省——不登记的话，HTTP 那边
/// `POST /sessions/{id}/messages` 的 `is_running` 检查看不到定时回合，两个回合会同时
/// 往同一个会话写消息（seq 冲突、assistant 消息交错）。
pub trait ScheduleHost {
    fn store(&self) -> &Store;
    fn agent(&self) -> &AgentService;
    /// 登记一轮回合，返回取消标志（HTTP 的 `/cancel` 因此也能停掉定时回合）。
    fn begin_turn(&self, session_id: &str) -> Arc<AtomicBool>;
    fn finish_turn(&self, session_id: &str);
    fn is_running(&self, session_id: &str) -> bool;
}

/// 正在跑的定时任务 id 集合。
///
/// 为什么要它：tick 之间允许重叠（最多 2 个），而「到期」是靠 `next_run_at` 判定的，
/// 一条任务在回合跑完前仍然是到期状态。没有这层去重，两个 tick 会在同一毫秒各领走
/// 同一条，同一个提示词被并发灌进同一个会话。
fn in_flight() -> &'static Mutex<HashSet<String>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 某条任务此刻是否被占着（排障与测试用：正常收尾后应当回到 `false`）。
pub fn is_in_flight(id: &str) -> bool {
    let running = in_flight()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    running.contains(id)
}

/// 领走一条任务的「占位」；`Drop` 时自动归还，回合失败/提前返回都不会漏。
struct Claim(String);

impl Claim {
    fn take(id: &str) -> Option<Self> {
        let mut running = in_flight()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.insert(id.to_owned()).then(|| Self(id.to_owned()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut running = in_flight()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.remove(&self.0);
    }
}

/// 在定长 RFC3339 上加秒，与 store 里 `shift` 的输出格式一致（UTC + 毫秒 + `Z`）。
///
/// 格式必须逐字节一致：到期判定是字符串比较（`next_run_at <= ?`），一边写毫秒、
/// 一边写秒，字典序就不等于时间序了。
fn advance(from: &str, secs: i64) -> Result<String> {
    let base =
        time::parse_iso(from).ok_or_else(|| Error::internal(format!("时间戳无法解析: {from}")))?;
    let step = ChronoDuration::try_seconds(secs)
        .ok_or_else(|| Error::internal(format!("间隔超出可表示范围: {secs}")))?;
    let next = base
        .checked_add_signed(step)
        .ok_or_else(|| Error::internal(format!("next_run_at 溢出: {from} + {secs}s")))?;
    Ok(next.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// 定时任务注入会话的提示词：第一行是来源标签，下面才是用户写的正文。
///
/// 标签带在消息里（而不是只写 meta）是为了看一眼对话就知道这条不是人打的；
/// `meta.scheduleId` 则给前端做跳转，两件事不互相替代。
fn schedule_prompt(schedule: &SessionSchedule) -> String {
    format!("[定时] {}\n{}", schedule.name, schedule.prompt)
}

/// 把回合里落库的那条用户消息标上 `scheduleId`。
///
/// `TurnRequest` 没有 meta 字段，用户消息由 `turn::run_turn` 内部构造；本模块不改
/// 那条路径，而是从事件流里拿到 `TurnStarted.user_message` 的 id 再补一次写。
/// 只在回合成功后补：失败时消息本身还留着（便于排查），但没有「这一轮属于哪条任务」
/// 的语义。
async fn mark_schedule_meta(store: &Store, message_id: &str, schedule_id: &str) {
    let Ok(mut message) = store.get_message(message_id).await else {
        return;
    };
    message.meta = serde_json::json!({ "scheduleId": schedule_id });
    if let Err(err) = store.update_message(message).await {
        tracing::warn!(
            message = %message_id,
            schedule = %schedule_id,
            error = %err,
            "定时任务消息的 meta 写入失败"
        );
    }
}

/// 边跑回合边把事件流抽干，顺便记下本轮用户消息的 id。
///
/// 必须抽干：通道容量 256，长回答的 `TextDelta` 很快就能填满，没人收就轮到
/// `tx.send` 阻塞，回合会停在中途等一个永远不会空出来的槽位。
async fn drain_user_message(mut rx: mpsc::Receiver<ChatEvent>) -> Option<String> {
    let mut user_message_id = None;
    while let Some(event) = rx.recv().await {
        if let ChatEvent::TurnStarted {
            user_message: Some(message),
            ..
        } = event
        {
            if message.role == Role::User {
                user_message_id = Some(message.id);
            }
        }
    }
    user_message_id
}

/// 跑一轮 tick：取到期任务、逐个执行，返回**成功**条数。
///
/// 不 spawn 循环、不 sleep，所以可以单测：调用方决定「什么时候算一轮」。
///
/// 领到的任务里，以下几种会**不执行**并留到下一 tick：
/// - 同一条已经在跑（[`Claim`] 占位失败）；
/// - 该会话正在被 HTTP 回合占用（`is_running`，在 [`run_one`] 里判定为 Conflict）；
/// - 读库失败（直接返回 0，不猜）。
pub async fn run_due<H: ScheduleHost + ?Sized>(state: &Arc<H>) -> usize {
    let now = time::now_iso();
    let due = match state.store().due_session_schedules(&now, DUE_LIMIT).await {
        Ok(due) => due,
        Err(err) => {
            tracing::warn!(error = %err, "读取到期定时任务失败，本轮跳过");
            return 0;
        }
    };
    if due.is_empty() {
        tracing::debug!("本轮 tick 没有到期的定时任务");
        return 0;
    }

    let mut ran = 0usize;
    for schedule in due {
        let Some(_claim) = Claim::take(&schedule.id) else {
            tracing::debug!(schedule = %schedule.id, "同一任务上一轮还没跑完，本轮跳过");
            continue;
        };
        match run_one(state, &schedule).await {
            Ok(()) => {
                ran += 1;
                // 只有真跑了才 info：15 秒一条 debug 已经够吵了。
                tracing::info!(
                    schedule = %schedule.id,
                    session = %schedule.session_id,
                    name = %schedule.name,
                    "定时任务执行完成"
                );
            }
            Err(err) if err.code() == "conflict" => {
                tracing::debug!(
                    schedule = %schedule.id,
                    session = %schedule.session_id,
                    error = %err,
                    "会话正在对话中，定时任务本轮跳过"
                );
            }
            Err(err) => {
                tracing::warn!(
                    schedule = %schedule.id,
                    session = %schedule.session_id,
                    error = %err,
                    "定时任务执行失败"
                );
            }
        }
    }
    ran
}

/// 执行一条任务：跑完一轮对话，再把结果写回这一行。
///
/// 顺序（**先跑后记**，见模块注释）：
/// 1. 读会话；已删除 → 记 `last_error` 并停用，返回错误；
/// 2. 登记回合 → 跑完 `AgentService::run_turn` → 收尾登记；
/// 3. `mark_session_schedule_run(id, started_at, next, error)`：成功记 `None`，
///    失败记 `Some(err)`。**失败不自动停用**——网络抖动、模型抽风都不该让用户的
///    任务悄无声息地死掉；只有「会话没了」这种不可恢复的情形才停用。
///
/// 下一跳从**收尾时刻**起算：60 秒的任务真跑了 90 秒，从开始时刻起算会立刻又到期，
/// 变成背靠背连跑。代价是「每 60 秒」在慢回合下退化为「上一轮结束 60 秒后」，
/// 这更接近人对定时的直觉。
pub async fn run_one<H: ScheduleHost + ?Sized>(
    state: &Arc<H>,
    schedule: &SessionSchedule,
) -> Result<()> {
    let started_at = time::now_iso();

    // 1) 会话还在不在。
    match state.store().get_session(&schedule.session_id).await {
        Ok(_) => {}
        Err(err) if err.code() == "not_found" => {
            let reason = "会话已删除";
            let next = advance(&started_at, schedule.every_secs)?;
            state
                .store()
                .mark_session_schedule_run(&schedule.id, &started_at, &next, Some(reason))
                .await?;
            let patch = SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            };
            state
                .store()
                .update_session_schedule(&schedule.id, patch)
                .await?;
            return Err(Error::not_found(format!(
                "定时任务「{}」指向的会话 {} 已删除，已自动停用",
                schedule.name, schedule.session_id
            )));
        }
        Err(err) => {
            // 数据库抖动之类：什么都不记，下一 tick 再试（记了就等于把这一跳吃掉）。
            tracing::warn!(
                schedule = %schedule.id,
                session = %schedule.session_id,
                error = %err,
                "读取定时任务的会话失败，本轮不执行"
            );
            return Err(err);
        }
    }

    // 2) 同一会话已有回合在跑：不抢，留到下一 tick。
    //    这里的登记会用新标志**覆盖**旧标志，真并发起来 `/cancel` 就指错人了。
    if state.is_running(&schedule.session_id) {
        return Err(Error::conflict(format!(
            "会话 {} 已有正在进行的回合",
            schedule.session_id
        )));
    }

    let mut request = TurnRequest::new(&schedule.session_id, schedule_prompt(schedule));
    let cancel = state.begin_turn(&schedule.session_id);
    request.cancel = Some(cancel);

    let (tx, rx) = mpsc::channel::<ChatEvent>(256);
    let (result, user_message_id) =
        tokio::join!(state.agent().run_turn(request, tx), drain_user_message(rx));
    state.finish_turn(&schedule.session_id);

    if result.is_ok() {
        if let Some(message_id) = user_message_id {
            mark_schedule_meta(state.store(), &message_id, &schedule.id).await;
        }
    }

    // 3) 先跑后记：写回执行结果。
    let next = advance(&time::now_iso(), schedule.every_secs)?;
    let error_text = result.as_ref().err().map(ToString::to_string);
    if let Err(err) = state
        .store()
        .mark_session_schedule_run(&schedule.id, &started_at, &next, error_text.as_deref())
        .await
    {
        tracing::warn!(schedule = %schedule.id, error = %err, "写回定时任务执行结果失败");
    }

    result.map(|_| ())
}

/// 起调度循环：每 [`TICK`] 一轮，最多 [`MAX_CONCURRENT`] 个回合同时在跑。
///
/// 名额用 `Semaphore` 而不是计数器：`try_acquire_owned` 拿不到就跳过本 tick，不需要
/// 手写「减一加一」和失败路径上的归还。名额在**整个 `run_due`** 期间持有（不是每条
/// 任务一个），因为一次 `run_due` 内部本来就是一个接一个地跑，占 1 个名额。
///
/// 第一轮 tick 会立即触发：`/run` 刚把 `next_run_at` 拉到 now 时，用户不必等满 15 秒。
pub fn spawn<H>(state: Arc<H>)
where
    H: ScheduleHost + Send + Sync + 'static,
{
    tokio::spawn(async move {
        let budget = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT));
        let mut ticker = tokio::time::interval(TICK);
        // 某轮跑得比周期长时，用 Delay 而不是 Burst：补跑一串已经过期的 tick 没有意义。
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            tracing::debug!(tick_secs = TICK.as_secs(), "定时任务 tick");
            let permit = match Arc::clone(&budget).try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    tracing::debug!(limit = MAX_CONCURRENT, "并发名额已满，跳过本轮 tick");
                    continue;
                }
            };
            let state = Arc::clone(&state);
            // 名额必须跟着任务走：留在循环作用域里，下一轮 tick 就立刻回收了，上限形同虚设。
            tokio::spawn(async move {
                run_due(&state).await;
                drop(permit);
            });
        }
    });
}
