//! 迁移 v21：给每个定时任务留一份「最近 N 轮」的运行历史。
//!
//! v19 记了「跑过没有」（`runs` / `last_run_at` / `last_error`），v20 记了「最近一次
//! 成功产出了什么」（`last_message_id` / `last_summary`）。这两套都是**单值**：一条
//! 任务在库里只有一行汇总，翻不回「上一轮」。于是用户问得出「这任务跑过几次」，问不出
//! 「最近 30 轮里几次是空产出」——`runs` 是个只增不减的计数，`last_error` 只留最后一次，
//! 中间发生过的抖动、偶发失败、连续空跑全都被下一次覆盖掉了。
//!
//! v21 加一张 `session_schedule_runs`：**一行一轮**。设计取舍：
//!
//! - **不建外键**（契约明确要求）。任务被删掉之后，历史行多留一会儿对排障更有用：
//!   「昨天那个每小时的活到底跑没跑成」这类问题往往在删除之后才被问起。清理交给
//!   `delete_session_schedule` 顺手做——它本来就是唯一会删任务的地方，把「连带清历史」
//!   写在同一处，比让数据库在后台悄悄 CASCADE 更可解释。
//! - **`outcome` 用 CHECK 约束**而不是自由文本：`ok` / `empty` / `failed` 三个值就是
//!   调度器能产出的全部结论，写死在这里，写错一个字母在插入那一刻就炸，而不是等到
//!   前端按 `=== 'ok'` 过滤时静默筛掉一半。
//! - **保留 50 条**（`SCHEDULE_RUNS_PER_TASK`）。50 是「够排障、又不至于让库随任务数
//!   线性膨胀」的折中：一天一轮的任务能回看一个多月，每分钟一轮的任务能回看最近一小时
//!   ——后者恰恰是最需要看「刚才连续失败了几次」的场景。剪枝在写入的同一个事务里做
//!   （一条 `DELETE ... NOT IN (SELECT ... LIMIT 50)`），不写定时清理任务：多一个后台
//!   循环就多一处「它没跑」的可能，而这条语句的代价只跟单个任务的行数有关。
//! - **索引 `(schedule_id, ran_at DESC)`** 同时服务两个查询：读最近 N 轮（`WHERE
//!   schedule_id = ? ORDER BY ran_at DESC`）与剪枝时取最新 50 个 id。`id` 作二级
//!   排序键是为了同一毫秒内的多轮也有稳定顺序（`ran_at` 是定长毫秒串，撞车不稀奇）。
//!
//! `message_id` 与 `error` 都可空，而且**不是二选一**：`empty` 那一轮既没有消息也没有
//! 错误（模型正常返回但没产出可展示的东西），这正是「光看 `last_error` 看不出问题」的
//! 那种情况。`failed` 那一轮通常有 `error` 没 `message_id`，但也不强制——调度器只保证
//! 「能给就给」，不替它编值。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS session_schedule_runs (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  ran_at TEXT NOT NULL,
  outcome TEXT NOT NULL CHECK (outcome IN ('ok','empty','failed')),
  message_id TEXT,
  error TEXT
);
CREATE INDEX IF NOT EXISTS idx_session_schedule_runs_by_schedule
  ON session_schedule_runs (schedule_id, ran_at DESC);
"#;
