//! 迁移 v2：多智能体编排（团队 / 队友 / 任务板）。
//!
//! 由 `lumen-store::schema::migrate` 按顺序执行；SQL 必须幂等（全部 `IF NOT EXISTS`），
//! 因为早前版本升级时可能一次性跳过多级。设计见 `docs/features/agent-teams.md`。

/// v2 迁移 SQL（B 线实现：团队、队友、任务、事件等表）。
pub const SQL: &str = "";
