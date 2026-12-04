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
//! - **先跑后记**。回合结束才写 `last_run_at` / `next_run_at` / `runs`；成功时一并写
//!   `last_message_id` / `last_summary`（这一轮到底说了什么），失败只写 `last_error`
//!   并保留上一次的产出。
//! - **每轮一条历史**。收尾时按真实结局写一行 `schedule_runs`：`ok` / `empty` /
//!   `failed`。先写历史、再写聚合结果；写历史失败只 `warn!`，绝不影响这一轮本身。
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
use lumen_store::{
    NewScheduleRun, ScheduleRunOutcome, SessionSchedule, SessionSchedulePatch, Store,
};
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

/// 把回合里落库的那条用户消息标上 `scheduleId` 与 `scheduleName`。
///
/// `TurnRequest` 没有 meta 字段，用户消息由 `turn::run_turn` 内部构造；本模块不改
/// 那条路径，而是从事件流里拿到 `TurnStarted.user_message` 的 id 再补一次写。
/// 只在回合成功后补：失败时消息本身还留着（便于排查），但没有「这一轮属于哪条任务」
/// 的语义。
async fn mark_schedule_meta(
    store: &Store,
    message_id: &str,
    schedule_id: &str,
    schedule_name: &str,
) {
    let Ok(mut message) = store.get_message(message_id).await else {
        return;
    };
    // 名字也写进来：任务之后可能被改名或删掉，聊天记录里这条得能自己说明来历。
    message.meta = serde_json::json!({ "scheduleId": schedule_id, "scheduleName": schedule_name });
    if let Err(err) = store.update_message(message).await {
        tracing::warn!(
            message = %message_id,
            schedule = %schedule_id,
            error = %err,
            "定时任务消息的 meta 写入失败"
        );
    }
}

/// 摘要上限：200 个字符（按 `char` 数，不按字节）。超出的部分截掉再补 `…`，
/// 所以最长是 201 个字符。
const SUMMARY_MAX_CHARS: usize = 200;

/// 抽干事件流时顺带记下的东西：本轮的用户消息、产出消息、产出文本。
#[derive(Debug, Default)]
struct TurnCapture {
    /// `TurnStarted.user_message` 的 id：用来补 `meta.scheduleId`。
    user_message_id: Option<String>,
    /// 本轮的助手消息 id，取**最后一条**（工具循环里每一步都是一条新助手消息）。
    assistant_message_id: Option<String>,
    /// 最后那条助手消息的文本，按 `TextDelta` 顺序拼起来。
    assistant_text: String,
}

impl TurnCapture {
    /// 把一段文本压成一行摘要：空白折叠成单个空格，取前 200 个字符；被截断就补 `…`。
    ///
    /// 折叠空白是为了让 `last_summary` 在列表里始终只占一行：模型动不动回一段带
    /// 空行和缩进的小作文，原样塞进去前端得自己再做一次 CSS 截断。
    fn summary(&self) -> Option<String> {
        summarize(&self.assistant_text)
    }

    /// 这一轮到底有没有「话」：只有空白字符的文本按没有处理。
    ///
    /// 用来区分 [`ScheduleRunOutcome::Ok`] 与 [`ScheduleRunOutcome::Empty`]：上游只回了
    /// `tool_call` 就结束、或助手消息是空串时，回合本身是成功的，但任务等于没产出。
    fn has_text(&self) -> bool {
        !self.assistant_text.trim().is_empty()
    }
}

fn summarize(text: &str) -> Option<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    let truncated = flat.chars().count() > SUMMARY_MAX_CHARS;
    let mut out: String = flat.chars().take(SUMMARY_MAX_CHARS).collect();
    if truncated {
        out.push('…');
    }
    Some(out)
}

/// 历史里错误串的上限：500 个 `char`（截断时 499 + `…`，含省略号正好 500）。
///
/// 上游的错误体可能是整段 HTML（Cloudflare 拦截页、网关的 502 页），原样进库会让
/// `schedule_runs` 一行就顶掉几十 KB，列表接口和页面都跟着遭殃。500 个字符够看清
/// 状态码、URL 和第一句原因——排障要的是「哪一类错误」，不是整页原文。
const ERROR_MAX_CHARS: usize = 500;

/// 把错误串截到 [`ERROR_MAX_CHARS`] 以内；没超长就原样返回。
fn truncate_error(text: &str) -> String {
    let mut out: String = text.chars().take(ERROR_MAX_CHARS - 1).collect();
    if text.chars().count() > ERROR_MAX_CHARS - 1 {
        out.push('…');
    }
    out
}

/// 边跑回合边把事件流抽干，顺手记下本轮的用户消息与产出。
///
/// 必须抽干：通道容量 256，长回答的 `TextDelta` 很快就能填满，没人收就轮到
/// `tx.send` 阻塞，回合会停在中途等一个永远不会空出来的槽位。
///
/// 用到的变体（按 `ChatEvent` 的实际定义，没有 `MessageCompleted` 这种名字）：
/// - `TurnStarted { user_message, assistant_message_id }`：用户消息 id + 本轮助手消息的
///   初始 id（消息在跑第一步之前就已经落库，占位为空）；
/// - `TextDelta { message_id, delta }`：助手文本增量。`message_id` 变了就说明进了下一
///   步，前面的文本丢掉——我们要的是**最后一条**助手消息；
/// - `MessageUpdated { message }`：定稿，`message.text()` 是权威全文，覆盖增量拼出来的
///   副本（定稿会带上被缓冲/被裁剪后的真实内容）；
/// - `TurnFinished { message_id }`：最终消息 id，空串表示这一轮失败了。
async fn drain_turn(mut rx: mpsc::Receiver<ChatEvent>) -> TurnCapture {
    let mut capture = TurnCapture::default();
    while let Some(event) = rx.recv().await {
        match event {
            ChatEvent::TurnStarted {
                user_message,
                assistant_message_id,
                ..
            } => {
                if let Some(message) = user_message {
                    if message.role == Role::User {
                        capture.user_message_id = Some(message.id);
                    }
                }
                if !assistant_message_id.is_empty() {
                    capture.assistant_message_id = Some(assistant_message_id);
                }
            }
            ChatEvent::TextDelta { message_id, delta } => {
                if capture.assistant_message_id.as_deref() != Some(message_id.as_str()) {
                    capture.assistant_message_id = Some(message_id);
                    capture.assistant_text.clear();
                }
                capture.assistant_text.push_str(&delta);
            }
            ChatEvent::MessageUpdated { message } if message.role == Role::Assistant => {
                if capture.assistant_message_id.as_deref() != Some(message.id.as_str()) {
                    capture.assistant_text.clear();
                }
                capture.assistant_message_id = Some(message.id.clone());
                capture.assistant_text = message.text();
            }
            ChatEvent::TurnFinished { message_id, .. } if !message_id.is_empty() => {
                if capture.assistant_message_id.as_deref() != Some(message_id.as_str()) {
                    // 没见过这条消息的增量：宁可没有摘要，也不要拿上一步的文本冒充。
                    capture.assistant_text.clear();
                }
                capture.assistant_message_id = Some(message_id);
            }
            _ => {}
        }
    }
    capture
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
/// 1. 读会话；已删除 → 写一条 `failed` 历史、记 `last_error` 并停用，返回错误；
/// 2. 登记回合 → 跑完 `AgentService::run_turn` → 收尾登记；
/// 3. 按这一轮的真实结局写一条历史（`ok` / `empty` / `failed`，见
///    [`ScheduleRunOutcome`]）；**写失败只 `warn!`**，不影响这一轮的成败；
/// 4. 成功走 `record_session_schedule_result(id, started_at, next, None, message_id,
///    summary)`，把「这一轮说了什么」记到任务行上；失败走
///    `mark_session_schedule_run(id, started_at, next, Some(err))`，**不清上次的产出**
///    （store 侧 `COALESCE` 保留旧值）。拿不到助手消息时 `message_id` / `summary`
///    传 `None`，同样保留旧值。**失败不自动停用**——网络抖动、模型抽风都不该让用户的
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
            // 和收尾处同一个顺序：先历史、后聚合。这一轮也确实算跑过（`runs` 会 +1），
            // 历史里就该有一条 `failed`，否则「runs=1 但历史为空」对不上账。
            if let Err(err) = state
                .store()
                .record_schedule_run(NewScheduleRun {
                    schedule_id: &schedule.id,
                    ran_at: &started_at,
                    outcome: ScheduleRunOutcome::Failed,
                    message_id: None,
                    error: Some(reason),
                })
                .await
            {
                tracing::warn!(
                    schedule = %schedule.id,
                    error = %err,
                    "写定时任务运行历史失败（不影响停用与记账）"
                );
            }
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
    let (result, capture) = tokio::join!(state.agent().run_turn(request, tx), drain_turn(rx));
    state.finish_turn(&schedule.session_id);

    if result.is_ok() {
        if let Some(message_id) = capture.user_message_id.as_deref() {
            mark_schedule_meta(state.store(), message_id, &schedule.id, &schedule.name).await;
        }
    }

    // 3) 先写这一轮的历史，再写聚合结果。
    //
    //    顺序是有意的：聚合写入（`record_session_schedule_result` / `mark_session_schedule_run`）
    //    只保留「最近一次」的状态，一旦它失败，这一轮就从任务行上消失了。历史先落库，
    //    排障时至少还能看到「这一轮确实跑过、结局是什么」。
    let next = advance(&time::now_iso(), schedule.every_secs)?;
    let error_text = result.as_ref().err().map(ToString::to_string);

    // 三种结局按「回合成功没有 + 有没有产出文本」判定，与 `TurnCapture` 的字段一一对应：
    // - 成功且有 assistant 文本 → `Ok`，带那条消息的 id（前端要能直链过去）；
    // - 成功但只有 `tool_call` / 空文本 → `Empty`，`message_id` 传 `None`；
    // - 回合失败 → `Failed`，错误串截到 500 字符再进库。
    //
    // `Empty` 不并进 `Ok`：前者是「任务在当前提示词下产不出话」（模型只肯调工具、
    // 或者回了个空串），后者是「正常跑完并说了点什么」。并成一种，用户在历史里就分不清
    // 「一切正常」和「该改写提示词了」。
    let outcome = match (result.is_ok(), capture.has_text()) {
        (true, true) => ScheduleRunOutcome::Ok,
        (true, false) => ScheduleRunOutcome::Empty,
        (false, _) => ScheduleRunOutcome::Failed,
    };
    let history_message_id = match outcome {
        ScheduleRunOutcome::Ok => capture.assistant_message_id.as_deref(),
        _ => None,
    };
    let history_error = error_text.as_deref().map(truncate_error);
    // 写历史**不能影响主流程**：历史是旁证，回合本身的结果才是这一轮的成败。这里
    // 无论 `record_schedule_run` 出什么问题都只 `warn!`，绝不把「记录失败」上升成
    // 「任务失败」——否则一次库抖动就会让用户以为提示词挂了。
    if let Err(err) = state
        .store()
        .record_schedule_run(NewScheduleRun {
            schedule_id: &schedule.id,
            ran_at: &started_at,
            outcome,
            message_id: history_message_id,
            error: history_error.as_deref(),
        })
        .await
    {
        tracing::warn!(
            schedule = %schedule.id,
            session = %schedule.session_id,
            error = %err,
            "写定时任务运行历史失败（不影响这一轮的结果）"
        );
    }

    // 4) 再写聚合结果。
    let written = match error_text.as_deref() {
        // 失败：只记错误，**不动**上一次的产出。`COALESCE` 会让 `last_message_id` /
        // `last_summary` 保持原值——「上次跑出来什么 + 这次为什么失败」比「只有错误」有用。
        Some(err) => {
            state
                .store()
                .mark_session_schedule_run(&schedule.id, &started_at, &next, Some(err))
                .await
        }
        // 成功：把「这次说了什么」一并记到任务行上。没拿到助手消息时传 `None`，
        // 与失败路径同理：`COALESCE` 保留旧值，而不是把上次的摘要擦成空。
        None => {
            let summary = capture.summary();
            state
                .store()
                .record_session_schedule_result(
                    &schedule.id,
                    &started_at,
                    &next,
                    None,
                    capture.assistant_message_id.as_deref(),
                    summary.as_deref(),
                )
                .await
        }
    };
    if let Err(err) = written {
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
