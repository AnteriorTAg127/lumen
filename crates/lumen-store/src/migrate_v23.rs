//! 迁移 v23：定时任务记住「为什么被自动暂停」。
//!
//! v22 的 `session_schedules` 只有 `enabled` 一个开关。连续几轮没有产出时，调度器
//! 会把它关掉（`enabled = 0`），但库里分不清这是「用户自己不想跑了」还是「系统替
//! 他停了」——两种状态在 UI 上是完全不同的两件事：前者只需要一个「启用」按钮，
//! 后者还得告诉用户**为什么**，否则用户只会看到任务莫名其妙地不跑了。
//!
//! 加一列：
//!
//! - `paused_reason TEXT`（可空）：自动暂停的原因，例如「连续 5 轮没有产出」。
//!   只用于展示，**不参与调度判定**——到期挑选仍然只看 `enabled = 1 AND
//!   next_run_at <= now`，把原因塞进 WHERE 会让「原因文案变了」悄悄改变行为。
//! - 用户手工停用（PATCH `enabled: false`）时这一列必须是 `NULL`：那是我主动关的，
//!   不是系统帮我关的。清理写在 `update_session_schedule` 里，见
//!   `session_schedules.rs` 的同名方法；恢复（`resume_session_schedule`）也会清空它。
//! - 没有默认值、没有回填：旧行读成 `NULL` == 「不是自动暂停的」，这正是事实。
//!
//! `ALTER TABLE ... ADD COLUMN` 对已有行是 O(1) 的元数据改动，不重写表。

pub const SQL: &str = r#"
ALTER TABLE session_schedules ADD COLUMN paused_reason TEXT;
"#;
