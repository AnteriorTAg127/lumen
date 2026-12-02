//! 会话预设（Agent Preset）：可复用的「会话起点」。
//!
//! 一条预设 = 人格文本 + 采样参数 + 模型 + 工具白名单 + 提示词模板名 + 工作区。
//! 它本身不参与回合组装（agent crate 不认识它），套用时由这里把它**物化**成一条
//! 普通人格（`id = "preset:<preset_id>"`），会话只改 `persona_id` 指向那条人格。
//! 这样一次套用对下游是「换了个普通人物」，不需要给 agent 加任何分支，
//! 而预设的编辑（改温度、改白名单）可以重复套用来刷新同一条人格。
//!
//! 两条硬规则：
//! - 预设里为空的可选字段（provider/model/workspace）**不清空**会话已有值——
//!   套预设是叠加意图，不是重置；
//! - 提示词模板名可能是别的机器上的灰度实验，找不到就只在 notice 里提示，不报错。

use std::collections::HashSet;
use std::path::Path as FsPath;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_core::models::{AgentPreset, ApprovalMode, MemoryScope, Persona, Session};
use lumen_core::time::now_iso;
use lumen_store::{PresetPatch, PRESET_ALLOWED_TOOLS_MAX, PRESET_NAME_MAX_CHARS};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/presets", get(list_presets).post(create_preset))
        .route(
            "/presets/{id}",
            get(get_preset).patch(update_preset).delete(delete_preset),
        )
        .route("/sessions/{id}/preset", post(apply_preset))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub approval: Option<String>,
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default)]
    pub memory_scope: Option<String>,
    #[serde(default)]
    pub time_awareness: Option<bool>,
    #[serde(default)]
    pub auto_compact: Option<bool>,
    #[serde(default)]
    pub prompt_template: Option<String>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyPresetBody {
    #[serde(default)]
    pub preset_id: Option<String>,
}

fn optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// 名称：trim 后按**字符**计 1..=40。
fn validated_name(raw: &str) -> ApiResult<String> {
    let name = raw.trim();
    let chars = name.chars().count();
    if chars == 0 {
        return Err(ApiError::bad_request("预设名不能为空"));
    }
    if chars > PRESET_NAME_MAX_CHARS {
        return Err(ApiError::bad_request(format!(
            "预设名最多 {PRESET_NAME_MAX_CHARS} 个字符（当前 {chars} 个）"
        )));
    }
    Ok(name.to_string())
}

/// 工具白名单：逐项 trim、丢空、去重（保序），最多 64 项。
fn validated_tools(tools: Vec<String>) -> ApiResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tool in tools {
        let tool = tool.trim().to_string();
        if tool.is_empty() || !seen.insert(tool.clone()) {
            continue;
        }
        out.push(tool);
    }
    if out.len() > PRESET_ALLOWED_TOOLS_MAX {
        return Err(ApiError::bad_request(format!(
            "allowedTools 最多 {PRESET_ALLOWED_TOOLS_MAX} 项（当前 {} 项）",
            out.len()
        )));
    }
    Ok(out)
}

fn validated_temperature(value: f64) -> ApiResult<f64> {
    if !(0.0..=2.0).contains(&value) || value.is_nan() {
        return Err(ApiError::bad_request(format!(
            "temperature 需在 0..=2 之间（当前 {value}）"
        )));
    }
    Ok(value)
}

fn validated_top_p(value: f64) -> ApiResult<f64> {
    if !(0.0..=1.0).contains(&value) || value.is_nan() {
        return Err(ApiError::bad_request(format!(
            "topP 需在 0..=1 之间（当前 {value}）"
        )));
    }
    Ok(value)
}

fn validated_max_tokens(value: u32) -> ApiResult<u32> {
    if !(1..=200_000).contains(&value) {
        return Err(ApiError::bad_request(format!(
            "maxTokens 需在 1..=200000 之间（当前 {value}）"
        )));
    }
    Ok(value)
}

fn validated_approval(raw: &str) -> ApiResult<ApprovalMode> {
    ApprovalMode::parse_checked(raw).ok_or_else(|| {
        ApiError::bad_request(format!(
            "未知的审批模式：{raw}（可选 auto / ask / read_only）"
        ))
    })
}

fn validated_memory_scope(raw: &str) -> ApiResult<MemoryScope> {
    match raw {
        "off" | "session" | "global" => Ok(MemoryScope::parse(raw)),
        other => Err(ApiError::bad_request(format!(
            "未知的记忆范围：{other}（可选 off / session / global）"
        ))),
    }
}

fn validated_workspace(raw: &str) -> ApiResult<String> {
    let dir = raw.trim();
    if !FsPath::new(dir).is_absolute() {
        return Err(ApiError::bad_request(format!(
            "workspaceDir 必须是绝对路径：{dir}"
        )));
    }
    Ok(dir.to_string())
}

/// 把输入就地应用到预设上（create 与 patch 共用同一套校验）。
fn apply_input(preset: &mut AgentPreset, input: PresetInput) -> ApiResult<()> {
    if let Some(name) = input.name.as_deref() {
        preset.name = validated_name(name)?;
    }
    if let Some(description) = input.description {
        preset.description = optional_text(Some(description));
    }
    if let Some(system_prompt) = input.system_prompt {
        // 系统提示词允许显式置空（只 trim 尾部空白，保留行首缩进）。
        preset.system_prompt = system_prompt.trim_end().to_string();
    }
    if let Some(provider_id) = input.provider_id {
        preset.provider_id = optional_text(Some(provider_id));
    }
    if let Some(model_id) = input.model_id {
        preset.model_id = optional_text(Some(model_id));
    }
    if let Some(temperature) = input.temperature {
        preset.temperature = validated_temperature(temperature)?;
    }
    if let Some(top_p) = input.top_p {
        preset.top_p = validated_top_p(top_p)?;
    }
    if let Some(max_tokens) = input.max_tokens {
        preset.max_tokens = validated_max_tokens(max_tokens)?;
    }
    if let Some(approval) = optional_text(input.approval) {
        preset.approval = validated_approval(&approval)?;
    }
    if let Some(tools) = input.allowed_tools {
        preset.allowed_tools = validated_tools(tools)?;
    }
    if let Some(scope) = optional_text(input.memory_scope) {
        preset.memory_scope = validated_memory_scope(&scope)?;
    }
    if let Some(time_awareness) = input.time_awareness {
        preset.time_awareness = time_awareness;
    }
    if let Some(auto_compact) = input.auto_compact {
        preset.auto_compact = auto_compact;
    }
    if let Some(template) = input.prompt_template {
        preset.prompt_template = optional_text(Some(template));
    }
    if let Some(dir) = input.workspace_dir {
        preset.workspace_dir = optional_text(Some(dir))
            .map(|dir| validated_workspace(&dir))
            .transpose()?;
    }
    Ok(())
}

/// 模板名来自灰度实验，可能是别的机器上的名字：不认识也不报错，只在 notice 里提示。
async fn template_warning(state: &Arc<AppState>, preset: &AgentPreset) -> Option<String> {
    let name = preset.prompt_template.as_deref()?;
    let templates = state.store.list_templates(None).await.ok()?;
    if templates.iter().any(|template| template.name == name) {
        return None;
    }
    Some(format!("提示词模板「{name}」在本机未知，已按原名保存"))
}

fn patch_from_input(input: PresetInput) -> ApiResult<PresetPatch> {
    let mut patch = PresetPatch::default();
    // 只有真正出现的字段才算“要改”，因此这里用 Option 包 Option：
    // 显式传空串 = 清空该可选字段，不带这个键 = 保持原值。
    if let Some(name) = input.name.as_deref() {
        patch.name = Some(validated_name(name)?);
    }
    if let Some(description) = input.description {
        patch.description = Some(optional_text(Some(description)));
    }
    if let Some(system_prompt) = input.system_prompt {
        patch.system_prompt = Some(system_prompt.trim_end().to_string());
    }
    if let Some(provider_id) = input.provider_id {
        patch.provider_id = Some(optional_text(Some(provider_id)));
    }
    if let Some(model_id) = input.model_id {
        patch.model_id = Some(optional_text(Some(model_id)));
    }
    if let Some(temperature) = input.temperature {
        patch.temperature = Some(validated_temperature(temperature)?);
    }
    if let Some(top_p) = input.top_p {
        patch.top_p = Some(validated_top_p(top_p)?);
    }
    if let Some(max_tokens) = input.max_tokens {
        patch.max_tokens = Some(validated_max_tokens(max_tokens)?);
    }
    if let Some(approval) = optional_text(input.approval) {
        patch.approval = Some(validated_approval(&approval)?);
    }
    if let Some(tools) = input.allowed_tools {
        patch.allowed_tools = Some(validated_tools(tools)?);
    }
    if let Some(scope) = optional_text(input.memory_scope) {
        patch.memory_scope = Some(validated_memory_scope(&scope)?);
    }
    if let Some(time_awareness) = input.time_awareness {
        patch.time_awareness = Some(time_awareness);
    }
    if let Some(auto_compact) = input.auto_compact {
        patch.auto_compact = Some(auto_compact);
    }
    if let Some(template) = input.prompt_template {
        patch.prompt_template = Some(optional_text(Some(template)));
    }
    if let Some(dir) = input.workspace_dir {
        patch.workspace_dir = match optional_text(Some(dir)) {
            Some(dir) => Some(Some(validated_workspace(&dir)?)),
            None => Some(None),
        };
    }
    Ok(patch)
}

// ---------------------------------------------------------------------------
// 预设 CRUD
// ---------------------------------------------------------------------------

async fn list_presets(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let items = state.store.list_presets().await.api()?;
    let count = items.len();
    Ok(Json(json!({ "items": items, "count": count })))
}

async fn get_preset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<AgentPreset>> {
    let preset = state.store.get_preset(&id).await.api()?;
    Ok(Json(preset))
}

async fn create_preset(
    State(state): State<Arc<AppState>>,
    Json(input): Json<PresetInput>,
) -> ApiResult<Json<Value>> {
    let Some(raw_name) = input.name.as_deref() else {
        return Err(ApiError::bad_request("name 不能为空"));
    };
    let name = validated_name(raw_name)?;
    let mut preset = AgentPreset::new(name.clone());
    apply_input(&mut preset, input)?;
    // 先查重再写：撞名走 409，而不是把 SQLite 的唯一键错误暴露出去。
    if state
        .store
        .preset_name_taken(&preset.name, None)
        .await
        .api()?
    {
        return Err(ApiError::conflict(format!(
            "预设名「{}」已存在",
            preset.name
        )));
    }
    let saved = state.store.create_preset(preset).await.api()?;
    let mut notice = format!("已保存「{}」", saved.name);
    if let Some(warning) = template_warning(&state, &saved).await {
        notice = format!("{notice}；{warning}");
    }
    Ok(Json(json!({ "preset": saved, "notice": notice })))
}

async fn update_preset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<PresetInput>,
) -> ApiResult<Json<Value>> {
    let patch = patch_from_input(input)?;
    // 改名撞已有名：先给 409，避免把“改了个别人已经占用的名字”说成 404。
    if let Some(name) = patch.name.as_deref() {
        if state.store.preset_name_taken(name, Some(&id)).await.api()? {
            return Err(ApiError::conflict(format!("预设名「{name}」已存在")));
        }
    }
    let saved = state.store.update_preset(&id, patch).await.api()?;
    let mut notice = format!("已更新「{}」", saved.name);
    if let Some(warning) = template_warning(&state, &saved).await {
        notice = format!("{notice}；{warning}");
    }
    Ok(Json(json!({ "preset": saved, "notice": notice })))
}

async fn delete_preset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.delete_preset(&id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

// ---------------------------------------------------------------------------
// 套用到会话：预设 → 物化人格 → 会话指针
// ---------------------------------------------------------------------------

/// 人设里由预设决定的字段（用于判断“套上去到底改变了吗”）。
fn persona_from_preset(preset: &AgentPreset, base: Option<&Persona>) -> Persona {
    let now = now_iso();
    Persona {
        // 一条预设恒定对应一条人格：重复套用就是原地刷新，不会堆垃圾人格。
        id: preset.persona_id(),
        name: preset.persona_name(),
        description: preset.description.clone(),
        system_prompt: preset.system_prompt.clone(),
        avatar: base.and_then(|p| p.avatar.clone()),
        color: base.and_then(|p| p.color.clone()),
        provider_id: preset.provider_id.clone(),
        model_id: preset.model_id.clone(),
        temperature: preset.temperature,
        top_p: preset.top_p,
        max_tokens: preset.max_tokens,
        approval: preset.approval,
        allowed_tools: preset.allowed_tools.clone(),
        memory_scope: preset.memory_scope,
        time_awareness: preset.time_awareness,
        auto_compact: preset.auto_compact,
        is_default: base.map(|p| p.is_default).unwrap_or(false),
        is_builtin: false,
        created_at: base.map(|p| p.created_at.clone()).unwrap_or(now.clone()),
        updated_at: now,
    }
}

/// 除时间戳外，人格内容是否真的变了（时间戳每次刷新，不该算“变化”）。
fn persona_changed(old: &Persona, new: &Persona) -> bool {
    let mut probe = new.clone();
    probe.created_at = old.created_at.clone();
    probe.updated_at = old.updated_at.clone();
    serde_json::to_value(&probe).ok() != serde_json::to_value(old).ok()
}

async fn apply_preset(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(body): Json<ApplyPresetBody>,
) -> ApiResult<Json<Value>> {
    let Some(preset_id) = body
        .preset_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
    else {
        return Err(ApiError::bad_request("presetId 不能为空"));
    };
    let preset = state.store.get_preset(&preset_id).await.api()?;
    let mut session: Session = state.store.get_session(&session_id).await.api()?;

    // 1) 物化/刷新人格。人格是 turn 组装时唯一读的地方，写它就够了。
    let previous = match state.store.get_persona(&preset.persona_id()).await {
        Ok(persona) => Some(persona),
        Err(lumen_core::Error::NotFound(_)) => None,
        Err(err) => return Err(err.into()),
    };
    let mut materialized = persona_from_preset(&preset, previous.as_ref());
    if let Some(old) = previous.as_ref() {
        materialized.created_at = old.created_at.clone();
    }
    let persona = state.store.upsert_persona(materialized).await.api()?;

    let mut applied: Vec<String> = Vec::new();
    if previous.is_none()
        || previous
            .as_ref()
            .is_some_and(|old| persona_changed(old, &persona))
    {
        applied.push("人设".to_string());
    }
    if session.persona_id.as_deref() != Some(persona.id.as_str()) {
        session.persona_id = Some(persona.id.clone());
        if !applied.iter().any(|item| item == "人设") {
            applied.push("人设".to_string());
        }
    }

    // 2) 会话上的模型：预设为空则保留会话原有值（套预设不是重置）。
    if let Some(provider_id) = preset.provider_id.as_deref().map(str::trim) {
        if !provider_id.is_empty() && session.provider_id.as_deref() != Some(provider_id) {
            session.provider_id = Some(provider_id.to_string());
            applied.push(format!("供应商 {provider_id}"));
        }
    }
    if let Some(model_id) = preset.model_id.as_deref().map(str::trim) {
        if !model_id.is_empty() && session.model_id.as_deref() != Some(model_id) {
            session.model_id = Some(model_id.to_string());
            applied.push(format!("模型 {model_id}"));
        }
    }

    // 3) 工作区：同样“为空不动”。
    if let Some(dir) = preset.workspace_dir.as_deref().map(str::trim) {
        if !dir.is_empty() && session.workspace_dir.as_deref() != Some(dir) {
            session.workspace_dir = Some(dir.to_string());
            applied.push(format!("工作区 {dir}"));
        }
    }

    // 4) 提示词模板没有对应的会话列：记进 meta，前端能显示“这轮用的是哪个模板”。
    // 新建会话的 meta 是 `null`，先归一成对象再写键（否则第一次套用就 500）。
    if !session.meta.is_object() {
        session.meta = json!({});
    }
    let meta = session
        .meta
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("会话 meta 不是对象"))?;
    if let Some(template) = preset.prompt_template.as_deref().map(str::trim) {
        if !template.is_empty()
            && meta.get("promptTemplate").and_then(Value::as_str) != Some(template)
        {
            meta.insert(
                "promptTemplate".to_string(),
                Value::String(template.to_string()),
            );
            applied.push(format!("提示词模板 {template}"));
        }
    }
    // 工具白名单落在人格上；空列表 = 不限制，也要说清楚。
    if previous
        .as_ref()
        .is_none_or(|old| old.allowed_tools != persona.allowed_tools)
    {
        let count = persona.allowed_tools.len();
        applied.push(if count == 0 {
            "工具不限制".to_string()
        } else {
            format!("工具白名单 {count} 个")
        });
    }

    meta.insert("presetId".to_string(), Value::String(preset.id.clone()));
    meta.insert("presetAppliedAt".to_string(), Value::String(now_iso()));

    session.updated_at = now_iso();
    let session = state.store.update_session(session).await.api()?;

    let notice = if applied.is_empty() {
        format!("已套用「{}」：配置无变化", preset.name)
    } else {
        format!("已套用「{}」：{}", preset.name, applied.join("、"))
    };
    Ok(Json(json!({
        "session": session,
        "persona": persona,
        "notice": notice,
    })))
}
