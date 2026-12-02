//! 会话（Session）：CRUD、分支、消息读取/删除、待办、工具调用日志、导出。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use lumen_core::models::{Session, SessionStatus, TodoItem, TodoStatus};
use lumen_core::time::now_iso;
use lumen_store::SessionFilter;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/sessions", get(list_sessions).post(create_session))
        .route(
            "/sessions/{id}",
            get(get_session)
                .patch(update_session)
                .delete(delete_session),
        )
        .route("/sessions/{id}/fork", post(fork_session))
        .route("/sessions/{id}/messages", get(list_messages))
        .route(
            "/sessions/{id}/messages/{message_id}",
            delete(delete_message),
        )
        .route("/sessions/{id}/todos", get(list_todos).put(replace_todos))
        .route("/sessions/{id}/tool-calls", get(list_tool_calls))
        .route("/sessions/{id}/export", get(export_session))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    include_internal: Option<bool>,
    #[serde(default)]
    pub include_archived: Option<bool>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionBody {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    /// 给了就等价于「建会话 → 立刻套用该预设」；不存在返回 404。
    #[serde(default)]
    pub preset_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionBody {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    /// 路由模式：`fixed` 或 `auto`（写入 `session.meta.routing`）。
    #[serde(default)]
    pub routing_mode: Option<String>,
    /// 技能白名单（写入 `session.meta.skills`）：非空 = 只允许这些技能，
    /// 空数组 = 不限制并**移除该键**；字段缺省则保持原值。
    #[serde(default)]
    pub skills: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkBody {
    #[serde(default)]
    pub upto_seq: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesQuery {
    /// `true` 时只返回未折叠的消息（上下文压缩后仍可见的部分）。
    #[serde(default)]
    pub visible_only: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportQuery {
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItemInput {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodosBody {
    #[serde(default)]
    pub items: Vec<TodoItemInput>,
}

// ---------------------------------------------------------------------------
// CRUD
// ---------------------------------------------------------------------------

async fn list_sessions(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<Session>>> {
    let filter = SessionFilter {
        include_archived: query.include_archived.unwrap_or(false),
        include_internal: query.include_internal.unwrap_or(false),
        query: util::non_empty(query.query),
        limit: util::clamp_limit(query.limit, 100, 500),
        offset: query.offset.unwrap_or(0).max(0),
    };
    let sessions = state.store.list_sessions(filter).await.api()?;
    Ok(Json(sessions))
}

async fn create_session(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateSessionBody>,
) -> ApiResult<Json<Session>> {
    // presetId 先查存在性：不存在就 404，不能先落一条半成品会话再报错。
    let preset = match util::non_empty(body.preset_id.clone()) {
        Some(preset_id) => Some(state.store.get_preset(&preset_id).await.api()?),
        None => None,
    };
    // 会话 body 里显式给的值优先于预设：用户刚在界面上选过，别被预设盖回去。
    let explicit_provider = util::non_empty(body.provider_id.clone());
    let explicit_model = util::non_empty(body.model_id.clone());
    let explicit_workspace = util::non_empty(body.workspace_dir.clone());

    let settings = state.store.app_settings().await.api()?;
    let mut session =
        Session::new(util::non_empty(body.title).unwrap_or_else(|| "新对话".to_string()));
    session.persona_id = util::non_empty(body.persona_id).or(settings.default_persona_id.clone());
    session.provider_id =
        util::non_empty(body.provider_id).or(settings.default_provider_id.clone());
    session.model_id = util::non_empty(body.model_id).or(settings.default_model_id.clone());
    session.system_prompt_override = util::non_empty(body.system_prompt_override);
    // 未显式指定时跟随设置里的 workspaceRoot（而不是永远用启动参数）。
    let requested = explicit_workspace
        .clone()
        .or_else(|| util::non_empty(settings.workspace_root.clone()));
    let workspace = util::resolve_workspace(&state.config, requested.as_deref())?;
    // 目录不存在就建出来，避免工具一上手就报“路径不存在”。
    if let Err(err) = std::fs::create_dir_all(&workspace) {
        return Err(ApiError::bad_request(format!(
            "工作区目录不可用：{}（{err}）",
            workspace.display()
        )));
    }
    session.workspace_dir = Some(workspace.to_string_lossy().to_string());
    // 显式工作区比较的是**解析后**的绝对路径：库里存的就是绝对路径。
    let explicit_workspace = explicit_workspace.map(|_| workspace.to_string_lossy().to_string());

    let saved = state.store.create_session(session).await.api()?;
    let Some(preset) = preset else {
        return Ok(Json(saved));
    };

    // 与 `POST /sessions/{id}/preset` 共用同一段代码：物化人格 + 写会话 + 算 notice。
    // `notice` 装不进 Session，这里丢弃（响应形状不变，详见 docs/API.md）。
    let (mut session, _persona, _notice) =
        crate::routes::presets::apply_preset_to_session(&state, saved, &preset).await?;

    // 预设会覆盖 provider/model/workspace；把 body 里显式给的值还原回来。
    let mut restored = false;
    if let Some(provider_id) = explicit_provider {
        if session.provider_id.as_deref() != Some(provider_id.as_str()) {
            session.provider_id = Some(provider_id);
            restored = true;
        }
    }
    if let Some(model_id) = explicit_model {
        if session.model_id.as_deref() != Some(model_id.as_str()) {
            session.model_id = Some(model_id);
            restored = true;
        }
    }
    if let Some(dir) = explicit_workspace {
        if session.workspace_dir.as_deref() != Some(dir.as_str()) {
            session.workspace_dir = Some(dir);
            restored = true;
        }
    }
    if restored {
        session.updated_at = now_iso();
        return Ok(Json(state.store.update_session(session).await.api()?));
    }
    Ok(Json(session))
}

async fn get_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Session>> {
    let session = state.store.get_session(&id).await.api()?;
    Ok(Json(session))
}

async fn update_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateSessionBody>,
) -> ApiResult<Json<Session>> {
    let mut session = state.store.get_session(&id).await.api()?;
    if let Some(title) = util::non_empty(body.title) {
        session.title = if title.chars().count() > 120 {
            title.chars().take(120).collect()
        } else {
            title
        };
    }
    if let Some(persona_id) = util::non_empty(body.persona_id) {
        session.persona_id = Some(persona_id);
    }
    if let Some(provider_id) = util::non_empty(body.provider_id) {
        session.provider_id = Some(provider_id);
    }
    if let Some(model_id) = util::non_empty(body.model_id) {
        session.model_id = Some(model_id);
    }
    if let Some(prompt) = body.system_prompt_override {
        let prompt = prompt.trim().to_string();
        session.system_prompt_override = if prompt.is_empty() {
            None
        } else {
            Some(prompt)
        };
    }
    if let Some(artived) = body.archived {
        session.status = if artived {
            SessionStatus::Archived
        } else {
            SessionStatus::Active
        };
    }
    if let Some(pinned) = body.pinned {
        session.pinned = pinned;
    }
    if let Some(mode) = body.routing_mode.as_deref().map(str::trim) {
        if mode.is_empty() {
            if let Some(meta) = session.meta.as_object_mut() {
                meta.remove("routing");
            }
        } else {
            let parsed = mode
                .parse::<lumen_core::models::RoutingMode>()
                .map_err(|_| {
                    ApiError::bad_request(format!("未知的路由模式：{mode}（可选 fixed / auto）"))
                })?;
            let meta = session
                .meta
                .as_object_mut()
                .ok_or_else(|| ApiError::internal("会话 meta 不是对象"))?;
            meta.insert(
                "routing".to_string(),
                serde_json::Value::String(parsed.as_str().to_string()),
            );
        }
    }
    if let Some(skills) = body.skills {
        // 预设与 PATCH 共用同一份校验（trim / 丢空 / 去重 / 名字规则 / 上限）。
        let skills = crate::routes::skills_support::validated_skills(skills)?;
        crate::routes::skills_support::write_session_skills(&mut session, &skills)?;
    }
    if let Some(dir) = body.workspace_dir {
        let workspace = util::resolve_workspace(&state.config, Some(dir.as_str()))?;
        session.workspace_dir = Some(workspace.to_string_lossy().to_string());
    }
    session.updated_at = now_iso();
    let saved = state.store.update_session(session).await.api()?;
    Ok(Json(saved))
}

async fn delete_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.delete_session(&id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

async fn fork_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<ForkBody>>,
) -> ApiResult<Json<Session>> {
    let upto_seq = body.and_then(|Json(body)| body.upto_seq);
    let forked = state.store.fork_session(&id, upto_seq).await.api()?;
    Ok(Json(forked))
}

// ---------------------------------------------------------------------------
// 消息
// ---------------------------------------------------------------------------

async fn list_messages(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> ApiResult<Json<Value>> {
    // 先确认会话存在，避免把 404 混成“空列表”。
    state.store.get_session(&id).await.api()?;
    let messages = if query.visible_only.unwrap_or(false) {
        state.store.visible_messages(&id).await
    } else {
        state.store.all_messages(&id).await
    }
    .api()?;
    Ok(Json(json!(messages)))
}

async fn delete_message(
    State(state): State<Arc<AppState>>,
    Path((id, message_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let message = state.store.get_message(&message_id).await.api()?;
    util::ensure_same_session(&id, &message)?;
    if message.role == lumen_core::models::Role::User && !message.folded_block_id.is_none() {
        // 折叠中的消息属于上下文块，直接删会让块引用悬空；先解压再删。
        return Err(ApiError::bad_request(
            "该消息已被压缩进上下文块，请先解压对应块再删除",
        ));
    }
    let deleted = state
        .store
        .delete_messages_from(&id, message.seq)
        .await
        .api()?;
    Ok(Json(
        json!({ "ok": true, "deleted": deleted, "fromSeq": message.seq }),
    ))
}

// ---------------------------------------------------------------------------
// 待办
// ---------------------------------------------------------------------------

async fn list_todos(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<TodoItem>>> {
    let todos = state.store.list_todos(&id).await.api()?;
    Ok(Json(todos))
}

async fn replace_todos(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<TodosBody>,
) -> ApiResult<Json<Vec<TodoItem>>> {
    state.store.get_session(&id).await.api()?;
    let mut items = Vec::new();
    for item in body.items {
        let content = item.content.trim().to_string();
        if content.is_empty() {
            continue;
        }
        let status = match item.status.as_deref().unwrap_or("pending") {
            "completed" | "done" => TodoStatus::Completed,
            "in_progress" | "inProgress" | "doing" | "active" => TodoStatus::InProgress,
            _ => TodoStatus::Pending,
        };
        items.push((content, status));
    }
    let todos = state.store.replace_todos(&id, &items).await.api()?;
    Ok(Json(todos))
}

// ---------------------------------------------------------------------------
// 工具调用日志
// ---------------------------------------------------------------------------

async fn list_tool_calls(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<LimitQuery>,
) -> ApiResult<Json<Value>> {
    let limit = util::clamp_limit(query.limit, 100, 200);
    let calls = state.store.list_tool_calls(&id, limit).await.api()?;
    Ok(Json(Value::Array(calls)))
}

// ---------------------------------------------------------------------------
// 导出
// ---------------------------------------------------------------------------

async fn export_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<ExportQuery>,
) -> ApiResult<Response> {
    let session = state.store.get_session(&id).await.api()?;
    let messages = state.store.all_messages(&id).await.api()?;
    let format = query.format.unwrap_or_else(|| "json".to_string());
    let filename_base = sanitize_filename(&session.title, &session.id);

    match format.as_str() {
        "json" => {
            let body = json!({
                "session": session,
                "messages": messages,
                "exportedAt": now_iso(),
            });
            let text = serde_json::to_string_pretty(&body).map_err(ApiError::from)?;
            Ok(download(
                text,
                "application/json; charset=utf-8",
                &format!("{filename_base}.json"),
            ))
        }
        "markdown" | "md" => {
            let text = render_markdown(&session, &messages);
            Ok(download(
                text,
                "text/markdown; charset=utf-8",
                &format!("{filename_base}.md"),
            ))
        }
        other => Err(ApiError::bad_request(format!(
            "不支持的导出格式：{other}（可选 json | markdown）"
        ))),
    }
}

fn sanitize_filename(title: &str, id: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\n' | '\r' | '\t' => '-',
            ch => ch,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('-').to_string();
    if cleaned.is_empty() {
        id.to_string()
    } else {
        format!("{}-{}", cleaned.chars().take(40).collect::<String>(), id)
    }
}

fn download(body: String, mime: &str, filename: &str) -> Response {
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(mime) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    let disposition = format!("attachment; filename=\"{filename}\"");
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    (headers, body).into_response()
}

fn render_markdown(session: &Session, messages: &[lumen_core::models::Message]) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "# {}", session.title);
    let _ = writeln!(
        out,
        "\n- 会话 ID：`{}`\n- 创建时间：{}\n- 消息数：{}",
        session.id,
        session.created_at,
        messages.len()
    );
    if let Some(model) = &session.model_id {
        let _ = writeln!(out, "- 模型：`{model}`");
    }
    out.push('\n');

    for message in messages {
        let (label, role) = match message.role {
            lumen_core::models::Role::User => ("你", "user"),
            lumen_core::models::Role::Assistant => ("Lumen", "assistant"),
            lumen_core::models::Role::System => ("系统", "system"),
            lumen_core::models::Role::Tool => ("工具", "tool"),
        };
        let _ = writeln!(out, "## {} · {} · m{:05}\n", label, role, message.seq);
        if let Some(folded) = &message.folded_block_id {
            let _ = writeln!(out, "> 已压缩进上下文块 `{folded}`\n");
        }
        for part in &message.parts {
            match part {
                lumen_core::models::ContentPart::Text { text } => {
                    let _ = writeln!(out, "{text}\n");
                }
                lumen_core::models::ContentPart::Reasoning { text } => {
                    let _ = writeln!(
                        out,
                        "<details><summary>思考</summary>\n\n{text}\n\n</details>\n"
                    );
                }
                lumen_core::models::ContentPart::Image { name, mime, .. } => {
                    let _ = writeln!(
                        out,
                        "_[图片 {} · {}]_\n",
                        name.clone().unwrap_or_else(|| "image".into()),
                        mime
                    );
                }
                lumen_core::models::ContentPart::File { name, mime, .. } => {
                    let _ = writeln!(out, "_[文件 {name} · {mime}]_\n");
                }
            }
        }
        for call in &message.tool_calls {
            let _ = writeln!(
                out,
                "**调用工具** `{}`：\n\n```json\n{}\n```\n",
                call.name, call.arguments
            );
        }
        if let Some(error) = &message.error {
            let _ = writeln!(out, "**错误**：{error}\n");
        }
    }
    out
}
