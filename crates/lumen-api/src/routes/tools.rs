//! 工具：列出全部工具、直接调用某个工具（调试/自动化用）。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_core::models::ToolSpec;
use lumen_tools::ToolContext;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tools", get(list_tools))
        .route("/tools/{name}/call", post(call_tool))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallBody {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub arguments: Option<Value>,
}

async fn list_tools(State(state): State<Arc<AppState>>) -> Json<Vec<ToolSpec>> {
    Json(state.agent.registry.specs())
}

async fn call_tool(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<ToolCallBody>,
) -> ApiResult<Json<Value>> {
    if !state.agent.registry.has(&name) {
        return Err(ApiError::not_found(format!("工具 {name}")));
    }
    // sessionId 可省略：省略时按“临时调用”处理，工作区用全局根目录。
    // 需要会话上下文的工具（记忆/待办/上下文折叠）会自己报错，其余工具照常可用。
    let session_id = body.session_id.unwrap_or_default();
    let mut context = ToolContext::new(
        state.store.clone(),
        state.config.clone(),
        session_id.clone(),
    );
    if !session_id.is_empty() {
        let session = state.store.get_session(&session_id).await.api()?;
        context.workspace = util::session_workspace(&state.config, &session);
    }
    let arguments = body.arguments.unwrap_or_else(|| json!({}));

    let output = state
        .agent
        .registry
        .call(&context, &name, arguments)
        .await
        .api()?;

    Ok(Json(json!({
        "content": output.content,
        "isError": output.is_error,
        "display": output.display
    })))
}
