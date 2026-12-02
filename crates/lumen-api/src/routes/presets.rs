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
use lumen_store::{PresetPatch, PRESET_ALLOWED_TOOLS_MAX, PRESET_NAME_MAX_CHARS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::routes::skills_support::validated_skills;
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
        // 撤销只回退最近一次套用：快照存在会话 `meta.presetUndo`，没有快照就 409。
        .route("/sessions/{id}/preset/undo", post(undo_preset))
        // 预览与套用共用 `plan_preset_to_session`，但这条只读不写。
        .route(
            "/sessions/{id}/preset/{preset_id}/preview",
            get(preview_preset),
        )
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

/// 预览/套用共用的一处变化。
///
/// `before: null` 表示「原来没有」，`after: null` 表示「将被移除」——
/// 例如预设 `skills: []` 时会把会话 `meta.skills` 删掉，此时 `after` 是 `null`
/// 而不是 `[]`：`[]` 在协议里没有独立语义，缺失/空都表达「不限制」。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    /// 稳定的小写标识：`personaId` / `providerId` / `modelId` / `workspaceDir` /
    /// `promptTemplate` / `allowedTools` / `skills`。
    pub field: String,
    /// 中文标签：人设、供应商、模型、工作区、提示词模板、工具白名单、技能白名单。
    pub label: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

impl Change {
    fn new(field: &str, label: &str, before: Option<Value>, after: Option<Value>) -> Self {
        Self {
            field: field.to_string(),
            label: label.to_string(),
            before,
            after,
        }
    }
}

/// 一次套用的「计算稿」：只算**不落库**——会话不写、`updated_at`/`meta` 不动、
/// 人格行也不 upsert。真正写库由 [`apply_preset_to_session`] 拿着这份计划一次完成。
///
/// 人格物化是唯一会碰 store 写路径的一步，所以它被拆到 apply 里；plan 只读
/// `store.get_persona`。预览时人格不存在不会创建，只把 `persona_created = true`
/// 和 `personaId` 的 before/after 标出来。
pub(crate) struct PresetPlan {
    /// 套用后的会话（内存稿）。预览绝不能把它写回 store。
    pub session: Session,
    /// 将要物化/刷新的人格行（内容算好，未写库）。预览只读它拿 id/name。
    pub persona: Option<Persona>,
    /// notice 里列的项（顺序与重构前逐字一致）。
    pub applied: Vec<String>,
    /// 结构化变更，供预览与前端展示。
    pub changes: Vec<Change>,
    /// 人格行当前不存在（预览不能因此写库；套用会新建）。
    pub persona_created: bool,
}

/// notice 文案的唯一实现：套用用「已套用」、预览用「将套用」，
/// 冒号后的部分完全由 `applied` 决定，保证两条入口逐字一致。
fn preset_notice(prefix: &str, preset: &AgentPreset, applied: &[String]) -> String {
    if applied.is_empty() {
        format!("{prefix}「{}」：配置无变化", preset.name)
    } else {
        format!("{prefix}「{}」：{}", preset.name, applied.join("、"))
    }
}

/// 算「套上去会发生什么」：唯一实现，预览与真正套用都走这里。
///
/// **只算不写**：人格若不存在只记 `persona_created`，不 `upsert_persona`；
/// 会话与人格的绑定只体现在返回的 `session` / `changes` 上，不落库。
/// 调用方负责取好 `session` 与 `preset`（不存在时 404 由调用方给出）。
pub(crate) async fn plan_preset_to_session(
    state: &Arc<AppState>,
    mut session: Session,
    preset: &AgentPreset,
) -> ApiResult<PresetPlan> {
    // 1) 读人格（只读）。不存在 = 还没物化过；预览不许在这里建行。
    let previous = match state.store.get_persona(&preset.persona_id()).await {
        Ok(persona) => Some(persona),
        Err(Error::NotFound(_)) => None,
        Err(err) => return Err(err.into()),
    };
    let mut materialized = persona_from_preset(preset, previous.as_ref());
    if let Some(old) = previous.as_ref() {
        materialized.created_at = old.created_at.clone();
    }
    let persona_created = previous.is_none();

    // 撤销快照的 `before` 必须在任何改动之前拍：`meta` 可能还是 `null`，
    // 一旦进了第 4 步就被归一成对象，读回来的「键不存在」就不真了。
    let undo_before = PresetUndoFields::capture(&session, previous.as_ref());

    let mut applied: Vec<String> = Vec::new();
    let mut changes: Vec<Change> = Vec::new();

    // 人设：人格内容会变 / 第一次物化 / 会话指针不指向它，都算「人设」。
    // 人格行本身只有 apply 才写；这里只体现在 session 与 changes 上。
    let persona_refreshed = previous
        .as_ref()
        .is_none_or(|old| persona_changed(old, &materialized));
    let pointer_changed = session.persona_id.as_deref() != Some(materialized.id.as_str());
    if persona_refreshed || pointer_changed {
        applied.push("人设".to_string());
    }
    // 人格不存在时也要给一条 personaId 变更（after 为将要物化的 id），
    // 即便会话恰好已指向它（历史脏数据），预览也如实说「将新建这条人格」。
    if persona_created || pointer_changed {
        changes.push(Change::new(
            "personaId",
            "人设",
            session.persona_id.clone().map(Value::String),
            Some(Value::String(materialized.id.clone())),
        ));
    }
    if pointer_changed {
        session.persona_id = Some(materialized.id.clone());
    }

    // 2) 会话上的模型：预设为空则保留会话原有值（套预设不是重置）。
    if let Some(provider_id) = preset.provider_id.as_deref().map(str::trim) {
        if !provider_id.is_empty() && session.provider_id.as_deref() != Some(provider_id) {
            changes.push(Change::new(
                "providerId",
                "供应商",
                session.provider_id.clone().map(Value::String),
                Some(Value::String(provider_id.to_string())),
            ));
            session.provider_id = Some(provider_id.to_string());
            applied.push(format!("供应商 {provider_id}"));
        }
    }
    if let Some(model_id) = preset.model_id.as_deref().map(str::trim) {
        if !model_id.is_empty() && session.model_id.as_deref() != Some(model_id) {
            changes.push(Change::new(
                "modelId",
                "模型",
                session.model_id.clone().map(Value::String),
                Some(Value::String(model_id.to_string())),
            ));
            session.model_id = Some(model_id.to_string());
            applied.push(format!("模型 {model_id}"));
        }
    }

    // 3) 工作区：同样“为空不动”。
    if let Some(dir) = preset.workspace_dir.as_deref().map(str::trim) {
        if !dir.is_empty() && session.workspace_dir.as_deref() != Some(dir) {
            changes.push(Change::new(
                "workspaceDir",
                "工作区",
                session.workspace_dir.clone().map(Value::String),
                Some(Value::String(dir.to_string())),
            ));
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
            changes.push(Change::new(
                "promptTemplate",
                "提示词模板",
                meta.get("promptTemplate").cloned(),
                Some(Value::String(template.to_string())),
            ));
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
        .is_none_or(|old| old.allowed_tools != materialized.allowed_tools)
    {
        changes.push(Change::new(
            "allowedTools",
            "工具白名单",
            previous.as_ref().map(|old| json!(&old.allowed_tools)),
            Some(json!(&materialized.allowed_tools)),
        ));
        let count = materialized.allowed_tools.len();
        applied.push(if count == 0 {
            "工具不限制".to_string()
        } else {
            format!("工具白名单 {count} 个")
        });
    }

    // 技能白名单落在会话 meta 上（技能工具每轮读它做过滤）。空列表 = 不限制：
    // 移除该键，这样「不限」既可表达、也可回退。
    if preset.skills.is_empty() {
        // notice 与重构前一致：清空白名单不追加一项；但 changes 里给出
        // before=原数组、after=null，预览才看得出「白名单将被移除」。
        if let Some(before) = meta.remove("skills") {
            changes.push(Change::new("skills", "技能白名单", Some(before), None));
        }
    } else {
        let next = json!(&preset.skills);
        // notice 只列真正变了的项：重复套用同一份白名单不报“变了”。
        if meta.get("skills") != Some(&next) {
            changes.push(Change::new(
                "skills",
                "技能白名单",
                meta.get("skills").cloned(),
                Some(next.clone()),
            ));
            applied.push(format!("技能白名单 {} 项", preset.skills.len()));
        }
        meta.insert("skills".to_string(), next);
    }

    // 这两项是书签而非「配置变化」：不计入 changes / notice。
    meta.insert("presetId".to_string(), Value::String(preset.id.clone()));
    meta.insert("presetAppliedAt".to_string(), Value::String(now_iso()));

    // 撤销快照：只存**需要还原**的字段，且只存最近一步（重复套用覆盖上一次）。
    // 预览也走这里，但预览不落库，所以 `meta.presetUndo` 只在真正套用时出现。
    let undo = PresetUndoSnapshot {
        at: now_iso(),
        preset_id: preset.id.clone(),
        preset_name: preset.name.clone(),
        before: undo_before,
        after: PresetUndoFields::capture(&session, Some(&materialized)),
    };
    let meta = session
        .meta
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("会话 meta 不是对象"))?;
    meta.insert(
        "presetUndo".to_string(),
        serde_json::to_value(&undo).map_err(ApiError::from)?,
    );

    session.updated_at = now_iso();
    Ok(PresetPlan {
        session,
        persona: Some(materialized),
        applied,
        changes,
        persona_created,
    })
}

/// 套用的唯一写入口：`POST /api/sessions/{id}/preset` 与 `POST /api/sessions`（带
/// `presetId`）都走这里，保证两条入口物化人格、写会话、算 notice 的行为一字不差。
///
/// 计算全部委托给 [`plan_preset_to_session`]；这里只做两件写操作：
/// upsert 人格行、update 会话。人格无条件 upsert 与重构前一致——重复套用会原地
/// 刷新 `updatedAt`，改过预设后再套一次也能覆盖回去。
pub(crate) async fn apply_preset_to_session(
    state: &Arc<AppState>,
    session: Session,
    preset: &AgentPreset,
) -> ApiResult<(Session, Persona, String)> {
    let plan = plan_preset_to_session(state, session, preset).await?;
    let materialized = plan
        .persona
        .ok_or_else(|| ApiError::internal("预设计划缺少人格"))?;
    let persona = state.store.upsert_persona(materialized).await.api()?;
    let session = state.store.update_session(plan.session).await.api()?;
    // 走到这里才是「真正落库的套用」：预览只走 plan、撤销走快照，都不经过这行。
    // 预设可能刚被别处删掉（`None`），此时会话已经套好了，不要把它变成错误。
    let _ = state.store.mark_preset_used(&preset.id).await.api()?;
    let notice = preset_notice("已套用", preset, &plan.applied);
    Ok((session, persona, notice))
}

/// `GET /api/sessions/{id}/preset/{preset_id}/preview`：只读预览。
///
/// 顺序与套用一致：先 404 预设、再 404 会话。plan 不写任何表，所以 `updated_at`、
/// `meta`、人格行在预览前后逐字段不变。
async fn preview_preset(
    State(state): State<Arc<AppState>>,
    Path((session_id, preset_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let preset = state.store.get_preset(&preset_id).await.api()?;
    let session: Session = state.store.get_session(&session_id).await.api()?;
    let plan = plan_preset_to_session(&state, session, &preset).await?;
    let notice = preset_notice("将套用", &preset, &plan.applied);
    let persona = plan
        .persona
        .as_ref()
        .map(|persona| json!({ "id": persona.id, "name": persona.name }));
    Ok(Json(json!({
        "notice": notice,
        "applied": plan.applied,
        "changes": plan.changes,
        "persona": persona,
        "personaCreated": plan.persona_created,
    })))
}

// ---------------------------------------------------------------------------
// 撤销：把最近一次套用退回去（只回退一步）
// ---------------------------------------------------------------------------

/// 没有可撤销快照时的 409 文案；`docs/API.md` 与 `scripts/smoke.sh` 都钉这一句。
pub(crate) const NO_PRESET_UNDO: &str = "这个会话没有可撤销的预设套用";

/// 快照里的一格。`None` 的语义按字段而定，撤销端全靠它决定「删键还是写值」：
///
/// - `personaId` / `providerId` / `modelId` / `workspaceDir`：`None` = 当时没有值（`NULL`）；
/// - `promptTemplate` / `skills`：`None` = 当时 `meta` 里**没有这个键**——它与空数组在
///   协议里同义（都是不限），但撤销只有删键才叫真的回退，写 `[]` 不算；
/// - `personaAllowedTools`：`None` = 套用前这条人格还不存在（工具白名单没有「之前」），
///   不是「这条人格没有白名单」。
///
/// `null` 恒出现在 JSON 里（不 `skip_serializing_if`）：撤销按字段逐项对账，少一个键
/// 就等于少一项检查，这种静默降级不要。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PresetUndoFields {
    pub persona_id: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub workspace_dir: Option<String>,
    pub prompt_template: Option<String>,
    pub skills: Option<Vec<String>>,
    pub persona_allowed_tools: Option<Vec<String>>,
}

impl PresetUndoFields {
    /// 从会话（+ 那条人格，如果有）拍一张。`meta` 为 `null` 或键缺失都读成 `None`。
    fn capture(session: &Session, persona: Option<&Persona>) -> Self {
        Self {
            persona_id: session.persona_id.clone(),
            provider_id: session.provider_id.clone(),
            model_id: session.model_id.clone(),
            workspace_dir: session.workspace_dir.clone(),
            prompt_template: meta_text(&session.meta, "promptTemplate"),
            skills: meta_skills(&session.meta),
            persona_allowed_tools: persona.map(|persona| persona.allowed_tools.clone()),
        }
    }
}

fn meta_text(meta: &Value, key: &str) -> Option<String> {
    meta.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `meta.skills` 只认字符串数组；不是数组、或混进非字符串，按「没有这个键」处理
/// （下游 `lumen-agent` 也只在它是数组时才当白名单用）。
fn meta_skills(meta: &Value) -> Option<Vec<String>> {
    let items = meta.get("skills")?.as_array()?;
    items
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

/// 一次套用的留底：`before` / `after` 各六格 + 人格白名单，逐字段比对就能同时回答
/// 「套用之后又被改过吗」与「该还原成什么」。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PresetUndoSnapshot {
    /// 套用时刻（RFC3339）；与 `meta.presetAppliedAt` 同一次套用，但不保证逐字相等。
    pub at: String,
    pub preset_id: String,
    pub preset_name: String,
    pub before: PresetUndoFields,
    pub after: PresetUndoFields,
}

impl PresetUndoSnapshot {
    /// 套用时会物化的那条人格的固定 id（`preset:<presetId>`）。
    fn persona_id(&self) -> String {
        format!("preset:{}", self.preset_id)
    }
}

/// 还原成什么值就说什么：`Some` 报新值，`None` 报「已清除」——不写「人设（保留当前
/// 人格）」这种既不是还原也不是保留的含糊话。
fn restored_text(prefix: &str, value: &Option<String>) -> String {
    match value {
        Some(text) => format!("{prefix} {text}"),
        None => format!("{prefix}（已清除）"),
    }
}

fn restored_tools(tools: &[String]) -> String {
    if tools.is_empty() {
        "工具不限制".to_string()
    } else {
        format!("工具白名单 {} 个", tools.len())
    }
}

fn restored_skills(skills: &Option<Vec<String>>) -> String {
    match skills {
        Some(skills) => format!("技能白名单 {} 项", skills.len()),
        None => "技能白名单（已清除）".to_string(),
    }
}

/// 冲突检测：只看**这次套用真正改过**的字段（`before != after`）。
///
/// 「真正改过」这个前提不能省：套了一条只改模型的预设，之后用户手改工作区，
/// 撤销照样该成功——把预设没碰过的字段也算进来，用户会莫名其妙被拦住。
fn undo_conflicts(
    session: &Session,
    snapshot: &PresetUndoSnapshot,
    persona: Option<&Persona>,
) -> Vec<&'static str> {
    let (before, after) = (&snapshot.before, &snapshot.after);
    let mut conflicts: Vec<&'static str> = Vec::new();
    let mut probe = |field: &'static str, touched: bool, same: bool| {
        if touched && !same {
            conflicts.push(field);
        }
    };
    probe(
        "人设",
        before.persona_id != after.persona_id,
        session.persona_id == after.persona_id,
    );
    probe(
        "供应商",
        before.provider_id != after.provider_id,
        session.provider_id == after.provider_id,
    );
    probe(
        "模型",
        before.model_id != after.model_id,
        session.model_id == after.model_id,
    );
    probe(
        "工作区",
        before.workspace_dir != after.workspace_dir,
        session.workspace_dir == after.workspace_dir,
    );
    probe(
        "提示词模板",
        before.prompt_template != after.prompt_template,
        meta_text(&session.meta, "promptTemplate") == after.prompt_template,
    );
    probe(
        "技能白名单",
        before.skills != after.skills,
        meta_skills(&session.meta) == after.skills,
    );
    // 人格白名单只在**真能还原**时才参与对账：`before` 为 `null`（人格是这次套用新建的）
    // 或人格行已经不在，撤销都不动人格，就不该拿人格的变化拦住会话的还原。
    if before.persona_allowed_tools.is_some() {
        if let Some(persona) = persona {
            probe(
                "工具白名单",
                before.persona_allowed_tools != after.persona_allowed_tools,
                Some(&persona.allowed_tools) == after.persona_allowed_tools.as_ref(),
            );
        }
    }
    conflicts
}

/// 按 `before` 还原会话上的六格，并返回 `restored`（与 notice 冒号后是同一份列表）。
///
/// 顺序刻意与套用的 `applied` 一致：人设、供应商、模型、工作区、提示词模板、
/// 工具白名单、技能白名单。人格那一格要落库（异步），所以文案由调用方算好传进来，
/// 只为了占住它该在的位置。
fn restore_before(
    session: &mut Session,
    snapshot: &PresetUndoSnapshot,
    persona_item: Option<String>,
) -> ApiResult<Vec<String>> {
    let (before, after) = (&snapshot.before, &snapshot.after);
    let mut restored: Vec<String> = Vec::new();

    if before.persona_id != after.persona_id {
        restored.push(match &before.persona_id {
            Some(_) => "人设".to_string(),
            None => "人设（已清除）".to_string(),
        });
        session.persona_id = before.persona_id.clone();
    }
    if before.provider_id != after.provider_id {
        restored.push(restored_text("供应商", &before.provider_id));
        session.provider_id = before.provider_id.clone();
    }
    if before.model_id != after.model_id {
        restored.push(restored_text("模型", &before.model_id));
        session.model_id = before.model_id.clone();
    }
    if before.workspace_dir != after.workspace_dir {
        restored.push(restored_text("工作区", &before.workspace_dir));
        session.workspace_dir = before.workspace_dir.clone();
    }

    if session.meta.is_null() {
        session.meta = json!({});
    }
    let meta = session
        .meta
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("会话 meta 不是对象"))?;
    // 书签一律清掉：撤销之后这个会话就是「没套过预设」。
    // 只回到「无预设」，不回到上一个预设——旧 presetId 没有被存进快照（文档写明）。
    meta.remove("presetUndo");
    meta.remove("presetAppliedAt");
    meta.remove("presetId");
    if before.prompt_template != after.prompt_template {
        restored.push(restored_text("提示词模板", &before.prompt_template));
        match &before.prompt_template {
            Some(template) => {
                meta.insert(
                    "promptTemplate".to_string(),
                    Value::String(template.clone()),
                );
            }
            None => {
                meta.remove("promptTemplate");
            }
        }
    }
    if let Some(item) = persona_item {
        restored.push(item);
    }
    if before.skills != after.skills {
        restored.push(restored_skills(&before.skills));
        match &before.skills {
            Some(skills) => {
                meta.insert("skills".to_string(), json!(skills));
            }
            None => {
                meta.remove("skills");
            }
        }
    }
    Ok(restored)
}

/// `POST /api/sessions/{id}/preset/undo`：把最近一次套用退回去。
///
/// 三条规则（`docs/API.md` 有同一份）：
/// 1. **只回退一步**：`meta.presetUndo` 只存最近一次套用的 `before`，再套一次就覆盖；
/// 2. **冲突就 409**：套用之后又被改过的项逐条列出，不做「尽力而为」的部分撤销——
///    半还原的会话比没还原更难收拾；
/// 3. **孤儿人格不回收**：人格行已删就只还原会话、不重建人格；`before` 里没有人格
///    白名单（人格是这次套用新建的）时也不动它。
///
/// 撤销不删预设、不删消息，也不动 `system_prompt_override` 等预设没写过的字段。
async fn undo_preset(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session: Session = state.store.get_session(&session_id).await.api()?;
    // `meta` 为 `null`（老会话）、不是对象、或没有这个键，都是「没有可撤销的套用」。
    let Some(raw) = session.meta.get("presetUndo").cloned() else {
        return Err(ApiError::conflict(NO_PRESET_UNDO));
    };
    let snapshot: PresetUndoSnapshot = serde_json::from_value(raw)
        .map_err(|err| ApiError::internal(format!("会话 meta.presetUndo 不是有效快照：{err}")))?;

    // 人格可能已经不在了（被删/被合并）：孤儿人格不回收，撤销照样做。
    let persona = match state.store.get_persona(&snapshot.persona_id()).await {
        Ok(persona) => Some(persona),
        Err(Error::NotFound(_)) => None,
        Err(err) => return Err(err.into()),
    };

    let conflicts = undo_conflicts(&session, &snapshot, persona.as_ref());
    if !conflicts.is_empty() {
        return Err(ApiError::conflict(format!(
            "会话在套用之后又改过：{}，无法撤销（请先手动改回或重新套用）",
            conflicts.join("、")
        )));
    }

    // 人格先还原（与套用同序：先人格行、再会话行）。`before` 为 `null` 时不动人格。
    let mut persona_item = None;
    if let (Some(tools), Some(mut persona)) =
        (snapshot.before.persona_allowed_tools.clone(), persona)
    {
        if snapshot.before.persona_allowed_tools != snapshot.after.persona_allowed_tools {
            persona.allowed_tools = tools.clone();
            persona.updated_at = now_iso();
            state.store.upsert_persona(persona).await.api()?;
            persona_item = Some(restored_tools(&tools));
        }
    }

    let mut session = session;
    let restored = restore_before(&mut session, &snapshot, persona_item)?;
    let session = state.store.update_session(session).await.api()?;
    let notice = if restored.is_empty() {
        format!("已撤销「{}」：配置无变化", snapshot.preset_name)
    } else {
        format!(
            "已撤销「{}」：{}",
            snapshot.preset_name,
            restored.join("、")
        )
    };
    Ok(Json(json!({
        "session": session,
        "restored": restored,
        "notice": notice,
    })))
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
    // 导出的是「配方」不是实例：id、时间戳、使用计数都属于本机这一行，跨机分享没有意义。
    // 导入端也一并不认 `useCount` / `lastUsedAt`，新行从 0 / null 起算。
    let mut recipe = serde_json::to_value(&preset).map_err(ApiError::from)?;
    if let Some(map) = recipe.as_object_mut() {
        map.remove("id");
        map.remove("createdAt");
        map.remove("updatedAt");
        map.remove("useCount");
        map.remove("lastUsedAt");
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
