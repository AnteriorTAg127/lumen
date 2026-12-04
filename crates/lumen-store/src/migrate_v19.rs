//! 迁移 v19：会话定时任务表（`session_schedules`）。
//!
//! **表名为什么不是 `schedules`**：0.94.0 的 v2 迁移已经建了一张 `schedules`，
//! 存的是「编排计划」（`root_session_id` + `workflow_id` + `cron`，配合
//! `runs` 表跑工作流）。两者语义不同、列完全不同，`CREATE TABLE IF NOT EXISTS
//! schedules` 在已有库上是**静默 no-op**，接着的 INSERT 就会撞上缺列错误。
//! 同理 `Store` 上的 `create_schedule` / `due_schedules` 等方法名也已被编排侧
//! 占用（`due_schedules(now)` 还是单参数），所以本模块统一加 `session_schedule`
//! 前缀：`create_session_schedule` / `due_session_schedules` / …。
//!
//! 0.94.0 及以前，想要「每 N 分钟让某个会话接着干一件事」只能靠外部 crontab +
//! `lumen` CLI 自己拼：节奏、失败记录、下次时间全散在 shell 里，用户看不到
//! 「这一轮为什么没跑」。v19 把它收进库里，让调度器、HTTP、CLI 读的是同一张表。
//!
//! 三个刻意的选择：
//!
//! - **存秒数，不存 cron 表达式**。cron 能表达「每月最后一个周五 03:17」，但
//!   这类需求在会话里几乎等于零；反过来，cron 的语法错误、时区、夏令时会让
//!   「我明明设了每分钟，怎么没跑」变成没法排查的问题。秒数只有一个解释，
//!   `next_run_at` 直接由它算出来，调度器不需要 cron 解析器。
//! - **`next_run_at` 是列，不是现算的派生值**。派生值要么在查询里做时间加法
//!   （拿不到索引，「谁到期了」就退化成全表扫描），要么每一轮都重算一遍、
//!   把「上次真正跑的时刻」抹掉。存成一列后，`(enabled, next_run_at)` 一个索引
//!   就能回答 tick 的唯一问题：**现在该跑谁**。
//! - **`runs` 与 `last_error` 同表**。失败不单独建表：一个任务的历史失败序列
//!   在「看清它是不是一直坏着」这件事上并不比「最近一次错 + 跑过几次」更有用，
//!   而单独一张表要连带清理策略。`runs` 只增不减，是给「每 60 秒的任务跑了
//!   三年」这类问题留一个粗粒度计数器，不做审计。
//!
//! `enabled` / `runs` 用 `INTEGER` 是 SQLite 没有布尔类型的老规矩，读侧统一走
//! `bool_to_i64` / `i64_to_bool`，别在别处自己写 `!= 0`。
//!
//! 索引两个：`(enabled, next_run_at)` 服务 tick 的到期查询；`session_id` 服务
//! 「这个会话挂了哪些定时任务」的列表查询——两者顺序不同，一个复合索引顶不了
//! 另一个的活。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS session_schedules (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL, name TEXT NOT NULL, prompt TEXT NOT NULL,
  every_secs INTEGER NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
  last_run_at TEXT, next_run_at TEXT NOT NULL, last_error TEXT, runs INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_schedules_due ON session_schedules(enabled, next_run_at);
CREATE INDEX IF NOT EXISTS idx_session_schedules_session ON session_schedules(session_id);
"#;
