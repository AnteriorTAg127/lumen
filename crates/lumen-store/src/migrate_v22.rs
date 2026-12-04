//! 迁移 v22：运行历史补上「跑了几步」和「停在哪」。
//!
//! v21 的 `session_schedule_runs` 只回答「这一轮结局是什么」（`outcome` 三选一）。
//! 但 `empty` 是个**结局**，不是一个**原因**：模型只肯调工具、撞上步数上限、被人
//! 取消，三种情况在 v21 里全都落成 `empty`，而修法完全不同——改提示词、调大上限、
//! 或者什么都不用修。v22 加两列把成因摊开：
//!
//! - `steps INTEGER NOT NULL DEFAULT 0`：这一轮实际执行了多少步。选 `i64` 而不是
//!   `usize` 不是为了省事：SQLite 的 `INTEGER` 是有符号 64 位，落库/读回都该是同一
//!   个类型；`usize` 的宽度随平台变（32 位机器上装不下一个大数），让它出现在
//!   store 的公开结构里等于把平台差异带进数据库契约。agent 侧拿到的
//!   `TurnOutcome.steps` 是 `usize`，由**调用方**在写库前转成 `i64`——转换点只有
//!   一个，store 不猜。
//!   默认值 0 让旧行（v22 之前写的历史）自然读成「不知道/没记」，而不是 `NULL`
//!   逼每个读侧都写一遍 `unwrap_or(0)`；0 步本身也不是合法的一轮（至少跑一步），
//!   所以不会和真实值混淆。
//! - `stop_reason TEXT`（可空）：这一轮为什么停下。**故意不加 CHECK 约束**：它是
//!   诊断标签，不是状态机。写入侧（agent 的调度器）保证取值集合是
//!   `text | tools | max_steps | empty | canceled | error`，store 只负责存。
//!   在库里写死枚举有两个代价：一是将来多一个取值就要一次迁移（而它不改任何读取
//!   语义，纯粹是标签变多）；二是 CHECK 会逼着 store 认识 agent 的语义——「tools」
//!   到底算不算异常，是调度器的判断，不是数据库的判断。旧行与老调用方写 NULL，
//!   读侧按「没记录」处理即可。
//!
//! 两列都可空/有默认，`ALTER TABLE ... ADD COLUMN` 对已有行是 O(1) 的元数据改动，
//! 不重写表，也不需要回填。

pub const SQL: &str = r#"
ALTER TABLE session_schedule_runs ADD COLUMN steps INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_schedule_runs ADD COLUMN stop_reason TEXT;
"#;
