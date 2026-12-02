//! 迁移 v13：会话预设的技能白名单。
//!
//! 预设除了「工具白名单」之外，还可以限定本会话**只允许用哪些技能**：
//! `skills` 存 JSON 文本数组（技能目录名），空数组 `[]` 表示不限制，
//! 与 `allowed_tools` 的语义完全对称。
//!
//! 老行由 `DEFAULT '[]'` 兜底，读回时统一走 `serde_json::from_str` +
//! `unwrap_or_default()`，因此不需要数据回填，也不需要版本分支。
//!
//! 技能本身仍然落在磁盘（`<data>/skills/<name>/SKILL.md`），这里只存名字；
//! 白名单里写了不存在的技能名是**允许**的——它只影响过滤，不影响预设落库。

pub const SQL: &str = r#"
ALTER TABLE agent_presets ADD COLUMN skills TEXT NOT NULL DEFAULT '[]';
"#;
