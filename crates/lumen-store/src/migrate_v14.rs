//! 迁移 v14：会话预设的使用计数与最近使用时间。
//!
//! 预设列表原本按名字排，用久了看不出「哪些是常用方案」。这里记两个
//! **服务端维护**的字段：
//!
//! - `use_count`：被**真正套用**（落库到会话）过多少次；
//! - `last_used_at`：最近一次真正套用的时刻（[`lumen_core::time::now_iso`] 的
//!   RFC3339 毫秒时间戳），从没套用过就是 `NULL`。
//!
//! 计数是「历史事实」，不是会话状态：预览不增、撤销也**不回退**，具体规则见
//! `docs/features/agent-presets.md` 的「使用计数」小节。
//!
//! 老行由 `DEFAULT 0` 与可空列兜底——语义就是「还没被套用过」，不做任何回填，
//! 也不需要版本分支。`last_used_at` 故意不加 `NOT NULL`：`NULL` 表示「从未」，
//! 和「1970 年」能区分开，排序时用 `(last_used_at IS NULL)` 把它压到最后。

pub const SQL: &str = r#"
ALTER TABLE agent_presets ADD COLUMN use_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE agent_presets ADD COLUMN last_used_at TEXT;
"#;
