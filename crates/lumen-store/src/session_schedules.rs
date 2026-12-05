//! 会话定时任务（Session Schedules）：存储层。
//!
//! 名字里的 `session_schedule` 前缀不是啰嗦：0.94.0 的 `orchestration.rs` 已经
//! 占了 `create_schedule` / `list_schedules` / `get_schedule` / `update_schedule`
//! / `due_schedules(now)` 这组方法名，表 `schedules` 也被编排计划占用。同一张
//! `impl Store` 上不能有两个同名方法，所以本模块的方法与表统一带 `session_`
//! 前缀；类型名保持 `Schedule` / `NewSchedule` / `SchedulePatch`（在 crate 根
//! 导出，不与 `orchestration::Schedule` 冲突）。
//!
//! 一张表、七个动词。整个模块只做一件事：让「哪个会话该在什么时候跑哪段提示词」
//! 有一个唯一的事实来源，并且**同一套校验**同时服务于 HTTP 与 CLI——校验放在
//! store 里而不是 handler 里，是因为 CLI 也走这里：两处各写一遍必然漂移，最后
//! 表现为「curl 建得出来、`lumen schedule add` 报错」这种没人愿意查的差异。
//!
//! 时间语义（三句话概括）：
//!
//! - **创建不立刻跑**。`next_run_at = now + every_secs`。新建即触发会让「每 60 秒」
//!   的配方在保存的瞬间先打一发，用户看到对话里凭空多出一轮，第一反应是 bug。
//! - **改文案不动节奏**。改 `name` / `prompt` 只是改字，用户不该因为顺手修了个
//!   错别字就重置「下一次」；只有改 `every_secs`、或从禁用切回启用才重算。
//! - **禁用保留时间**。禁用时 `next_run_at` 保持原值——不重置成过去，也不推到
//!   未来；重新启用那一刻才从 `now` 重新起算，避免启用瞬间补跑一堆欠账。
//!
//! 到期判定用字符串比较（`next_run_at <= ?`）：`time::now_iso()` 固定输出
//! UTC + 毫秒 + `Z` 的定长 RFC3339，字典序等于时间序，所以不必在 SQL 里解时间。
//! 这条前提由 write 侧的 `shift` 统一保证——**任何写 `next_run_at` 的路径都必须
//! 经过它**，否则比较就不可靠了。

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use lumen_core::ids;
use lumen_core::{time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::{bool_to_i64, db_err, i64_to_bool, Store};

/// 最短间隔：1 分钟。再短就和「一轮对话」的耗时同量级，调度器会挤在一起跑。
pub const SCHEDULE_EVERY_SECS_MIN: i64 = 60;

/// 最长间隔：30 天。再长就属于「记 calendar」而不是「定时任务」，也没人验证得了。
pub const SCHEDULE_EVERY_SECS_MAX: i64 = 2_592_000;

/// 名字上限（按字符数，不按字节）：长到 80 已经能在列表里显示不下了。
pub const SCHEDULE_NAME_MAX_CHARS: usize = 80;

/// 提示词上限：和 `session prompt` 的量级对齐，避免一次 tick 塞进几万字。
pub const SCHEDULE_PROMPT_MAX_CHARS: usize = 8_000;

/// 一轮 tick 最多领多少条：上限夹住，防止某个坏掉的库把 tick 拖成分钟级。
pub const SCHEDULE_DUE_LIMIT_MAX: i64 = 32;

/// 「在报错的任务」最多列多少条：体检只取前 5 个做 `detail`，`--failing` 也只
/// 用来让人扫一眼。夹在 200 是防一个坏掉的库把输出刷到没法看。
pub const SCHEDULE_FAILING_LIMIT_MAX: i64 = 200;

/// 每条任务最多留多少条运行历史（0.99.0，表 `session_schedule_runs`）。
///
/// 50 是「够排障、又不至于随任务数线性膨胀」的折中：一天一轮能回看一个多月，
/// 每分钟一轮能回看最近一小时——后者恰恰是最需要「刚才连续失败了几次」的场景。
/// 剪枝跟着写入走（同一个事务里一条 `DELETE`），不另外起定时清理任务。
pub const SCHEDULE_RUNS_PER_TASK: i64 = 50;

/// 一次最多读多少条运行历史。和 `/api/skills/usage` 的 `limit` 同一个上限，
/// 免得两个分页参数的边界各自漂移。
pub const SCHEDULE_RUNS_LIMIT_MAX: i64 = 200;

/// 「连续空产出」的观察窗口（0.101.0）：只看每个任务最近这么多轮。
///
/// 5 和每天的节奏无关，它回答的是「这几天它到底产出了什么」：一次偶发的 `empty`
/// 不值得报，连着五轮都没一条 `ok` 才说明这个任务**现在**不工作。
pub const EMPTY_STREAK_WINDOW: i64 = 5;

/// 「连续空产出」的最少样本数（0.101.0）：窗口内至少这么多条记录才判。
///
/// 2 条 `empty` 可能只是刚建好的任务头两次没跑出东西；攒到 3 条才说明
/// 「这不是一次意外，是它一直这样」。
pub const EMPTY_STREAK_MIN_RUNS: i64 = 3;

/// 每条任务最多留多少条提示词历史（0.105.0，表 `session_schedule_prompts`）。
///
/// 20 条不是「历史能有多长」的预算，而是「回退能退多远」的预算：一轮改稿通常
/// 连着试三五次，20 个版本足够把这次折腾完整回放；再往前翻的多半是半年以前的
/// 老文案，留着只会让「上一版」这个动作变得不可信（退到哪一版都看不出差别）。
pub const SCHEDULE_PROMPTS_PER_TASK: i64 = 20;

/// 一次最多读多少条提示词历史：与 [`SCHEDULE_PROMPTS_PER_TASK`] 同一个上限。
///
/// 读比写多没有意义——库里根本不会存在超过 20 条，多要只会让调用方以为
/// 「是不是还有更早的没读到」。
pub const SCHEDULE_PROMPTS_LIMIT_MAX: i64 = 20;

/// `/attempts` 不给 `limit` 时读多少条恢复尝试（0.105.0）。
///
/// 10 条够看清楚「最近几次改动分别把结果推到哪」，又不会让响应长出用不上的
/// 老结论；趋势判读另有自己的窗口（[`RECOVERY_TREND_WINDOW`]）。
pub const RECOVERY_ATTEMPTS_DEFAULT: i64 = 10;

/// 一次最多读多少条恢复尝试（0.105.0）：和运行历史同量级。
pub const RECOVERY_ATTEMPTS_LIMIT_MAX: i64 = 50;

/// 趋势判读的窗口（0.105.0）：只看最近这么多条恢复尝试。
///
/// 20 与 [`SCHEDULE_RUNS_PER_TASK`] 的 50 不同：趋势回答的是「**此刻**还该不该
/// 再改提示词」，不是「这个任务历史上好不好」，窗口越长越容易被几个月前的好日子
/// 稀释成一句「还不错」。
pub const RECOVERY_TREND_WINDOW: i64 = 20;

/// 连续两次更差时给出的建议（0.105.0）。文案在 store 里定，HTTP / CLI / 体检
/// 三处共用同一句：各自拼一句必然漂移，用户看到两种说法就会怀疑是哪边算错了。
pub const ADVICE_REGRESSING: &str = "连续两次更差：改的方向可能错了，先回退上一版提示词再试";

/// 整个窗口里没有明显集中的停因时的兜底结论（0.108.0）。
///
/// 它写的是「下一步该看什么」而不是「一切正常」：合计分散只说明没有**跨任务**的
/// 共同成因，单条任务可能仍然卡得很死。
pub const ADVICE_INSIGHTS_NONE: &str = "没有明显集中的停因：继续按单条任务的时间线看";

/// 改了两轮仍没有变好时给出的建议（0.105.0）。
pub const ADVICE_STUCK: &str = "改了两轮还是没变好：先看看最近那一轮停在哪个原因，别再改提示词了";

/// 当前这版两轮都没变好、但历史上有某一版变好过时的建议（0.106.0）。
///
/// 与 [`ADVICE_STUCK`] 的区别只在**有回头路**：那一版真的把结果推好过，这不是
/// 「换个方向猜」，而是「回到已知有效的版本上，再换个角度」——所以文案必须带上
/// 版本号，否则用户还是不知道该回哪一版。序号从 1 起（`index + 1`）：给人看的编号
/// 不数 0。
pub fn advice_backtrack(index: i64) -> String {
    format!(
        "这一版改了 2 轮都没变好，但第 {} 版曾经变好过：先回到那一版，再换个角度重写",
        index + 1
    )
}

/// 提示词预览按字符截断的长度（0.106.0）。
const PROMPT_PREVIEW_CHARS: usize = 60;

/// 一版提示词最多给多少条差异行（0.107.0）。
///
/// 40 是「一屏读完」的量级：差异行回答的是「这一版相对上一版动了哪几句」，不是
/// 补丁文件——真要逐行比对，该去看两版的 `prompt` 全文。超过 40 行说明这次是重写
/// 而不是微调，此时前 40 行已经够回答「还是不是同一段话」，多给只会把响应撑长。
pub const PROMPT_DIFF_LINES_MAX: usize = 40;

/// LCS 表的格子上限（`上一版行数 × 这一版行数`，0.107.0）。
///
/// 文案本身有 [`SCHEDULE_PROMPT_MAX_CHARS`] 的 8000 字上限，正常一版几十行，表小到
/// 不值一提；但「一行一个字」的极端文案能凑出 8000×8000 = 6400 万格（256MB），为
/// 了「哪几行变了」去吞掉进程的堆不值当。超过这个预算就退化成「中间那段全变了」，
/// 并把 `truncated` 置真——它表达的正是「这份结果不完整」。
const PROMPT_DIFF_CELLS_MAX: usize = 4_000_000;

/// 跨任务透视的时间窗下限（0.108.0，`/insights?days=`）。
pub const SCHEDULE_INSIGHTS_DAYS_MIN: i64 = 1;

/// 跨任务透视的时间窗上限（0.108.0）：一年。再长的窗口只是把几年前的老行为
/// 拖进来一起平均，得不出「这一阵子卡在哪」。
pub const SCHEDULE_INSIGHTS_DAYS_MAX: i64 = 365;

/// 不给 `days` 时看多少天（0.108.0）。和 `/api/skills/usage` 的默认窗口同一个量级。
pub const SCHEDULE_INSIGHTS_DAYS_DEFAULT: i64 = 30;

/// 容量变更记录里 `field` 目前唯一的取值（0.110.0）。
///
/// 用的是设置项的名字（`AppSettings.maxTurnSteps` 的驼峰写法），不是列名也不是
/// 中文：这条值会被写进库、被文档引用、被测试断言，三处必须一模一样。
pub const CAPACITY_FIELD_MAX_TURN_STEPS: &str = "maxTurnSteps";

/// 改完容量以后：还没有任何一轮落在变更之后（0.110.0）。
///
/// 三态里的「不知道」，不是「没用」。改完上限立刻去看，本来就不该有数据——把
/// 它算成 `no-effect` 会让每次刚改完的人都以为白改了。
pub const CAPACITY_VERDICT_PENDING: &str = "pending";

/// 改完容量以后，原本撞线的那批任务一轮都没再撞线（0.110.0）。
pub const CAPACITY_VERDICT_WORKED: &str = "worked";

/// 改完容量以后，原本撞线的那批任务仍然撞线（0.110.0）。
///
/// 有至少一轮、且其中仍有 `max_steps`。注意它只说「上限还不是瓶颈」这件事没被
/// 证伪——不保证别的原因（提示词、工具）就没事。
pub const CAPACITY_VERDICT_NO_EFFECT: &str = "no-effect";

/// 判定「连续几次改动都没用」时最多回看多少条改动记录（0.111.0）。
///
/// 这个数不是为了省事，而是为了避免把一次请求变成 N 次聚合：每条改动都要在
/// 自己的窗口里数一遍轮次，20 条就是 20 次查询的上限。再往前的改动早就被后来
/// 的改动盖住了——读的人关心的是「刚才这两三次」，不是半年前的某个下午。
const CAPACITY_STREAK_SCAN: usize = 20;

/// 停因 → 中文说法（0.108.0 从 api 侧挪进来）。
///
/// 这张表原先只长在 `crates/lumen-api/src/routes/schedule_rescue.rs` 里，纯粹为了
/// 展示；0.108.0 的跨任务透视要按停因给 `label`，如果在 store 里再抄一份就是第三
/// 份，所以搬到这里，api 侧的 `stop_reason_zh` 改成直接调 [`stop_reason_label`]。
///
/// `lumen-agent` 的调度器还有一张同内容的表（判定/记账用，不 `pub`）：那侧不能依赖
/// store 的展示层，所以仍然是两份，但每次改文案只需同步两处而不是三处。
pub fn stop_reason_label(reason: &str) -> &'static str {
    match reason {
        "text" => "正常回答",
        "tools" => "只调了工具",
        "max_steps" => "撞到步数上限",
        "empty" => "没有产出",
        "canceled" => "被取消",
        "error" => "出错",
        _ => "未知原因",
    }
}

/// `stop_reason IS NULL` 那些轮次的标签（0.108.0）。
///
/// 刻意与「未知原因」分开、而且带上版本号：NULL 不是脏数据，是 0.100.0 之前那张
/// 表根本没有这一列。一句「没记录（0.100.0 之前）」把「数据比行为少」这件事直接
/// 摆在桶名里——把它并进别的桶就等于假装那批历史也是按成因记下来的。
pub const STOP_REASON_UNRECORDED_LABEL: &str = "没记录（0.100.0 之前）";

/// 一条停因「恢复后更容易变差」的最小样本量（0.108.0）。
///
/// 少于 3 轮就说「变差」是把一两轮的波动当趋势；3 轮是「一次比较 + 一次复现 +
/// 一次反证」的下限。
const INSIGHTS_REGRESS_MIN_RUNS: i64 = 3;

/// 顶层结论用的占比阈值（百分比，0.108.0）：40%。
///
/// 整数比较写成 `part * 100 >= total * 40`，不做浮点：占比结论要能被复述成
/// 「近一半」，小数点在两次复述之间会漂。
const INSIGHTS_SHARE_PERCENT: i64 = 40;

/// 一条任务要进「该动手」名单，至少得在同一停因（`max_steps`）上撞几次（0.109.0）。
///
/// 2 次才算「反复」：1 次是偶发（长文件、临时加了个大任务），把它列进名单等于让
/// 用户去调一个没坏的东西。与顶层建议的 3 轮阈值不同是有意的——建议是「这一类
/// 停因值得注意」，名单是「这条任务值得动手」，后者门槛可以低一档。
pub const INSIGHT_TARGET_MIN_RUNS: i64 = 2;

/// `targets` 最多列几条（0.109.0）：5 条。
///
/// 名单是「现在该动手的」，不是「全量清单」。超过 5 条说明问题普遍到了环境层，
/// 再多列也只会让用户从第一行读不到最后一行；完整分布看 `byStopReason` 与单条
/// 任务的时间线。
pub const INSIGHT_TARGET_MAX: usize = 5;

/// 所有读取共用的列序，和 [`row_to_session_schedule`] 一一对应。
const COLUMNS: &str = "id, session_id, name, prompt, every_secs, enabled, \
                       last_run_at, next_run_at, last_error, last_message_id, last_summary, \
                       runs, created_at, updated_at, paused_reason, recovered_at";

/// 运行历史表的列序，和 [`row_to_schedule_run`] 一一对应。
const RUN_COLUMNS: &str =
    "id, schedule_id, ran_at, outcome, message_id, error, steps, stop_reason, \
                           verdict, baseline_runs, baseline_ok";

/// 一条定时任务。
///
/// 字段全部是「读出来的样子」，不做懒计算：`next_run_at` 已经在库里，`runs` 已经
/// 是累计值，前端/CLI 拿到就能直接显示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSchedule {
    pub id: String,
    pub session_id: String,
    pub name: String,
    pub prompt: String,
    pub every_secs: i64,
    pub enabled: bool,
    pub last_run_at: Option<String>,
    pub next_run_at: String,
    pub last_error: Option<String>,
    /// 最近一次成功产出的消息 id。失败的一轮不覆盖它（`COALESCE` 写入）。
    pub last_message_id: Option<String>,
    /// 最近一次成功产出的一句话摘要。同上：失败不清空，用户要能同时看到
    /// 「上次跑出来的东西」和「这次为什么失败」。
    pub last_summary: Option<String>,
    pub runs: i64,
    pub created_at: String,
    pub updated_at: String,
    /// 自动暂停的原因（0.102.0）。`None` 表示「没有被系统停过」——用户手工停用的
    /// 任务也是 `None`：那条路径会把这个字段清空，与「系统替我关的」区分开。
    /// 只用于展示，**不参与调度判定**：到期挑选只看 `enabled` 与 `next_run_at`。
    pub paused_reason: Option<String>,
    /// 「恢复的时刻」（0.104.0）。`resume_session_schedule` 写 `now`，恢复后的第一轮
    /// 被记下来之后清回 `NULL`。
    ///
    /// 它不是审计字段，而是一个**开关**：非 `NULL` 表示「下一次运行才是对比的对象」。
    /// 这正是「改完提示词到底有没有变好」能被回答的原因——没有它，历史里分不清哪一轮
    /// 是改动前的、哪一轮是改动后的。**不改 `next_run_at`**：恢复不是重置周期。
    pub recovered_at: Option<String>,
}

/// 创建入参。`next_run_at` 不在这里：它由 `every_secs` 推出来，调用方无从干预。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionSchedule {
    pub session_id: String,
    pub name: String,
    pub prompt: String,
    pub every_secs: i64,
    pub enabled: bool,
}

/// 局部更新。`None` 一律表示「这一项没动」，不是「改成空」。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSchedulePatch {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub every_secs: Option<i64>,
    pub enabled: Option<bool>,
}

fn id() -> String {
    ids::prefixed("sched")
}

/// 一轮执行最后落在哪个状态上（0.99.0）。
///
/// 三个值就是调度器能得出的全部结论，没有第四个：
///
/// - `Ok`：真的产出了东西（有 `message_id`，通常还有摘要）；
/// - `Empty`：跑完了、没报错，但**没有可展示的产出**（模型返回空、或者这一轮被
///   判定为无事可做）。它和 `Failed` 必须分开：`empty` 不该把任务标红，但连续
///   10 次 `empty` 又确实说明提示词该改了；
/// - `Failed`：这一轮报错了（有 `error`，没有产出）。
///
/// 序列化成小写字面量（`ok` / `empty` / `failed`），和库里的 `CHECK` 约束、索引
/// 顺序、前端 `=== 'ok'` 的判断三处同一套词。`FromStr` 只在读库时用，所以非法值
/// 走 `internal` 而不是 `bad_request`：库里的脏值不是调用方的错。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleRunOutcome {
    Ok,
    Empty,
    Failed,
}

impl ScheduleRunOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Empty => "empty",
            Self::Failed => "failed",
        }
    }

    /// 这一轮算不算「没问题」。`Empty` 也算：没报错就是没报错，要不要标红是调用方
    /// 的事（体检只看 `Failed`，避免把「空产出」渲染成故障）。
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Ok | Self::Empty)
    }
}

impl std::str::FromStr for ScheduleRunOutcome {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "ok" => Ok(Self::Ok),
            "empty" => Ok(Self::Empty),
            "failed" => Ok(Self::Failed),
            _ => Err(Error::internal(format!("无效的运行结果: {value}"))),
        }
    }
}

impl std::fmt::Display for ScheduleRunOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 「恢复后的第一轮」比恢复之前好还是差（0.104.0）。
///
/// 三个取值就是一次对比能得出的全部结论，和 [`ScheduleRunOutcome`] 一样没有第四个：
///
/// - `Better`：这一轮 `ok`，而恢复之前的基线并不是全 ok；
/// - `Same`：和基线同一个水平（两边都 ok，或者两边都没有 ok）；
/// - `Worse`：这一轮没产出，而基线是产出过的。
///
/// **只在「有 `recovered_at` 的那一轮」写**，之后的轮次一律 `NULL`——不做长期对比：
/// 长期对比要有地方记住基线，会让「值不值得跑」随历史漂移；这里只回答一次
/// 「改动生效后的第一轮，比改动之前好还是差」。
///
/// 序列化成小写字面量（`better` / `same` / `worse`），与库里的值、文档、前端判断
/// 三处同一套词。读库时**不走这个枚举**（[`ScheduleRun::verdict`] 是 `Option<String>`）：
/// 历史是只读证据，遇到不认识的标签应当原样带出来，而不是让整次查询失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunVerdict {
    Better,
    Same,
    Worse,
}

impl RunVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Better => "better",
            Self::Same => "same",
            Self::Worse => "worse",
        }
    }
}

impl std::fmt::Display for RunVerdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 把「这一轮」与「恢复之前的基线」换算成同一个结论。
///
/// 尺子是 **`ok` 占比**：基线是 `baseline_ok / baseline_runs`，这一轮是 `1/1`（`ok`）
/// 或 `0/1`（`empty` / `failed`）。两边交叉相乘比较，不引入浮点：
///
/// ```text
/// this_ok * baseline_runs  >  baseline_ok  → Better
/// this_ok * baseline_runs ==  baseline_ok  → Same
/// this_ok * baseline_runs  <  baseline_ok  → Worse
/// ```
///
/// `baseline_runs` 为 0（恢复前一轮都没跑过）时按 1 算：`ok` → `Better`（从无到有），
/// 否则 `Same`（本来就没产出过，谈不上变差）。这正好满足边界要求——恢复后第一轮就是
/// `failed` 时，结论也一定落在 `Same` 或 `Worse` 上，不会缺席。
///
/// `empty` 与 `failed` 在这一把尺子上同权（都不是产出），和
/// [`Store::consecutive_non_ok_runs`] / [`Store::empty_streaks`] 的口径一致：
/// 「变好了没有」问的是产不产出，不是报没报错。
fn verdict_against(baseline_runs: i64, baseline_ok: i64, ok: bool) -> RunVerdict {
    let runs = baseline_runs.max(1);
    let this_ok = i64::from(ok);
    match (this_ok * runs).cmp(&baseline_ok.max(0)) {
        std::cmp::Ordering::Greater => RunVerdict::Better,
        std::cmp::Ordering::Equal => RunVerdict::Same,
        std::cmp::Ordering::Less => RunVerdict::Worse,
    }
}

/// 一条运行历史（0.99.0）。一行一轮，不再被下一轮覆盖。
///
/// 0.100.0（迁移 v22）加了 `steps` / `stop_reason`：`outcome` 说的是「结局」，
/// 这两个说的是「过程」——同样一个 `empty`，「只调了工具就停」「撞上步数上限」
/// 「被取消」的修法完全不同。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRun {
    pub id: String,
    pub schedule_id: String,
    /// 定长 UTC RFC3339（毫秒 + `Z`），字典序即时间序，可直接当排序键。
    pub ran_at: String,
    pub outcome: ScheduleRunOutcome,
    /// 这一轮产出的 assistant 消息 id。`empty` / `failed` 没有。
    pub message_id: Option<String>,
    /// 这一轮的报错。`ok` / `empty` 没有。
    pub error: Option<String>,
    /// 这一轮实际执行了多少步（0.100.0）。`i64` 与 SQLite `INTEGER` 对齐；
    /// 旧库（v22 之前）的行一律读成 0，表示「没记录」。
    pub steps: i64,
    /// 这一轮为什么停下（0.100.0）：`text` / `tools` / `max_steps` / `empty` /
    /// `canceled` / `error`。**store 不校验这个集合**（没有 CHECK 约束）：它是
    /// 诊断标签，不是状态机；写侧的取值语义归 agent。旧行与老调用方是 `None`。
    pub stop_reason: Option<String>,
    /// 恢复后第一轮的对比结论（0.104.0）：`better` / `same` / `worse`。
    ///
    /// 只写在「有 `recovered_at` 的那一轮」；其余轮次（包括所有旧行）是 `None`。
    /// 读侧有意不收成枚举：历史是只读证据，遇到不认识的标签原样带出来比整次查询
    /// 失败有用。
    pub verdict: Option<String>,
    /// 这一轮拿来对比的基线：恢复之前跑过多少轮（0.104.0）。没有对比时是 `None`。
    pub baseline_runs: Option<i64>,
    /// 基线里有多少轮 `ok`（0.104.0）。没有对比时是 `None`。
    ///
    /// 和 `verdict` 一起存，是因为「better」单独出现没法复核：三轮回两轮 ok 与三轮回
    /// 零轮，同一个 `better` 的分量完全不同。
    pub baseline_ok: Option<i64>,
}

/// 写入一条运行历史。`id` 由 store 生成，调用方无从干预（和 `sched_` 一样）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewScheduleRun<'a> {
    pub schedule_id: &'a str,
    pub ran_at: &'a str,
    pub outcome: ScheduleRunOutcome,
    pub message_id: Option<&'a str>,
    pub error: Option<&'a str>,
    /// 这一轮执行步数。调用方从 `TurnOutcome.steps`（`usize`）转成 `i64` 再传：
    /// store 不引入平台相关的整数宽度。
    pub steps: i64,
    /// 停止原因标签；`None` 表示这一路没记录（旧调用方）。
    pub stop_reason: Option<&'a str>,
}

/// 一个「连续几轮都没产出」的定时任务（0.101.0）。
///
/// 判据写在 [`Store::empty_streaks`] 的 SQL 里：最近 [`EMPTY_STREAK_WINDOW`] 轮
/// **没有任何一条 `outcome = 'ok'`**，且至少有 [`EMPTY_STREAK_MIN_RUNS`] 条记录。
/// `last_stop_reason` 只解释「为什么会这样」，不参与判定——`stop_reason` 是诊断
/// 标签（老记录还是 `NULL`），`outcome` 才是「这一轮到底产出没产出」的事实。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptyStreak {
    pub schedule_id: String,
    pub name: String,
    pub session_id: String,
    /// 窗口内实际有几条记录（`>= EMPTY_STREAK_MIN_RUNS`）。
    pub runs: i64,
    /// 窗口内**最新一条**的停因。`None` 表示老记录没写（或这一路没记录）。
    pub last_stop_reason: Option<String>,
    /// 任务行自己的 `last_run_at`。
    pub last_ran_at: Option<String>,
    /// 任务行自己的 `last_error`（不是某一轮的错误）。
    pub last_error: Option<String>,
}

/// 一条提示词历史（0.105.0）：**被替换掉的那一版文案**。
///
/// 只存旧文案，不存新文案：当前那一版永远在 `session_schedules.prompt` 上，
/// 历史表里再存一份就会有两个真相，改到一半崩溃时谁也说不清哪个生效。所以这张表
/// 的语义是「这里的东西都已经被替换掉了」，`replaced_at` 是它**被替换**的时刻，
/// 不是它被写下的时刻——两者在本实现里相同（先插旧文案、再更新当前行），但语义
/// 上要按前者理解：它标记的是「从这一刻起它不再是当前提示词」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePrompt {
    /// 那时被替换掉的文案（原样，不 trim：要能逐字回退）。
    pub prompt: String,
    /// 被替换的时刻。定长 UTC RFC3339，字典序即时间序。
    pub replaced_at: String,
}

/// 一次「恢复后的第一轮」——也就是一条带 `verdict` 的运行历史（0.105.0）。
///
/// 为什么不直接返回 [`ScheduleRun`]：时间线要的是**结论**，不是那一轮的完整记录
/// （消息 id、报错原文在 `/runs` 里已经有了）。字段挑的是「能不能判断这次改动
/// 有没有用」所需的最小集：结局、基线与基线里多少轮 ok（好判断这个结论有多重）、
/// 停因与步数（好判断差是差在方向上还是差在别处）。
///
/// `verdict` 是 `String` 而不是 [`RunVerdict`]：和 [`ScheduleRun::verdict`] 同一个
/// 理由——历史是只读证据，遇到不认识的标签原样带出来比整次查询失败有用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryAttempt {
    /// 这一轮跑的时刻。
    pub ran_at: String,
    /// 结论：`better` / `same` / `worse`（库里有 `CHECK` 之外的写入纪律，见 v24）。
    pub verdict: String,
    /// 恢复之前跑过多少轮（基线大小）。
    pub baseline_runs: i64,
    /// 基线里有多少轮 `ok`。
    pub baseline_ok: i64,
    pub stop_reason: Option<String>,
    pub steps: i64,
    pub outcome: String,
    /// 这一轮用的提示词版本号（0.106.0）：0 是历史里最早那一版，最后一版是当前的
    /// `prompt`。`None` 只出现在「历史读不出来」的退化路径上——正常读取一定填得上
    /// （最差也有当前这一版，编号 0）。
    pub prompt_index: Option<i64>,
}

/// 恢复尝试的趋势判读（0.105.0）。**纯计算**，不落库。
///
/// 三个计数字段是「最近 [`RECOVERY_TREND_WINDOW`] 条里各结局的**累计数**」，
/// 不是连续数：连续数会把「好-坏-好」说成「最近一直在变好」，而用户真正要问的是
/// 「**此刻**该不该再改提示词」。所以「该不该再改」由**最新两条**的连读决定
/// （见 [`Store::recovery_trend`]），累计数只用来交代「这 20 次里好坏各几次」，
/// 让人看出这是「偶发变差」还是「一路都在变差」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryTrend {
    /// 参与判读的恢复尝试条数（窗口内的，可能少于用户以为的全部历史）。
    pub attempts: usize,
    /// 窗口内 `better` 的条数。
    pub improving: i64,
    /// 窗口内 `worse` 的条数。
    pub regressing: i64,
    /// 窗口内 `same`（以及任何非 better/worse 标签）的条数。
    pub stuck: i64,
    /// 最新那一条恢复尝试；窗口为空时是 `None`。
    pub latest: Option<RecoveryAttempt>,
    /// 此刻的建议。空字符串表示「没有值得打断用户的话」——不是「数据缺失」。
    pub advice: String,
}

/// 一行差异的方向（0.107.0）。序列化成 `added` / `removed`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptDiffKind {
    /// 这一版**新加**的一行（上一版没有）。
    Added,
    /// 这一版**删掉**的一行（上一版有、这一版没有）。
    Removed,
}

/// 一行差异（0.107.0）：方向 + 那一行的原文。
///
/// `text` 是 `trim_end` 之后的行：尾随空格不参与比较（见 [`prompt_diff`]），所以也不
/// 出现在输出里——把「行尾多了两个空格」当成一次改稿，是最典型的噪音。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptDiffLine {
    pub kind: PromptDiffKind,
    pub text: String,
}

/// 行级 LCS 差异（0.107.0）。**纯函数**：不碰库、不碰时间，只吃两段文案。
///
/// 只返回**变化**的行（`Removed` / `Added`），相同的行丢掉：调用方要回答的是「这一版
/// 相对上一版改了哪几句」，把没动的上下文也塞回来，用户就得自己在几十行里找带 `+`/`-`
/// 的那几行。输出顺序固定为**先 `Removed` 再 `Added`**。
///
/// 三条边界：
///
/// - 两版完全相同 → `(空, false)`。没有变化就不该造出「有 diff」的错觉。
/// - `previous` 为空 → `(空, false)`。**没有「上一版」就不该编一个 diff 出来**：最早
///   那一版要么显示「这是第一版」，要么什么都不显示，但不能显示成「加了 N 行」——那会
///   让人以为之前有一版被整段删掉了。
/// - 超过 [`PROMPT_DIFF_LINES_MAX`] 行 → 截断到前 40 行并置 `truncated = true`。
///
/// 行按 `\n` 切、**保留空行**：空行是排版，删掉一整段之间的空行也是改动。比较前每行
/// `trim_end`，纯尾随空格的差异不算改动。算法是经典 LCS（`before.len() × after.len()`
/// 的 `u32` 表），相同的前后缀先切掉——它们一定在某个最长公共子序列里，切掉不改变
/// 结果，只让表小两圈。
pub fn prompt_diff(previous: &str, current: &str) -> (Vec<PromptDiffLine>, bool) {
    if previous.is_empty() || previous == current {
        return (Vec::new(), false);
    }
    let before: Vec<&str> = previous.split('\n').map(str::trim_end).collect();
    let after: Vec<&str> = current.split('\n').map(str::trim_end).collect();
    let head = before
        .iter()
        .zip(after.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let tail = before[head..]
        .iter()
        .rev()
        .zip(after[head..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let before = &before[head..before.len() - tail];
    let after = &after[head..after.len() - tail];

    let mut removed: Vec<&str> = Vec::new();
    let mut added: Vec<&str> = Vec::new();
    if before.len().saturating_mul(after.len()) > PROMPT_DIFF_CELLS_MAX {
        removed.extend_from_slice(before);
        added.extend_from_slice(after);
    } else {
        let mut table = vec![vec![0u32; after.len() + 1]; before.len() + 1];
        for (row, line) in before.iter().enumerate().rev() {
            for (col, other) in after.iter().enumerate().rev() {
                table[row][col] = if line == other {
                    table[row + 1][col + 1] + 1
                } else {
                    table[row + 1][col].max(table[row][col + 1])
                };
            }
        }
        let (mut row, mut col) = (0usize, 0usize);
        while row < before.len() && col < after.len() {
            if before[row] == after[col] {
                row += 1;
                col += 1;
            } else if table[row + 1][col] >= table[row][col + 1] {
                // 两边一样长时先删：删的行要排在加的行前面，回溯也得朝这个方向选。
                removed.push(before[row]);
                row += 1;
            } else {
                added.push(after[col]);
                col += 1;
            }
        }
        removed.extend_from_slice(&before[row..]);
        added.extend_from_slice(&after[col..]);
    }

    let total = removed.len() + added.len();
    let truncated = total > PROMPT_DIFF_LINES_MAX;
    let mut lines: Vec<PromptDiffLine> = Vec::with_capacity(total.min(PROMPT_DIFF_LINES_MAX));
    // 先删后加：读的人先看「拿掉了什么」，再看「换上了什么」。顺序反了会把一次重写
    // 读成「先冒出一堆新句子，旧句子过了一会儿才消失」——而这两件事是同一件事。
    for text in removed {
        if lines.len() == PROMPT_DIFF_LINES_MAX {
            break;
        }
        lines.push(PromptDiffLine {
            kind: PromptDiffKind::Removed,
            text: text.to_owned(),
        });
    }
    for text in added {
        if lines.len() == PROMPT_DIFF_LINES_MAX {
            break;
        }
        lines.push(PromptDiffLine {
            kind: PromptDiffKind::Added,
            text: text.to_owned(),
        });
    }
    (lines, truncated)
}

/// 某一版提示词的战绩（0.106.0）。
///
/// 一版提示词的**任期**由两个时刻夹出来：从 `since` 起生效，到 `replaced_at` 被换掉。
/// 最早一版没有 `since`（历史表只记「被替换」的时刻，它之前发生过什么没人知道），
/// 当前这一版没有 `replaced_at`（还没被换掉）。两个 `None` 都是「边界外」的诚实表达，
/// 不是缺字段。
///
/// 四个计数是**全量**恢复尝试按版本归堆的结果（最多
/// [`RECOVERY_ATTEMPTS_LIMIT_MAX`] 条，见 [`Store::recovery_report`]）：不随 `limit`
/// 变。这是这一版唯一能回答「换回来有没有用」的地方——被 `limit` 截断的那批只够
/// 展示时间线，拿来算战绩会让用户翻页时看到同一版的胜率在跳。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptVersion {
    /// 版本号，从 0 起、由旧到新；最后一版就是当前 `prompt`。
    pub index: i64,
    /// 首行压平后截断的预览（给人扫一眼用，不保证唯一）。
    pub preview: String,
    /// 原样文案（可逐字回退）。
    pub prompt: String,
    /// 这一版什么时候开始生效；最早那一版是 `None`。
    pub since: Option<String>,
    /// 这一版什么时候被换掉；当前那一版是 `None`。
    pub replaced_at: Option<String>,
    /// 这一版的任期里发生过多少次恢复尝试（全量，不受 `limit` 影响）。
    pub attempts: i64,
    pub better: i64,
    pub same: i64,
    pub worse: i64,
    /// 相对**上一版**的行级差异（0.107.0，见 [`prompt_diff`]）：只含变化行，先删后加。
    ///
    /// 最早那一版恒为空数组——它没有「上一版」，给一段「全是你新加的」会让人以为
    /// 前面还删过一整版。要判断「这一版改了什么」，看它自己的 `diff` 就够，不必回头
    /// 去比 `versions[i-1].prompt`。
    pub diff: Vec<PromptDiffLine>,
    /// `diff` 是否被截断（0.107.0）：真表示「变化的行比 40 行多，这里只给了前 40 条」。
    ///
    /// 单独一个布尔而不是把「还有多少条」也算出来：界面只需要显示一句「改动较多，只
    /// 显示前 40 行」，多余计数没人看，还得多算一遍。
    pub diff_truncated: bool,
}

/// `/attempts` 的完整回执（0.106.0）：时间线 + 趋势 + 每个版本的战绩。
///
/// 三块**同源**（一次读库）：`items` 与 `versions` 的 `promptIndex` 用同一套映射算，
/// 所以 `items[i].promptIndex` 一定能在 `versions` 里找到对应项。`versions` 永远是
/// 全量（至少一项：当前那一版），`items` 才受 `limit` 约束。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryReport {
    /// 恢复尝试时间线，最新在前，最多 `limit` 条。
    pub items: Vec<RecoveryAttempt>,
    /// 趋势判读（口径与 0.105.0 相同）。
    pub trend: RecoveryTrend,
    /// 全部提示词版本，由旧到新，战绩为全量统计。
    pub versions: Vec<PromptVersion>,
}

/// 版本表 + 带版本号的全量恢复尝试（0.106.0 的内部回执）。
///
/// 不做成公开类型：`items` 只是 `attempts` 的前 `limit` 条，单独暴露它只会多一个
/// 没人会用的形状。放在这里是因为它的两个字段就是 [`RecoveryReport`] 去掉 `trend`
/// 之后的样子，读代码时能一眼对上。
struct PromptTimeline {
    versions: Vec<PromptVersion>,
    attempts: Vec<RecoveryAttempt>,
}

/// 一个停因桶：这一类停因在窗口内各结局的分布（0.108.0）。
///
/// 字段全部是**计数**，没有比率：比率由读的人按 `runs` 自己算，避免同一份数据
/// 出现「占比 41%」与「占比 40%」两种写法。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopReasonBucket {
    /// 库里的原始标签；`None` 是 0.100.0 之前那些没记停因的行。
    ///
    /// 序列化成 `null` 而不是空串：空串会被当成「一个叫空字符串的停因」，
    /// 而 `null` 明确表示「这一列当时还不存在」。
    pub reason: Option<String>,
    /// 给人看的中文（NULL 桶是 [`STOP_REASON_UNRECORDED_LABEL`]）。
    pub label: String,
    pub runs: i64,
    /// 这一桶里 `outcome = ok` 的轮数。
    pub ok: i64,
    /// 这一桶里 `outcome = empty` 的轮数（没报错，但没产出）。
    pub empty: i64,
    /// 这一桶里 `outcome = failed` 的轮数。
    pub failed: i64,
    /// 只统计 `verdict` 非空的轮次：`better` / `same` / `worse`。
    pub better: i64,
    pub same: i64,
    pub worse: i64,
    /// 针对这一桶的一句话；没有针对性建议时是空串（不是「无建议」的另一种说法）。
    pub advice: String,
}

/// 跨任务透视里的一条「该动手」任务（0.109.0）。
///
/// 0.108.0 只说了「撞到步数上限占 41%」，读的人没法动手；这里把百分比落回到具体
/// 任务上：哪几条任务贡献了这些轮次、里面几轮失败、几轮没产出、现在还开没开。
///
/// **只针对 `max_steps` 一种停因**（选择规则见 [`aggregate_insight_targets`]）：
/// 它是唯一「改容量就能解决、与措辞无关」的停因。`empty` / `error` / NULL 桶指向
/// 提示词或环境，列出任务名单只会诱导用户去改错东西。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InsightTarget {
    pub schedule_id: String,
    pub name: String,
    /// 这条任务在窗口内「该停因」（即 `max_steps`）的轮数（只数这些轮）。
    pub runs: i64,
    /// 其中 `outcome = failed` 的轮数。
    pub failed: i64,
    /// 其中 `outcome = empty` 的轮数（没报错，但没产出）。
    pub empty: i64,
    /// 这条任务在该停因最后一次出现时的停因标签（中文，用于页面副文案）。
    ///
    /// 当前只收 `max_steps` 一种停因，所以它恒等于 [`stop_reason_label`] 的结果；
    /// 仍然从行上的 `stop_reason` 现算而不是写死字符串——将来若放宽筛选，标签跟着
    /// 行变，而不是悄悄对所有任务都说「撞到步数上限」。
    pub last_label: String,
    /// 是否仍启用。禁用的任务不该进「该动手」名单。
    pub enabled: bool,
    /// 窗口内**最近一条** `stop_reason = 'max_steps'` 那轮的 `message_id`（0.111.0）。
    ///
    /// `targets` 只说「该动手的是这几条」，点不进去：读的人还得自己去翻这条任务的
    /// 时间线，才找得到「就是那一轮跑到一半撞墙」。这里直接把那一轮的消息 id 给出
    /// 来，界面就能给出「去看那一轮」的入口——**入口指向的必须是撞线的那一轮**，
    /// 不是最后一条消息（最后一条可能是后来的成功轮，看了等于什么也没看到）。
    ///
    /// `None` = 窗口内那几轮都没记 `message_id`（0.100.0 之前的行、或者调度器没拿到
    /// 消息 id）。缺失就是缺失，不拿别的轮次顶替。
    pub last_message_id: Option<String>,
}

/// [`aggregate_insight_targets`] 吃的一行：一条任务在某个停因、某个结局上的轮数。
///
/// 形状就是第二条 `GROUP BY schedule_id, stop_reason, outcome` 的原始结果：
/// `(schedule_id, name, enabled, stop_reason, outcome, runs, last_message_id)`。
/// 抽成类型别名而不是又一个结构体，是为了让纯函数单测能像 `aggregate_insights`
/// 那样直接喂元组。
///
/// 最后一列（0.111.0）是那条标量子查询带出来的「窗口内最近一条 `max_steps` 轮的
/// 消息 id」：同一任务的每一行都带同一个值，纯函数只需在第一次见到该任务时收下
/// 它——同一任务的多行不可能给出不同的 `last_message_id`。
pub type InsightTargetRow = (
    String,
    String,
    bool,
    Option<String>,
    String,
    i64,
    Option<String>,
);

/// 跨任务停因透视的完整回执（0.108.0，`GET /api/session-schedules/insights`）。
///
/// 它回答的问题与单条任务的历史互补：那条任务自己的时间线说明「它怎么坏的」，
/// 这里说明「有好几条任务都坏在同一个地方」——同一个地方反复失败，改的是环境或
/// 容量（步数上限、鉴权、收敛条件），不是某一条的措辞。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleInsights {
    /// 实际生效的窗口天数（夹到 1–365 之后的值，不是调用方传的原值）。
    pub days: i64,
    /// 窗口起点的 UTC 时刻（`YYYY-MM-DDT00:00:00Z`）。
    pub since: String,
    /// 窗口内的总轮数。
    pub runs: i64,
    /// 窗口内有过轮次的任务数（`COUNT(DISTINCT schedule_id)`）。
    pub tasks: i64,
    /// 按 `runs` 降序、`reason` 升序；NULL 桶（`reason: null`）**一定在**。
    pub by_stop_reason: Vec<StopReasonBucket>,
    /// 该动手的具体任务（0.109.0）：只看 `max_steps`、只看启用中的任务，
    /// 按该停因轮数降序、名字升序，最多 [`INSIGHT_TARGET_MAX`] 条。
    ///
    /// 空数组是正常结果（没有集中的容量问题），不是错误。
    pub targets: Vec<InsightTarget>,
    /// 全局结论，0–3 条；没命中任何规则时是一条「没有明显集中的停因」。
    pub advice: Vec<String>,
    /// 「提高上限之后到底有没有用」（0.110.0）。
    ///
    /// `None` 表示**从来没有记录过容量变更**——不是「改了但看不出效果」。两者
    /// 必须分开：前者是「还没动手」，后者是「动了没管用」，页面上的下一步完全
    /// 不同。判定规则见 [`capacity_followup`]。
    pub capacity: Option<CapacityFollowup>,
}

/// 一次容量改动的记录（0.110.0）。
///
/// 它不是设置的快照，而是**改动本身**：`from_value` 是改之前的值（首次显式设置
/// 时可以是 `None`），`to_value` 是改之后的值，`at` 是这件事发生的时刻。`settings`
/// 表只能回答「现在是几」，回答不了「什么时候、从几改成几」——历史不能被下一次
/// 修改覆盖，所以它必须有自己的表（见 `crate::migrate_v26`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityChange {
    /// `cchg_` + 32 位十六进制，与既有 id 同一套生成方式。
    pub id: String,
    /// 哪个容量被改了；当前只有 [`CAPACITY_FIELD_MAX_TURN_STEPS`]。
    pub field: String,
    /// 改之前的值。`None` = 当时库里还没有这个值（首次显式设置）。
    pub from_value: Option<i64>,
    pub to_value: i64,
    /// 改动时刻（UTC，毫秒精度）。
    pub at: DateTime<Utc>,
}

/// 「提高上限之后到底有没有用」的回执（0.110.0）。
///
/// 判定**只看变更前撞过线的那批任务**：改的是全局上限，但只有原本撞在
/// `max_steps` 上的任务能验证这个假设。把从没撞过线的任务算进来，`worked` 会
/// 被稀释成必然——它们本来就不会撞线，少数几轮自然是 `ok`，于是任何一次修改
/// 都会「有效」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityFollowup {
    /// 最近一次容量变更的时刻，也是「变更前 / 变更后」的分界线。
    pub changed_at: DateTime<Utc>,
    pub field: String,
    pub from_value: Option<i64>,
    pub to_value: i64,
    /// 变更之后、那批曾撞线任务的轮数总数（不限窗口，见 [`capacity_followup`]）。
    pub runs: i64,
    /// 其中仍然 `stop_reason = 'max_steps'` 的轮数。
    pub still_max_steps: i64,
    /// [`CAPACITY_VERDICT_PENDING`] / [`CAPACITY_VERDICT_WORKED`] /
    /// [`CAPACITY_VERDICT_NO_EFFECT`] 三值之一。
    pub verdict: String,
    /// 从最近一次往旧数，连续多少次改动的回访结论是 `no-effect`（0.111.0）。
    ///
    /// 中间夹一次 `worked` 或 `pending` 就断：`pending` 是「还没跑」，它既不能
    /// 证明上限有用、也不能证明没用，拿它续上 streak 等于把「不知道」当成
    /// 「又失败了一次」。没有记录时是 0。
    pub no_effect_streak: i64,
    /// 连续两次（及以上）`no-effect` 之后给的一句话（0.111.0）；其余情况是 `None`。
    ///
    /// 第一次没用说明不了什么——长文件、临时的大任务都会让一轮撞线。第二次还是
    /// 没用，才能把假设从「上限不够」改成「步数不是瓶颈」。
    pub advice: Option<String>,
}

/// 在定长 RFC3339 上加秒。写 `next_run_at` 的唯一入口。
fn shift(from: &str, secs: i64) -> Result<String> {
    let base =
        time::parse_iso(from).ok_or_else(|| Error::internal(format!("时间戳无法解析: {from}")))?;
    let secs = Duration::try_seconds(secs)
        .ok_or_else(|| Error::internal(format!("间隔超出可表示范围: {secs}")))?;
    let next = base
        .checked_add_signed(secs)
        .ok_or_else(|| Error::internal(format!("next_run_at 溢出: {from} + {secs}s")))?;
    Ok(next.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn validate_every_secs(every_secs: i64) -> Result<i64> {
    if (SCHEDULE_EVERY_SECS_MIN..=SCHEDULE_EVERY_SECS_MAX).contains(&every_secs) {
        Ok(every_secs)
    } else {
        Err(Error::bad_request(
            "everySecs 必须在 60 到 2592000 之间（秒）",
        ))
    }
}

fn validate_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    let chars = name.chars().count();
    if chars == 0 {
        return Err(Error::bad_request("name 不能为空"));
    }
    if chars > SCHEDULE_NAME_MAX_CHARS {
        return Err(Error::bad_request(format!(
            "name 最多 {SCHEDULE_NAME_MAX_CHARS} 个字符（当前 {chars} 个）"
        )));
    }
    Ok(name.to_owned())
}

fn validate_prompt(raw: &str) -> Result<String> {
    let prompt = raw.trim();
    let chars = prompt.chars().count();
    if chars == 0 {
        return Err(Error::bad_request("prompt 不能为空"));
    }
    if chars > SCHEDULE_PROMPT_MAX_CHARS {
        return Err(Error::bad_request(format!(
            "prompt 最多 {SCHEDULE_PROMPT_MAX_CHARS} 个字符（当前 {chars} 个）"
        )));
    }
    Ok(prompt.to_owned())
}

/// 提示词预览（0.106.0）：取**第一行**、压平空白、按 **char** 截
/// [`PROMPT_PREVIEW_CHARS`]，多出的补 `…`。
///
/// 为什么只取第一行：版本列表是让人「认出是哪一版」的索引，不是正文。整段塞进
/// 列表会把一项撑成十几行，反而认不出来。为什么按 char 截而不是按字节：中文一个字
/// 三个字节，按字节截会把字劈成半个，JSON 里就是一个替换符。
///
/// 第一行是空行（文案以换行开头）时退回整段压平——预览的任务是「有个能认的东西」，
/// 给一个空串等于这一版在列表里是没有脸的。整段都是空白才是真没有内容，给 `（空）`。
fn prompt_preview(raw: &str) -> String {
    if raw.trim().is_empty() {
        return "（空）".to_owned();
    }
    let first = raw.split('\n').next().unwrap_or_default();
    let mut flat: String = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if flat.chars().count() <= PROMPT_PREVIEW_CHARS {
        return flat;
    }
    let mut out: String = flat.chars().take(PROMPT_PREVIEW_CHARS).collect();
    out.push('…');
    out
}

/// 某次恢复尝试用的版本号（0.106.0）：历史里**第一个** `replaced_at > at` 的那一行的
/// 序号；没有这样的行就是当前那一版（序号 = `rows.len()`）。
///
/// `rows` 必须按 `replaced_at` **升序**（`list_schedule_prompts` 是降序，调用方反转）。
/// 时间戳是定长 UTC RFC3339，字典序即时间序，所以这里直接比字符串。
fn prompt_index_at(rows: &[SchedulePrompt], at: &str) -> i64 {
    match rows.iter().position(|row| row.replaced_at.as_str() > at) {
        Some(index) => index as i64,
        None => rows.len() as i64,
    }
}

/// 把「历史行（升序）」+「当前 prompt」展开成完整版本表，并用 `attempts`（全量）归堆
/// 计数（0.106.0）。
///
/// 第 i 版的任期是 `[rows[i-1].replaced_at, rows[i].replaced_at)`：`since` 取前一行的
/// 替换时刻，`replaced_at` 取自己那一行。当前那一版的 `since` 是最后一行的替换时刻，
/// `replaced_at` 为空。
///
/// 0.107.0 起每版还带 `diff`：第 i 版相对第 i-1 版的行级差异（[`prompt_diff`] 算，
/// 最早那一版恒为空）。差异就地算、不落库——它是两段文案的函数，存下来只会多一个
/// 会跟 `prompt` 对不上的副本。
fn build_prompt_versions(
    rows: &[SchedulePrompt],
    current: &str,
    attempts: &[RecoveryAttempt],
) -> Vec<PromptVersion> {
    let mut versions: Vec<PromptVersion> = Vec::with_capacity(rows.len() + 1);
    for (index, row) in rows.iter().enumerate() {
        versions.push(PromptVersion {
            index: index as i64,
            preview: prompt_preview(&row.prompt),
            prompt: row.prompt.clone(),
            since: index
                .checked_sub(1)
                .map(|prev| rows[prev].replaced_at.clone()),
            replaced_at: Some(row.replaced_at.clone()),
            attempts: 0,
            better: 0,
            same: 0,
            worse: 0,
            // 差异行留到全部版本都摆好之后再填：它要看「上一版」的 prompt。
            diff: Vec::new(),
            diff_truncated: false,
        });
    }
    versions.push(PromptVersion {
        index: rows.len() as i64,
        preview: prompt_preview(current),
        prompt: current.to_owned(),
        since: rows.last().map(|row| row.replaced_at.clone()),
        replaced_at: None,
        attempts: 0,
        better: 0,
        same: 0,
        worse: 0,
        diff: Vec::new(),
        diff_truncated: false,
    });
    // 差异行：第 i 版相对第 i-1 版算；最早那一版没有「上一版」，保持空 + false。
    // 放在归堆计数之前，顺序无关，但先说「这一版改了什么」再接「拿它跑了几次」，
    // 读起来正是「为什么改 → 改完有没有用」。
    for position in 1..versions.len() {
        let previous = versions[position - 1].prompt.clone();
        let current = versions[position].prompt.clone();
        let (diff, diff_truncated) = prompt_diff(&previous, &current);
        versions[position].diff = diff;
        versions[position].diff_truncated = diff_truncated;
    }
    for attempt in attempts {
        let index = prompt_index_at(rows, &attempt.ran_at);
        // 越界只可能来自「历史行读得比尝试少」这种退化路径，跳过而不是 panic。
        let Some(version) = versions.iter_mut().find(|version| version.index == index) else {
            continue;
        };
        version.attempts += 1;
        match attempt.verdict.as_str() {
            "better" => version.better += 1,
            "worse" => version.worse += 1,
            // `same` 与任何不认识的标签都算「没有变好」（与 `recovery_trend` 同口径）。
            _ => version.same += 1,
        }
    }
    versions
}

/// 建议里「该回到哪一版」的目标（0.106.0）：当前那版改了两轮都没变好、而历史上
/// 有某一版真的变好过时，返回**最近**那一版的序号。
///
/// 为什么取最近的一版而不是最好的一版：这一版离当前最近，要回退的路最短，被回退
/// 掉的上下文也最少；「最好的一版」是事后诸葛，它好在的那个场景可能已经不在了。
/// 为什么要求当前那版 `attempts >= 2`：一轮没变好说明不了方向错——可能是还没跑出来。
/// 为什么要求 `better == 0`：这一版已经变好过就别再往回走，那会把刚拿到的进展丢了。
fn backtrack_target(versions: &[PromptVersion]) -> Option<i64> {
    let (current, history) = versions.split_last()?;
    if current.attempts < 2 || current.better != 0 {
        return None;
    }
    history
        .iter()
        .rev()
        .find(|version| version.better >= 1)
        .map(|version| version.index)
}

fn row_to_session_schedule(row: &Row<'_>) -> rusqlite::Result<SessionSchedule> {
    Ok(SessionSchedule {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        name: row.get("name")?,
        prompt: row.get("prompt")?,
        every_secs: row.get("every_secs")?,
        enabled: i64_to_bool(row.get("enabled")?),
        last_run_at: row.get("last_run_at")?,
        next_run_at: row.get("next_run_at")?,
        last_error: row.get("last_error")?,
        last_message_id: row.get("last_message_id")?,
        last_summary: row.get("last_summary")?,
        runs: row.get("runs")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        paused_reason: row.get("paused_reason")?,
        recovered_at: row.get("recovered_at")?,
    })
}

fn row_to_schedule_run(row: &Row<'_>) -> rusqlite::Result<ScheduleRun> {
    Ok(ScheduleRun {
        id: row.get("id")?,
        schedule_id: row.get("schedule_id")?,
        ran_at: row.get("ran_at")?,
        outcome: crate::read_enum(row, "outcome")?,
        message_id: row.get("message_id")?,
        error: row.get("error")?,
        steps: row.get("steps")?,
        stop_reason: row.get("stop_reason")?,
        verdict: row.get("verdict")?,
        baseline_runs: row.get("baseline_runs")?,
        baseline_ok: row.get("baseline_ok")?,
    })
}

fn row_to_empty_streak(row: &Row<'_>) -> rusqlite::Result<EmptyStreak> {
    Ok(EmptyStreak {
        schedule_id: row.get("schedule_id")?,
        name: row.get("name")?,
        session_id: row.get("session_id")?,
        runs: row.get("runs")?,
        last_stop_reason: row.get("last_stop_reason")?,
        last_ran_at: row.get("last_ran_at")?,
        last_error: row.get("last_error")?,
    })
}

fn select_by_id(conn: &Connection, id: &str) -> Result<Option<SessionSchedule>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM session_schedules WHERE id = ?1"),
        params![id],
        row_to_session_schedule,
    )
    .optional()
    .map_err(db_err)
}

/// 把一版旧提示词写进历史，并把该任务的历史剪到最新 [`SCHEDULE_PROMPTS_PER_TASK`] 条。
///
/// 两步挨在一起、且必须在调用方的同一个事务里：插入是「留证据」，剪枝是「别让证据
/// 堆成垃圾」。分开写就会出现「剪枝跑了、插入没跑」（历史凭空少一条）或反过来
/// （某个任务悄悄突破上限）。
///
/// 剪枝条件用 `id NOT IN (最近 N 条)`，而不是「数一遍再删最老的」：同一条 SQL 就能
/// 表达，且 `replaced_at` 是定长 UTC RFC3339（字典序即时间序），`DESC` 就是「最新的
/// N 条」。`id DESC` 只是给同一毫秒写进来的两条一个确定的顺序，让剪枝结果可复现。
fn record_prompt_history(
    conn: &Connection,
    schedule_id: &str,
    prompt: &str,
    replaced_at: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO session_schedule_prompts (id, schedule_id, prompt, replaced_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![ids::prefixed("sprompt"), schedule_id, prompt, replaced_at],
    )
    .map_err(db_err)?;
    // 排序用 rowid 兜底：同一毫秒内改两次时 replaced_at 相同（Windows 时钟粒度 15 ms
    // 更常见），此时 id 是随机 hex、排序没有语义，按插入序才能让「最新在前」成立。
    conn.execute(
        "DELETE FROM session_schedule_prompts WHERE schedule_id = ?1 AND id NOT IN \
         (SELECT id FROM session_schedule_prompts WHERE schedule_id = ?1 \
          ORDER BY replaced_at DESC, rowid DESC LIMIT ?2)",
        params![schedule_id, SCHEDULE_PROMPTS_PER_TASK],
    )
    .map_err(db_err)?;
    Ok(())
}

impl Store {
    /// 新建一条定时任务。`next_run_at = now + every_secs`（**不是**立刻到期）。
    ///
    /// 会话必须存在：`prompt` 最终是喂给那个会话的，悬空的 `session_id` 只会在
    /// 触发那一刻才炸，那时候「谁建的、为什么建」早就没人记得了。
    pub async fn create_session_schedule(
        &self,
        input: NewSessionSchedule,
    ) -> Result<SessionSchedule> {
        let session_id = input.session_id.trim().to_owned();
        let name = validate_name(&input.name)?;
        let prompt = validate_prompt(&input.prompt)?;
        let every_secs = validate_every_secs(input.every_secs)?;
        if session_id.is_empty() {
            return Err(Error::bad_request("sessionId 不能为空"));
        }
        // 文案带上「不存在」而不是复用 `get_session` 的裸 id：这个 404 会直接显示给
        // 用户（HTTP `{ "error": … }` 与 CLI 的 `✗ …`），「会话 ses_x」读起来像半句话。
        match self.get_session(&session_id).await {
            Ok(_) => {}
            Err(Error::NotFound(_)) => {
                return Err(Error::not_found(format!("会话 {session_id} 不存在")));
            }
            Err(err) => return Err(err),
        }

        let now = time::now_iso();
        let schedule = SessionSchedule {
            id: id(),
            session_id,
            name,
            prompt,
            every_secs,
            enabled: input.enabled,
            last_run_at: None,
            next_run_at: shift(&now, every_secs)?,
            last_error: None,
            last_message_id: None,
            last_summary: None,
            runs: 0,
            created_at: now.clone(),
            updated_at: now,
            paused_reason: None,
            recovered_at: None,
        };

        let write = schedule.clone();
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO session_schedules \
                 (id, session_id, name, prompt, every_secs, enabled, last_run_at, next_run_at, \
                  last_error, runs, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, NULL, 0, ?8, ?9)",
                params![
                    write.id,
                    write.session_id,
                    write.name,
                    write.prompt,
                    write.every_secs,
                    bool_to_i64(write.enabled),
                    write.next_run_at,
                    write.created_at,
                    write.updated_at,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
        .await?;

        Ok(schedule)
    }

    /// 列出定时任务。`None` 表示全库；排序固定 `next_run_at ASC, id ASC`，
    /// 让「马上要跑的先出现」，同一时刻的按 id 定序（否则列表顺序随磁盘）。
    pub async fn list_session_schedules(
        &self,
        session: Option<&str>,
    ) -> Result<Vec<SessionSchedule>> {
        let session = session
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.call(move |conn| {
            let mut out = Vec::new();
            match session {
                Some(session_id) => {
                    let mut stmt = conn
                        .prepare(&format!(
                            "SELECT {COLUMNS} FROM session_schedules WHERE session_id = ?1 \
                             ORDER BY next_run_at ASC, id ASC"
                        ))
                        .map_err(db_err)?;
                    let rows = stmt
                        .query_map(params![session_id], row_to_session_schedule)
                        .map_err(db_err)?;
                    for row in rows {
                        out.push(row.map_err(db_err)?);
                    }
                }
                None => {
                    let mut stmt = conn
                        .prepare(&format!(
                            "SELECT {COLUMNS} FROM session_schedules ORDER BY next_run_at ASC, id ASC"
                        ))
                        .map_err(db_err)?;
                    let rows = stmt.query_map((), row_to_session_schedule).map_err(db_err)?;
                    for row in rows {
                        out.push(row.map_err(db_err)?);
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    /// 读一条。不存在就是 404，不做 `Option` 让调用方各写一遍。
    pub async fn get_session_schedule(&self, id: &str) -> Result<SessionSchedule> {
        let id = id.to_owned();
        self.call(move |conn| {
            select_by_id(conn, &id)?
                .ok_or_else(|| Error::not_found(format!("定时任务 {id} 不存在")))
        })
        .await
    }

    /// 局部更新，返回更新后的整行。
    ///
    /// 重算 `next_run_at` 只有两种情况：改了 `every_secs`，或 `enabled` 从 false
    /// 变 true（从 `now` 重新起算）。改名字/提示词、以及禁用动作本身都不动时间表。
    ///
    /// 0.105.0 起顺手留一版旧提示词：`patch.prompt` 存在、且 trim 之后与当前文案
    /// 不同，就把**旧文案**写进 `session_schedule_prompts`（每任务只留最新
    /// [`SCHEDULE_PROMPTS_PER_TASK`] 条）。这是「改坏了能不能退回去」的唯一依据——
    /// 没有它，用户点保存的那一刻，上一版就永久消失了。写历史与更新当前行在同一个
    /// `Immediate` 事务里，所以不会出现「历史有了、当前没改」这种半截状态。
    pub async fn update_session_schedule(
        &self,
        id: &str,
        patch: SessionSchedulePatch,
    ) -> Result<SessionSchedule> {
        let name = patch.name.as_deref().map(validate_name).transpose()?;
        let prompt = patch.prompt.as_deref().map(validate_prompt).transpose()?;
        let every_secs = patch.every_secs.map(validate_every_secs).transpose()?;
        let id = id.to_owned();
        let now = time::now_iso();

        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let current = select_by_id(&tx, &id)?
                .ok_or_else(|| Error::not_found(format!("定时任务 {id} 不存在")))?;

            let every_changed = every_secs.is_some_and(|e| e != current.every_secs);
            // 手工写 `enabled`（无论 true 还是 false）都等于「我自己决定了」，所以
            // 顺手清掉自动暂停的原因：留着旧原因会让「我主动关的」被渲染成「系统替我关的」。
            // 传了 `enabled` 却不清理，还会让恢复后的任务带着一条过期解释。
            let enabled_written = patch.enabled.is_some();
            let enabled = patch.enabled.unwrap_or(current.enabled);
            let reenabled = !current.enabled && enabled;
            let every = every_secs.unwrap_or(current.every_secs);
            let next_run_at = if every_changed || reenabled {
                shift(&now, every)?
            } else {
                current.next_run_at.clone()
            };

            // 0.105.0：改文案之前要先把**旧文案**存进历史，所以判定与取值都在组装
            // `updated` **之前**——`updated` 会把 `current` 拆走，之后就没地方拿旧值了。
            //
            // 只比 trim 之后的文本：仅仅多了个空格的 PATCH 不算「换了一版」，否则
            // 用户每点一次保存，历史里就多一条读起来一模一样的文案，「上一版」这个
            // 动作也就没意义了。
            let prompt_changed = prompt
                .as_deref()
                .is_some_and(|next| next != current.prompt.trim());
            let old_prompt = current.prompt.clone();
            let updated = SessionSchedule {
                name: name.unwrap_or_else(|| current.name.clone()),
                prompt: prompt.unwrap_or_else(|| current.prompt.clone()),
                every_secs: every,
                enabled,
                next_run_at,
                updated_at: now.clone(),
                paused_reason: if enabled_written {
                    None
                } else {
                    current.paused_reason.clone()
                },
                ..current
            };
            // 先插历史、再走原来那条 `UPDATE`：顺序一反过来就取不到旧值。两步在同一个
            // `Immediate` 事务里，要么都写、要么都不写，不会留下「历史记了新版本、
            // 当前还是旧版本」这种半截状态。
            if prompt_changed {
                record_prompt_history(&tx, &id, &old_prompt, &now)?;
            }
            tx.execute(
                "UPDATE session_schedules SET name = ?2, prompt = ?3, every_secs = ?4, enabled = ?5, \
                 next_run_at = ?6, updated_at = ?7, paused_reason = ?8 WHERE id = ?1",
                params![
                    id,
                    updated.name,
                    updated.prompt,
                    updated.every_secs,
                    bool_to_i64(updated.enabled),
                    updated.next_run_at,
                    updated.updated_at,
                    updated.paused_reason,
                ],
            )
            .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(updated)
        })
        .await
    }

    /// 自动暂停：停用并把原因写进 `paused_reason`（0.102.0）。
    ///
    /// 调用方是调度器——它观察到连续几轮没有产出，替用户把任务停下来。原因**只用于
    /// 展示**，不参与任何判定：到期挑选依旧只看 `enabled` 与 `next_run_at`，把文案
    /// 塞进 WHERE 会让「换个说法」悄悄改变行为。
    ///
    /// 一条 `UPDATE` 搞定，`updated_at` 跟着刷新；id 不存在 → `not_found`，和
    /// [`Self::update_session_schedule`] 的口径一致。重复暂停不报错（幂等）：
    /// 调度器可能在一个 tick 里看到同一条任务两次，覆盖同一个原因是无害的。
    pub async fn pause_session_schedule(&self, id: &str, reason: &str) -> Result<SessionSchedule> {
        let id = id.to_owned();
        let reason = reason.to_owned();
        let now = time::now_iso();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let affected = tx
                .execute(
                    "UPDATE session_schedules SET enabled = 0, paused_reason = ?2, updated_at = ?3 \
                     WHERE id = ?1",
                    params![id, reason, now],
                )
                .map_err(db_err)?;
            if affected == 0 {
                return Err(Error::not_found(format!("定时任务 {id} 不存在")));
            }
            let updated = select_by_id(&tx, &id)?
                .ok_or_else(|| Error::not_found(format!("定时任务 {id} 不存在")))?;
            tx.commit().map_err(db_err)?;
            Ok(updated)
        })
        .await
    }

    /// 恢复：启用 + 清空 `paused_reason`（0.102.0）。
    ///
    /// 「用户点开始」与「自动暂停之后人工恢复」走**同一条路径**：两者要的结果完全
    /// 相同（能再被 tick 领走、不再显示旧原因），分两条实现只会在其中一条上漏掉
    /// 清原因。
    ///
    /// **不动 `next_run_at`**：恢复的含义是「让它继续按原来的节奏跑」，不是「立刻
    /// 补跑」。如果 `next_run_at` 已经过去（自动暂停往往发生在一串失败之后），恢复
    /// 后的下一个 tick 就会领走它——这正是用户点「开始」时期待的「马上跑一轮」；
    /// 如果还没到点，就保持原节奏，不会因为点了一下按钮就重置周期。想在将来才生效
    /// 的调用方可以随后 PATCH `enabled: true` 让 store 从 `now` 重算。
    ///
    /// 0.104.0 起顺手把 `recovered_at` 写成 `now`（**这是「恢复的时刻」**）：它是
    /// 「下一次运行要不要和恢复之前对比」的开关。和 `next_run_at` 不同——这里必须
    /// 写，因为「改完提示词到底有没有变好」需要一个分界点；而 `next_run_at` 不能动，
    /// 因为恢复不是重置周期。两者一个记「改动发生在什么时候」，一个记「下次什么时候跑」。
    pub async fn resume_session_schedule(&self, id: &str) -> Result<SessionSchedule> {
        let id = id.to_owned();
        let now = time::now_iso();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let affected = tx
                .execute(
                    "UPDATE session_schedules SET enabled = 1, paused_reason = NULL, \
                     recovered_at = ?2, updated_at = ?2 WHERE id = ?1",
                    params![id, now],
                )
                .map_err(db_err)?;
            if affected == 0 {
                return Err(Error::not_found(format!("定时任务 {id} 不存在")));
            }
            let updated = select_by_id(&tx, &id)?
                .ok_or_else(|| Error::not_found(format!("定时任务 {id} 不存在")))?;
            tx.commit().map_err(db_err)?;
            Ok(updated)
        })
        .await
    }

    /// 这个任务最近**连续**多少轮不是 `ok`（0.102.0）。
    ///
    /// 从最新一条往前数（`ran_at DESC, id DESC`，与 [`Self::list_schedule_runs`]
    /// 同序），遇到第一条 `ok` 就停，最多数 20 条。没有历史返回 0；20 条全不是
    /// `ok` 就返回 20（调用方需要「够长了」的结论，不需要精确到第几轮）。
    ///
    /// 判定用 `outcome = 'ok'` 而不是 `is_ok()`：`empty` 在本函数的口径里算「没有
    /// 产出」，驱动自动暂停的正是它。这与体检 `empty_streaks` 的窗口口径一致，
    /// 但**不读那张视图**：暂停要看的是「从最新一条往回」，不是「最近 5 轮里有没有
    /// ok」。20 条上限只防一个坏库把扫描拖长，不影响正常任务（连错 20 轮早该停了）。
    pub async fn consecutive_non_ok_runs(&self, id: &str) -> Result<i64> {
        let id = id.to_owned();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT outcome FROM session_schedule_runs WHERE schedule_id = ?1 \
                     ORDER BY ran_at DESC, id DESC LIMIT 20",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![id], |row| row.get::<_, String>(0))
                .map_err(db_err)?;
            let mut streak = 0i64;
            for row in rows {
                let outcome = row.map_err(db_err)?;
                if outcome == "ok" {
                    break;
                }
                streak += 1;
            }
            Ok(streak)
        })
        .await
    }

    /// 删除。已删过再删就是 404——静默成功会让「我以为删掉了」变成长期幻觉。
    ///
    /// 0.99.0 起同一个事务里顺手清掉这条任务的运行历史（`session_schedule_runs`
    /// 没有外键，见 `migrate_v21`）；0.105.0 起再带上提示词历史
    /// （`session_schedule_prompts`，见 `migrate_v25`）。放在这里而不是靠 CASCADE，
    /// 是因为「删任务」只有这一个入口；把连带清理写在同一处，删完不会留下没人认领的行。
    pub async fn delete_session_schedule(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let affected = tx
                .execute("DELETE FROM session_schedules WHERE id = ?1", params![id])
                .map_err(db_err)?;
            if affected == 0 {
                return Err(Error::not_found(format!("定时任务 {id} 不存在")));
            }
            tx.execute(
                "DELETE FROM session_schedule_runs WHERE schedule_id = ?1",
                params![id],
            )
            .map_err(db_err)?;
            // 0.105.0：提示词历史跟着走。留着它就成了「没有任务归属的旧文案」——
            // 谁也说不清它属于哪条计划，而 `previousPrompts` 又永远不会再查它。
            tx.execute(
                "DELETE FROM session_schedule_prompts WHERE schedule_id = ?1",
                params![id],
            )
            .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 这一轮该跑谁：启用 + 到期，按到期时间升序，`limit` 夹在 1..=32。
    ///
    /// 夹上限不是洁癖：调度器是串行跑的，一次领 500 条只会让后面 499 条全部
    /// 迟到，而且用户在 UI 上根本区分不出「排队中」和「卡住了」。
    pub async fn due_session_schedules(
        &self,
        now: &str,
        limit: i64,
    ) -> Result<Vec<SessionSchedule>> {
        let now = now.to_owned();
        let limit = limit.clamp(1, SCHEDULE_DUE_LIMIT_MAX);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM session_schedules WHERE enabled = 1 AND next_run_at <= ?1 \
                     ORDER BY next_run_at ASC, id ASC LIMIT ?2"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![now, limit], row_to_session_schedule)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 最近一次执行失败、且仍然启用的任务（`last_error` 非空）。
    ///
    /// 只读：体检的 `schedules.failing` 和 `schedule list --failing` 都用它，
    /// 免得两边各写一份 SQL 再各自漂移。
    ///
    /// 禁用中的任务**不算**：用户已经手动关了它，就不是「一直在报错」，而是
    /// 「明确不要了」。把停用的也算进来，只会让体检永远红着、教人无视线。
    pub async fn failing_session_schedules(&self, limit: i64) -> Result<Vec<SessionSchedule>> {
        let limit = limit.clamp(1, SCHEDULE_FAILING_LIMIT_MAX);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM session_schedules \
                     WHERE last_error IS NOT NULL AND last_error <> '' AND enabled = 1 \
                     ORDER BY updated_at DESC, id ASC LIMIT ?1"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![limit], row_to_session_schedule)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 连续几轮都没产出的任务（0.101.0，体检 `schedules.empty-streak` 的唯一判据）。
    ///
    /// 判定在**一条 SQL** 里做完（窗口函数，不按任务逐个查）：
    ///
    /// - 只看 `enabled = 1` 的任务：停用的不该刷屏（同 [`Self::failing_session_schedules`]）；
    /// - 每个任务取最近 [`EMPTY_STREAK_WINDOW`] 条运行记录（`ROW_NUMBER()` 按
    ///   `ran_at DESC, id DESC` 排，与 [`Self::list_schedule_runs`] 同序）；
    /// - 这些记录里 `outcome = 'ok'` 的条数**为 0**，且总条数 `>= EMPTY_STREAK_MIN_RUNS`；
    /// - 按 `runs DESC, name ASC` 排序（轮数多的先报，同轮数按名字稳定）。
    ///
    /// **为什么用 `outcome` 而不是 `stop_reason` 判**：`outcome` 是「这一轮有没有
    /// 产出」的持久事实（`ok` / `empty` / `failed`，写侧有 CHECK），每一行都有值；
    /// `stop_reason` 只是解释成因的诊断标签，0.99.0 写下的老行是 `NULL`，而且
    /// `text` / `tools` / `max_steps` / `canceled` / `error` 各自语义完全不同。
    /// 拿标签当判据会把「老记录」误判成「没产出」，也会把 `error`（失败，不是空产出）
    /// 和 `tools`（空产出的一种成因）混成一件事。
    pub async fn empty_streaks(&self) -> Result<Vec<EmptyStreak>> {
        let sql = format!(
            "WITH recent AS (\
               SELECT r.schedule_id AS schedule_id, r.outcome AS outcome, \
                      ROW_NUMBER() OVER (PARTITION BY r.schedule_id \
                                         ORDER BY r.ran_at DESC, r.id DESC) AS rn \
               FROM session_schedule_runs r \
               JOIN session_schedules s ON s.id = r.schedule_id \
               WHERE s.enabled = 1\
             ) \
             SELECT s.id AS schedule_id, s.name AS name, s.session_id AS session_id, \
                    COUNT(*) AS runs, \
                    (SELECT r2.stop_reason FROM session_schedule_runs r2 \
                      WHERE r2.schedule_id = s.id \
                      ORDER BY r2.ran_at DESC, r2.id DESC LIMIT 1) AS last_stop_reason, \
                    s.last_run_at AS last_ran_at, s.last_error AS last_error \
             FROM recent JOIN session_schedules s ON s.id = recent.schedule_id \
             WHERE recent.rn <= {EMPTY_STREAK_WINDOW} \
             GROUP BY s.id \
             HAVING SUM(CASE WHEN recent.outcome = 'ok' THEN 1 ELSE 0 END) = 0 \
                AND COUNT(*) >= {EMPTY_STREAK_MIN_RUNS} \
             ORDER BY runs DESC, s.name ASC"
        );
        self.call(move |conn| {
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt.query_map([], row_to_empty_streak).map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 记录一次执行的结果。`error` 非空表示这一轮失败。
    ///
    /// 失败时**不清空**上一次成功的 `last_summary`：用户看到「上次跑出来的东西」+「这次失败」，
    /// 比只看到错误更有用。
    ///
    /// 一条 UPDATE 写完五个字段（`last_run_at` / `next_run_at` / `last_error` /
    /// `runs + 1` / `updated_at`），两个产出列走 `COALESCE`：
    ///
    /// - `last_message_id = COALESCE(?6, last_message_id)`
    /// - `last_summary = COALESCE(?7, last_summary)`
    ///
    /// 这里**不能**写成「没值就写 NULL」：失败那一轮没有产出，传的是 `None`，直接赋值
    /// 会把上一次成功的摘要擦掉，用户点开只剩一句报错，反而丢了「这任务到底产出过什么」
    /// 这条唯一有用的信息。反过来，成功一轮传 `Some` 才会覆盖（`COALESCE` 取第一个
    /// 非 NULL 参数），所以「上次成功」永远是最近一次**成功**的那条。
    ///
    /// 任务在执行途中被人删掉时返回 `Ok(())` 而不是 404：这一轮确实跑完了，
    /// 把它当错误只会让调度器为一个已经不存在的东西打日志。
    ///
    /// 0.104.0 起顺手把 `recovered_at` 清成 `NULL`：这条聚合写是**成功路径**的收尾，
    /// 「恢复后第一轮」到这一刻已经记完了（历史行带上了 verdict），开关必须关掉，
    /// 否则下一轮会被再标一次「恢复后第一次」。清空与聚合写同一条 `UPDATE`——
    /// 分两次写，中间崩了同样会留下一个把下一轮误标的开关。
    pub async fn record_session_schedule_result(
        &self,
        id: &str,
        ran_at: &str,
        next: &str,
        error: Option<&str>,
        message_id: Option<&str>,
        summary: Option<&str>,
    ) -> Result<()> {
        let id = id.to_owned();
        let ran_at = ran_at.to_owned();
        let next = next.to_owned();
        let error = error.map(str::to_owned);
        let message_id = message_id.map(str::to_owned);
        let summary = summary.map(str::to_owned);
        // `updated_at` 与 `last_run_at` 恒为同一刻，但单列成 ?5：产出两列因此稳定落在
        // ?6 / ?7，和文档、契约里的 SQL 逐字对上，读的人不用在占位符之间倒推。
        let updated_at = ran_at.clone();
        self.call(move |conn| {
            conn.execute(
                "UPDATE session_schedules SET last_run_at = ?2, next_run_at = ?3, last_error = ?4, \
                 runs = runs + 1, updated_at = ?5, recovered_at = NULL, \
                 last_message_id = COALESCE(?6, last_message_id), \
                 last_summary = COALESCE(?7, last_summary) WHERE id = ?1",
                params![id, ran_at, next, error, updated_at, message_id, summary],
            )
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 记录一次执行（不带产出）：写回 `last_run_at` / 下一跳 / 最近错误，`runs += 1`。
    ///
    /// 内部委托 [`Self::record_session_schedule_result`]，产出两列传 `None`——按
    /// `COALESCE` 语义等于「这一轮不动上次的结果」。保留这个方法是因为失败路径
    /// （调度器报错、CLI 的记账）本来就没有消息可记，多传两个 `None` 只是噪音。
    ///
    /// 任务在执行途中被人删掉时返回 `Ok(())` 而不是 404：这一轮确实跑完了，
    /// 把它当错误只会让调度器为一个已经不存在的东西打日志。
    pub async fn mark_session_schedule_run(
        &self,
        id: &str,
        ran_at: &str,
        next: &str,
        error: Option<&str>,
    ) -> Result<()> {
        self.record_session_schedule_result(id, ran_at, next, error, None, None)
            .await
    }

    /// 手动触发：**只把 `next_run_at` 拉到 `now`**，真正执行交给下一轮 tick。
    ///
    /// 不在 HTTP 里跑完整对话，是因为一次对话动辄几十秒到几分钟，请求早超时了；
    /// 而且「手动触发」与「定时触发」走两条代码路径，时间一长必定行为分叉。
    /// 置 due 之后两条路径归一，用户看到的 `runs` 增长、`last_error` 口径都一致。
    ///
    /// 禁用中的任务直接拒绝：置了 due 也不会被调度器领走，返回成功等于骗人。
    pub async fn mark_session_schedule_due(&self, id: &str) -> Result<SessionSchedule> {
        let id = id.to_owned();
        let now = time::now_iso();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let current = select_by_id(&tx, &id)?
                .ok_or_else(|| Error::not_found(format!("定时任务 {id} 不存在")))?;
            if !current.enabled {
                return Err(Error::bad_request(format!(
                    "定时任务「{}」已禁用，先启用再手动触发",
                    current.name
                )));
            }
            let updated = SessionSchedule {
                next_run_at: now.clone(),
                updated_at: now.clone(),
                ..current
            };
            tx.execute(
                "UPDATE session_schedules SET next_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                params![id, now],
            )
            .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(updated)
        })
        .await
    }

    /// 记一轮运行历史（0.99.0）。插入之后立刻剪枝，**同一事务**里只留最新
    /// [`SCHEDULE_RUNS_PER_TASK`] 条。
    ///
    /// 0.100.0 起一行还带 `steps` / `stop_reason`。两列都**只存不校验**：
    /// `stop_reason` 是诊断标签（`text|tools|max_steps|empty|canceled|error` 由
    /// agent 保证），库里的 CHECK 一旦写死枚举，将来多一个标签就要一次迁移，而且
    /// 会逼着 store 认识 agent 的语义。`steps` 收 `i64`，调用方负责从
    /// `TurnOutcome.steps`（`usize`）转换——store 不引入平台相关的宽度。
    ///
    /// 不校验任务是否存在：调度器写这一行时任务可能刚被删掉（`delete_session_schedule`
    /// 会把已有历史一起清走），这时留一条孤立的运行记录反而比报错有用——「它确实跑过」
    /// 这件事不该因为任务被删就消失得无影无踪。清理是紧接着的那个事务的副产物。
    ///
    /// 剪枝只写一条 `DELETE`（`NOT IN (SELECT … LIMIT 50)`），不写循环：SQLite 对
    /// 这个形状能用 `idx_session_schedule_runs_by_schedule` 直接走索引取最新 50 个 id，
    /// 行数再涨也只是一次索引扫描。
    ///
    /// 0.104.0 起这一层只做转调：[`Self::record_session_schedule_run`] 才是真正的写入点
    /// （它多带 `verdict` / `baseline_runs` / `baseline_ok`）。签名保持不变，因为
    /// `crates/lumen-agent/src/scheduler.rs` 用**结构体字面量**构造 [`NewScheduleRun`]：
    /// 给结构体加字段就得同时改 agent，那是另一条线的改动。
    ///
    /// 对比语义不因此缺失：有 `recovered_at` 的那一轮，verdict 由 store 自己算出来
    /// （见 [`Self::record_session_schedule_run`]），手动触发、CLI、调度器走的都是这条路。
    pub async fn record_schedule_run(&self, run: NewScheduleRun<'_>) -> Result<()> {
        self.record_session_schedule_run(
            run.schedule_id,
            run.ran_at,
            run.outcome,
            run.message_id,
            run.error,
            run.steps,
            run.stop_reason,
            None,
            0,
            0,
        )
        .await
    }

    /// 记一轮运行历史，并且负责「恢复后第一次对比」的全部写入（0.104.0）。
    ///
    /// 三件事在**同一个 `Immediate` 事务**里做，顺序也是语义的一部分：
    ///
    /// 1. 读该任务当前的 `recovered_at`。非 `NULL` ⇒ 这一轮就是「恢复后的第一轮」，
    ///    在插入前先数一遍**既有的**历史（`COUNT(*)` 与 `COUNT(outcome = 'ok')`）当作基线；
    ///    插入之后再数就会把这一轮自己算进基线，`Same` 会永远成立。
    /// 2. 插历史行，带上 `verdict` / `baseline_runs` / `baseline_ok`，然后剪枝到最新
    ///    [`SCHEDULE_RUNS_PER_TASK`] 条。
    /// 3. 把 `recovered_at` 清成 `NULL`——**同一事务内**。这是「第一次恢复后运行只可能
    ///    被标一次」的全部保证：两次写如果分开，中间崩溃就会让同一个恢复时刻标出第二条
    ///    「恢复后第一次」。清空也**不碰 `updated_at`**：它是开关，不是用户可见的状态变更。
    ///
    /// `verdict` 的两种来源：
    ///
    /// - 调用方给了就照写（连同给的 `baseline_runs` / `baseline_ok`，负数按 0 处理）。
    ///   store 不替调用方否决明确的结论。
    /// - 调用方没给、而 `recovered_at` 非 `NULL`：用上面数出来的基线自己算
    ///   （同 [`verdict_against`]）。**失败轮也算**：`failed` 一样有结论（`worse` 或
    ///   `same`），否则用户会以为「没有对比 = 没改好也没改坏」。
    /// - 其余情况三列都是 `NULL`：没有对比就没有结论，不写 `same` 冒充「比过了」。
    ///
    /// `baseline_*` 收的是**参数**而不是从表里现算，是为了让「调用方自己算的结论」也能
    /// 带上它用来对比的那个基线：只存 `verdict`，「better」出现时没人能复核它凭的是什么。
    ///
    /// 十个位置参数确实多，但顺序是「历史行的既有字段在前、0.104.0 的三个在后」，与
    /// [`NewScheduleRun`] 的字段顺序一致，读起来就是那条 `INSERT`。
    #[allow(clippy::too_many_arguments)]
    pub async fn record_session_schedule_run(
        &self,
        schedule_id: &str,
        ran_at: &str,
        outcome: ScheduleRunOutcome,
        message_id: Option<&str>,
        error: Option<&str>,
        steps: i64,
        stop_reason: Option<&str>,
        verdict: Option<RunVerdict>,
        baseline_runs: i64,
        baseline_ok: i64,
    ) -> Result<()> {
        let run_id = ids::prefixed("srun");
        let schedule_id = schedule_id.to_owned();
        let ran_at = ran_at.to_owned();
        let message_id = message_id.map(str::to_owned);
        let error = error.map(str::to_owned);
        let stop_reason = stop_reason.map(str::to_owned);
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            // 任务行可能已经不在了（跑完之前被删）：那时没有「恢复时刻」可言，
            // 也没有开关要关，但历史照写——「它确实跑过」这件事不该随任务消失。
            let recovered_at: Option<String> = tx
                .query_row(
                    "SELECT recovered_at FROM session_schedules WHERE id = ?1",
                    params![schedule_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(db_err)?
                .flatten();
            let comparing = recovered_at.is_some();
            let (verdict, baseline_runs, baseline_ok) = match verdict {
                Some(verdict) => (
                    Some(verdict.as_str()),
                    Some(baseline_runs.max(0)),
                    Some(baseline_ok.max(0)),
                ),
                None if comparing => {
                    let (runs, ok): (i64, i64) = tx
                        .query_row(
                            "SELECT COUNT(*), \
                             COALESCE(SUM(CASE WHEN outcome = 'ok' THEN 1 ELSE 0 END), 0) \
                             FROM session_schedule_runs WHERE schedule_id = ?1",
                            params![schedule_id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .map_err(db_err)?;
                    (
                        Some(verdict_against(runs, ok, outcome.is_ok()).as_str()),
                        Some(runs),
                        Some(ok),
                    )
                }
                None => (None, None, None),
            };
            tx.execute(
                "INSERT INTO session_schedule_runs \
                 (id, schedule_id, ran_at, outcome, message_id, error, steps, stop_reason, \
                  verdict, baseline_runs, baseline_ok) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    run_id,
                    schedule_id,
                    ran_at,
                    outcome.as_str(),
                    message_id,
                    error,
                    steps,
                    stop_reason,
                    verdict,
                    baseline_runs,
                    baseline_ok
                ],
            )
            .map_err(db_err)?;
            tx.execute(
                "DELETE FROM session_schedule_runs WHERE schedule_id = ?1 AND id NOT IN \
                 (SELECT id FROM session_schedule_runs WHERE schedule_id = ?1 \
                  ORDER BY ran_at DESC, id DESC LIMIT ?2)",
                params![schedule_id, SCHEDULE_RUNS_PER_TASK],
            )
            .map_err(db_err)?;
            if comparing {
                tx.execute(
                    "UPDATE session_schedules SET recovered_at = NULL WHERE id = ?1",
                    params![schedule_id],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 读一条任务的最近若干轮，**最新在前**（`ran_at DESC, id DESC`）。
    ///
    /// `limit` 夹在 `1..=200`：夹而不是报错，是因为这是「读多少」而不是「写什么」，
    /// 多要几条不算错误；HTTP 层的 400 在 handler 里做，好让 CLI 也能拿到一个能用的结果。
    ///
    /// 任务不存在时返回空 `Vec` 而不是 404：这个函数只回答「有哪些历史」，存不存在是
    /// `get_session_schedule` 的问题。HTTP 的 404 由 handler 先查一次给出来。
    pub async fn list_schedule_runs(
        &self,
        schedule_id: &str,
        limit: i64,
    ) -> Result<Vec<ScheduleRun>> {
        let schedule_id = schedule_id.to_owned();
        let limit = limit.clamp(1, SCHEDULE_RUNS_LIMIT_MAX);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {RUN_COLUMNS} FROM session_schedule_runs WHERE schedule_id = ?1 \
                     ORDER BY ran_at DESC, id DESC LIMIT ?2"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![schedule_id, limit], row_to_schedule_run)
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 读一条任务被替换掉的提示词，**最新在前**（0.105.0）。
    ///
    /// `limit` 夹在 `1..=SCHEDULE_PROMPTS_LIMIT_MAX`（=20，也就是库里的上限）：
    /// 与 [`Self::list_schedule_runs`] 同一个理由——这是「读多少」而不是「写什么」，
    /// 多要几条不算错误；HTTP 层的 400 在 handler 里做。
    ///
    /// 任务不存在时返回空 `Vec` 而不是 404：这里只回答「有哪些旧版本」，存不存在是
    /// `get_session_schedule` 的问题（`/rescue` 也是先查一次任务再读它）。
    pub async fn list_schedule_prompts(
        &self,
        schedule_id: &str,
        limit: i64,
    ) -> Result<Vec<SchedulePrompt>> {
        let schedule_id = schedule_id.to_owned();
        let limit = limit.clamp(1, SCHEDULE_PROMPTS_LIMIT_MAX);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT prompt, replaced_at FROM session_schedule_prompts \
                     WHERE schedule_id = ?1 ORDER BY replaced_at DESC, rowid DESC LIMIT ?2",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![schedule_id, limit], |row| {
                    Ok(SchedulePrompt {
                        prompt: row.get(0)?,
                        replaced_at: row.get(1)?,
                    })
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 恢复尝试时间线（0.105.0）：**只读那些带 `verdict` 的行**，最新在前。
    ///
    /// 判据是 `verdict IS NOT NULL` 而不是「`recovered_at` 之后的第一条」：`verdict`
    /// 恰好只写在「有 `recovered_at` 的那一轮」（见 [`Self::record_session_schedule_run`]），
    /// 所以它是这句问话在库里的**唯一**事实来源；拿时间戳现算一遍会得到两份定义，
    /// 其中一份早晚会漂移（恢复按钮被连点、任务被删了又建、时钟回拨）。
    ///
    /// `limit` 夹在 `1..=RECOVERY_ATTEMPTS_LIMIT_MAX`（=50），缺省 10 由调用方给：
    /// 这里不猜「用户想要几条」，只保证越界值不会把查询拖长。
    ///
    /// 任务不存在时返回空 `Vec`（与 [`Self::list_schedule_runs`] 同口径），404 由
    /// handler 先查任务给出来。
    pub async fn recovery_attempts(
        &self,
        schedule_id: &str,
        limit: i64,
    ) -> Result<Vec<RecoveryAttempt>> {
        let schedule_id = schedule_id.to_owned();
        let limit = limit.clamp(1, RECOVERY_ATTEMPTS_LIMIT_MAX);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT ran_at, verdict, COALESCE(baseline_runs, 0), COALESCE(baseline_ok, 0), \
                     stop_reason, COALESCE(steps, 0), outcome FROM session_schedule_runs \
                     WHERE schedule_id = ?1 AND verdict IS NOT NULL \
                     ORDER BY ran_at DESC, id DESC LIMIT ?2",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![schedule_id, limit], |row| {
                    Ok(RecoveryAttempt {
                        ran_at: row.get(0)?,
                        verdict: row.get(1)?,
                        baseline_runs: row.get(2)?,
                        baseline_ok: row.get(3)?,
                        stop_reason: row.get(4)?,
                        steps: row.get(5)?,
                        outcome: row.get(6)?,
                        // 版本号要读历史表才知道，这里先留空；`recovery_report` 会回填
                        // （单独调这个方法的人只要时间线，不需要版本）。
                        prompt_index: None,
                    })
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 恢复尝试的趋势判读（0.105.0）。**纯计算**：读 [`Self::recovery_attempts`]，
    /// 不写任何东西，也不缓存。
    ///
    /// 三个计数（`improving` / `regressing` / `stuck`）是最近
    /// [`RECOVERY_TREND_WINDOW`] 条里各结局的**累计数**。「该不该再改」只由**最新
    /// 两条**决定：
    ///
    /// - 两条都 `worse` → 判为「方向错了」，建议先回退上一版提示词。两次连续的坏
    ///   结论排除了「这一轮只是运气差」，继续朝同一个方向改只会把版本推得更远。
    /// - 最新一条 `better` → 不改，建议留空。用户会继续按现在这条路走，用不着提醒。
    /// - 其余（`same` / `worse` 后接 `same` / 只有一条 `same`）→ 判为「卡住了」，
    ///   建议先看停因，别再动提示词。改了两轮还是原样，说明瓶颈不在文案上。
    ///
    /// 0.106.0 在这三条之后追加第四条：落到「卡住了」时，若当前这一版**自己**的
    /// 战绩是「改了两轮、一次都没变好」，而历史上**某一版真变好过**，建议就从
    /// 「别再改」改成「回第 N 版再换角度」——有回头路的时候，"别改了" 是错的建议。
    /// 这条只改文案，`improving/regressing/stuck` 的口径一个字没动。
    ///
    /// **为什么连读只看最新两条、而不是数「连续多少条同向」**：连续数把「好-坏-好」
    /// 判成「没问题」，可用户问的是**此刻**还该不该再改——最近两次都没变好就足以
    /// 说明这一轮的方向不奏效，更早的好日子不构成「继续改」的理由。反过来，
    /// 「坏-好-好-好」在连续数下会先被判成「连续变坏」，而最新两条已经说明它在变好。
    /// 换句话说：连续数描述的是历史曲线，用户要的是**下一步动作**。
    ///
    /// 条数不足两条时**不下趋势结论**（`advice` 为空）：一条只说明「改过一次」，
    /// 谈不上趋势；用一条就断言「卡住」会把「刚改完、还没看出来」误报成「改了没用」。
    /// 计数仍然照常累计——它们是事实，不是判断。
    pub async fn recovery_trend(&self, schedule_id: &str) -> Result<RecoveryTrend> {
        // 一次读齐「版本表 + 带版本号的全量尝试」：第四条规则要看版本战绩，而
        // `trend.latest` 也要带 `prompt_index`——两处必须是同一套映射。
        let Some(timeline) = self.prompt_timeline(schedule_id).await? else {
            // 任务不存在：和 0.105.0 一样给一份空判读（404 由 handler 先查一次给出）。
            return Ok(trend_of(&[], &[]));
        };
        let attempts =
            &timeline.attempts[..timeline.attempts.len().min(RECOVERY_TREND_WINDOW as usize)];
        Ok(trend_of(attempts, &timeline.versions))
    }

    /// 版本表 + 带版本号的全量尝试（0.106.0 内部用）。
    ///
    /// 三件事必须**同源**，否则 `items[i].promptIndex`、`trend.latest.promptIndex` 与
    /// `versions[].index` 会各自漂移：读一次历史行（升序）、读一次全量尝试
    /// （[`RECOVERY_ATTEMPTS_LIMIT_MAX`] 条，顺带填 `prompt_index`）、展开版本表。
    /// 任务不存在时返回 `Ok(None)`——空版本表会被误读成「一版都没改过」。
    async fn prompt_timeline(&self, schedule_id: &str) -> Result<Option<PromptTimeline>> {
        let schedule = match self.get_session_schedule(schedule_id).await {
            Ok(schedule) => schedule,
            Err(Error::NotFound(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        let mut rows = self
            .list_schedule_prompts(schedule_id, SCHEDULE_PROMPTS_LIMIT_MAX)
            .await?;
        // 历史表按「最新在前」读，版本号要「由旧到新」，这里翻回来。
        rows.reverse();
        let mut attempts = self
            .recovery_attempts(schedule_id, RECOVERY_ATTEMPTS_LIMIT_MAX)
            .await?;
        for attempt in &mut attempts {
            attempt.prompt_index = Some(prompt_index_at(&rows, &attempt.ran_at));
        }
        let versions = build_prompt_versions(&rows, &schedule.prompt, &attempts);
        Ok(Some(PromptTimeline { versions, attempts }))
    }

    /// `/attempts` 的完整回执（0.106.0）：时间线 + 趋势 + 全量版本战绩。
    ///
    /// 三块同一套映射：`items[i].promptIndex` 与 `versions[j].index` 都来自
    /// [`prompt_index_at`]，所以前者的每个值在后者的 `index` 里都能找到。
    ///
    /// `limit` 只切 `items`（夹在 `1..=RECOVERY_ATTEMPTS_LIMIT_MAX`），`versions`
    /// **永远全量**：版本数由历史表决定（最多 [`SCHEDULE_PROMPTS_PER_TASK`] 行 + 当前
    /// 一版），与用户这一页想看多少条恢复尝试无关。
    ///
    /// **战绩为什么不能用被 `limit` 截断的那一批算**：`items` 是「最新在前」的前 N 条，
    /// 换 `limit` 就是换窗口——同一版的 `better` 会随着用户翻页在「2」和「0」之间跳，
    /// 而版本战绩是句事实陈述（这一版到底赢过几次），不该取决于这一页显示几条。
    /// 所以这里再读一次全量（[`RECOVERY_ATTEMPTS_LIMIT_MAX`]），只用全量归堆；
    /// 顺带让 `versions` 与 `trend`（窗口 20）在同一份数据上对得上。
    ///
    /// 任务不存在 → `Ok(None)`（404 由 handler 给），不是空报告：空报告会被读成
    /// 「这个任务从没改过提示词」。
    pub async fn recovery_report(
        &self,
        schedule_id: &str,
        limit: i64,
    ) -> Result<Option<RecoveryReport>> {
        let Some(timeline) = self.prompt_timeline(schedule_id).await? else {
            return Ok(None);
        };
        let limit = limit.clamp(1, RECOVERY_ATTEMPTS_LIMIT_MAX);
        // `timeline.attempts` 就是 `recovery_attempts(id, RECOVERY_ATTEMPTS_LIMIT_MAX)`
        // 的结果（最新在前），它的前 `limit` 条**正是** `recovery_attempts(id, limit)`
        // 会返回的那几条——同一个查询、同一个排序，所以不再重复读一遍库。
        let items: Vec<RecoveryAttempt> = timeline
            .attempts
            .iter()
            .take(limit as usize)
            .cloned()
            .collect();
        // 趋势窗口是「最新 20 条」，同样只是全量的前缀。
        let window =
            &timeline.attempts[..timeline.attempts.len().min(RECOVERY_TREND_WINDOW as usize)];
        let trend = trend_of(window, &timeline.versions);
        Ok(Some(RecoveryReport {
            items,
            trend,
            versions: timeline.versions,
        }))
    }

    /// 跨任务停因透视（0.108.0）：窗口内所有任务按 `stop_reason` 归堆。
    ///
    /// **常数条 SQL（0.109.0 起是两条）**：第一条 `GROUP BY stop_reason, outcome,
    /// verdict` 的聚合（外加一个 `COUNT(DISTINCT schedule_id)` 的子查询）给桶；第二条
    /// 同样带窗口、`JOIN session_schedules` 的 `GROUP BY schedule_id, stop_reason,
    /// outcome` 给 `targets`。两条都用同一个 `?1`（`since` 的日期前缀），不会出现
    /// 「桶按 30 天、名单按 29 天」的对不上。
    ///
    /// 不做「先列任务、再逐任务查历史」——那是 N+1，而这里要的恰恰是**跨任务**的
    /// 合计，逐任务查出来还得再合一遍，白读。
    ///
    /// 时间窗按 `ran_at >= since_day` 比字符串（`ran_at` 是定长 RFC3339，字典序
    /// 等于时间序，与 `next_run_at` 同一条前提）。**比较串只到日**（`YYYY-MM-DD`），
    /// 不是 `…T00:00:00.000Z`：后者在字典序上比同一刻的毫秒写法小，会把恰好落在
    /// 00:00:00.000 的那一轮漏掉；而 `YYYY-MM-DD` 是 `YYYY-MM-DDT…` 的严格前缀，
    /// 前缀比较正好就是「这一天及以后」，没有边界漏洞。回执里的 `since` 才补成
    /// `…T00:00:00Z` 给人看。
    ///
    /// 窗口口径与 `/api/skills/usage` 一致（`skill_usage::since_day` 同款算法：`days - 1` 天前
    /// 那天起算，含当天）。
    pub async fn schedule_insights(&self, days: i64) -> Result<ScheduleInsights> {
        let days = days.clamp(SCHEDULE_INSIGHTS_DAYS_MIN, SCHEDULE_INSIGHTS_DAYS_MAX);
        // 与 `skill_usage::since_day` 同一口径：往前 `days - 1` 天的那一天（含当天）。
        let day = (chrono::Utc::now().date_naive() - Duration::days(days - 1))
            .format("%Y-%m-%d")
            .to_string();
        let since = format!("{day}T00:00:00Z");
        let rows = self
            .call(move |conn| {
                // CTE 被引两次（一次 GROUP BY、一次数任务数）是故意的：两处必须看
                // 同一个窗口，否则 `tasks` 和 `runs` 会对不上。
                let sql = "WITH windowed AS (\
                             SELECT stop_reason, outcome, verdict, schedule_id \
                             FROM session_schedule_runs WHERE ran_at >= ?1\
                           ) \
                           SELECT stop_reason AS stop_reason, outcome AS outcome, \
                                  verdict AS verdict, COUNT(*) AS runs, \
                                  (SELECT COUNT(DISTINCT schedule_id) FROM windowed) AS tasks \
                           FROM windowed \
                           GROUP BY stop_reason, outcome, verdict";
                let mut stmt = conn.prepare(sql).map_err(db_err)?;
                let mut out: Vec<(Option<String>, String, Option<String>, i64)> = Vec::new();
                let mut tasks = 0i64;
                let rows = stmt
                    .query_map(params![day], |row| {
                        Ok((
                            row.get::<_, Option<String>>("stop_reason")?,
                            row.get::<_, String>("outcome")?,
                            row.get::<_, Option<String>>("verdict")?,
                            row.get::<_, i64>("runs")?,
                            row.get::<_, i64>("tasks")?,
                        ))
                    })
                    .map_err(db_err)?;
                for row in rows {
                    let (reason, outcome, verdict, runs, row_tasks) = row.map_err(db_err)?;
                    tasks = row_tasks;
                    out.push((reason, outcome, verdict, runs));
                }
                // 第二条：同样带窗口的任务级聚合，给 `targets`。在 SQL 里就把
                // `max_steps` 与 `enabled = 1` 筛掉，纯函数里再筛一遍是为了单测能
                // 直接证明「empty 桶 5 轮也不进名单」，而不是信 SQL。
                let target_sql = "SELECT r.schedule_id AS schedule_id, s.name AS name, \
                                         s.enabled AS enabled, r.stop_reason AS stop_reason, \
                                         r.outcome AS outcome, COUNT(*) AS runs, \
                                         (SELECT r2.message_id FROM session_schedule_runs r2 \
                                           WHERE r2.schedule_id = r.schedule_id \
                                             AND r2.stop_reason = 'max_steps' \
                                             AND r2.ran_at >= ?1 \
                                           ORDER BY r2.ran_at DESC, r2.rowid DESC \
                                           LIMIT 1) AS last_message_id \
                                  FROM session_schedule_runs r \
                                  JOIN session_schedules s ON s.id = r.schedule_id \
                                  WHERE r.ran_at >= ?1 AND r.stop_reason = 'max_steps' \
                                    AND s.enabled = 1 \
                                  GROUP BY r.schedule_id, s.name, s.enabled, \
                                           r.stop_reason, r.outcome";
                let mut target_stmt = conn.prepare(target_sql).map_err(db_err)?;
                let mut targets: Vec<InsightTargetRow> = Vec::new();
                let target_rows = target_stmt
                    .query_map(params![day], |row| {
                        Ok((
                            row.get::<_, String>("schedule_id")?,
                            row.get::<_, String>("name")?,
                            row.get::<_, i64>("enabled")? != 0,
                            row.get::<_, Option<String>>("stop_reason")?,
                            row.get::<_, String>("outcome")?,
                            row.get::<_, i64>("runs")?,
                            row.get::<_, Option<String>>("last_message_id")?,
                        ))
                    })
                    .map_err(db_err)?;
                for row in target_rows {
                    targets.push(row.map_err(db_err)?);
                }
                // 第三条：容量变更的后续（0.110.0）。它**不带窗口**，理由见
                // [`capacity_followup`]。
                let capacity = capacity_followup(conn)?;
                Ok((tasks, out, targets, capacity))
            })
            .await?;
        let (tasks, rows, target_rows, capacity) = rows;
        let mut insights = aggregate_insights(days, &since, tasks, &rows);
        insights.targets = aggregate_insight_targets(&target_rows);
        insights.capacity = capacity;
        Ok(insights)
    }

    /// 记下一次容量改动（0.110.0）。
    ///
    /// 写入是**旁路**：调用方（`PATCH /api/settings`）在设置已经存盘之后才调它，
    /// 失败只打日志，不让「设置保存失败」这种假故障冒出来。这条纪律写在调用侧，
    /// 这里就只管写——一个「记不了就当没改」的写接口，最后会让设置和记录对不上，
    /// 那比没有记录更难查。
    ///
    /// `id` 用 `ids::prefixed("cchg")`：与 `sched_` / `srun_` 同一套，`cchg_` + 32
    /// 位十六进制。`at` 取当前时刻并落成定长毫秒 UTC 串——后续「这轮在改动之后吗」
    /// 全靠字符串比较，格式必须与 `ran_at` 完全一致。
    pub async fn record_capacity_change(
        &self,
        field: &str,
        from_value: Option<i64>,
        to_value: i64,
    ) -> Result<CapacityChange> {
        let field = field.trim().to_owned();
        if field.is_empty() {
            return Err(Error::bad_request("field 不能为空"));
        }
        let at_raw = time::now_iso();
        let at = time::parse_iso(&at_raw)
            .ok_or_else(|| Error::internal(format!("当前时间无法解析: {at_raw}")))?;
        let change = CapacityChange {
            id: ids::prefixed("cchg"),
            field,
            from_value,
            to_value,
            at,
        };
        let row = change.clone();
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO capacity_changes (id, field, from_value, to_value, at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![row.id, row.field, row.from_value, row.to_value, at_raw],
            )
            .map_err(db_err)?;
            Ok(())
        })
        .await?;
        Ok(change)
    }

    /// 某个字段最近一次容量改动（0.110.0）。没有记录返回 `None`。
    ///
    /// 排序是 `at DESC, rowid DESC`：同一毫秒内两次改动（脚本连点、或者先降后
    /// 升）靠插入顺序决出先后。**特意不用 `id DESC`**：id 是 UUID v4，同毫秒时
    /// 按它排等于随机挑一条，测试会间歇性失败，判定则会退回上一次改动的
    /// `to_value`。`rowid` 在普通表上单调递增，恰好就是「谁后写」这件事本身。
    pub async fn last_capacity_change(&self, field: &str) -> Result<Option<CapacityChange>> {
        let field = field.to_owned();
        self.call(move |conn| last_capacity_change_conn(conn, &field))
            .await
    }
}

/// 读一条容量变更行，`None` 表示这个字段还没有任何记录。
///
/// 时间戳在行外解析：`Row::get` 的闭包只能吐 `rusqlite::Error`，而把「库里的
/// 时间串坏了」表达成 SQL 类型错误会误导排查——它其实是数据问题，不是列类型问题。
fn row_to_capacity_change(
    row: &Row<'_>,
) -> rusqlite::Result<(String, String, Option<i64>, i64, String)> {
    Ok((
        row.get("id")?,
        row.get("field")?,
        row.get("from_value")?,
        row.get("to_value")?,
        row.get("at")?,
    ))
}

fn last_capacity_change_conn(conn: &Connection, field: &str) -> Result<Option<CapacityChange>> {
    let raw = conn
        .query_row(
            "SELECT id, field, from_value, to_value, at FROM capacity_changes \
             WHERE field = ?1 ORDER BY at DESC, rowid DESC LIMIT 1",
            params![field],
            row_to_capacity_change,
        )
        .optional()
        .map_err(db_err)?;
    let Some((id, field, from_value, to_value, at)) = raw else {
        return Ok(None);
    };
    let at = time::parse_iso(&at)
        .ok_or_else(|| Error::internal(format!("capacity_changes.at 无法解析: {at}")))?;
    Ok(Some(CapacityChange {
        id,
        field,
        from_value,
        to_value,
        at,
    }))
}

/// 「提高上限之后到底有没有用」的判定（0.110.0）。
///
/// 三步：
///
/// 1. 取 [`CAPACITY_FIELD_MAX_TURN_STEPS`] 最近一次改动。没有记录 → `None`。
/// 2. 找**变更前撞过线**的任务：`stop_reason = 'max_steps' AND ran_at < 变更时刻`。
///    只有它们能验证这个假设——改的是全局上限，但没撞过线的任务本来就不会撞，
///    算进来等于给「有效」塞进一批必然成功的样本。
/// 3. 数这批任务在**变更之后**的轮次，以及其中仍然撞线的轮数。三态：
///    `runs == 0` → [`CAPACITY_VERDICT_PENDING`]（还没有证据，不是「没用」）；
///    `still_max_steps == 0` → [`CAPACITY_VERDICT_WORKED`]；否则
///    [`CAPACITY_VERDICT_NO_EFFECT`]（一次没撞是运气，再一次撞线才证伪）。
///
/// **为什么不限时间窗**：透视的 `days` 是「最近这段时间卡在哪」的窗口，而这个
/// 问题的主语是一次具体的改动。若把它夹进 30 天窗口，一次 40 天前的改动会突然
/// 变成 `pending`（窗口里正好没有那批任务的轮次），读的人会以为记录丢了。窗口
/// 内的口径已经由 `byStopReason` / `targets` 回答，这里不重复。
///
/// 时间比较用字符串：`at` 与 `ran_at` 都是定长毫秒 UTC（`…T…:…:….mmmZ`），字典序
/// 即时间序，与 `next_run_at`、`since` 同一条前提。`<` / `>` 严格不等：恰好同一
/// 毫秒的轮次既不算「变更前」也不算「变更后」，宁可少算一轮，也不把因果顺序搞反。
///
/// **0.111.0 起多了两件事**：`no_effect_streak`（连续几次没用）与 `advice`（连
/// 两次没用之后的那句话）。它们由 [`capacity_history`] 一次扫完，本函数只负责把
/// 最近一次改动的读数搬进回执；判定规则只有 [`capacity_verdict`] 一份。
fn capacity_followup(conn: &Connection) -> Result<Option<CapacityFollowup>> {
    let Some(change) = last_capacity_change_conn(conn, CAPACITY_FIELD_MAX_TURN_STEPS)? else {
        return Ok(None);
    };
    let history = capacity_history(conn, &time::now_iso())?;
    Ok(Some(CapacityFollowup {
        changed_at: change.at,
        field: change.field,
        from_value: change.from_value,
        to_value: change.to_value,
        runs: history.latest_runs,
        still_max_steps: history.latest_still_max_steps,
        verdict: history.latest_verdict.to_owned(),
        no_effect_streak: history.no_effect_streak,
        advice: history.advice,
    }))
}

/// 最近几次改动一起判完之后的结果（0.111.0）。
///
/// `latest_*` 是最近一次改动的窗口读数（也就是 [`CapacityFollowup`] 的老三样），
/// 其余两项是「连续几次没用」。合成一个结构是为了让 [`capacity_history`] 只扫一遍
/// 表：最近一次改动的窗口判定就是 streak 的第一环，分开算等于同一个窗口数两次。
struct CapacityHistory {
    latest_runs: i64,
    latest_still_max_steps: i64,
    latest_verdict: &'static str,
    no_effect_streak: i64,
    advice: Option<String>,
}

/// 一次容量改动在它自己的窗口里「到底有没有用」（0.110.0，0.111.0 抽出窗口上界）。
///
/// 窗口是 `[changed_at, until)`：下界是这次改动，上界是**下一次改动**（最近一次
/// 用 `now`）。这不是随手取的范围——
///
/// - 上界取 `now`：后面几次改动的效果会被算进上一次，于是「第一次调高 12 → 20
///   没用、第二次 20 → 30 才有用」会被读成「12 → 20 有效」，而它明明没用。窗口
///   被下一次改动截断之后，每一次改动只为自己那段区间负责。
/// - 上界取 `now` 也让「还没跑」成为可判定的 `pending`，而不是把未来的轮次（时钟
///   偏了、脚本写错了）算成证据。
///
/// 「变更前撞过线」的集合在窗口下界之前算：`ran_at < changed_at`。三态规则写在
/// 这里，[`capacity_followup`]（最近一次）和 streak（每一次）都只调它——两份规则
/// 迟早会漂，一份漂了就会得到「最近一次说 worked、streak 却说它 no-effect」这种
/// 自相矛盾的回执。
fn capacity_verdict(
    conn: &Connection,
    changed_at: &str,
    until: &str,
) -> Result<(i64, i64, &'static str)> {
    let sql = "WITH hit_before AS (\
                 SELECT DISTINCT schedule_id FROM session_schedule_runs \
                 WHERE stop_reason = 'max_steps' AND ran_at < ?1\
               ) \
               SELECT COUNT(*) AS runs, \
                      COALESCE(SUM(CASE WHEN r.stop_reason = 'max_steps' THEN 1 ELSE 0 END), 0) \
                        AS still_max_steps \
               FROM session_schedule_runs r \
               JOIN hit_before h ON h.schedule_id = r.schedule_id \
               WHERE r.ran_at > ?1 AND r.ran_at < ?2";
    let (runs, still_max_steps) = conn
        .query_row(sql, params![changed_at, until], |row| {
            Ok((
                row.get::<_, i64>("runs")?,
                row.get::<_, i64>("still_max_steps")?,
            ))
        })
        .map_err(db_err)?;
    let verdict = if runs == 0 {
        CAPACITY_VERDICT_PENDING
    } else if still_max_steps == 0 {
        CAPACITY_VERDICT_WORKED
    } else {
        CAPACITY_VERDICT_NO_EFFECT
    };
    Ok((runs, still_max_steps, verdict))
}

/// 最近 [`CAPACITY_STREAK_SCAN`] 条改动的回访结论，以及「连续几次没用」（0.111.0）。
///
/// 从最新往回数：每一条都用 [`capacity_verdict`] 在自己的窗口里判一次，遇到不是
/// `no-effect` 的就停。`pending`（还没跑）与 `worked`（跑通了）都算断点——不把
/// 「不知道」续成「又失败了一次」，也不把「有用」当没看见。
///
/// 每条改动一次聚合查询，最多 `CAPACITY_STREAK_SCAN` 次；不按任务展开，所以开销与
/// 任务数无关（`insights` 每次请求的 N 个任务不会乘进来）。
fn capacity_history(conn: &Connection, now: &str) -> Result<CapacityHistory> {
    let mut stmt = conn
        .prepare(
            "SELECT from_value, to_value, at FROM capacity_changes \
             WHERE field = ?1 ORDER BY at DESC, rowid DESC LIMIT ?2",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(
            params![CAPACITY_FIELD_MAX_TURN_STEPS, CAPACITY_STREAK_SCAN as i64],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .map_err(db_err)?;
    let mut changes: Vec<(Option<i64>, i64, String)> = Vec::new();
    for row in rows {
        changes.push(row.map_err(db_err)?);
    }

    let mut no_effect_streak = 0i64;
    let mut latest = (0i64, 0i64, CAPACITY_VERDICT_PENDING);
    for (index, (_, _, at)) in changes.iter().enumerate() {
        // 上界是「下一条更晚的改动」而不是 now：把后面几次改动的效果算进上一次，
        // 就会把「第一次没用」误判成「用了之后有效」。最新那条没有更晚的改动，
        // 才用 now 封口。
        let until = match index {
            0 => now.to_owned(),
            _ => changes[index - 1].2.clone(),
        };
        let (runs, still_max_steps, verdict) = capacity_verdict(conn, at, &until)?;
        if index == 0 {
            latest = (runs, still_max_steps, verdict);
        }
        if verdict != CAPACITY_VERDICT_NO_EFFECT {
            break;
        }
        no_effect_streak += 1;
    }
    let advice = if no_effect_streak >= 2 {
        Some(capacity_streak_advice(&changes[1], &changes[0]))
    } else {
        None
    };
    Ok(CapacityHistory {
        latest_runs: latest.0,
        latest_still_max_steps: latest.1,
        latest_verdict: latest.2,
        no_effect_streak,
        advice,
    })
}

/// 连续两次 `no-effect` 之后的那句话（0.111.0）。
///
/// 写死两处 `N → M` 是有意的：只给一句「步数不是瓶颈」，读的人会问「哪两次」；
/// 把两次改动都摆在括号里，这句话才能被复核。`from_value` 缺失（首次显式设置）
/// 时写「默认」，不编一个不存在的旧值。
fn capacity_streak_advice(
    older: &(Option<i64>, i64, String),
    newer: &(Option<i64>, i64, String),
) -> String {
    fn arrow(from: Option<i64>, to: i64) -> String {
        match from {
            Some(from) => format!("{from} → {to}"),
            None => format!("默认 → {to}"),
        }
    }
    format!(
        "连续两次调高上限都没用（{}，再 {}）：步数不是瓶颈，去看这几条任务的工具调用为什么没收敛",
        arrow(older.0, older.1),
        arrow(newer.0, newer.1)
    )
}

/// 趋势判读的纯函数部分（0.105.0 起，0.106.0 多一条 advice 规则）。
///
/// `attempts` 是**窗口内**的恢复尝试（最新在前），`versions` 是**全量**版本表。
/// 两个口径不同是故意的：计数只该看最近这一段，而「历史上有没有哪版变好过」是
/// 长期事实，被窗口切掉就会让那条建议时有时无。
fn trend_of(attempts: &[RecoveryAttempt], versions: &[PromptVersion]) -> RecoveryTrend {
    let mut improving = 0i64;
    let mut regressing = 0i64;
    let mut stuck = 0i64;
    for attempt in attempts {
        match attempt.verdict.as_str() {
            "better" => improving += 1,
            "worse" => regressing += 1,
            // `same` 以及任何不认识的标签都算「没有变好」：读侧不认识它，
            // 就不能替它宣称「有效」。
            _ => stuck += 1,
        }
    }
    let latest = attempts.first().cloned();
    let advice = match (attempts.first(), attempts.get(1)) {
        (Some(newest), Some(previous))
            if newest.verdict == "worse" && previous.verdict == "worse" =>
        {
            ADVICE_REGRESSING.to_owned()
        }
        (Some(newest), Some(_)) if newest.verdict == "better" => String::new(),
        (Some(_), Some(_)) => match backtrack_target(versions) {
            Some(index) => advice_backtrack(index),
            None => ADVICE_STUCK.to_owned(),
        },
        // 0 条 / 1 条：样本不够，不下结论。
        _ => String::new(),
    };
    RecoveryTrend {
        attempts: attempts.len(),
        improving,
        regressing,
        stuck,
        latest,
        advice,
    }
}

/// 跨任务透视的纯函数部分（0.108.0）：吃聚合行，吐回执。
///
/// 行是 `(stop_reason, outcome, verdict, 该组合的轮数)`——就是那条 `GROUP BY`
/// 的原始形状。抽成纯函数是为了让「排序 / NULL 桶 / verdict 只算非空 / 建议规则」
/// 这些判断能在单测里直接喂数据，不必起库、不必造历史。
///
/// 三件容易写错的事，在这里一次说清：
///
/// - **NULL 桶必须出现**：`stop_reason IS NULL` 是 0.100.0 之前的行。把它们丢掉，
///   窗口内的 `runs` 就会和「各桶之和」对不上，而那批历史恰恰是最需要被看见的
///   ——「数据比行为少」时，界面必须显示少在哪，否则读的人会以为那段时间真的
///   没跑过。
/// - **`better/same/worse` 只统计 `verdict` 非空的行**：`verdict` 只写在「恢复后
///   第一轮」，绝大多数轮次是 `NULL`。把它当 `same` 会把「没比过」算成「比过而且
///   一样」，让 `worse > better` 这类结论整个偏掉。不认识的标签也**不计数**：
///   读侧不认识它，就不能替它宣称任何一种结局。
/// - **排序 `runs` 降序、`reason` 升序，NULL 排最后**：`Option` 的默认序是
///   `None < Some(_)`，直接用会让「没记录」那桶在同样多轮时排到最前面——它不该
///   抢在最常见的具体停因之前。
pub fn aggregate_insights(
    days: i64,
    since: &str,
    tasks: i64,
    rows: &[(Option<String>, String, Option<String>, i64)],
) -> ScheduleInsights {
    let mut buckets: Vec<StopReasonBucket> = Vec::new();
    let mut total = 0i64;
    for (reason, outcome, verdict, count) in rows {
        // 负数行只可能是调用方喂错了；按 0 处理，不让它把总数带歪。
        let count = (*count).max(0);
        if count == 0 {
            continue;
        }
        total += count;
        let index = match buckets
            .iter()
            .position(|bucket| bucket.reason.as_deref() == reason.as_deref())
        {
            Some(index) => index,
            None => {
                buckets.push(StopReasonBucket {
                    reason: reason.clone(),
                    label: match reason.as_deref() {
                        Some(reason) => stop_reason_label(reason).to_owned(),
                        None => STOP_REASON_UNRECORDED_LABEL.to_owned(),
                    },
                    runs: 0,
                    ok: 0,
                    empty: 0,
                    failed: 0,
                    better: 0,
                    same: 0,
                    worse: 0,
                    advice: String::new(),
                });
                buckets.len() - 1
            }
        };
        let bucket = &mut buckets[index];
        bucket.runs += count;
        match outcome.as_str() {
            "ok" => bucket.ok += count,
            "empty" => bucket.empty += count,
            "failed" => bucket.failed += count,
            // 库里有 CHECK 约束，走到这里说明有人绕过了写侧；不认识的结局不并入
            // 任何一种，`runs` 仍然是全量——总数不能因为读侧不认识就少算。
            _ => {}
        }
        match verdict.as_deref() {
            Some("better") => bucket.better += count,
            Some("same") => bucket.same += count,
            Some("worse") => bucket.worse += count,
            // `None`：这一轮没有恢复对比；`Some(其它)`：不认识的标签。两者都不计。
            _ => {}
        }
    }
    for bucket in &mut buckets {
        bucket.advice = bucket_advice(bucket);
    }
    buckets.sort_by(|a, b| {
        b.runs
            .cmp(&a.runs)
            .then_with(|| match (&a.reason, &b.reason) {
                (Some(a), Some(b)) => a.cmp(b),
                // 同样多轮时，具体停因排在「没记录」前面。
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
    });
    let advice = global_advice(total, &buckets);
    ScheduleInsights {
        days,
        since: since.to_owned(),
        runs: total,
        tasks,
        by_stop_reason: buckets,
        // `targets` 由第二条 SQL 的聚合单独算（[`aggregate_insight_targets`]）：
        // 它要 JOIN 任务表拿 name/enabled，形状与本函数的行不同。这里留空而不是
        // 塞个占位，调用方（`schedule_insights`）一定会覆盖它。
        targets: Vec::new(),
        advice,
        // 与 `targets` 同理：容量后续要读表（`capacity_changes`），不是这份聚合
        // 行能算出来的，由 `schedule_insights` 覆盖。
        capacity: None,
    }
}

/// `targets` 的纯函数部分（0.109.0）：吃任务级聚合行，吐「该动手」名单。
///
/// 行的形状见 [`InsightTargetRow`]（`GROUP BY schedule_id, stop_reason, outcome`）。
/// 判断全在这里，单测不必起库。四条选择规则（也是文档里写的那四条）：
///
/// 1. **只收 `max_steps`**：它是唯一「改容量就能解决、与措辞无关」的停因。
///    `empty` / `error` / NULL 指向提示词或环境，列名单只会诱导用户去改错东西。
/// 2. **该停因轮数 ≥ [`INSIGHT_TARGET_MIN_RUNS`]（2）**：1 次是偶发，2 次才算反复。
/// 3. **只看 `enabled` 的任务**：已停用的任务不在「该动手」里（改它也没意义）。
/// 4. **轮数降序、名字升序，最多 [`INSIGHT_TARGET_MAX`] 条**；同轮数同名时再按
///    `schedule_id` 升序，保证输出稳定（排序结果不该取决于 SQL 的返回顺序）。
///
/// 返回空 `Vec` 是正常结果（没有集中的容量问题），不是错误。
pub fn aggregate_insight_targets(rows: &[InsightTargetRow]) -> Vec<InsightTarget> {
    let mut targets: Vec<InsightTarget> = Vec::new();
    for (schedule_id, name, enabled, reason, outcome, count, last_message_id) in rows {
        // 规则 1：只收 `max_steps`。SQL 已经筛过，这里再筛一遍——纯函数的筛选规则
        // 必须能被单测直接证明，而不是「信那条 SQL 写对了」。
        if reason.as_deref() != Some("max_steps") {
            continue;
        }
        // 规则 3：停用的任务不进名单。
        if !*enabled {
            continue;
        }
        // 负数/零行只可能是调用方喂错了；按 0 处理，不让它混进名单。
        let count = (*count).max(0);
        if count == 0 {
            continue;
        }
        let index = match targets
            .iter()
            .position(|target| target.schedule_id == *schedule_id)
        {
            Some(index) => index,
            None => {
                targets.push(InsightTarget {
                    schedule_id: schedule_id.clone(),
                    name: name.clone(),
                    runs: 0,
                    failed: 0,
                    empty: 0,
                    // 只收 max_steps，所以这里恒为「撞到步数上限」；从行上的
                    // reason 现算是为了将来放宽筛选时标签不会说谎。
                    last_label: stop_reason_label(reason.as_deref().unwrap_or_default()).to_owned(),
                    enabled: *enabled,
                    // 同一任务的多行带同一个值（标量子查询按 schedule_id 相关），
                    // 所以「第一次见到时收下」就是最终答案；后面再见到不必覆盖。
                    last_message_id: last_message_id.clone(),
                });
                targets.len() - 1
            }
        };
        let target = &mut targets[index];
        target.runs += count;
        match outcome.as_str() {
            "failed" => target.failed += count,
            "empty" => target.empty += count,
            // 其它结局（ok 等）：`runs` 照算，两个细分计数不加。
            _ => {}
        }
    }
    // 规则 2：少于 2 轮的不算「反复」。
    targets.retain(|target| target.runs >= INSIGHT_TARGET_MIN_RUNS);
    // 规则 4：轮数降序、名字升序（同轮数同名再看 id，保证稳定）。
    targets.sort_by(|a, b| {
        b.runs
            .cmp(&a.runs)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.schedule_id.cmp(&b.schedule_id))
    });
    targets.truncate(INSIGHT_TARGET_MAX);
    targets
}

/// 一个桶的针对性建议（0.108.0）：只给一句，没有就空串。
///
/// 优先级是「先看结构、再看证据、最后看措辞」：`max_steps` / `failed` 这类停因
/// 改提示词根本无效，先说要改的地方；`worse` 多于 `better` 说明上一轮改错了方向，
/// 该回退而不是继续加字；`empty` 才是提示词本身缺收敛条件的典型。
fn bucket_advice(bucket: &StopReasonBucket) -> String {
    if bucket.runs < INSIGHTS_REGRESS_MIN_RUNS {
        // 样本太少：3 轮以下连「这类停因常见」都谈不上，更别说成因。
        return String::new();
    }
    if bucket.reason.as_deref() == Some("max_steps") {
        return "这类停因多半是结构问题：先把 max_turn_steps 调高，再谈提示词".to_owned();
    }
    if bucket.reason.is_none() {
        return "这些轮次没记停因：先升级到 0.100.0 之后再按成因看，否则只能看个大概".to_owned();
    }
    if bucket.worse > bucket.better {
        return "恢复后变差的比变好的多：先回退上一版提示词，别再往上加字".to_owned();
    }
    if share_at_least(bucket.failed, bucket.runs, INSIGHTS_SHARE_PERCENT) {
        return "失败居多：先看错误文本与 provider 鉴权，别改提示词".to_owned();
    }
    if share_at_least(bucket.empty, bucket.runs, INSIGHTS_SHARE_PERCENT) {
        return "空产出居多：提示词里缺「没有新内容就只回一句」的收敛条件".to_owned();
    }
    String::new()
}

/// 顶层全局结论（0.108.0）：0–3 条，按「越具体越先」排，都不命中给一句兜底。
fn global_advice(total: i64, buckets: &[StopReasonBucket]) -> Vec<String> {
    let mut advice: Vec<String> = Vec::new();
    // 规则 1：某类停因恢复后更容易变差（桶已按 runs 降序，先命中的就是最值得
    // 先说的那一类）。
    for bucket in buckets {
        if bucket.runs >= INSIGHTS_REGRESS_MIN_RUNS && bucket.worse > bucket.better {
            advice.push(format!(
                "「{}」这类停因恢复后更容易变差：先停手，别在提示词上继续加字",
                bucket.label
            ));
        }
    }
    if total <= 0 {
        return vec![ADVICE_INSIGHTS_NONE.to_owned()];
    }
    // 规则 2：步数上限占了近一半——容量问题。
    let max_steps = buckets
        .iter()
        .find(|bucket| bucket.reason.as_deref() == Some("max_steps"))
        .map_or(0, |bucket| bucket.runs);
    if share_at_least(max_steps, total, INSIGHTS_SHARE_PERCENT) {
        advice.push("近一半的轮次撞在步数上限：这是容量问题，不是措辞问题".to_owned());
    }
    // 规则 3：空产出占近一半——提示词缺收敛条件。
    let empty: i64 = buckets.iter().map(|bucket| bucket.empty).sum();
    if share_at_least(empty, total, INSIGHTS_SHARE_PERCENT) {
        advice.push("空产出居多：提示词里缺「没有新内容就只回一句」的收敛条件".to_owned());
    }
    // 规则 4：失败占近一半——先看错误文本与鉴权。
    let failed: i64 = buckets.iter().map(|bucket| bucket.failed).sum();
    if share_at_least(failed, total, INSIGHTS_SHARE_PERCENT) {
        advice.push("失败居多：先看错误文本与 provider 鉴权，别改提示词".to_owned());
    }
    if advice.is_empty() {
        return vec![ADVICE_INSIGHTS_NONE.to_owned()];
    }
    // 0–3 条：规则 1 可能命中多个桶，超了从后面截（前面的桶轮数更多，更值得说）。
    advice.truncate(3);
    advice
}

/// `part / total` 是否至少 `percent` 百分比（整数比较，不引入浮点）。
///
/// `total <= 0` 一律为假：没有样本时不该有任何占比结论。
fn share_at_least(part: i64, total: i64, percent: i64) -> bool {
    total > 0 && part * 100 >= total * percent
}
