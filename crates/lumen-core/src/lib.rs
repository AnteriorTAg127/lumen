//! Lumen 核心：领域模型、错误、配置、时间感知、token 估算。
//!
//! 这一层不依赖数据库、HTTP 或具体模型供应商，保证被所有 crate 安全复用。

pub mod config;
pub mod error;
pub mod events;
pub mod ids;
pub mod models;
pub mod time;
pub mod tokens;

pub use error::{Error, Result};
pub use ids::new_id;
