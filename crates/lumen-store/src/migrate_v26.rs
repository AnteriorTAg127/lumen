//! 迁移 v26：把「改了容量」这件事记下来。
//!
//! v24 的恢复对比能回答「改完之后有没有变好」，v25 能回答「上一版是什么」。到
//! 0.109.0 为止还差最后一句追问，而且是每次建议「提高一档」之后必然被问起的那句：
//!
//! > 我把上限从 12 调到 20 了，到底有没有用？
//!
//! 这个问题在 `AppSettings` 里问不出来。`settings` 表存的是**现在是什么**
//! （`maxTurnSteps = 20`），一次覆盖写就把「原来 12」抹掉了；而判断「有没有用」需
//! 要的恰恰是**两个时刻**：改动发生的时刻（分界线）和改动前的值（改的是什么）。
//! 更关键的是它还会被改第二次——把历史塞进 settings，第二次修改就会覆盖第一次的
//! 证据，用户永远只能看到「最近一次」，看不到「上一次调高有没有白调」。所以：
//!
//! - `capacity_changes`：一行一次改动。`from_value` 可空（首次显式设置时没有旧值），
//!   `to_value` 必填。`at` 是定长 UTC RFC3339 毫秒串，字典序即时间序——「这条轮次
//!   发生在改动之后吗」全靠它做字符串比较，和 `ran_at`、`next_run_at` 同一条前提。
//! - 只记 `field = 'maxTurnSteps'`（`field` 列留着是因为下一个可调的容量迟早会有，
//!   加列只需要写侧多一个字符串，加表却要再来一次迁移）。
//!
//! 为什么不是一张通用的 `settings_history(key, old, new, at)`：那样每条设置改动都会
//! 落一行，噪声大到没人看，而真正被当成「改动」来追问的只有容量这一个；宽表还会
//! 迫使读数的一方自己判断「哪些行算数」。窄表 + 明确的列名，让 `last_capacity_change`
//! 只有一种读法。
//!
//! 索引带 `(field, at DESC)`：读法永远是「这个字段最近一次改动」
//! （`WHERE field = ? ORDER BY at DESC, id DESC LIMIT 1`），顺序一致才能直接走索引。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS capacity_changes (
  id TEXT PRIMARY KEY,
  field TEXT NOT NULL,
  from_value INTEGER,
  to_value INTEGER NOT NULL,
  at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_capacity_changes_by_field
  ON capacity_changes (field, at DESC);
"#;
