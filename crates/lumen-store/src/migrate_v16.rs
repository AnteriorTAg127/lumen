//! 迁移 v16：技能使用台账（`skill_usage_daily`）。
//!
//! 技能是磁盘上的 Markdown，从文件系统看不出「它到底有没有被用上」：技能清单每轮都
//! 注入 `<runtime_state>`，但注入不等于被读；`skill_search` 返回了它也不等于模型采纳。
//! 这里把三种信号按 (UTC 天, 技能) 累加，回答的是「过去 N 天这个技能被挑中/搜到/读过
//! 多少次」，而不是「现在它在不在库里」（后者问文件系统就够了）。
//!
//! 列的含义：
//!
//! - `day`：UTC 日期 `YYYY-MM-DD`，与 `plugin_stats_daily` 同一口径。**不按本地时区
//!   分天**：跨时区、夏令时、闰秒都不该改变「一行属于哪一天」，读窗口也按 UTC 算。
//! - `skill`：技能名，规则与 `SkillStore::is_valid_name` 一致
//!   （`^[a-z0-9][a-z0-9_-]{0,63}$`）；写入口先校验，非法条目直接跳过。
//! - `picked`：被提示词挑中（这一轮进了 `<runtime_state>` 的候选）；
//! - `searched`：出现在 `skill_search` 的检索结果里；
//! - `read`：`skill_read` 真正成功读了正文。
//!
//! 三列都是**累加**计数，不是布尔：同一天同一技能可以既被挑中又被读。写入一律
//! `ON CONFLICT DO UPDATE ... + excluded`，**不用 `REPLACE INTO`**——后者会先删
//! 后插，把同一天已有的计数清零。
//!
//! `last_at` 是这一行最后一次被更新的 UTC RFC3339 毫秒时间戳
//! （[`lumen_core::time::now_iso`] 的格式），三种 kind 共用一个：读接口要的是
//! 「最近一次被用上」，不是「每种 kind 各自一次」。老行不删：窗口读法按 `day`
//! 过滤，保留期交给上层决定（真嫌大再按 `day` 修剪，索引已经建好）。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS skill_usage_daily (
    day TEXT NOT NULL,
    skill TEXT NOT NULL,
    picked INTEGER NOT NULL DEFAULT 0,
    searched INTEGER NOT NULL DEFAULT 0,
    read INTEGER NOT NULL DEFAULT 0,
    last_at TEXT NOT NULL,
    PRIMARY KEY (day, skill)
);
CREATE INDEX IF NOT EXISTS idx_skill_usage_day ON skill_usage_daily(day);
"#;
