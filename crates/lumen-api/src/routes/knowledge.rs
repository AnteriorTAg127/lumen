//! 知识库与语义记忆 API（C 线实现）。设计见 `docs/features/memory-knowledge.md`。

use std::sync::Arc;

use axum::Router;

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
}
