//! 迁移 v17：技能首见登记表（`skill_registry`）。
//!
//! v16 的 `skill_usage_daily` 只回答「过去 N 天被用了几次」，回答不了另一个更要紧的
//! 问题：**这个技能是这一窗里新冒出来的，还是一直在那儿、只是一直没轮到？**
//!
//! 两种情况的「挑中 3 次、读 0 次」在台账上是同一行数字，但处置完全不同：
//!
//! - 新来的：库刚加进来，12 个槽位还没轮到它，再等几轮；
//! - 一直被跳过的：它在候选清单里已经出现很多次，模型每次都绕开它——说明说明写得
//!   不对，或者它根本不该在前 12 个里。
//!
//! 所以这里只存一件事：**每个技能第一次被提示词装配看见的时刻**。
//!
//! 列的含义：
//!
//! - `skill`：技能名，规则与 `SkillStore::is_valid_name` 一致
//!   （`^[a-z0-9][a-z0-9_-]{0,63}$`），写入口先校验，非法条目跳过。
//! - `first_seen_at`：首见时刻（UTC RFC3339 毫秒，[`lumen_core::time::now_iso`] 的格式）。
//!   **写入只增不改**：`ON CONFLICT DO UPDATE` 只刷新 `last_seen_at`，`first_seen_at`
//!   永远保留第一次的值。它一旦被覆盖，「老技能」就会在每次被挑中时重新变成「新来的」，
//!   这张表也就没有意义了。
//! - `last_seen_at`：最近一次被提示词装配看见的时刻。只用来回答「它还活着吗」，
//!   不参与新旧判定。
//!
//! 写入点只有一个：`crates/lumen-agent/src/prompt.rs` 的 `render_skills`（与
//! `bump_skill_usage(Picked)` 同一批名字）。**不写在 `skill_search` 上**：搜索是
//! 高频动作，写在那边会把「首见」提前到「第一次被搜到」，而搜到不等于进过候选清单。
//!
//! 索引建在 `first_seen_at` 上：读窗口要按 `first_seen_at >= since` 判断新旧，
//! 虽然现在的读法是先取出窗口内的技能名再回查（`WHERE skill IN (...)`，走主键），
//! 保留这个索引是为了将来「直接按首见时间查新技能」的查询不必再迁移一次。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS skill_registry (
    skill TEXT PRIMARY KEY,
    first_seen_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_skill_registry_first ON skill_registry(first_seen_at);
"#;
