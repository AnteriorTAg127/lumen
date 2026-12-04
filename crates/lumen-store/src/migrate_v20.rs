//! 迁移 v20：给 `session_schedules` 记住「最近一次跑出什么」。
//!
//! v19 只记了「跑过没有」：`last_run_at` / `runs` / `last_error`。用户点开一条任务，
//! 想知道的是**上一次到底产出了什么**——哪条消息、一句摘要；在此之前只能顺着会话
//! 往回翻，翻到哪条算哪条。v20 把这两件事落成两列：`last_message_id`（产出消息的 id，
//! 前端可以直链过去）与 `last_summary`（一句话摘要，列表里不必再拉整条消息）。
//!
//! 两列都**可空**，而且刻意没有 `DEFAULT`：
//!
//! - 可空是语义上的「还没有」。新建任务是 NULL（从没跑过），不在建表时编一个空串冒充
//!   「跑过了但没内容」——两者在 UI 上是不同的两句话。
//! - 无默认值让 `ALTER TABLE ADD COLUMN` 保持 O(1)：SQLite 只改 schema 头，历史行读出来
//!   就是 NULL，不需要回填、不会在升级时重写整张表。带 `DEFAULT ''` 反而会让「还没跑过」
//!   与「跑过但产出为空」混成同一个值。
//!
//! **写入侧必须用 `COALESCE(?6, last_message_id)` 而不是直接赋值**（见
//! `session_schedules.rs::record_session_schedule_result`）：失败的那一轮没有产出，
//! 传进来的是 `NULL`；直接赋值会把上一次成功的结果擦掉，用户就只剩下一句报错。
//! 「上次跑出来什么 + 这次为什么失败」比「只有错误」有用得多，所以缺值一律保留旧值。
//!
//! 这两列不参与任何 WHERE / ORDER BY，因此不建索引：它们只跟着主键读出来展示。
//! tick 的到期查询仍然走 v19 的 `(enabled, next_run_at)`。

pub const SQL: &str = r#"
ALTER TABLE session_schedules ADD COLUMN last_message_id TEXT;
ALTER TABLE session_schedules ADD COLUMN last_summary TEXT;
"#;
