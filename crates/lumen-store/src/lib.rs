//! Lumen 存储层。
//!
//! 设计取舍：
//! - 本地单文件 SQLite（WAL），跨平台零外部依赖；
//! - 所有查询在线程池中执行，避免阻塞 tokio 运行时；
//! - 搜索用 LIKE 而非 FTS5：中文分词在 FTS5 默认 tokenizer 下不可用，本地数据量
//!   也不需要倒排索引，直接子串匹配更可靠。

pub mod db;
mod migrate_v2;
mod migrate_v3;
pub mod schema;

mod context;
pub mod embeddings;
pub mod knowledge;
mod memory;
mod messages;
pub mod orchestration;
mod personas;
mod plugins;
mod providers;
mod sessions;
mod settings;
pub mod teams;
mod todos;
mod usage;

pub use db::Store;
pub use memory::MemoryFilter;
pub use sessions::{auto_title, SessionFilter};
