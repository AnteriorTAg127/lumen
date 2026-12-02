//! 会话预设（Agent Preset）：可复用的「会话起点」。
//!
//! 一条预设 = 人格文本 + 采样参数 + 模型 + 工具白名单 + 提示词模板名 + 工作区。
//! 它本身不参与回合组装（agent crate 不认识它），套用时由这里把它**物化**成一条
//! 普通人格（`id = "preset:<preset_id>"`），会话只改 `persona_id` 指向那条人格。
//! 这样一次套用对下游是「换了个普通人物」，不需要给 agent 加任何分支，
//! 而预设的编辑（改温度、改白名单）可以重复套用来刷新同一条人格。
//!
//! 三条生命周期规则：
//! - 预设里为空的可选字段（provider/model/workspace）**不清空**会话已有值——
//!   套预设是叠加意图，不是重置；
//! - 提示词模板名可能是别的机器上的灰度实验，找不到就只在 notice 里提示，不报错；
//! - 复制/导出/导入只搬「配方」（不含 id 与时间戳），**不物化人格**——只有套用才物化。

use std::collections::HashSet;
use std::path::Path as FsPath;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_core::models::{AgentPreset, ApprovalMode, MemoryScope, Persona, Session};
use lumen_core::time::now_iso;
use lumen_core::Error;
use lumen_store::{
    PresetPatch, SkillStore, PRESET_ALLOWED_TOOLS_MAX, PRESET_NAME_MAX_CHARS, PRESET_SKILLS_MAX,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

/// 导出/导入的「配方」格式标记；导入端严格比对，不匹配直接 400。
pub(crate) const PRESET_FORMAT: &str = "lumen-preset/1";
/// 复制/改名冲突时最多试 `副本` .. `副本 20`；全被占就 409。
const PRESET_COPY_ATTEMPTS: usize = 20;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/presets", get(list_presets).post(create_preset))
        // 静态路径写在这里不冲突：axum/matchit 让 `/presets/import` 优先于 `{id}`。
        .route("/presets/import", post(import_preset))
        .route(
            "/presets/{id}",
            get(get_preset).patch(update_preset).delete(delete_preset),
        )
        .route("/presets/{id}/duplicate", post(duplicate_preset))
        .route("/presets/{id}/export", get(export_preset))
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
    pub skills: Option<Vec<String>>,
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

/// 导入请求：`preset` 直接复用 [`PresetInput`]，所以 `id` / `createdAt` / `updatedAt`
/// 以及任何未知字段都会被 serde 忽略——导入的是「配方」，不是实例。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPresetBody {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub preset: Option<PresetInput>,
    #[serde(default)]
    pub rename_on_conflict: bool,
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

/// 技能白名单：逐项 trim、丢空、去重（保序），最多 32 项；名字规则与
/// `lumen_store::SkillStore` 完全一致（`^[a-z0-9][a-z0-9_-]{0,63}$`）。
///
/// 白名单里允许出现**当前不存在**的技能名：它只影响过滤，不影响预设落库
/// （技能是磁盘上的目录，可能稍后才建出来）。
fn validated_skills(skills: Vec<String>) -> ApiResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for skill in skills {
        let skill = skill.trim().to_string();
        if skill.is_empty() || !seen.insert(skill.clone()) {
            continue;
        }
        if !SkillStore::is_valid_name(&skill) {
            return Err(ApiError::bad_request(format!(
                "技能名不合法：{skill}（只允许小写字母、数字、连字符、下划线，最长 64）"
            )));
        }
        out.push(skill);
    }
    if out.len() > PRESET_SKILLS_MAX {
        return Err(ApiError::bad_request(format!(
            "skills 最多 {PRESET_SKILLS_MAX} 项（当前 {} 项）",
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
    if let Some(skills) = input.skills {
        preset.skills = validated_skills(skills)?;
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
    if let Some(skills) = input.skills {
        patch.skills = Some(validated_skills(skills)?);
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
    let session: Session = state.store.get_session(&session_id).await.api()?;
    let (session, persona, notice) = apply_preset_to_session(&state, session, &preset).await?;
    Ok(Json(json!({
        "session": session,
        "persona": persona,
        "notice": notice,
    })))
}

/// 套用的唯一实现：`POST /api/sessions/{id}/preset` 与 `POST /api/sessions`（带
/// `presetId`）都走这里，保证两条入口物化人格、写会话、算 notice 的行为一字不差。
///
/// 调用方负责取好 `session` 与 `preset`（不存在时 404 发生在建会话之前/由调用方给出）。
pub(crate) async fn apply_preset_to_session(
    state: &Arc<AppState>,
    mut session: Session,
    preset: &AgentPreset,
) -> ApiResult<(Session, Persona, String)> {
    // 1) 物化/刷新人格。人格是 turn 组装时唯一读的地方，写它就够了。
    let previous = match state.store.get_persona(&preset.persona_id()).await {
        Ok(persona) => Some(persona),
        Err(lumen_core::Error::NotFound(_)) => None,
        Err(err) => return Err(err.into()),
    };
    let mut materialized = persona_from_preset(preset, previous.as_ref());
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

    // 技能白名单落在会话 meta 上（技能工具每轮读它做过滤）。空列表 = 不限制：
    // 移除该键，这样「不限」既可表达、也可回退。
    if preset.skills.is_empty() {
        meta.remove("skills");
    } else {
        let next = json!(&preset.skills);
        // notice 只列真正变了的项：重复套用同一份白名单不报“变了”。
        if meta.get("skills") != Some(&next) {
            applied.push(format!("技能白名单 {} 项", preset.skills.len()));
        }
        meta.insert("skills".to_string(), next);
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
    Ok((session, persona, notice))
}

// ---------------------------------------------------------------------------
// 复制 / 导出 / 导入：只搬「配方」，不物化人格
// ---------------------------------------------------------------------------

/// 复制/导入重名时的候选名：`<原名> 副本`、`<原名> 副本 2` …
/// 原名过长时从尾部截掉原名部分给后缀让位（后缀本身不截），保证不超 40 字符。
fn copy_name(base: &str, nth: usize) -> String {
    let suffix = if nth <= 1 {
        " 副本".to_string()
    } else {
        format!(" 副本 {nth}")
    };
    let budget = PRESET_NAME_MAX_CHARS.saturating_sub(suffix.chars().count());
    let trimmed: String = base.trim().chars().take(budget).collect();
    let trimmed = trimmed.trim_end();
    format!("{trimmed}{suffix}")
}

/// 按 `副本` 编号找一个没被占用的名字并落库；并发下被别人抢先就顺延下一个编号。
/// `template` 只提供内容，`id` / 时间戳每次重生成。
async fn create_renamed_copy(
    state: &Arc<AppState>,
    template: &AgentPreset,
    base: &str,
) -> ApiResult<AgentPreset> {
    for nth in 1..=PRESET_COPY_ATTEMPTS {
        let name = copy_name(base, nth);
        if state.store.preset_name_taken(&name, None).await.api()? {
            continue;
        }
        let now = now_iso();
        let candidate = AgentPreset {
            id: AgentPreset::new_id(),
            name,
            created_at: now.clone(),
            updated_at: now,
            ..template.clone()
        };
        match state.store.create_preset(candidate).await {
            Ok(saved) => return Ok(saved),
            // 查重与写入之间被别处抢先：换下一个编号，别把唯一键错误抛给调用方。
            Err(Error::Conflict(_)) => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(ApiError::conflict(format!(
        "「{base}」的副本名已被占满（试到 {PRESET_COPY_ATTEMPTS} 个）"
    )))
}

async fn duplicate_preset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let preset = state.store.get_preset(&id).await.api()?;
    // 复制不物化人格：预设只是配置，人格只在「套用」时产生。
    let copied = create_renamed_copy(&state, &preset, &preset.name).await?;
    Ok(Json(json!({
        "preset": copied,
        "notice": format!("已复制为「{}」", copied.name),
    })))
}

/// 导出文件名里的 slug：只留 ASCII 字母数字，中文名全部被滤掉时回落 `preset`。
fn filename_slug(name: &str) -> String {
    let slug: String = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    if slug.is_empty() {
        "preset".to_string()
    } else {
        slug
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

async fn export_preset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let preset = state.store.get_preset(&id).await.api()?;
    // 导出的是「配方」不是实例：id 与时间戳属于本机这一行，跨机分享没有意义。
    let mut recipe = serde_json::to_value(&preset).map_err(ApiError::from)?;
    if let Some(map) = recipe.as_object_mut() {
        map.remove("id");
        map.remove("createdAt");
        map.remove("updatedAt");
    }
    let body = json!({
        "format": PRESET_FORMAT,
        "exportedAt": now_iso(),
        "preset": recipe,
    });
    let text = serde_json::to_string_pretty(&body).map_err(ApiError::from)?;
    Ok(download(
        text,
        "application/json; charset=utf-8",
        &format!("lumen-preset-{}.json", filename_slug(&preset.name)),
    ))
}

async fn import_preset(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImportPresetBody>,
) -> ApiResult<Json<Value>> {
    let format = body.format.unwrap_or_default();
    if format != PRESET_FORMAT {
        let shown = if format.trim().is_empty() {
            "<缺失>".to_string()
        } else {
            format
        };
        return Err(ApiError::bad_request(format!(
            "不认识的预设格式：{shown}（期望 {PRESET_FORMAT}）"
        )));
    }
    let Some(input) = body.preset else {
        return Err(ApiError::bad_request("缺少 preset 对象"));
    };
    // 缺 name 与空 name 走同一条校验，400 文案一致（「预设名不能为空」）。
    let raw_name = input.name.as_deref().unwrap_or_default();
    // 导入必须整份重校验：外部文件不可信，id/时间戳已在反序列化时被忽略。
    let name = validated_name(raw_name)?;
    let mut preset = AgentPreset::new(name);
    apply_input(&mut preset, input)?;
    let base = preset.name.clone();

    if state
        .store
        .preset_name_taken(&preset.name, None)
        .await
        .api()?
    {
        if !body.rename_on_conflict {
            return Err(ApiError::conflict(format!(
                "预设名「{}」已存在",
                preset.name
            )));
        }
        let saved = create_renamed_copy(&state, &preset, &base).await?;
        let notice = format!("原名「{base}」已存在，已导入为「{}」", saved.name);
        return Ok(Json(json!({
            "preset": saved,
            "notice": notice,
            "renamed": true,
        })));
    }

    // 查重与写入之间的并发窗口由存储层 409 兜底：允许改名时顺延编号重试。
    let saved = match state.store.create_preset(preset.clone()).await {
        Ok(saved) => saved,
        Err(Error::Conflict(_)) if body.rename_on_conflict => {
            create_renamed_copy(&state, &preset, &base).await?
        }
        Err(err) => return Err(err.into()),
    };
    let renamed = saved.name != base;
    let notice = if renamed {
        format!("原名「{base}」已存在，已导入为「{}」", saved.name)
    } else {
        format!("已导入「{}」", saved.name)
    };
    Ok(Json(json!({
        "preset": saved,
        "notice": notice,
        "renamed": renamed,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_skills_dedupes_keeps_order_and_rejects_bad_names() {
        let ok = validated_skills(vec![
            "beta-two".into(),
            " alpha-one ".into(),
            "beta-two".into(),
            "".into(),
        ])
        .expect("合法白名单");
        assert_eq!(ok, vec!["beta-two", "alpha-one"]);

        let err = validated_skills(vec!["one".into(), "Bad-Name".into()]).expect_err("非法技能名");
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(err.code(), "bad_request");
        assert!(
            err.message().contains("技能名不合法：Bad-Name"),
            "{}",
            err.message()
        );
    }

    #[test]
    fn validated_skills_caps_at_32() {
        let names: Vec<String> = (0..33).map(|index| format!("skill-{index}")).collect();
        let err = validated_skills(names).expect_err("超过上限");
        assert!(err.message().contains("最多 32 项"), "{}", err.message());
    }
}
