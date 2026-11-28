//! 迁移 v6：为记忆去重准备归一化键。
//!
//! `content_key` 是内容归一化（小写、去空白与标点）后的精确键，写入时由
//! `memory::memory_key` 计算；`Store::open` 在迁移后会对历史行做一次幂等回填。

pub const SQL: &str = r#"
ALTER TABLE memory_entries ADD COLUMN content_key TEXT NOT NULL DEFAULT '';
CREATE INDEX IF NOT EXISTS idx_memory_content_key ON memory_entries(content_key);
"#;
