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
//!   `failed`，连同这一轮的 `steps` 与 `stop_reason`（跑了几步、停在哪，见
//!   [`stop_reason`]）。先写历史、再写聚合结果；写历史失败只 `warn!`，绝不影响这一轮本身。
//! - **连续没产出就自己停下**（[`AUTO_PAUSE_AFTER`]）。历史与聚合都写完之后数一次
//!   [`Store::consecutive_non_ok_runs`]：连着 5 轮不是 `ok` 就把任务停用并写清原因。
//!   暂停失败只 `warn!`——止损是旁支，不该把一轮真跑完的回合变成失败。
//! - **恢复后的第一轮要跟恢复前比一次**（0.104.0，[`recovery_verdict`]）。用户点了
//!   「恢复」之后最想知道的是「改了提示词到底有没有用」，而这个答案只有跑完一轮才知道。
//!   于是这一轮在写历史**之前**取恢复之前的最近 5 轮当基线，判出 `better` / `same` /
//!   `worse` 并连同基线条数一起落库；判定失败（读库错）只 `warn!`，绝不把这一轮变成失败。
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
    RunVerdict, ScheduleRun, ScheduleRunOutcome, SessionSchedule, SessionSchedulePatch, Store,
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

/// 「连续没产出就自己停下来」的止损线（0.102.0）：连着这么多轮 `outcome != ok` 就停用。
///
/// 数值和体检的 `EMPTY_STREAK_WINDOW`（也是 5）同口径，但**故意各自定义一份**：
///
/// - 体检（`lumen doctor` 的 `schedules.empty-streak`）是**提醒**——报一行，等人来看；
/// - 这里是**止损**——直接把任务关掉，不再烧 token。
///
/// 两者的松紧本来就该分开调：把体检窗口放宽到 7 轮，只是想让报告别太敏感；把止损线
/// 收紧到 3 轮，是因为一次跑一轮就要花掉真金白银。共用一个常量的话，改其中一个必然
/// 顺带改另一个，而这两种「误判」的代价完全不对称（多报一行 vs. 少跑一天）。
pub const AUTO_PAUSE_AFTER: i64 = 5;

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

/// 抽干事件流时顺带记下的东西：本轮的用户消息、产出消息、产出文本、调了几次工具。
#[derive(Debug, Default)]
struct TurnCapture {
    /// `TurnStarted.user_message` 的 id：用来补 `meta.scheduleId`。
    user_message_id: Option<String>,
    /// 本轮的助手消息 id，取**最后一条**（工具循环里每一步都是一条新助手消息）。
    assistant_message_id: Option<String>,
    /// 最后那条助手消息的文本，按 `TextDelta` 顺序拼起来。
    assistant_text: String,
    /// 这一轮真的执行了几次工具（数 `ToolStarted`，不数 `ToolCallDelta`）。
    ///
    /// 为什么不用 `ToolCallDelta`：那是流式参数碎片，**一次**调用会来几十条（每个分片一条），
    /// 累加出来的是 token 数而不是调用次数。`ToolStarted` 是「参数收齐、开始执行」那一刻，
    /// 一次调用一条，与 [`ChatEvent::ToolFinished`] 一一对应。
    tool_calls: usize,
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
            // 工具真的开始执行了才算一次调用。碎片（`ToolCallDelta`）不数，见字段注释。
            ChatEvent::ToolStarted { .. } => capture.tool_calls += 1,
            _ => {}
        }
    }
    capture
}

/// 「撞上限」判定的步数尺子。
///
/// 与 `turn.rs` 的 `MAX_STEPS_CAP` 同一个形状（`clamp(1, N)`）：写坏的配置不能让每一轮都
/// 被判成 `max_steps`，0 也不行（那样任何一轮都算撞上限）。
const STOP_MAX_STEPS_CAP: usize = 32;

/// 读设置失败时的步数上限兜底值（与 `AppSettings::default()` 的 12 不同：这里只是
/// 「不知道上限时按一个保守的小值遮一下」，见 [`capture_max_steps`] 的注释）。
const FALLBACK_MAX_STEPS: usize = 8;

/// 本轮的 `max_turn_steps`，clamp 到 `1..=STOP_MAX_STEPS_CAP`。
///
/// **读设置失败按 [`FALLBACK_MAX_STEPS`] 兜底、绝不向上返回错误**：停因是旁证，读一次
/// 设置失败不该把一轮成功的回合变成失败（那会让 `runs` 记成 `failed`、`last_error` 被写上，
/// 用户在界面上看到的是「模型挂了」，而真相只是这一次读库抖动）。
async fn capture_max_steps<H: ScheduleHost + ?Sized>(state: &Arc<H>, schedule_id: &str) -> usize {
    match state.store().app_settings().await {
        Ok(settings) => (settings.max_turn_steps as usize).clamp(1, STOP_MAX_STEPS_CAP),
        Err(err) => {
            tracing::warn!(
                schedule = %schedule_id,
                error = %err,
                max_steps = FALLBACK_MAX_STEPS,
                "读取设置失败，步数上限按兜底值判定停因"
            );
            FALLBACK_MAX_STEPS
        }
    }
}

/// 这一轮到底为什么停下——写进 `schedule_runs.stop_reason`，也是「下一轮该改什么」的线索。
///
/// 六种取值，判据按顺序短路（顺序即优先级，与 `run_one` 里的注释一一对应）：
///
/// - `error`：回合失败（`run_turn` 返回 `Err`）。此时 `steps` 一定是 0，错误串另存一列；
/// - `canceled`：被 `/cancel` 停掉（或登记回合时拿到的取消标志被置位）；
/// - `text`：说完了话——有非空白的 assistant 文本。最常见的一种；
/// - `max_steps`：`steps >= max_steps`，撞了步数上限就停了。**这一轮没有文本**也照样
///   说明「模型一直在调工具、把预算烧完了」，下一轮该调 `max_turn_steps` 或收紧提示词；
/// - `tools`：调过工具（`tool_calls > 0`）但没留下文本——只调工具就停了；
/// - `empty`：什么都没发生（一步就跑完、没调工具、也没文本）。
///
/// 写成纯函数是为了能在 `#[cfg(test)]` 里把六条分支直接钉住：`run_one` 里那六个条件的
/// 组合要真造出来得跑六个真实回合，而这里的判据本身与「回合」无关，只与几个计数有关。
fn stop_reason(
    result_ok: bool,
    canceled: bool,
    has_text: bool,
    tool_calls: usize,
    steps: usize,
    max_steps: usize,
) -> &'static str {
    if !result_ok {
        "error"
    } else if canceled {
        "canceled"
    } else if has_text {
        "text"
    } else if steps >= max_steps {
        "max_steps"
    } else if tool_calls > 0 {
        "tools"
    } else {
        "empty"
    }
}

/// 停因的中文说法，只给自动暂停的 `paused_reason` 用。
///
/// 历史行里存的仍是英文短标签（`tools` / `max_steps` / …）——那是给 SQL、CLI 的
/// `--json` 和页面用的稳定标识，不做本地化。这里翻译的是一句**给人看的话**：
/// 用户点开任务只知道「它被系统停了」，得同时看到「最近一次停在什么状态」才知道
/// 下一步该改提示词还是调上限。
///
/// 措辞与 `lumen schedule runs` 的表格同一套词；只有 `empty` 从表格里的「没产出」
/// 改成「没有产出」——它嵌在完整句子里（「最近一次停在没有产出」），两个字的缩写
/// 读起来像残句。
fn stop_reason_zh(stop_reason: &str) -> &'static str {
    match stop_reason {
        "text" => "正常回答",
        "tools" => "只调了工具",
        "max_steps" => "撞到步数上限",
        "empty" => "没有产出",
        "canceled" => "被取消",
        "error" => "出错",
        // 理论上走不到（`stop_reason` 只产出上面六个），但停因是 String → 中文，
        // 硬编码的 `_` 比 panic 合适：一句「原因不明」不该再弄坏一个已经坏掉的任务。
        _ => "未知原因",
    }
}

/// 恢复之后第一轮最多拿几条「恢复之前」的历史当基线（0.104.0）。
///
/// 5 与 [`AUTO_PAUSE_AFTER`] 同数不是巧合：把任务按停的正是最近这几轮，用户点「恢复」
/// 之前心里想的也是「刚才那几次」。再往前翻，比的是两个提示词版本的行为，混在一起反而
/// 看不出「这次改的到底有没有用」。
const VERDICT_BASELINE_RUNS: usize = 5;

/// 筛基线时先读多少条历史。
///
/// 读 20 再筛，是为了「恢复之后又跑了几轮」的情形：那时最新几条的 `ran_at` 已经晚于
/// `recovered_at`，先读 5 条可能会被这几轮自己挤满，一条恢复前的都剩不下。20 是
/// [`Store::consecutive_non_ok_runs`] 同一个口径，也够覆盖「恢复后跑过十几轮」的排障场景。
const VERDICT_SCAN_LIMIT: i64 = 20;

/// 「恢复之后到底有没有变好」的判定（0.104.0）：把这一轮与恢复之前的基线比一次。
///
/// 三条按顺序短路，规则写死在这里：
///
/// - 本轮 `Ok` → `Better`，**不看基线**。恢复任务是因为它停了；改完提示词之后终于有了
///   产出，这就是「变好」的全部含义。基线 0 条（历史被清过、或刚一恢复就跑）与基线全
///   `ok`（暂停另有原因）都不改变这个结论——把一次成功判成「没变化」，只会让用户以为
///   自己的修改白做了；
/// - 本轮不是 `Ok`、基线里一条 `ok` 都没有 → `Same`。之前就产不出东西，现在还是产不出，
///   提示词没改对（或者干脆没改）；
/// - 本轮不是 `Ok`、基线里有 `ok` → `Worse`。**这条最要紧**：恢复前它能说话，改了之后
///   反而不能了，问题极可能就出在这次改动上，得让人立刻看见。
///
/// 写成纯函数是为了把三条分支直接钉住：真造出三种基线要跑好几轮真实回合，而判据本身
/// 只与「这一轮的结局」和「基线里几条 ok」有关。
fn judge_verdict(outcome: ScheduleRunOutcome, baseline_ok: i64) -> RunVerdict {
    if outcome == ScheduleRunOutcome::Ok {
        RunVerdict::Better
    } else if baseline_ok == 0 {
        RunVerdict::Same
    } else {
        RunVerdict::Worse
    }
}

/// 算这一轮的 verdict 与基线，返回 `(verdict, baseline_runs, baseline_ok)`。
///
/// 调用点是**写历史之前**：这一轮自己的行还没进库，所以「恢复之前的行」不会被自己污染。
///
/// 三条路径：
/// - 没有 `recovered_at`（普通轮）：`(None, 0, 0)`，一次库都不读；
/// - 有：读最近 [`VERDICT_SCAN_LIMIT`] 条，只留 `ran_at < recovered_at` 的行，取最新
///   [`VERDICT_BASELINE_RUNS`] 条（`list_schedule_runs` 最新在前，所以这 5 条正是「紧挨着
///   恢复那一下的几轮」）；
/// - 读库失败：`(None, 0, 0)` 并 `warn!`。对比是**附加值**，不是这一轮的结论：读不到基线
///   只能说「这次比不了」，不能让一轮已经跑完的回合跟着失败（那会让用户在界面上看到
///   「模型挂了」，而真相只是一次读库抖动）。
async fn recovery_verdict<H: ScheduleHost + ?Sized>(
    state: &Arc<H>,
    schedule: &SessionSchedule,
    outcome: ScheduleRunOutcome,
) -> (Option<RunVerdict>, i64, i64) {
    let Some(recovered_at) = schedule.recovered_at.as_deref() else {
        return (None, 0, 0);
    };
    let runs = match state
        .store()
        .list_schedule_runs(&schedule.id, VERDICT_SCAN_LIMIT)
        .await
    {
        Ok(runs) => runs,
        Err(err) => {
            tracing::warn!(
                schedule = %schedule.id,
                error = %err,
                "读取恢复前的运行历史失败，本轮不判定 verdict"
            );
            return (None, 0, 0);
        }
    };
    let baseline: Vec<&ScheduleRun> = runs
        .iter()
        .filter(|run| run.ran_at.as_str() < recovered_at)
        .take(VERDICT_BASELINE_RUNS)
        .collect();
    let baseline_runs = baseline.len() as i64;
    let baseline_ok = baseline
        .iter()
        .filter(|run| run.outcome == ScheduleRunOutcome::Ok)
        .count() as i64;
    (
        Some(judge_verdict(outcome, baseline_ok)),
        baseline_runs,
        baseline_ok,
    )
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
/// 3. 先算「恢复后第一轮有没有变好」（[`recovery_verdict`]），再按这一轮的真实结局写
///    一条历史（`ok` / `empty` / `failed`，见 [`ScheduleRunOutcome`]），连同
///    `verdict` / `baseline_runs` / `baseline_ok` 一起走
///    `record_session_schedule_run`。**写失败只 `warn!`**，不影响这一轮的成败；
/// 4. 再写任务行上的聚合：成功走 `record_session_schedule_result(id, started_at, next,
///    None, message_id, summary)`，把「这一轮说了什么」记下来；失败走
///    `mark_session_schedule_run(id, started_at, next, Some(err))`，**不清上次的产出**
///    （store 侧 `COALESCE` 保留旧值）。拿不到助手消息时 `message_id` / `summary`
///    传 `None`，同样保留旧值。**失败不自动停用**——网络抖动、模型抽风都不该让用户的
///    任务悄无声息地死掉；只有「会话没了」这种不可恢复的情形才停用。
///
/// 第 3、4 步是两张表：`session_schedule_runs` 一行一轮，`session_schedules` 只有一行。
/// 0.104.0 之后 store 侧把「历史」单独开成 `record_session_schedule_run`（它才是带
/// `verdict` 的那个入口），`record_session_schedule_result` / `mark_session_schedule_run`
/// 只管聚合。所以失败轮**不必**为了带上 verdict 改走别处：verdict 在第 3 步已经无条件
/// 跟着历史行落库了，"恢复后第一轮就 failed" 一样会被标成 `Worse` / `Same`。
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
            // 「恢复之后第一轮就发现会话没了」也是一种结局：照样跟恢复前的基线比一次。
            // 会话被删不是模型的问题，但用户看到 `worse` 至少能确认「这次恢复没救回来」，
            // 而不是以为任务还在正常跑。
            let (verdict, baseline_runs, baseline_ok) =
                recovery_verdict(state, schedule, ScheduleRunOutcome::Failed).await;
            // 和收尾处同一个顺序：先历史、后聚合。这一轮也确实算跑过（`runs` 会 +1），
            // 历史里就该有一条 `failed`，否则「runs=1 但历史为空」对不上账。
            //
            // 0.104.0 起历史统一走 `record_session_schedule_run`：它比老的
            // `record_schedule_run` 多三个尾参数（`verdict` / `baseline_runs` /
            // `baseline_ok`）。老签名没有这个位置，而「恢复后第一轮就失败」恰恰是最
            // 该被标成 `Worse` 的一种结局——要带上判定，就只能走新入口。
            if let Err(err) = state
                .store()
                .record_session_schedule_run(
                    &schedule.id,
                    &started_at,
                    ScheduleRunOutcome::Failed,
                    None,
                    Some(reason),
                    // 一轮都没开始跑：0 步，停因就是「失败」。这一条不能省——它和正常收尾
                    // 写的是同一张表，缺列会让人以为「这一轮没记步数」而不是「它没跑」。
                    0,
                    Some("error"),
                    verdict,
                    baseline_runs,
                    baseline_ok,
                )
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

    // 「跑了几步、停在哪」。步数只认 `TurnOutcome.steps`：失败的一轮是 0 步，**不要**
    // 拿 `tool_calls + 1` 之类去猜——工具循环的「一步」是「一次模型往返」，与调了几次
    // 工具不是一回事（一步里可以并行好几个工具，也可以一个都不调）。
    let steps = result.as_ref().map(|o| o.steps).unwrap_or(0) as i64;
    let canceled = result.as_ref().is_ok_and(|o| o.canceled);
    let max_steps = capture_max_steps(state, &schedule.id).await;
    let stop_reason = stop_reason(
        result.is_ok(),
        canceled,
        capture.has_text(),
        capture.tool_calls,
        steps as usize,
        max_steps,
    );
    if stop_reason == "max_steps" {
        // 撞上限是「这一轮没说完」，不是「这一轮坏了」：留一行日志，方便对着步数上限排障。
        tracing::info!(
            schedule = %schedule.id,
            steps = steps,
            max_steps = max_steps,
            "定时任务撞到步数上限，本轮没有产出文本"
        );
    }

    // 写历史**不能影响主流程**：历史是旁证，回合本身的结果才是这一轮的成败。这里
    // 无论 `record_session_schedule_run` 出什么问题都只 `warn!`，绝不把「记录失败」上升成
    // 「任务失败」——否则一次库抖动就会让用户以为提示词挂了。
    //
    // 0.104.0 起这一行还带「恢复后第一轮有没有变好」。判定必须在**写历史之前**算完：
    // 这一轮自己的行一旦落库，就会被当成基线的一部分，「比恢复前」变成「比自己」。
    // 只有 `recovered_at` 非空的那一轮才有结论；store 侧写这一行时会顺手把它清成
    // `NULL`，所以第二轮回落到普通的「没有对比」。
    //
    // 历史与聚合是两张表、两个入口：`record_session_schedule_run` 只写
    // `session_schedule_runs`（一行一轮，唯一带 `verdict` 的地方），
    // `record_session_schedule_result` / `mark_session_schedule_run` 只写
    // `session_schedules`（一行一任务）。这里显式把算好的结论传下去而不是留 `None`，
    // 是因为判定口径在调度器这边：`Ok` 一律算 `Better`（见 [`judge_verdict`]），而
    // store 在 `None` 时的兜底是另一把尺子（`ok` 占比，基线全 `ok` 时会把一次成功
    // 判成 `Same`）。给了结论，结论就以这里为准。
    let (verdict, baseline_runs, baseline_ok) = recovery_verdict(state, schedule, outcome).await;
    if let Some(verdict) = verdict {
        tracing::info!(
            schedule = %schedule.id,
            outcome = %outcome,
            verdict = %verdict,
            baseline_runs = baseline_runs,
            baseline_ok = baseline_ok,
            "恢复后的第一轮：与恢复前的基线比过了"
        );
    }
    if let Err(err) = state
        .store()
        .record_session_schedule_run(
            &schedule.id,
            &started_at,
            outcome,
            history_message_id,
            history_error.as_deref(),
            steps,
            Some(stop_reason),
            verdict,
            baseline_runs,
            baseline_ok,
        )
        .await
    {
        tracing::warn!(
            schedule = %schedule.id,
            session = %schedule.session_id,
            error = %err,
            "写定时任务运行历史失败（不影响这一轮的结果）"
        );
    }

    // 4) 再写聚合结果。verdict 不在这里：聚合表 `session_schedules` 没有这三列，
    //    结论已经随上面那条历史行落库，再写一遍只会多一处不一致的来源。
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

    // 5) 连续没产出就自己停下来（0.102.0）。
    //
    //    位置在**写历史之后、写聚合之后**，两件都不是巧合：
    //    - 写历史之后：streak 数的是库里的行。这一轮自己的那条历史必须先落库，否则永远
    //      差一轮——4 条 `empty` 之后再跑一轮，查出来仍是 4，止损线变成「6 轮」；
    //    - 写聚合之后：暂停会改 `enabled` 与 `paused_reason`，聚合写（`record_..._result`
    //      / `mark_..._run`）只碰 `last_*` / `runs` / `next_run_at`，先后无所谓，但把
    //      暂停放最后，语义上是「这一轮记完了，顺手做个决定」，与上面「先跑后记」同一顺序。
    //
    //    只对 `outcome != Ok` 数：`ok` 的一轮本身就是 streak 的终点，白白查一次库而已。
    //
    //    停用的任务本来就不会被 `due_session_schedules` 领走（它只看 `enabled` 与
    //    `next_run_at`），所以这里不需要再判一次 `enabled`——重复暂停是幂等的。
    if outcome != ScheduleRunOutcome::Ok {
        let streak = state
            .store()
            .consecutive_non_ok_runs(&schedule.id)
            .await
            // 数不出来就当 0：读一次库抖了就暂停任务，等于「因为读不到证据所以判它有罪」。
            // 下一轮还会再数一次，真到了止损线照样会停。
            .unwrap_or(0);
        if streak >= AUTO_PAUSE_AFTER {
            let reason = format!(
                "连续 {streak} 轮没有产出（最近一次停在{}），已自动暂停；\
                 改好提示词或调高步数上限后在页面上点「恢复」",
                stop_reason_zh(stop_reason)
            );
            match state
                .store()
                .pause_session_schedule(&schedule.id, &reason)
                .await
            {
                Ok(_) => tracing::info!(
                    schedule = %schedule.id,
                    session = %schedule.session_id,
                    streak = streak,
                    "定时任务连续 {} 轮没有产出，已自动暂停",
                    streak
                ),
                // **暂停失败只 warn**：这一轮确实跑完了，`outcome` 也已经落库，把
                // `Ok(())` 改成 `Err` 会让 `run_due` 记一条「执行失败」、`ran` 不计数，
                // 用户在页面上看到的是「模型挂了」，而真相只是一次写库失败。任务仍然开着，
                // 下一 tick 照旧跑，下一轮到了止损线还会再试一次暂停。
                Err(err) => tracing::warn!(
                    schedule = %schedule.id,
                    session = %schedule.session_id,
                    streak = streak,
                    error = %err,
                    "自动暂停定时任务失败（不影响这一轮的结果）"
                ),
            }
        }
    }

    // 到这里返回的是**这一轮**的成败，不是「任务还开着吗」：跑完但没产出（`Empty`）是
    // 成功的一轮，被自动暂停也是成功的一轮——`run_due` 该把它算进 `ran`，而不是在日志里
    // 记一条「执行失败」。暂停是止损的副作用，不是回合的结局。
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

#[cfg(test)]
mod tests {
    use super::{judge_verdict, stop_reason, stop_reason_zh};
    use lumen_store::{RunVerdict, ScheduleRunOutcome};

    /// 恢复后首轮的三条判定分支（0.104.0）。
    ///
    /// 判据只与「这一轮的结局」和「基线里几条 `ok`」有关，与真实回合发生了什么无关，
    /// 所以纯函数单测比造三种真实基线更直接；行为层面（基线怎么数、什么时候清开关）
    /// 由 `tests/scheduler.rs` 那四条覆盖。
    #[test]
    fn verdict_rules_are_fixed() {
        // 有产出就是变好，**不看基线**：基线全 ok 也一样。
        assert_eq!(judge_verdict(ScheduleRunOutcome::Ok, 0), RunVerdict::Better);
        assert_eq!(judge_verdict(ScheduleRunOutcome::Ok, 5), RunVerdict::Better);
        // 一直产不出：之前没有 ok，现在还是没有。
        assert_eq!(
            judge_verdict(ScheduleRunOutcome::Empty, 0),
            RunVerdict::Same
        );
        assert_eq!(
            judge_verdict(ScheduleRunOutcome::Failed, 0),
            RunVerdict::Same
        );
        // 之前能产、改了之后不能：最要紧的一条。
        assert_eq!(
            judge_verdict(ScheduleRunOutcome::Empty, 1),
            RunVerdict::Worse
        );
        assert_eq!(
            judge_verdict(ScheduleRunOutcome::Failed, 5),
            RunVerdict::Worse
        );
    }

    /// 停因的中文话术（只出现在自动暂停的 `paused_reason` 里）也是用户会读到的句子，
    /// 六个取值一个都不能漏、也不能串。
    #[test]
    fn stop_reason_zh_covers_every_label() {
        assert_eq!(stop_reason_zh("text"), "正常回答");
        assert_eq!(stop_reason_zh("tools"), "只调了工具");
        assert_eq!(stop_reason_zh("max_steps"), "撞到步数上限");
        assert_eq!(stop_reason_zh("empty"), "没有产出");
        assert_eq!(stop_reason_zh("canceled"), "被取消");
        assert_eq!(stop_reason_zh("error"), "出错");
        // 兜底：库里/将来多出来的标签不该 panic，也不该显示空白。
        assert_eq!(stop_reason_zh("something_new"), "未知原因");
    }

    /// 默认这套参数：跑成功、没取消、有文本、调过一次工具、走了两步、上限 8。
    /// 六个用例各自只改一处，这样「判据顺序」本身也被钉住了。
    const MAX: usize = 8;

    #[test]
    fn failed_turn_is_error() {
        // 失败压过其他一切：即使有文本、有工具调用，停因也只能是 error。
        assert_eq!(stop_reason(false, false, true, 3, 5, MAX), "error");
        assert_eq!(stop_reason(false, true, false, 0, 0, MAX), "error");
    }

    #[test]
    fn canceled_turn_is_canceled() {
        // 取消优先于「有文本」：被 /cancel 停掉的一轮可能已经吐了半段话。
        assert_eq!(stop_reason(true, true, true, 1, 2, MAX), "canceled");
        assert_eq!(stop_reason(true, true, false, 0, 1, MAX), "canceled");
    }

    #[test]
    fn text_wins_over_steps_and_tools() {
        // 说了话就是 text——哪怕同时撞了上限、调过工具。
        assert_eq!(stop_reason(true, false, true, 2, MAX, MAX), "text");
    }

    #[test]
    fn no_text_falls_back_to_max_steps_tools_empty() {
        // 没文本：撞上限 > 调过工具 > 什么都没发生。
        assert_eq!(stop_reason(true, false, false, 1, MAX, MAX), "max_steps");
        assert_eq!(stop_reason(true, false, false, 1, 3, MAX), "tools");
        assert_eq!(stop_reason(true, false, false, 0, 1, MAX), "empty");
        // 边界：`steps == max_steps` 就算撞上限（`>=`，不是 `>`）。
        assert_eq!(stop_reason(true, false, false, 0, MAX, MAX), "max_steps");
    }
}
