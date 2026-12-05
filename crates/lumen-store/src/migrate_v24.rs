//! 迁移 v24：定时任务要能回答「改完提示词恢复之后，到底有没有变好」。
//!
//! 到 v23 为止，`session_schedules` 知道「下一跳什么时候」「上次为什么停」，运行历史
//! 知道「每一轮的结局」。但这些信息拼不出那句最常被问的话：
//!
//! > 我改了提示词、点了恢复，它是不是真的变好了？
//!
//! 缺的是「恢复」这个**时刻**：没有它，历史里分不清哪一轮是改动之前的、哪一轮是改动
//! 之后的，所有轮次混成一条曲线，用户只能凭感觉。v24 加四列：
//!
//! - `session_schedules.recovered_at TEXT`（可空）：**恢复的时刻**。
//!   `resume_session_schedule` 写 `now`；「恢复后第一轮」被记下来之后清回 `NULL`。
//!   它是「下一次运行该不该做对比」的开关，不是审计字段——所以它只被恢复和运行两个
//!   动作碰，`next_run_at` 依旧不受影响（恢复不重置周期）。
//! - `session_schedule_runs.verdict TEXT`（可空）：`better` / `same` / `worse`，只写在
//!   「有 `recovered_at` 的那一轮」。之后的轮次一律 `NULL`：**不做长期对比**。长期
//!   对比需要在某处记住基线，那是另一件事（也会让「值不值得跑」随历史漂移）；
//!   这里只回答一次「改动生效后的第一轮，比改动之前好还是差」。
//! - `session_schedule_runs.baseline_runs INTEGER` / `baseline_ok INTEGER`（可空）：
//!   那一轮拿来对比的基线——恢复之前它跑过多少轮、其中多少轮 `ok`。存下来是因为
//!   「better」单独出现没法复核：三轮回两轮 ok 与三轮回零轮，同一个 `better` 的
//!   分量完全不同。
//!
//! 为什么 `verdict` 不加 `CHECK`：和 v22 的 `stop_reason` 同一个理由——写入侧
//! （store 的 `RunVerdict::as_str`）只有三个取值，但这一列在语义上是**结论标签**，
//! 不是状态机。旧行（`NULL`）表示「这一轮不在对比的范围内」，和「比了个平手」
//! （`same`）是两件事，靠 `NULL` 与 `'same'` 区分。
//!
//! 为什么 `baseline_*` 可空而不是 `NOT NULL DEFAULT 0`：0 是一个合法的基线（恢复前
//! 一轮都没跑过），用 0 表示「没有基线」会把「新任务第一次跑就 ok」记成「比 0 好」，
//! 读的人无法分辨。旧行没有基线就是 `NULL`。
//!
//! `ALTER TABLE ... ADD COLUMN` 对已有行是 O(1) 的元数据改动，不重写表，也不需要回填。

pub const SQL: &str = r#"
ALTER TABLE session_schedules ADD COLUMN recovered_at TEXT;
ALTER TABLE session_schedule_runs ADD COLUMN verdict TEXT;
ALTER TABLE session_schedule_runs ADD COLUMN baseline_runs INTEGER;
ALTER TABLE session_schedule_runs ADD COLUMN baseline_ok INTEGER;
"#;
