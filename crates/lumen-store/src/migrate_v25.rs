//! 迁移 v25：每次改写提示词，都把上一版留下来。
//!
//! 到 v24 为止，定时任务能回答「改完之后到底有没有变好」，却回答不了它前面的那句
//! 追问：
//!
//! > 那我改之前写的是什么呢？
//!
//! `session_schedules.prompt` 只有一个格子：`PATCH` 一落地，上一版就永久消失了。
//! 用户被建议「先回退上一版提示词再试」（[`crate::session_schedules::ADVICE_REGRESSING`]）
//! 的时候，库里已经没有任何东西能告诉他上一版长什么样——这条建议于是变成了一句
//! 空话。v25 加一张表补上它：
//!
//! - `session_schedule_prompts`：**被替换掉的**文案，一行一个版本。
//!   `prompt` 原样保存（不 trim、不重排），否则「回退」会变成「回退到差不多的东西」。
//!   `replaced_at` 是它**不再是当前提示词**的时刻，定长 UTC RFC3339，字典序即时间序。
//!
//! 为什么是独立表而不是给 `session_schedules` 再加几列（`prev_prompt`、
//! `prev_prompt_2`……）：回退要看的是「一叠版本」，不是固定深度的几格；列数一旦写死，
//! 想多留一版就得再来一次迁移。表天然是「有多少留多少」，上限交给写侧的剪枝
//! （每任务 20 条）——**上限是策略，不是结构**。
//!
//! 为什么没写外键：和 `session_schedule_runs`（v21）同一个理由。任务被删时历史也
//! 没有意义，清理放在 `delete_session_schedule` 的同一个事务里，比依赖
//! `PRAGMA foreign_keys` 的运行时开关更可靠——那个开关默认是关的，忘了打开就等于
//! 没有约束，却还让人以为有。
//!
//! 为什么索引带 `DESC`：读法永远是「这个任务最新的 N 条」（`ORDER BY replaced_at
//! DESC, id DESC LIMIT ?`），索引顺序与查询顺序一致才能直接走索引、不必临时排序。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS session_schedule_prompts (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  prompt TEXT NOT NULL,
  replaced_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_schedule_prompts_by_schedule
  ON session_schedule_prompts (schedule_id, replaced_at DESC);
"#;
