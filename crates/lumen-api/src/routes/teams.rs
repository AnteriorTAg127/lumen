//! 多智能体编排 API（B 线实现）。设计见 `docs/features/agent-teams.md`。

use std::sync::Arc;

use axum::Router;

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
}
