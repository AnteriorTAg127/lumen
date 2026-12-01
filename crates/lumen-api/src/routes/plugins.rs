//! 插件管理：列表、详情、扫描、安装、启停、卸载、重载。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{SecondsFormat, Utc};
use lumen_core::models::PluginInfo;
use lumen_plugins::config_history;
use lumen_plugins::registry::{RegistryEntry, SignatureVerdict};
use lumen_plugins::HookEntry;
use lumen_plugins::HookPoint;
use lumen_store::{normalize_log_since, PluginLogSession, PLUGIN_LOG_SESSION_LIMIT};
use lumen_tools::ToolOutput;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::market_remote::MarketHealthReport;
use crate::plugins_bridge;
use crate::state::AppState;
use crate::util;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/plugins", get(list_plugins))
        // 斜杠指令：`/hello` 这类不进模型的快捷方式（AstrBot「Star 注册命令」）
        .route("/commands", get(list_commands))
        .route("/plugins/scan", post(scan_plugins))
        // 试跑取样用：会话里最近几次真实工具调用（只读消息表）
        .route("/plugins/hook-calls", get(list_hook_calls))
        .route("/plugins/validate", post(validate_plugin_dir))
        .route("/plugins/export", get(export_plugins))
        .route("/plugins/import", post(import_plugins))
        .route("/plugins/install", post(install_plugin))
        // 装之前先看「按什么顺序装」：依赖在前、缺谁、有没有环
        .route("/plugins/install-order", post(install_order))
        // 画图用：节点 / 边 / 拓扑序 / 所有环 / 缺失依赖（只读）
        .route("/plugins/graph", get(plugin_graph))
        .route("/plugins/reload", post(reload_plugins))
        // 能力授权：加载期闸门的可写口子。授权 = 立刻重载该插件（不重启进程）。
        .route("/plugins/grants", get(list_plugin_grants))
        .route(
            "/plugins/{id}/grants",
            get(get_plugin_grants).post(post_plugin_grant),
        )
        .route("/plugins/{id}/grants/events", get(plugin_grant_events))
        // 插件日志：宿主把 `host_call("log")` 落进库，这里只读 + 清空
        .route(
            "/plugins/{id}/logs",
            get(plugin_logs).delete(clear_plugin_logs),
        )
        // 会话维度的汇总：页面下拉与「只看异常」一次取完
        .route("/plugins/{id}/logs/sessions", get(plugin_log_sessions))
        .route("/plugins/log-counts", get(plugin_log_counts))
        .route("/plugins/{id}", get(get_plugin).delete(remove_plugin))
        .route("/plugins/{id}/enabled", post(set_enabled))
        .route(
            "/plugins/{id}/config",
            get(get_plugin_config).put(put_plugin_config),
        )
        // 配置历史：每次落盘留一份快照，改错了能退回去
        .route("/plugins/{id}/config/history", get(get_config_history))
        .route(
            "/plugins/{id}/config/history/{file}",
            get(get_config_version),
        )
        .route("/plugins/{id}/config/rollback", post(rollback_config))
        .route("/plugins/{id}/pages", get(list_plugin_pages))
        .route("/plugins/{id}/pages/{name}", get(serve_plugin_page))
        // 页面动作：只读工具直接执行；非只读工具先发一次性确认令牌（202），
        // 由宿主界面确认后再执行（`/confirm`）。
        .route(
            "/plugins/{id}/pages/{name}/actions/{tool}",
            post(call_page_action),
        )
        .route(
            "/plugins/{id}/pages/{name}/actions/{tool}/confirm",
            post(confirm_page_action),
        )
        // 待确认动作的账本：宿主看得见全部、也能单条撤回。
        // 这两条不接受 iframe 调用——页面令牌只是一个 id，撤回/确认权都在宿主。
        .route(
            "/plugins/page-actions/pending",
            get(list_pending_page_actions),
        )
        .route(
            "/plugins/page-actions/{id}/cancel",
            post(cancel_page_action),
        )
        // 插件钩子：列出声明 + 用默认/自定义 payload 试跑一次（不经过真实聊天）
        .route("/plugins/{id}/hooks", get(list_plugin_hooks))
        .route("/plugins/{id}/hooks/{point}/try", post(try_plugin_hook))
        .route("/plugins/market", get(market_index))
        // 收藏的仓库：逐个探测索引，坏仓库只标红，不影响其它仓库
        .route("/plugins/market/repos", get(market_repos))
        // 一次看清所有收藏源的健康状况：可达性 + 签名 + 索引新鲜度 + 装不动的条目数
        .route("/plugins/market/health", get(market_health))
        // 装之前先算账：这次会装谁、谁已经满足、谁挡住（挡路也返回 200，好显示原因）
        .route("/plugins/market/plan", get(market_plan))
        .route("/plugins/market/install", post(market_install))
        .route("/plugins/market/upgrade-all", post(market_upgrade_all))
        // 自动升级策略只做建议：先看计划（绿=升 / 灰=跳 / 橙=挡），再按计划执行
        .route("/plugins/market/upgrade-plan", get(market_upgrade_plan))
        .route(
            "/plugins/market/upgrade-plan/apply",
            post(market_upgrade_plan_apply),
        )
        // 改了啥：和上一版 / 任意一版 / 本机当前配置逐键对比
        .route(
            "/plugins/{id}/config/history/{file}/diff",
            get(get_config_diff),
        )
        // DELETE 与 GET 同路径，分别注册一次以保持代码可读
        .route("/plugins/{id}/delete", delete(remove_plugin_alias))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallBody {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnabledBody {
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 插件列表。每项在 `PluginInfo` 之外补 `hooks: [name...]` 与 `hookDetails: [{...}]`。
///
/// `hooks` 在清单里是 `[[hooks]] name = "tool.before"`（对象数组），前端想直接渲染
/// 「工具调用前 / 后」这类徽标，用压平后的字符串数组更省事；声明顺序保持清单顺序，
/// 没有声明时是空数组。`PluginInfo` 在 lumen-core 里，本轮不动它的形状，所以在路由层补。
///
/// `hookDetails` 是同一个数组的声明面（`title` / `kind` / `description` / `reads` /
/// `writes`），给「钩子 · 工具调用前（拦截）· 读工具名与参数」那一行用。老插件没写
/// 这些字段时给 `null` / `[]`，前端退回只显示名字；`hooks` 的字符串数组契约不变。
/// `GET /api/commands`：已注册的斜杠指令（`{name, description, plugin, tool}`）。
///
/// 指令来自已加载且启用的插件，按名字升序、全局唯一（重名时插件 id 字典序先到先得）。
/// 宿主没装插件时是空列表 + `pluginAvailable: false`——客户端据此隐藏下拉，而不是当 500 处理。
async fn list_commands(State(state): State<Arc<AppState>>) -> Json<Value> {
    let items: Vec<Value> = state
        .plugins
        .commands()
        .iter()
        .map(|spec| spec.to_json())
        .collect();
    // `AppState` 里的插件宿主是必填字段，所以恒为 true；字段保留是为了让客户端
    // 能区分「服务没插件系统」与「装了插件但没声明指令」。
    Json(json!({ "items": items, "pluginAvailable": true }))
}

/// `GET /api/plugins/graph`：插件依赖图。
///
/// 节点是本机落库的所有插件，边来自清单里的 `[dependencies]`，`cycles` 给的是**每条环的
/// 闭环路径**（`a → b → a`，自依赖是 `a → a`），前端照着画箭头、标红环就够了。
/// 数据源是落库的 `PluginInfo.manifest`：跑一次 `/plugins/scan`，图就跟着变。
async fn plugin_graph(State(state): State<Arc<AppState>>) -> ApiResult<Json<lumen_plugins::Graph>> {
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    Ok(Json(lumen_plugins::registry::dependency_graph(&plugins)))
}

async fn list_plugins(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<Value>>> {
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    let items = plugins
        .into_iter()
        .map(|plugin| {
            let hooks = declared_hooks(&plugin);
            let hook_details = declared_hook_details(&plugin);
            let mut value = serde_json::to_value(&plugin).unwrap_or_else(|_| json!({}));
            if let Some(object) = value.as_object_mut() {
                object.insert("hooks".to_string(), json!(hooks));
                object.insert("hookDetails".to_string(), json!(hook_details));
            }
            value
        })
        .collect();
    Ok(Json(items))
}

/// 从落库的清单 JSON 里取钩子名（`manifest.hooks[].name`，去空白、保序）。
fn declared_hooks(plugin: &PluginInfo) -> Vec<String> {
    plugin
        .manifest
        .get("hooks")
        .and_then(Value::as_array)
        .map(|hooks| {
            hooks
                .iter()
                .filter_map(|hook| hook.get("name").and_then(Value::as_str))
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 从落库的清单 JSON 里取钩子的声明面（`description` / `reads` / `writes` 等）。
///
/// 与 [`declared_hooks`] 同源、同序：`hooks` 是名字数组，`hookDetails` 是完整的
/// [`HookEntry`]（`title` / `kind` 由钩子点推导，老清单没写也能显示「拦截 / 通知」）。
fn declared_hook_details(plugin: &PluginInfo) -> Vec<Value> {
    plugin
        .manifest
        .get("hooks")
        .and_then(Value::as_array)
        .map(|hooks| {
            hooks
                .iter()
                .filter_map(HookEntry::from_manifest_hook)
                .map(|entry| entry.to_detail_json())
                .collect()
        })
        .unwrap_or_default()
}

async fn get_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<PluginInfo>> {
    let mut plugin = plugins_bridge::get(&state.plugins, &id).await.api()?;
    attach_page_actions(&state, &mut plugin);
    Ok(Json(plugin))
}

/// 把**磁盘清单**里的页面声明（含 `actions`）盖到 `PluginInfo.manifest.pages` 上。
///
/// 落库的清单 JSON 是上一次扫描的快照：插件改了 `[[pages]]` 又没重扫时它会缺 `actions`，
/// 前端读详情就看不到可调用动作。这里以插件目录里的 `plugin.toml` 为准，读不到就保持原样
/// （详情接口不该因为清单读失败而整体 500）。
fn attach_page_actions(state: &AppState, plugin: &mut PluginInfo) {
    let Ok(manifest) = plugin_manifest(state, &plugin.id) else {
        return;
    };
    if manifest.pages.is_empty() {
        return;
    }
    let pages: Vec<Value> = manifest
        .pages
        .iter()
        .map(|page| {
            json!({
                "name": page.name,
                "title": page.title,
                "entry": page.entry,
                "actions": page.actions,
                "confirm": page.confirm,
            })
        })
        .collect();
    if let Some(object) = plugin.manifest.as_object_mut() {
        object.insert("pages".to_string(), Value::Array(pages));
    }
}

// ---------------------------------------------------------------------------
// 能力授权（加载期闸门）
// ---------------------------------------------------------------------------

/// `GET /api/plugins/{id}/grants/events` 返回的条数上限。
const GRANT_EVENT_LIMIT: i64 = 50;

/// `GET /api/plugins/grants`：全部插件的授权视图。
///
/// 每项 `{id, declared, granted, pending, status}`；`pending` 非空就是这个插件被
/// `blocked` 的原因。一次扫描全部算完，前端不必逐个插件再请求。
async fn list_plugin_grants(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    let mut items = Vec::with_capacity(plugins.len());
    for plugin in &plugins {
        let view = state.plugins.grant_view(plugin).await;
        items.push(json!({
            "id": view.id,
            "declared": view.declared,
            "granted": view.granted,
            "pending": view.pending,
            "status": plugin.status,
        }));
    }
    Ok(Json(json!({ "items": items })))
}

/// `GET /api/plugins/{id}/grants`：单个插件的 `declared / granted / pending`。
async fn get_plugin_grants(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<lumen_plugins::GrantView>> {
    let plugin = plugins_bridge::get(&state.plugins, &id).await.api()?;
    Ok(Json(state.plugins.grant_view(&plugin).await))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantBody {
    #[serde(default)]
    pub capability: String,
    /// 缺省按「授予」处理（`curl -d '{"capability":"http"}'` 是最常见的用法）。
    #[serde(default)]
    pub grant: Option<bool>,
}

/// `POST /api/plugins/{id}/grants`：授予/撤销一项能力，成功即重载该插件。
///
/// 能力必须是清单里声明过、宿主认识的，否则 400（给没声明的能力授权没有任何效果）。
/// 返回 `{id, plugin, grants}`：`plugin` 是重载后的最新 `PluginInfo`，
/// 前端据此刷新详情与列表，不用再取一次。
async fn post_plugin_grant(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<GrantBody>,
) -> ApiResult<Json<Value>> {
    let capability = body.capability.trim().to_string();
    if capability.is_empty() {
        return Err(ApiError::bad_request("capability 不能为空"));
    }
    let grant = body.grant.unwrap_or(true);
    let (plugin, grants) = state
        .plugins
        .set_grant(&id, &capability, grant, "api")
        .await
        .api()?;
    Ok(Json(
        json!({ "id": id, "plugin": plugin, "grants": grants }),
    ))
}

/// `GET /api/plugins/{id}/grants/events`：最近 50 条授权事件（倒序）。
async fn plugin_grant_events(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    // 插件不存在时给 404，而不是「空事件列表」——后者会被读成「从没人动过」。
    let _ = plugins_bridge::get(&state.plugins, &id).await.api()?;
    let events = state
        .store
        .recent_events(&id, GRANT_EVENT_LIMIT)
        .await
        .api()?;
    Ok(Json(json!({ "id": id, "events": events })))
}

// ---------------------------------------------------------------------------
// 插件日志
// ---------------------------------------------------------------------------

/// `GET /api/plugins/{id}/logs` 未给 `limit` 时的默认条数。页面最多显示 200 行，
/// 默认值和它对齐；存储层还会把任何请求夹到 1..=500。
const PLUGIN_LOG_LIMIT: i64 = 200;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogQuery {
    pub limit: Option<i64>,
    /// 只看某个回合写的日志；空串与省略等价（不筛）。
    pub session_id: Option<String>,
    /// 只看这个时间之后的日志（RFC3339，如 `2026-11-30T00:00:00.000Z`）。
    pub since: Option<String>,
}

/// `GET /api/plugins/{id}/logs/sessions` 的查询参数。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogSessionsQuery {
    /// 只统计这个时间之后的日志（RFC3339）；省略即全部时间。
    pub since: Option<String>,
}

/// `GET /api/plugins/log-counts` 的查询参数。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLogCountsQuery {
    /// 只数某个回合写的日志；空串与省略等价（不筛）。
    pub session_id: Option<String>,
    /// 只数这个时间之后的日志（RFC3339）。
    pub since: Option<String>,
}

/// 会话筛选参数归一：空白视为没传，避免 `?sessionId=` 把「全部」筛成 0 条。
fn log_session(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|id| !id.is_empty())
}

/// 时间范围参数归一：空白视为没传；非 RFC3339 → 400。
///
/// `at` 存的是 `2026-11-30T02:52:32.880Z` 这种定长 UTC 毫秒串，归一后 SQL 直接做
/// 字符串比较即可（和 `audit.rs` 的 `since` 同一个解析入口）。
fn log_since(raw: Option<String>) -> ApiResult<Option<String>> {
    match util::non_empty(raw) {
        Some(raw) => normalize_log_since(&raw)
            .map(Some)
            .ok_or_else(|| ApiError::bad_request("since 需要 RFC3339 时间")),
        None => Ok(None),
    }
}

/// `GET /api/plugins/{id}/logs`：最近的插件日志（新的在前）+ 当前筛选下的总条数 + 会话汇总。
///
/// 返回 `{id, entries:[{id, pluginId, level, message, at, sessionId}], total, sessions}`。
/// `total` 是**当前筛选下**的条数（`sessionId` + `since` 都算），不受 `limit` 影响，
/// 页面才能显示「已显示 200 / 共 4213 条」。`sessions` 是该插件在 `since` 范围内
/// 出现过的全部会话（最多 20 条，新 → 旧），不受当前 `sessionId` 影响——下拉选项不能
/// 因为选中某一项就只剩一项。插件不存在时 404——空列表会被误读成「它从来没打过日志」。
async fn plugin_logs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<PluginLogQuery>,
) -> ApiResult<Json<Value>> {
    let _ = plugins_bridge::get(&state.plugins, &id).await.api()?;
    let limit = query.limit.unwrap_or(PLUGIN_LOG_LIMIT);
    let session = log_session(query.session_id.as_deref());
    let since = log_since(query.since)?;
    let entries = state
        .store
        .list_plugin_logs_by_session(&id, session, limit, since.as_deref())
        .await
        .api()?;
    let total = state
        .store
        .count_plugin_logs_by_session(&id, session, since.as_deref())
        .await
        .api()?;
    let summaries = state
        .store
        .plugin_log_sessions(&id, PLUGIN_LOG_SESSION_LIMIT, since.as_deref())
        .await
        .api()?;
    let sessions: Vec<PluginLogSession> = summaries
        .sessions
        .into_iter()
        .map(|row| PluginLogSession {
            id: row.session_id,
            title: row.title,
            count: row.total,
        })
        .collect();
    Ok(Json(json!({
        "id": id,
        "entries": entries,
        "total": total,
        "sessions": sessions,
    })))
}

/// `GET /api/plugins/{id}/logs/sessions?since=`：按会话汇总该插件的日志。
///
/// 返回 `{id, sessions:[{sessionId, title, total, warn, error, firstAt, lastAt}], orphan}`
/// ——`sessions` 按最近一条日志倒序，最多 20 个；`session_id` 缺失的历史日志与
/// 加载期钩子的日志归到 `orphan`（`{total, warn, error}`），**单独聚合、不占
/// `sessions` 的名额**，所以会话再多也不会把它截掉。`since` 同时收窄两组。
/// `title` 优先取会话标题，会话已删除或没标题时回落 id 前 12 个字符。插件不存在时
/// 404，和 `/logs` 一致。
async fn plugin_log_sessions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<PluginLogSessionsQuery>,
) -> ApiResult<Json<Value>> {
    let _ = plugins_bridge::get(&state.plugins, &id).await.api()?;
    let since = log_since(query.since)?;
    let rows = state
        .store
        .plugin_log_sessions(&id, PLUGIN_LOG_SESSION_LIMIT, since.as_deref())
        .await
        .api()?;
    Ok(Json(json!({
        "id": id,
        "sessions": rows.sessions,
        "orphan": rows.orphan,
    })))
}

/// `DELETE /api/plugins/{id}/logs`：清空该插件的日志，返回 `{id, removed}`。
///
/// 日志是插件输出，不是账本，所以允许删除；删完的 `total` 归零，历史不补写。
async fn clear_plugin_logs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = plugins_bridge::get(&state.plugins, &id).await.api()?;
    let removed = state.store.clear_plugin_logs(&id).await.api()?;
    Ok(Json(json!({ "id": id, "removed": removed })))
}

/// `GET /api/plugins/log-counts?sessionId=&since=`：`{counts: {pluginId: n}}`，没有日志
/// 的插件不出现。
///
/// 列表页用一次请求就能在每个插件卡上标出「有 3 条日志」，不必逐个插件再查。
/// 带 `sessionId` 时只数该回合写的日志（徽标随会话筛选一起变）；`since` 同理。
async fn plugin_log_counts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PluginLogCountsQuery>,
) -> ApiResult<Json<Value>> {
    let session = log_session(query.session_id.as_deref());
    let since = log_since(query.since)?;
    let counts = if session.is_some() {
        state
            .store
            .plugin_log_counts_by_session(session, since.as_deref())
            .await
    } else {
        state.store.plugin_log_counts(since.as_deref()).await
    }
    .api()?;
    Ok(Json(json!({ "counts": counts })))
}

/// 插件被 `blocked` 时不给页面：409（资源在，但当前状态与请求冲突）。
async fn ensure_pages_available(state: &AppState, id: &str) -> ApiResult<()> {
    let info = plugins_bridge::get(&state.plugins, id).await.api()?;
    if info.status != "blocked" {
        return Ok(());
    }
    Err(ApiError::conflict(format!(
        "插件 `{id}` 需要授权后才能访问页面：{}",
        info.last_error
            .unwrap_or_else(|| "在「插件」页的能力授权里勾选".to_string())
    )))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookTryBody {
    /// 手填 JSON：最高优先级，原样发送（和 `--payload` 一致）。
    #[serde(default)]
    pub payload: Option<Value>,
    /// 从审计记录取样：`approval_events.id`（和 `--from-audit` 一致）。
    #[serde(default)]
    pub from_audit_id: Option<i64>,
    /// 从会话取样：会话 id（和 `--from-session` 一致）。
    #[serde(default)]
    pub from_session_id: Option<String>,
    /// 只和 `fromSessionId` 一起用：挑哪个工具（缺省取最近一次任意工具调用）。
    #[serde(default)]
    pub tool_name: Option<String>,
}

impl HookTryBody {
    /// 三种来源在此收成一个请求结构；互斥校验在 `lumen_agent::hooks` 里。
    fn sample_request(self) -> lumen_agent::hooks::SampleRequest {
        lumen_agent::hooks::SampleRequest {
            payload: self.payload,
            from_audit: self.from_audit_id,
            from_session: self.from_session_id,
            tool: self.tool_name,
        }
    }
}

/// 列出插件声明的钩子：`{id, hooks: [{name, label, title, kind, description, reads, writes}]}`。
///
/// 只读清单（和「是否已加载 / 已启用」无关），顺序与清单一致；重复名只留第一条。
/// `label` 是 `title` 的旧名（0.34 之前只有这两个字段），保留给老客户端。
async fn list_plugin_hooks(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let manifest = plugin_manifest(&state, &id)?;
    let mut names: Vec<String> = Vec::new();
    for name in manifest.hook_names() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let hooks: Vec<Value> = names
        .iter()
        .map(|name| {
            let entry = manifest
                .hook(name)
                .map(HookEntry::from_decl)
                .unwrap_or_else(|| HookEntry::named(name.clone()));
            let mut value = entry.to_detail_json();
            if let Some(object) = value.as_object_mut() {
                object.insert("label".to_string(), json!(entry.label()));
            }
            value
        })
        .collect();
    Ok(Json(json!({ "id": id, "hooks": hooks })))
}

/// 试跑一次钩子：构造（或接收）payload、真的执行 wasm，把结果原样摊给作者。
///
/// - 未知钩子点 / 插件没有声明这个钩子 → 400；
/// - 插件调用失败（未加载、超时、返回非法 JSON）→ 200 且 `allowed: true`，
///   与运行时「失败即放行」一致，原因放在 `error`；
/// - `raw` 是插件返回的 JSON 文本，截断到 2000 字符。
async fn try_plugin_hook(
    State(state): State<Arc<AppState>>,
    Path((id, point)): Path<(String, String)>,
    body: Option<Json<HookTryBody>>,
) -> ApiResult<Json<Value>> {
    let manifest = plugin_manifest(&state, &id)?;
    let parsed = HookPoint::parse(&point).ok_or_else(|| {
        ApiError::bad_request(format!("未知钩子点 `{point}`；可用：{}", HookPoint::list()))
    })?;
    if !manifest.hook_subscribed(parsed.as_str()) {
        return Err(ApiError::bad_request(missing_hook_message(
            &manifest,
            parsed.as_str(),
        )));
    }
    // 取样：手填 JSON > 审计记录 > 会话历史 > 默认载荷（三者互斥，见 SampleRequest::validate）。
    // 取样只读库，不写审计、不执行工具——试跑依旧只回答「这段代码拿到这份载荷会怎么判」。
    let request = body
        .map(|Json(body)| body.sample_request())
        .unwrap_or_default();
    let sampled = lumen_agent::hooks::sample(Some(&state.store), parsed, request)
        .await
        .map_err(ApiError::bad_request)?;
    let args = sampled.payload;

    let started = std::time::Instant::now();
    let host = state.plugins.clone();
    let plugin_id = manifest.id.clone();
    let hook = parsed.as_str().to_string();
    // call_hook 是同步的（内部有 8.5s 硬超时）；放到阻塞线程池，别占住 async worker。
    let call = tokio::task::spawn_blocking(move || host.call_hook(&plugin_id, &hook, args));
    let outcome = match tokio::time::timeout(std::time::Duration::from_secs(10), call).await {
        Ok(Ok(result)) => result.map_err(|err| err.to_string()),
        Ok(Err(join)) => Err(format!("插件调用线程失败：{join}")),
        Err(_) => Err("插件调用超时（10 秒）".to_string()),
    };
    let latency = started.elapsed().as_millis() as u64;

    let (allowed, denied_by, reason, raw, error) = match outcome {
        Ok(value) => {
            let denied = value.get("action").and_then(Value::as_str).map(str::trim) == Some("deny");
            let reason = if denied {
                value
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
            let raw = serde_json::to_string(&value).unwrap_or_default();
            (
                !denied,
                denied.then(|| manifest.id.clone()),
                reason,
                Some(truncate_chars(&raw, 2000)),
                None,
            )
        }
        Err(message) => (true, None, None, None, Some(message)),
    };
    Ok(Json(json!({
        "plugin": manifest.id,
        "point": parsed.as_str(),
        "allowed": allowed,
        "deniedBy": denied_by,
        "reason": reason,
        "latencyMs": latency,
        "raw": raw,
        "error": error,
        // 这次试跑用的是哪种载荷、长什么样（脱敏后）：前端与 CLI 都靠它说清「重放的是哪条」。
        "source": sampled.source.as_str(),
        "payloadPreview": sampled.preview,
        "payloadNote": sampled.note,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookCallsQuery {
    /// 会话 id（页面只用「当前会话」，不接受任意输入框）。
    pub session_id: String,
    /// 最多几条，默认 5，夹到 1..=20。
    #[serde(default)]
    pub limit: Option<usize>,
}

/// 会话里最近几次工具调用，按工具名去重、保留最新一次。
///
/// 给「试跑」的取样选择用：契约只带 `toolName`，所以按工具去重后「点哪条 = 重放哪条」。
/// 只读消息表；参数预览和试跑同一套脱敏规则，截到 300 字符。
async fn list_hook_calls(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HookCallsQuery>,
) -> ApiResult<Json<Value>> {
    if query.session_id.trim().is_empty() {
        return Err(ApiError::bad_request("sessionId 不能为空"));
    }
    let limit = query.limit.unwrap_or(5).clamp(1, 20);
    let calls = lumen_agent::hooks::recent_tool_calls(&state.store, &query.session_id, limit)
        .await
        .map_err(ApiError::bad_request)?;
    let items: Vec<Value> = calls
        .iter()
        .map(|hit| {
            json!({
                "tool": hit.tool,
                "callId": hit.call_id,
                "messageSeq": hit.message_seq,
                "at": hit.at,
                "preview": hit.preview(),
            })
        })
        .collect();
    Ok(Json(
        json!({ "sessionId": query.session_id, "calls": items }),
    ))
}

/// 插件没有声明该钩子时的 400 文案（与 `call_hook` 的说法一致）。
fn missing_hook_message(manifest: &lumen_plugins::PluginManifest, hook: &str) -> String {
    let declared = manifest.hook_names();
    let declared = if declared.is_empty() {
        "（无）".to_string()
    } else {
        declared.join(" / ")
    };
    format!(
        "插件 `{}` 没有声明钩子 `{hook}`；已声明：{declared}",
        manifest.id
    )
}

/// 按字符截断，超了补省略号。
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportQuery {
    /// 是否把密钥类配置一起导出（默认不带，导入时保留本机原值）
    #[serde(default)]
    pub secrets: bool,
}

/// 导出插件状态：启用与否 + 配置（密钥默认抹掉，只留 `redacted` 名单）。
async fn export_plugins(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ExportQuery>,
) -> ApiResult<Json<Value>> {
    let plugins = state.plugins.list().await.api()?;
    let bundle = lumen_plugins::bundle::export(&state.plugins, &plugins, query.secrets).api()?;
    Ok(Json(bundle))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBody {
    pub bundle: Value,
    #[serde(default)]
    pub dry_run: bool,
}

/// 导入插件状态：只对齐已安装插件，版本不一致的跳过而不是硬装。
async fn import_plugins(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImportBody>,
) -> ApiResult<Json<Value>> {
    let report = lumen_plugins::bundle::import(&state.plugins, &body.bundle, body.dry_run)
        .await
        .api()?;
    Ok(Json(report.to_json()))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBody {
    #[serde(default)]
    pub values: Value,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackBody {
    #[serde(default)]
    pub file: String,
}

/// 读取插件声明的配置项与当前取值（密钥类字段只回 `hasValue`）。
async fn get_plugin_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let manifest = plugin_manifest(&state, &id)?;
    let stored = lumen_plugins::manifest::load_values(&state.config.data_dir, &id).api()?;
    let mut values = serde_json::Map::new();
    let mut fields = Vec::new();
    for field in &manifest.config {
        let current = stored
            .get(&field.key)
            .cloned()
            .unwrap_or_else(|| field.default_value());
        // 新 kind 的元数据：前端据此选控件、显示上限（老 kind 这里是 null）。
        let max_chars = if field.kind == "text" {
            json!(field.text_limit())
        } else {
            Value::Null
        };
        // `json` 和它的两个受限别名 `dict` / `list` 共用 `max_bytes`；
        // `kind` 原样回声明名，前端才能标出「dict / list（AstrBot 兼容写法）」。
        let max_bytes = if field.is_json_family() {
            json!(field.json_limit())
        } else {
            Value::Null
        };
        fields.push(json!({
            "key": field.key,
            "kind": field.kind,
            "label": field.display(),
            "description": field.description,
            "options": field.options,
            "secret": field.secret,
            "default": field.default_value(),
            "min": field.min,
            "max": field.max,
            "maxChars": max_chars,
            "maxBytes": max_bytes,
            "hasValue": !matches!(&current, Value::Null)
                && !(current.as_str() == Some("") ),
        }));
        if field.secret {
            // 密钥不回显：只告诉前端「已经填过」
            continue;
        }
        values.insert(field.key.clone(), current);
    }
    Ok(Json(
        json!({ "id": id, "fields": fields, "values": values }),
    ))
}

/// 保存插件配置：按清单校验类型、枚举、边界与文件路径，合并默认值后原子落盘。
async fn put_plugin_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ConfigBody>,
) -> ApiResult<Json<Value>> {
    let manifest = plugin_manifest(&state, &id)?;
    // `file` 字段要查「在插件目录里存在、是文件、没越界、没超限」，所以把真实目录传下去。
    // 用请求里的 id（`plugin_manifest` 已经过字符白名单）而不是清单自称的 id：清单是插件写的，
    // 目录是我们读它的那一个。
    let dir = state.config.plugins_dir.join(&id);
    let merged = lumen_plugins::manifest::save_values_in(
        &state.config.data_dir,
        &dir,
        &manifest,
        &body.values,
    )
    .api()?;
    Ok(Json(json!({ "id": id, "values": merged })))
}

/// 列出配置的历史版本（新 → 旧）：时间、文件名、当时的键、相对上一版变化了哪些键。
async fn get_config_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    plugin_manifest(&state, &id)?;
    let versions = config_history::list_versions(&state.config.data_dir, &id).api()?;
    Ok(Json(json!({ "id": id, "versions": versions })))
}

/// 读某一版历史配置。密钥掩码成 `••••`，与 `GET /config` 的口径一致。
async fn get_config_version(
    State(state): State<Arc<AppState>>,
    Path((id, file)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let manifest = plugin_manifest(&state, &id)?;
    let snapshot = config_history::read_version(&state.config.data_dir, &id, &file).api()?;
    let saved_at = snapshot.get("savedAt").cloned().unwrap_or(Value::Null);
    let values = snapshot.get("values").cloned().unwrap_or_else(|| json!({}));
    Ok(Json(json!({
        "id": id,
        "file": file,
        "savedAt": saved_at,
        "values": mask_secrets(&manifest, &values),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffQuery {
    /// 对照方：某份快照的文件名，或 `current`（本机当前配置，缺省）。
    #[serde(default)]
    pub against: Option<String>,
}

/// 某一版配置改了什么：`?against=current`（缺省）比本机当前配置，`?against=<文件>`
/// 比另一份快照。逐键给出 `before` / `after`（`None` = 那一版没有这个键），密钥掩码成 `••••`。
///
/// 方向恒按时间：`before` 来自较旧的一侧、`after` 来自较新的一侧；响应里的 `file` 跟着
/// 请求路径走、`other` 跟着 `against` 走，所以前端不用自己判断谁新谁旧。
async fn get_config_diff(
    State(state): State<Arc<AppState>>,
    Path((id, file)): Path<(String, String)>,
    Query(query): Query<DiffQuery>,
) -> ApiResult<Json<Value>> {
    // 插件不存在 → 404；路径里的文件名不合规 → 400。
    let manifest = plugin_manifest(&state, &id)?;
    let file = file.trim().to_string();
    if !config_history::is_diff_file_name(&file) {
        return Err(ApiError::bad_request(format!(
            "非法的历史版本文件名 `{file}`"
        )));
    }
    let data_dir = &state.config.data_dir;
    let versions = config_history::list_versions(data_dir, &id).api()?;
    let position = |name: &str| versions.iter().position(|version| version.file == name);
    let Some(file_index) = position(&file) else {
        return Err(ApiError::not_found(format!(
            "插件 `{id}` 没有历史版本 `{file}`"
        )));
    };

    let against = query
        .against
        .as_deref()
        .unwrap_or(config_history::CURRENT_LABEL)
        .trim()
        .to_string();
    let secret_keys: Vec<String> = manifest
        .config
        .iter()
        .filter(|field| field.secret)
        .map(|field| field.key.clone())
        .collect();

    let mut diff = if against == config_history::CURRENT_LABEL {
        // 当前配置读的是磁盘上的真值（可能被手改过），不是「最新快照」。
        let current = lumen_plugins::manifest::load_values(data_dir, &id).api()?;
        config_history::diff_against_current_with_secrets(
            data_dir,
            &id,
            &file,
            &current,
            &secret_keys,
        )
        .api()?
    } else {
        let Some(against_index) = position(&against) else {
            return Err(ApiError::bad_request(format!(
                "没有历史版本 `{against}`：`against` 只能是 `current` 或某一份快照的文件名"
            )));
        };
        // 列表新 → 旧：下标小的更新。
        if file_index < against_index {
            config_history::diff_versions_with_secrets(data_dir, &id, &against, &file, &secret_keys)
                .api()?
        } else {
            config_history::diff_versions_with_secrets(data_dir, &id, &file, &against, &secret_keys)
                .api()?
        }
    };
    // 标签跟着请求走：file 是路径里那一版，other 是对照方。
    diff.file = file;
    diff.other = against;
    Ok(Json(json!({ "plugin": id, "diff": diff })))
}

/// 回滚到某一版：写回旧值并再记一条快照，返回合并默认值后的新取值。
async fn rollback_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<RollbackBody>,
) -> ApiResult<Json<Value>> {
    let manifest = plugin_manifest(&state, &id)?;
    let (values, saved_at) =
        config_history::rollback(&state.config.data_dir, &manifest, &id, &body.file).api()?;
    Ok(Json(json!({
        "id": id,
        "values": mask_secrets(&manifest, &values),
        "savedAt": saved_at,
    })))
}

/// 历史快照里存的是密钥原值（回滚必须写回），对外响应统一掩码。
fn mask_secrets(manifest: &lumen_plugins::PluginManifest, values: &Value) -> Value {
    let mut masked = values.as_object().cloned().unwrap_or_default();
    for field in &manifest.config {
        if field.secret && masked.contains_key(&field.key) {
            masked.insert(field.key.clone(), json!("••••"));
        }
    }
    Value::Object(masked)
}

/// 从插件目录读出清单；插件不存在时给出与其它接口一致的 404。
fn plugin_manifest(state: &AppState, id: &str) -> ApiResult<lumen_plugins::PluginManifest> {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ApiError::bad_request(format!("插件 id `{id}` 不合法")));
    }
    let dir = state.config.plugins_dir.join(id);
    if !dir.join("plugin.toml").is_file() {
        return Err(ApiError::not_found(format!("插件 `{id}` 不存在")));
    }
    lumen_plugins::PluginManifest::from_dir(&dir).api()
}

async fn scan_plugins(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<PluginInfo>>> {
    let plugins = plugins_bridge::scan(&state.plugins).await.api()?;
    Ok(Json(plugins))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateBody {
    #[serde(default)]
    pub dir: Option<String>,
}

/// 插件清单体检：只读目录，不安装、不写库，与界面上的「体检」按钮同一个实现。
///
/// 有 Error 级问题也返回 200（`ok: false`），这样前端能一次把问题列全；
/// 只有「目录根本不存在」才是请求错误 400。
async fn validate_plugin_dir(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ValidateBody>,
) -> ApiResult<Json<Value>> {
    let raw = util::required(body.dir.as_deref(), "dir")?;
    let path = PathBuf::from(&raw);
    let path = if path.is_absolute() {
        path
    } else {
        state.config.data_dir.join(path)
    };
    let report = lumen_plugins::lint::lint_dir(&path).api()?;
    Ok(Json(report.to_json()))
}

async fn install_plugin(
    State(state): State<Arc<AppState>>,
    Json(body): Json<InstallBody>,
) -> ApiResult<Json<PluginInfo>> {
    let raw = util::required(body.path.as_deref(), "path")?;
    let path = PathBuf::from(&raw);
    let path = if path.is_absolute() {
        path
    } else {
        state.config.plugins_dir.join(path)
    };
    if !path.exists() {
        return Err(ApiError::bad_request(format!(
            "插件路径不存在：{}",
            path.display()
        )));
    }
    let plugin = plugins_bridge::install(&state.plugins, &path).await.api()?;
    Ok(Json(plugin))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOrderBody {
    /// 仓库目录（含 index.json）、单个插件目录，或 http(s) 索引地址；留空则看本机已装的这批。
    #[serde(default)]
    pub repo: Option<String>,
}

/// `POST /api/plugins/install-order`：预览「按什么顺序装」。
///
/// 返回 `{order, missing, errors}`：`order` 里被依赖的插件在前；`missing` 是连
/// 候选集合也补不上的依赖（带当前版本）；`errors` 是人类可读的失败原因（缺失依赖 /
/// 版本不满足 / 环，环会给出闭环路径如 `a → b → a`）。
async fn install_order(
    State(state): State<Arc<AppState>>,
    Json(body): Json<InstallOrderBody>,
) -> ApiResult<Json<Value>> {
    let raw_repo = body.repo.as_deref().unwrap_or_default().trim().to_string();
    let installed = installed_versions(&state).await;
    let nodes = if crate::market_remote::is_remote(&raw_repo) {
        let (_, index) = crate::market_remote::fetch_index(&raw_repo).await?;
        lumen_plugins::registry::dependency_nodes(&index.plugins)
    } else if raw_repo.is_empty() {
        installed_nodes(&state).await?
    } else {
        let dir = market_repo(&state, body.repo.as_deref())?;
        local_nodes(&dir)?
    };
    Ok(Json(install_order_payload(&nodes, &installed)))
}

/// 本机已装插件的排序输入（按目录里的清单读，读不到就跳过）。
async fn installed_nodes(state: &AppState) -> Result<Vec<lumen_plugins::DependencyNode>, ApiError> {
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    Ok(plugins
        .iter()
        .filter_map(|plugin| {
            lumen_plugins::PluginManifest::from_dir(FsPath::new(&plugin.path)).ok()
        })
        .map(|m| (m.id, m.version, m.dependencies))
        .collect())
}

/// 本地目录的排序输入：单个插件目录直接用清单；仓库目录逐个读清单（索引可能过期）。
fn local_nodes(dir: &FsPath) -> Result<Vec<lumen_plugins::DependencyNode>, ApiError> {
    if dir.join("plugin.toml").is_file() {
        let manifest = lumen_plugins::PluginManifest::from_dir(dir).api()?;
        return Ok(vec![(manifest.id, manifest.version, manifest.dependencies)]);
    }
    let index = lumen_plugins::registry::RegistryIndex::load(dir).api()?;
    Ok(index
        .plugins
        .iter()
        .map(
            |entry| match lumen_plugins::PluginManifest::from_dir(&entry.dir(dir)) {
                Ok(manifest) => (manifest.id, manifest.version, manifest.dependencies),
                Err(_) => (
                    entry.id.clone(),
                    entry.version.clone(),
                    entry.dependencies.clone(),
                ),
            },
        )
        .collect())
}

/// 组装 install-order 的响应体。
///
/// 排序时把「已装但不在候选里」的插件补成无依赖节点，免得已装依赖被当成缺失；
/// 输出顺序再过滤回候选集合。
fn install_order_payload(
    nodes: &[lumen_plugins::DependencyNode],
    installed: &HashMap<String, String>,
) -> Value {
    let candidates: BTreeSet<&str> = nodes.iter().map(|(id, _, _)| id.as_str()).collect();
    let mut graph: Vec<lumen_plugins::DependencyNode> = nodes.to_vec();
    for (id, version) in installed {
        if !candidates.contains(id.as_str()) {
            graph.push((id.clone(), version.clone(), BTreeMap::new()));
        }
    }
    let (order, mut errors) = match lumen_plugins::registry::resolve_order_nodes(&graph) {
        Ok(order) => (order, Vec::new()),
        // 环在这里换一种措辞：「检测到依赖环：a → b → a」比「依赖成环」更像一句给人看的话。
        // 排序器仍然按老文案产出环（测试钉着它），所以先滤掉再按图补一遍。
        Err(errors) => (
            Vec::new(),
            errors
                .into_iter()
                .filter(|line| !line.starts_with("依赖成环："))
                .collect::<Vec<String>>(),
        ),
    };
    for cycle in &lumen_plugins::registry::dependency_graph_nodes(&graph).cycles {
        errors.push(lumen_plugins::registry::cycle_message(cycle));
    }
    let order: Vec<String> = order
        .into_iter()
        .filter(|id| candidates.contains(id.as_str()))
        .collect();

    let mut available: BTreeMap<String, String> = installed
        .iter()
        .map(|(id, version)| (id.clone(), version.clone()))
        .collect();
    for (id, version, _) in nodes {
        available.insert(id.clone(), version.clone());
    }
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for (id, _, deps) in nodes {
        for (key, constraint) in deps {
            let satisfied = available
                .get(key)
                .map(|version| lumen_plugins::registry::satisfies(version, constraint))
                .unwrap_or(false);
            if satisfied {
                continue;
            }
            let gap = lumen_plugins::registry::DependencyGap {
                key: key.clone(),
                constraint: constraint.trim().to_string(),
                installed: available.get(key).cloned(),
            };
            missing.insert(format!("`{id}` 需要 {}", gap.line()));
        }
    }
    json!({
        "order": order,
        "missing": missing.into_iter().collect::<Vec<_>>(),
        "errors": errors,
    })
}

/// 仓库条目声明的依赖里，本机满足不了的那些（`base-tools >=0.2.0（当前未安装）`）。
fn entry_missing_dependencies(
    entry: &lumen_plugins::RegistryEntry,
    installed: &HashMap<String, String>,
) -> Vec<String> {
    entry
        .dependencies
        .iter()
        .filter(|(key, constraint)| {
            installed
                .get(key.as_str())
                .map(|version| lumen_plugins::registry::satisfies(version, constraint))
                != Some(true)
        })
        .map(|(key, constraint)| {
            lumen_plugins::registry::DependencyGap {
                key: key.clone(),
                constraint: constraint.trim().to_string(),
                installed: installed.get(key.as_str()).cloned(),
            }
            .line()
        })
        .collect()
}

/// 插件安装目录（规范化后），用于读取清单与页面文件。
async fn plugin_dir(state: &AppState, id: &str) -> Result<PathBuf, ApiError> {
    let info = state.plugins.get(id).await.api()?;
    std::fs::canonicalize(&info.path)
        .map_err(|e| ApiError::not_found(format!("插件目录不可用：{e}")))
}

/// 列出插件声明的页面（标题 + 名字），前端据此渲染入口。
async fn list_plugin_pages(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    ensure_pages_available(&state, &id).await?;
    let manifest = plugin_manifest(&state, &id)?;
    let pages: Vec<Value> = manifest
        .pages
        .iter()
        .map(|page| {
            json!({
                "name": page.name,
                "title": page.title,
                "entry": page.entry,
                "actions": page.actions,
                "confirm": page.confirm,
            })
        })
        .collect();
    Ok(Json(json!({ "id": id, "pages": pages })))
}

/// 返回插件页面的 html。宿主给它加 `sandbox` CSP：页面跑在自己的不透明源里，
/// 拿不到宿主的 DOM / Cookie / 接口；要用数据只能走 iframe 的 postMessage 桥。
async fn serve_plugin_page(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult<axum::response::Response> {
    ensure_pages_available(&state, &id).await?;
    let manifest = plugin_manifest(&state, &id)?;
    let dir = plugin_dir(&state, &id).await?;
    let page = manifest
        .pages
        .iter()
        .find(|page| page.name == name)
        .ok_or_else(|| ApiError::not_found(format!("插件 `{id}` 没有页面 `{name}`")))?;
    let path = dir.join(&page.entry);
    let canonical = path
        .canonicalize()
        .map_err(|e| ApiError::not_found(format!("页面文件不可用：{e}")))?;
    if !canonical.starts_with(&dir) {
        return Err(ApiError::bad_request("页面路径越出了插件目录"));
    }
    let meta = std::fs::metadata(&canonical)
        .map_err(|e| ApiError::not_found(format!("页面文件不可用：{e}")))?;
    if meta.len() > lumen_plugins::manifest::MAX_PAGE_BYTES {
        return Err(ApiError::bad_request(format!(
            "页面超过 {} KB 上限",
            lumen_plugins::manifest::MAX_PAGE_BYTES / 1024
        )));
    }
    let html =
        std::fs::read(&canonical).map_err(|e| ApiError::internal(format!("读取页面失败：{e}")))?;
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "sandbox allow-scripts; default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:",
        ),
    ];
    Ok((headers, html).into_response())
}

/// `POST /api/plugins/{id}/pages/{name}/actions/{tool}` 的请求体。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageActionBody {
    /// 工具参数，缺省按 `{}` 处理；只接受 JSON 对象。
    #[serde(default)]
    args: Value,
    /// 这次调用属于哪个回合：只影响审计与插件日志的 `session_id`。
    #[serde(default)]
    session_id: Option<String>,
}

/// `POST /api/plugins/{id}/pages/{name}/actions/{tool}/confirm` 的请求体。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageActionConfirmBody {
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    approve: Option<bool>,
}

/// 待确认动作的存活时间与内存上限。令牌只存在内存里：进程重启后未确认的动作自然作废。
const PAGE_APPROVAL_TTL_SECS: u64 = 120;
const PAGE_APPROVAL_TTL: Duration = Duration::from_secs(PAGE_APPROVAL_TTL_SECS);
const PAGE_APPROVAL_TTL_MS: u64 = PAGE_APPROVAL_TTL_SECS * 1_000;
const PAGE_APPROVAL_MAX: usize = 50;

/// 已发出去、等宿主界面确认的一次页面动作。
struct PendingPageAction {
    plugin: String,
    page: String,
    tool: String,
    args: Value,
    session: Option<String>,
    created: Instant,
    /// 集成测试用的过期标记；生产路径永远为 `false`。
    expired: bool,
}

fn pending_page_actions() -> &'static Mutex<HashMap<String, PendingPageAction>> {
    static PENDING: OnceLock<Mutex<HashMap<String, PendingPageAction>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_pending() -> std::sync::MutexGuard<'static, HashMap<String, PendingPageAction>> {
    pending_page_actions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 页面动作一次性令牌的 id 前缀（`ids::prefixed("pa")` → `pa_<uuid>`）。
pub(crate) const PAGE_ACTION_PREFIX: &str = "pa_";

/// 判断一个待确认 id 是不是页面动作：统一裁决端点靠前缀分流，不去查两张表。
pub(crate) fn is_page_action_id(approval_id: &str) -> bool {
    approval_id.starts_with(PAGE_ACTION_PREFIX)
}

/// 已经被**统一 resolve 端点**吃掉的令牌（值是一次性用的时刻）。
///
/// 只为了区分两种「令牌不在了」：没发过（旧 confirm 回 400，本仓既有测试钉着）与
/// 「统一端点已经裁决过了」（旧 confirm 回 410，与契约一致）。
const RESOLVED_MARK_TTL: Duration = Duration::from_secs(300);
const RESOLVED_MARK_MAX: usize = 256;

fn resolved_marks() -> &'static Mutex<HashMap<String, Instant>> {
    static MARKS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    MARKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 记一笔「这个令牌已被统一端点用掉」，顺手清掉过老的标记。
pub(crate) fn mark_resolved(approval_id: &str) {
    let now = Instant::now();
    let mut marks = resolved_marks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    marks.retain(|_, at| now.saturating_duration_since(*at) < RESOLVED_MARK_TTL);
    if marks.len() >= RESOLVED_MARK_MAX {
        marks.clear();
    }
    marks.insert(approval_id.to_string(), now);
}

/// 取走（并消费）一条标记：同一次「已裁决」只报一次 410。
pub(crate) fn take_resolved_mark(approval_id: &str) -> bool {
    let now = Instant::now();
    let mut marks = resolved_marks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    marks.retain(|_, at| now.saturating_duration_since(*at) < RESOLVED_MARK_TTL);
    marks.remove(approval_id).is_some()
}

/// 待确认页面动作的只读快照，给宿主账本（`GET /api/plugins/page-actions/pending`）
/// 与统一收件箱（`GET /api/approvals/inbox`）共用。
///
/// 每项都算好 `remainingMs`（过期项为 0）以及 `createdAt` / `expiresAt`（按 `created`
/// 反推的墙钟时间）；按 `created` 升序，最老的在最前面。**不删除过期项**：GET 不改状态，
/// 清理只发生在发令牌（容量满时）与 confirm / cancel 两条路径上。
pub(crate) fn page_actions_snapshot() -> Vec<Value> {
    let now = Instant::now();
    let wall = Utc::now();
    let mut rows: Vec<(Instant, Value)> = {
        let pending = lock_pending();
        pending
            .iter()
            .map(|(id, item)| {
                let age_ms = now.saturating_duration_since(item.created).as_millis() as u64;
                let remaining_ms = PAGE_APPROVAL_TTL_MS.saturating_sub(age_ms);
                let created_at = wall - chrono::Duration::milliseconds(age_ms as i64);
                let expires_at =
                    created_at + chrono::Duration::milliseconds(PAGE_APPROVAL_TTL_MS as i64);
                (
                    item.created,
                    json!({
                        "id": id,
                        "plugin": item.plugin,
                        "page": item.page,
                        "tool": item.tool,
                        "sessionId": item.session,
                        "args": item.args,
                        "ageMs": age_ms,
                        // 常量 0：过期项留在列表里，但不会再显示负数倒计时。
                        "remainingMs": if item.expired { 0 } else { remaining_ms },
                        "createdAt": created_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                        "expiresAt": expires_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                    }),
                )
            })
            .collect()
    };
    rows.sort_by_key(|(created, _)| *created);
    rows.into_iter().map(|(_, row)| row).collect()
}

/// 只给集成测试用：把指定令牌标成已过期，确认接口应回 410。只动这一条，避免影响并行测试。
#[doc(hidden)]
pub fn expire_page_approval_for_test(approval_id: &str) -> bool {
    let mut pending = lock_pending();
    match pending.get_mut(approval_id) {
        Some(item) => {
            item.expired = true;
            true
        }
        None => false,
    }
}

/// 写一条页面动作审计。`meta.source` 恒为 `page`；确认过的动作额外带 `approvalId`。
async fn record_page_action_audit(
    state: &AppState,
    plugin: &str,
    page: &str,
    tool: &str,
    action: &str,
    approval_id: Option<&str>,
    session: Option<&str>,
) {
    let mut meta = json!({"source": "page", "pluginId": plugin, "page": page});
    if let Some(approval_id) = approval_id {
        meta["approvalId"] = json!(approval_id);
    }
    let note = if action == "deny" {
        format!("插件页面动作：{page}（用户取消）")
    } else if approval_id.is_some() {
        format!("插件页面动作：{page}（已确认）")
    } else {
        format!("插件页面动作：{page}")
    };
    let mut event = lumen_store::NewAuditEvent::new("tool", format!("{plugin}:{tool}"), action)
        .note(note)
        .meta(meta.to_string());
    if let Some(session) = session {
        event = event.session(session);
    }
    if let Err(err) = state.store.record_audit(event).await {
        tracing::warn!(
            %err, plugin = %plugin, page = %page, tool = %tool,
            "写页面动作审计失败（动作本身已执行或已被取消）"
        );
    }
}

fn page_action_payload(plugin: &str, page: &str, tool: &str, output: ToolOutput) -> Value {
    let mut payload = json!({
        "plugin": plugin,
        "page": page,
        "tool": tool,
        "ok": !output.is_error,
        "content": output.content,
        "isError": output.is_error,
    });
    if let Some(display) = output.display {
        payload["display"] = display;
    }
    payload
}

/// 让插件页面执行一个动作。
///
/// 只读工具保持 0.44.0 的直接执行；非只读工具不执行，改成发一次性令牌（202），
/// 等宿主界面确认后再走 [`confirm_page_action`]。确认权只属于宿主——iframe 是插件自己的代码，
/// 它发来的任何「已确认」都不算数。
async fn call_page_action(
    State(state): State<Arc<AppState>>,
    Path((id, name, tool)): Path<(String, String, String)>,
    body: Option<Json<PageActionBody>>,
) -> ApiResult<axum::response::Response> {
    ensure_pages_available(&state, &id).await?;
    let body = body.map(|Json(body)| body).unwrap_or_default();
    let args = match body.args {
        Value::Null => json!({}),
        value if value.is_object() => value,
        _ => return Err(ApiError::bad_request("args 必须是 JSON 对象")),
    };
    let session = body
        .session_id
        .map(|session| session.trim().to_string())
        .filter(|session| !session.is_empty());

    let plugins = Arc::clone(&state.plugins);
    let (task_id, task_page, task_tool) = (id.clone(), name.clone(), tool.clone());
    let spec = tokio::task::spawn_blocking(move || {
        plugins.page_action_spec(&task_id, &task_page, &task_tool)
    })
    .await
    .map_err(|err| ApiError::internal(format!("插件页面动作线程失败：{err}")))?
    .api()?;

    if spec.needs_confirmation() {
        let approval_id = lumen_core::ids::prefixed("pa");
        {
            let mut pending = lock_pending();
            // 只有到容量上限才清过期项：提前清掉会让「过期确认」变成 400，区分不出 410。
            if pending.len() >= PAGE_APPROVAL_MAX {
                pending
                    .retain(|_, item| !item.expired && item.created.elapsed() <= PAGE_APPROVAL_TTL);
                if pending.len() >= PAGE_APPROVAL_MAX {
                    if let Some(oldest) = pending
                        .iter()
                        .min_by_key(|(_, item)| item.created)
                        .map(|(id, _)| id.clone())
                    {
                        pending.remove(&oldest);
                    }
                }
            }
            pending.insert(
                approval_id.clone(),
                PendingPageAction {
                    plugin: id.clone(),
                    page: name.clone(),
                    tool: tool.clone(),
                    args: args.clone(),
                    session: session.clone(),
                    created: Instant::now(),
                    expired: false,
                },
            );
        }
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "needsApproval": true,
                "approvalId": approval_id,
                "plugin": id,
                "page": name,
                "tool": tool,
                "args": args,
                "spec": { "name": spec.name, "description": spec.description },
                "expiresInSec": PAGE_APPROVAL_TTL_SECS,
            })),
        )
            .into_response());
    }

    let plugins = Arc::clone(&state.plugins);
    let (task_id, task_page, task_tool) = (id.clone(), name.clone(), tool.clone());
    let task_session = session.clone();
    let output = tokio::task::spawn_blocking(move || {
        plugins.call_page_action(
            &task_id,
            &task_page,
            &task_tool,
            args,
            task_session.as_deref(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("插件页面动作线程失败：{err}")))?
    .api()?;

    record_page_action_audit(&state, &id, &name, &tool, "allow", None, session.as_deref()).await;
    Ok(Json(page_action_payload(&id, &name, &tool, output)).into_response())
}

/// 页面动作的裁决方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageDecision<'a> {
    /// 允许：把一次性令牌换成一次真正执行。
    Allow,
    /// 拒绝：令牌作废。`cancel_note` 有值时按「撤回」口径写审计（撤回端点用），
    /// 没有值时按「用户取消」写（confirm 的 `approve=false` 与统一 resolve 的 deny）。
    Deny { cancel_note: Option<&'a str> },
}

/// 统一裁决页面动作时的失败原因；各调用方自己映射成 404 / 410 / 400 / 500。
#[derive(Debug)]
pub(crate) enum PageResolveError {
    /// 令牌不存在：没发过、已经用过、已经撤回，或者过期后被清掉了。
    NotFound,
    /// 令牌存在但已过期（→ 410 Gone）。
    Expired,
    /// 旧 `/confirm` 路径：令牌与路径里的插件/页面/工具不匹配（→ 400）。
    Mismatch,
    /// 令牌合法，但执行工具本身失败。
    Api(ApiError),
}

/// 裁决成功后的结果：允许（带工具输出）或拒绝。
pub(crate) enum PageResolved {
    Allowed(Value),
    Denied,
}

/// 谁在裁决：决定「令牌用掉之后旧 confirm 端点怎么回」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageOrigin {
    /// 旧 confirm 端点：令牌用掉后再来是 400（本仓既有测试钉着）。
    Confirm,
    /// 旧 cancel 端点：同上。
    Cancel,
    /// 统一 `POST /api/approvals/resolve`：令牌用掉后再来是 410，「这条已经裁决过」。
    Unified,
}

/// 页面动作的**唯一**裁决实现：旧 confirm 端点、旧 cancel 端点、统一
/// `POST /api/approvals/resolve` 都走这里，保证三处语义一致。
///
/// 令牌一次性：先摘掉再校验，无论执行成功、失败、过期还是归属不匹配都不会留下第二次机会。
/// `expect` 只给旧的 `/confirm` 路径用——它要求令牌与路径里的插件/页面/工具三者一致。
pub(crate) async fn resolve_page_action(
    state: &Arc<AppState>,
    approval_id: &str,
    decision: PageDecision<'_>,
    expect: Option<(&str, &str, &str)>,
    origin: PageOrigin,
) -> Result<PageResolved, PageResolveError> {
    let pending = {
        let mut guard = lock_pending();
        let Some(item) = guard.remove(approval_id) else {
            return Err(PageResolveError::NotFound);
        };
        if item.expired || item.created.elapsed() > PAGE_APPROVAL_TTL {
            return Err(PageResolveError::Expired);
        }
        if let Some((id, name, tool)) = expect {
            if item.plugin != id || item.page != name || item.tool != tool {
                return Err(PageResolveError::Mismatch);
            }
        }
        item
    };

    // 统一端点裁决过的令牌留一笔标记：旧 confirm 端点此时回 410「已裁决」，
    // 而不是 400「根本没这个令牌」。旧的 confirm / cancel 路径不留标记（保持 400 语义）。
    if origin == PageOrigin::Unified {
        mark_resolved(approval_id);
    }

    if let PageDecision::Deny { cancel_note } = decision {
        match cancel_note {
            Some(note) => {
                record_page_action_cancel_audit(state, approval_id, &pending, Some(note)).await
            }
            None => {
                record_page_action_audit(
                    state,
                    &pending.plugin,
                    &pending.page,
                    &pending.tool,
                    "deny",
                    Some(approval_id),
                    pending.session.as_deref(),
                )
                .await
            }
        }
        return Ok(PageResolved::Denied);
    }

    let plugins = Arc::clone(&state.plugins);
    let (task_id, task_page, task_tool) = (
        pending.plugin.clone(),
        pending.page.clone(),
        pending.tool.clone(),
    );
    let task_session = pending.session.clone();
    let output = tokio::task::spawn_blocking(move || {
        plugins.call_page_action_confirmed(
            &task_id,
            &task_page,
            &task_tool,
            pending.args,
            task_session.as_deref(),
        )
    })
    .await
    .map_err(|err| {
        PageResolveError::Api(ApiError::internal(format!("插件页面动作线程失败：{err}")))
    })?
    .api()
    .map_err(PageResolveError::Api)?;

    let payload = page_action_payload(&pending.plugin, &pending.page, &pending.tool, output);
    let session = pending.session.as_deref();
    record_page_action_audit(
        state,
        &pending.plugin,
        &pending.page,
        &pending.tool,
        "allow",
        Some(approval_id),
        session,
    )
    .await;
    Ok(PageResolved::Allowed(payload))
}

/// 确认（或取消）一个待执行的页面动作（旧端点，语义与统一 resolve 一致）。
async fn confirm_page_action(
    State(state): State<Arc<AppState>>,
    Path((id, name, tool)): Path<(String, String, String)>,
    body: Option<Json<PageActionConfirmBody>>,
) -> ApiResult<axum::response::Response> {
    ensure_pages_available(&state, &id).await?;
    let body = body.map(|Json(body)| body).unwrap_or_default();
    let approval_id = body
        .approval_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::bad_request("approvalId 不能为空"))?
        .to_string();
    let approve = body
        .approve
        .ok_or_else(|| ApiError::bad_request("approve 不能为空"))?;

    let decision = if approve {
        PageDecision::Allow
    } else {
        PageDecision::Deny { cancel_note: None }
    };
    match resolve_page_action(
        &state,
        &approval_id,
        decision,
        Some((&id, &name, &tool)),
        PageOrigin::Confirm,
    )
    .await
    {
        Ok(PageResolved::Allowed(payload)) => Ok(Json(payload).into_response()),
        Ok(PageResolved::Denied) => {
            Ok(Json(json!({ "ok": false, "cancelled": true })).into_response())
        }
        // 已经被统一 resolve 端点用掉的令牌：回 410，让旧客户端知道「这条已经裁决过」。
        Err(PageResolveError::NotFound) if take_resolved_mark(&approval_id) => Ok((
            StatusCode::GONE,
            Json(json!({
                "error": "这条待确认已经裁决过，令牌已作废",
                "code": "gone",
            })),
        )
            .into_response()),
        Err(PageResolveError::NotFound) => Err(ApiError::bad_request("确认令牌不存在或已被使用")),
        Err(PageResolveError::Expired) => Ok((
            StatusCode::GONE,
            Json(json!({ "error": "确认已过期，请重新触发", "code": "gone" })),
        )
            .into_response()),
        Err(PageResolveError::Mismatch) => {
            Err(ApiError::bad_request("确认令牌与插件/页面/工具不匹配"))
        }
        Err(PageResolveError::Api(err)) => Err(err),
    }
}

/// `POST /api/plugins/page-actions/{id}/cancel` 的请求体。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageActionCancelBody {
    /// 撤回原因，接在标准文案后面进审计；缺省或空白就不加。
    #[serde(default)]
    note: Option<String>,
}

/// `GET /api/plugins/page-actions/pending`：宿主侧的待确认账本。
///
/// 纯只读：**不清过期项**。清理只发生在发令牌（容量满了才清）与 confirm / cancel 两条路径上，
/// 这样界面能看见「这条已经过期、等它自己消失」，也不会因为刷新一下列表就改变谁的 410。
async fn list_pending_page_actions() -> Json<Value> {
    // 按 created 升序：最老的在最前面，界面据此先催最该处理的那条。
    // 快照已经算好 remainingMs；这里只挑出账本对外的字段，快照里的 args 不外露。
    let items: Vec<Value> = page_actions_snapshot()
        .into_iter()
        .map(|row| {
            json!({
                "id": row["id"],
                "plugin": row["plugin"],
                "page": row["page"],
                "tool": row["tool"],
                "sessionId": row["sessionId"],
                "ageMs": row["ageMs"],
                "remainingMs": row["remainingMs"],
            })
        })
        .collect();
    Json(json!({
        "ttlMs": PAGE_APPROVAL_TTL_MS,
        "max": PAGE_APPROVAL_MAX,
        "items": items,
    }))
}

/// `POST /api/plugins/page-actions/{id}/cancel`：宿主撤回一条待确认动作。
///
/// 令牌一次性：先摘掉再校验，撤回之后 confirm 一定回 400。撤回写一条 `deny` 审计，
/// 所以「发过令牌但没执行」在账本上留痕，而不是悄悄消失。
async fn cancel_page_action(
    State(state): State<Arc<AppState>>,
    Path(approval_id): Path<String>,
    body: Option<Json<PageActionCancelBody>>,
) -> ApiResult<axum::response::Response> {
    let note = body
        .map(|Json(body)| body)
        .unwrap_or_default()
        .note
        .map(|note| note.trim().to_string())
        .filter(|note| !note.is_empty());

    let decision = PageDecision::Deny {
        cancel_note: note.as_deref(),
    };
    match resolve_page_action(&state, &approval_id, decision, None, PageOrigin::Cancel).await {
        Ok(PageResolved::Denied) => Ok(Json(json!({
            "ok": true,
            "id": approval_id,
            "cancelled": true,
        }))
        .into_response()),
        // 撤回端点不上执行路径，这里理论上到不了；到了就按内部错误如实说。
        Ok(PageResolved::Allowed(payload)) => Ok(Json(payload).into_response()),
        Err(PageResolveError::NotFound) => Err(ApiError::not_found("确认号不存在或已处理")),
        Err(PageResolveError::Expired) => Ok((
            StatusCode::GONE,
            Json(json!({
                "error": "确认号已过期",
                "code": "gone",
                "detail": null,
            })),
        )
            .into_response()),
        Err(PageResolveError::Mismatch) => Err(ApiError::bad_request("确认号与动作不匹配")),
        Err(PageResolveError::Api(err)) => Err(err),
    }
}

/// 撤回的审计：`kind=tool`、`action=deny`，`meta` 里带 `approvalId`，
/// 审计页据此把「发了令牌」和「谁撤的、什么时候撤的」对起来。
///
/// 与 confirm 路径的取消不同，这里多一个可选 `note`：宿主界面能把「换了参数重发」这类
/// 原因写进去，事后看账本才知道为什么撤。
async fn record_page_action_cancel_audit(
    state: &AppState,
    approval_id: &str,
    action: &PendingPageAction,
    note: Option<&str>,
) {
    let mut text = format!("插件页面动作：{}（已取消）", action.page);
    if let Some(note) = note {
        text.push_str(" · ");
        text.push_str(note);
    }
    let meta = json!({
        "source": "page",
        "approvalId": approval_id,
        "plugin": action.plugin,
        "page": action.page,
    });
    let mut event = lumen_store::NewAuditEvent::new(
        "tool",
        format!("{}:{}", action.plugin, action.tool),
        "deny",
    )
    .note(text)
    .meta(meta.to_string());
    if let Some(session) = action.session.as_deref() {
        event = event.session(session);
    }
    if let Err(err) = state.store.record_audit(event).await {
        tracing::warn!(
            %err, approval_id = %approval_id, plugin = %action.plugin,
            "写撤回审计失败（令牌已经作废，动作不会再执行）"
        );
    }
}

async fn set_enabled(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<EnabledBody>,
) -> ApiResult<Json<PluginInfo>> {
    let enabled = body
        .enabled
        .ok_or_else(|| ApiError::bad_request("enabled 不能为空"))?;
    let plugin = plugins_bridge::set_enabled(&state.plugins, &id, enabled)
        .await
        .api()?;
    Ok(Json(plugin))
}

async fn remove_plugin(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    plugins_bridge::remove(&state.plugins, &id).await.api()?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

async fn remove_plugin_alias(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    remove_plugin(State(state), Path(id)).await
}

async fn reload_plugins(State(state): State<Arc<AppState>>) -> ApiResult<Json<Vec<PluginInfo>>> {
    let plugins = plugins_bridge::reload(&state.plugins).await.api()?;
    Ok(Json(plugins))
}

/// 市场查询参数：仓库目录（含 `index.json`）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketQuery {
    #[serde(default)]
    repo: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketInstallBody {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    allow_hash_mismatch: Option<bool>,
    /// 允许用仓库里的更高版本覆盖本机已装版本（默认只允许同版本重装）。
    #[serde(default)]
    upgrade: bool,
    /// 连带把仓库里缺的依赖一起装（默认 false：只装这一个，保持老行为）。
    #[serde(default)]
    with_dependencies: bool,
}

fn market_repo(state: &AppState, raw: Option<&str>) -> Result<PathBuf, ApiError> {
    let raw = util::required(raw, "repo")?;
    let path = PathBuf::from(&raw);
    let path = if path.is_absolute() {
        path
    } else {
        state.config.data_dir.join(path)
    };
    if !path.is_dir() {
        return Err(ApiError::bad_request(format!(
            "插件仓库目录不存在：{}（里面应有 index.json，可用 `lumen plugin index <dir>` 生成）",
            path.display()
        )));
    }
    Ok(path)
}

/// 本机已装插件的版本表（id → 版本）。
async fn installed_versions(state: &AppState) -> HashMap<String, String> {
    state
        .plugins
        .list()
        .await
        .map(|items| {
            items
                .into_iter()
                .map(|item| (item.id, item.version))
                .collect()
        })
        .unwrap_or_default()
}

/// 条目相对本机已装版本的升级状态：`(installedVersion, hasUpdate)`。
///
/// `hasUpdate` 只在两端都是合法 semver 且已装版本更低时为真；同版本与
/// 「装了更高版本」都不算有更新（后者安装时会 400，UI 据此禁用按钮）。
fn upgrade_state(installed: Option<&str>, target: &str) -> (Option<String>, bool) {
    match installed {
        Some(current) => (
            Some(current.to_string()),
            lumen_plugins::registry::compare_versions(current, target)
                == Some(std::cmp::Ordering::Less),
        ),
        None => (None, false),
    }
}

/// 安装裁决：`Ok(Some(旧版本))` 表示这是一次覆盖升级。
///
/// - 已装更高版本：无论 `upgrade` 都是 400（不降级）；
/// - 已装更低版本：只有 `upgrade=true` 才允许覆盖，否则 400 并说明要怎么升；
/// - 同版本（或任一端不是合法 semver）：保持原来的覆盖安装行为。
fn upgrade_verdict(
    id: &str,
    installed: Option<&str>,
    target: &str,
    upgrade: bool,
) -> Result<Option<String>, ApiError> {
    let Some(current) = installed else {
        return Ok(None);
    };
    match lumen_plugins::registry::compare_versions(current, target) {
        Some(std::cmp::Ordering::Greater) => Err(ApiError::bad_request(format!(
            "插件 `{id}` 已装版本 {current} 高于仓库 {target}，不降级"
        ))),
        Some(std::cmp::Ordering::Less) if upgrade => Ok(Some(current.to_string())),
        Some(std::cmp::Ordering::Less) => Err(ApiError::bad_request(format!(
            "插件 `{id}` 已装版本 {current} 低于仓库 {target}，覆盖升级请带 upgrade=true"
        ))),
        _ => Ok(None),
    }
}

/// 安装结果：`PluginInfo` 原样 + `upgradedFrom`（非升级时为 `null`）。
///
/// 退役密钥命中时再带一个 `signatureWarning`：包能装，但界面要提示重签。
fn install_payload(
    plugin: PluginInfo,
    upgraded_from: Option<String>,
    signature: &lumen_plugins::registry::SignatureVerdict,
) -> Value {
    let mut value = serde_json::to_value(&plugin).unwrap_or_else(|_| json!({}));
    if let Some(object) = value.as_object_mut() {
        object.insert("upgradedFrom".to_string(), json!(upgraded_from));
        object.insert("signatureWarning".to_string(), json!(signature.warning()));
    }
    value
}

/// 设置里的插件信任策略：`(当前密钥, 退役密钥)`，均已归一化。
///
/// 读设置失败时按"两边都空"处理：那等于不强制签名，宁可放宽也不要因为设置库读不出来
/// 连市场列表都打不开。
async fn trust_lists(state: &AppState) -> (Vec<String>, Vec<String>) {
    match state.store.app_settings().await {
        Ok(settings) => (
            settings.plugins.normalized_keys(),
            settings.plugins.normalized_retired_keys(),
        ),
        Err(_) => (Vec::new(), Vec::new()),
    }
}

/// 给市场响应顶层的 `signature` 对象：状态 + 一句能直接显示的中文说明。
fn signature_json(verdict: &lumen_plugins::registry::SignatureVerdict) -> Value {
    json!({
        "signed": verdict.signed,
        "keyId": verdict.key_id,
        "trusted": verdict.trusted,
        "verified": verdict.verified,
        "enforced": verdict.enforced,
        "trust": verdict.trust_slug(),
        "trustKeyPrefix": verdict.trust_key_prefix(),
        "label": verdict.label(),
        "detail": verdict.detail,
    })
}

/// 收藏的插件仓库与可达性。
///
/// 设置里的顺序即返回顺序；单个仓库失败只带 `reachable:false` 与一句话原因，
/// 不影响其它仓库（下拉框照常可用）。并发上限由 `probe_repos` 控制为 4。
///
/// 探测按设置里的信任公钥判档（与安装裁决同一套语义），因此这里的 `trust`
/// 和「市场列表顶层的 `signature.trust`」对同一个源给的是同一档。
async fn market_repos(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let settings = state.store.app_settings().await.api()?;
    let repos = settings.plugins.normalized_market_repos();
    let probes = crate::market_remote::probe_repos_with_trust(
        &repos,
        &settings.plugins.normalized_keys(),
        &settings.plugins.normalized_retired_keys(),
    )
    .await;
    Ok(Json(json!({ "repos": probes })))
}

/// 所有收藏源的体检报告：逐个探测 + 服务端汇总。
///
/// `summary` 由服务端算，前端/CLI 不各算一遍（口径只在这里维护一处）：
/// `unsigned` 只数可达的源，`trusted` 含退役密钥命中（可信但会打重签提示）。
async fn market_health(State(state): State<Arc<AppState>>) -> ApiResult<Json<MarketHealthReport>> {
    let settings = state.store.app_settings().await.api()?;
    let repos = settings.plugins.normalized_market_repos();
    let probes = crate::market_remote::probe_repos_with_trust(
        &repos,
        &settings.plugins.normalized_keys(),
        &settings.plugins.normalized_retired_keys(),
    )
    .await;
    Ok(Json(crate::market_remote::MarketHealthReport::new(probes)))
}

/// 列出仓库索引里的插件，并标出哪些已经装过。
async fn market_index(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MarketQuery>,
) -> ApiResult<Json<Value>> {
    let raw_repo = query.repo.as_deref().unwrap_or_default().trim().to_string();
    if crate::market_remote::is_remote(&raw_repo) {
        return remote_market_index(&state, &raw_repo).await;
    }
    let repo = market_repo(&state, query.repo.as_deref())?;
    let index = lumen_plugins::registry::RegistryIndex::load(&repo).api()?;
    // 列表只展示签名状态，不放行/拦截；真正的裁决在 market_install
    let (active_keys, retired_keys) = trust_lists(&state).await;
    let signature = lumen_plugins::registry::signature_verdict(&index, &active_keys, &retired_keys);
    let signed = signature.signed;
    let trust = signature.trust_slug();
    let trust_key_prefix = signature.trust_key_prefix();
    let installed = installed_versions(&state).await;
    let current = crate::VERSION;
    let entries: Vec<Value> = index
        .plugins
        .iter()
        .map(|entry| {
            let compatible = entry
                .min_lumen
                .as_deref()
                .map(|min| lumen_plugins::registry::meets_min_lumen(current, min))
                .unwrap_or(true);
            let installed_version = installed.get(&entry.id).map(String::as_str);
            let (installed_version, has_update) = upgrade_state(installed_version, &entry.version);
            json!({
                "id": entry.id,
                "name": entry.name,
                "version": entry.version,
                "description": entry.description,
                "author": entry.author,
                "permissions": entry.permissions,
                // 市场只展示工具数量；工具名属于插件详情，不在这里摊开。
                "tools": entry.tools.len(),
                "pages": entry.pages,
                // `hooks` 保持字符串数组（老契约），`hookDetails` 是声明面。
                "hooks": entry.hooks.iter().map(|hook| hook.name.clone()).collect::<Vec<_>>(),
                "hookDetails": entry.hooks.iter().map(HookEntry::to_detail_json).collect::<Vec<_>>(),
                "minLumen": entry.min_lumen,
                "sha256": entry.sha256,
                "path": entry.path,
                "installed": installed_version.is_some(),
                "compatible": compatible,
                "installedVersion": installed_version,
                "hasUpdate": has_update,
                "dependencies": entry.dependencies,
                "missingDependencies": entry_missing_dependencies(entry, &installed),
                "signed": signed,
                "trust": trust,
                "trustKeyPrefix": trust_key_prefix.clone(),
            })
        })
        .collect();
    Ok(Json(json!({
        "repo": repo,
        "name": index.name,
        "generatedAt": index.generated_at,
        "currentVersion": current,
        "signature": signature_json(&signature),
        "plugins": entries,
    })))
}

/// 远程仓库索引：直接取 `index.json`，条目形状与本地一致。
async fn remote_market_index(state: &Arc<AppState>, repo: &str) -> ApiResult<Json<Value>> {
    let (base, index) = crate::market_remote::fetch_index(repo).await?;
    let (active_keys, retired_keys) = trust_lists(state).await;
    let signature = lumen_plugins::registry::signature_verdict(&index, &active_keys, &retired_keys);
    let installed = installed_versions(state).await;
    let entries: Vec<Value> = index
        .plugins
        .iter()
        .map(|entry| {
            let installed_version = installed.get(&entry.id).map(String::as_str);
            let mut value = crate::market_remote::entry_json(
                entry,
                installed_version.is_some(),
                crate::market_remote::compatible(entry),
                &signature,
            );
            let (installed_version, has_update) = upgrade_state(installed_version, &entry.version);
            if let Some(object) = value.as_object_mut() {
                // 远程条目的形状由 market_remote 决定，这里补两个与本机已装版本相关的字段
                object.insert("installedVersion".to_string(), json!(installed_version));
                object.insert("hasUpdate".to_string(), json!(has_update));
                object.insert("dependencies".to_string(), json!(entry.dependencies));
                object.insert(
                    "missingDependencies".to_string(),
                    json!(entry_missing_dependencies(entry, &installed)),
                );
            }
            value
        })
        .collect();
    Ok(Json(json!({
        "repo": base,
        "name": index.name,
        "generatedAt": index.generated_at,
        "currentVersion": crate::VERSION,
        "signature": signature_json(&signature),
        "plugins": entries,
    })))
}

/// 装一个插件（或连它的依赖一起装）：先按索引校验摘要与最低版本，再交给宿主。
///
/// - 默认只装目标条目：`upgrade=true` 才允许用仓库里的更高版本覆盖本机已装版本，
///   已装版本更高时一律 400（不降级）；升级成功时响应里带 `upgradedFrom`。
/// - `withDependencies=true` 时先算安装计划，按「被依赖的在前」逐个装（见 [`install_tree`]）。
async fn market_install(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MarketInstallBody>,
) -> ApiResult<Json<Value>> {
    let raw_repo = body.repo.as_deref().unwrap_or_default().trim().to_string();
    let id = util::required(body.id.as_deref(), "id")?;
    let (source, index, signature) = if crate::market_remote::is_remote(&raw_repo) {
        let (base, index) = crate::market_remote::fetch_index(&raw_repo).await?;
        // 先验钥匙再验内容：信任策略不通过，连插件文件都不下载
        let signature = authorize(&state, &index).await?;
        (MarketSource::Remote(base), index, signature)
    } else {
        let repo = market_repo(&state, body.repo.as_deref())?;
        let index = lumen_plugins::registry::RegistryIndex::load(&repo).api()?;
        let signature = authorize(&state, &index).await?;
        (MarketSource::Local(repo), index, signature)
    };

    if body.with_dependencies {
        return install_tree(&state, &source, &index, &signature, &body, &id).await;
    }

    let entry = index.entry(&id).api()?;
    check_min_lumen(entry)?;
    let installed = installed_versions(&state).await;
    let upgraded_from = upgrade_verdict(
        &id,
        installed.get(&id).map(String::as_str),
        &entry.version,
        body.upgrade,
    )?;
    let plugin = install_entry(
        &state.plugins,
        &source,
        entry,
        body.allow_hash_mismatch.unwrap_or(false),
        &signature,
    )
    .await?;
    Ok(Json(install_payload(plugin, upgraded_from, &signature)))
}

/// 一键升级的请求体：`POST /api/plugins/market/upgrade-all`。
///
/// 只认一个仓库（远程或本地），`dryRun` 只算不装，`allowHashMismatch` 透传给取包环节。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketUpgradeAllBody {
    repo: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    allow_hash_mismatch: bool,
}

/// 一条升级结果；成功与失败都在 `upgraded` 里，靠 `ok` 区分。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeItem {
    pub id: String,
    pub ok: bool,
    pub from_version: Option<String>,
    pub to_version: String,
    pub error: Option<String>,
}

/// 一个没升级的条目 + 具体理由（签名不可信 / 需要更高 Lumen / 不降级 / 依赖挡住…）。
#[derive(Debug, Serialize)]
pub struct UpgradeSkip {
    pub id: String,
    pub reason: String,
}

/// 一键升级的计数：`candidates` 是通过初筛的条目数，`upgraded + failed` 是真正动过手的。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeSummary {
    pub candidates: usize,
    pub upgraded: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// 一键升级的结果（HTTP 与 CLI `--json` 共用同一份形状）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeAllReport {
    pub repo: String,
    pub dry_run: bool,
    pub upgraded: Vec<UpgradeItem>,
    pub skipped: Vec<UpgradeSkip>,
    pub summary: UpgradeSummary,
}

/// 候选条目的依赖拓扑序：被依赖的排在前面。
///
/// 排序复用 [`lumen_plugins::registry::plan_install_report`]——把候选都当成「未装」跑一遍计划，
/// 被依赖的自然排前面；计划挡路（缺依赖 / 版本不满足）或需要顺带装新插件的候选直接进
/// 返回的 skip 列表。一键升级与「按策略执行」共用这一份，两个入口的安装顺序不会各走一套。
fn order_candidates(
    index: &lumen_plugins::registry::RegistryIndex,
    table: &BTreeMap<String, String>,
    candidates: &[String],
) -> (Vec<String>, Vec<UpgradeSkip>) {
    let candidate_set: BTreeSet<String> = candidates.iter().cloned().collect();
    let mut planning = table.clone();
    for id in candidates {
        planning.remove(id);
    }
    let mut order: Vec<String> = Vec::new();
    let mut skipped: Vec<UpgradeSkip> = Vec::new();
    let mut skipped_ids: BTreeSet<String> = BTreeSet::new();
    for id in candidates {
        match lumen_plugins::registry::plan_install_report(index, &planning, id) {
            Ok(plan) => {
                if let Some(reason) = plan.blocked_reason(&planning) {
                    skipped.push(UpgradeSkip {
                        id: id.clone(),
                        reason,
                    });
                    skipped_ids.insert(id.clone());
                    continue;
                }
                let extra: Vec<String> = plan
                    .order
                    .iter()
                    .filter(|other| *other != id && !candidate_set.contains(other.as_str()))
                    .cloned()
                    .collect();
                if !extra.is_empty() {
                    skipped.push(UpgradeSkip {
                        id: id.clone(),
                        reason: format!(
                            "需要先安装依赖 {}（一键升级只升已装的，不装新插件）",
                            extra.join("、")
                        ),
                    });
                    skipped_ids.insert(id.clone());
                    continue;
                }
                for other in plan.order {
                    if candidate_set.contains(&other) && !order.contains(&other) {
                        order.push(other);
                    }
                }
            }
            Err(err) => {
                skipped.push(UpgradeSkip {
                    id: id.clone(),
                    reason: format!("依赖排不出顺序：{err}"),
                });
                skipped_ids.insert(id.clone());
            }
        }
    }
    // 兜底：理论上计划会把每个候选都排进来，漏网的按索引顺序补上，别让它们悄悄消失
    for id in candidates {
        if !skipped_ids.contains(id) && !order.contains(id) {
            order.push(id.clone());
        }
    }
    order.retain(|id| !skipped_ids.contains(id));
    (order, skipped)
}

/// 一键升级所有「本机装了、仓库里版本更高」的插件。
///
/// - 候选筛选：已安装、仓库版本更高、`minLumen` 满足、仓库签名通过信任策略；
///   本机版本更高算「不降级」，和签名/版本需求不满足一样进 `skipped`（带人话理由）。
/// - 排序：复用 [`lumen_plugins::registry::plan_install_report`] 的拓扑序——把候选都当成
///   「未装」跑一遍计划，被依赖的自然排在前面；依赖挡住或需要顺带装新插件的候选直接跳过。
/// - 执行：单个失败**不中断**，收集成 `{id, ok, fromVersion, toVersion, error}`；
///   `dry_run=true` 只算不装（`upgraded` 里列的是「会升到哪个版本」）。
pub async fn upgrade_all(
    host: &lumen_plugins::PluginHost,
    repo: &str,
    dry_run: bool,
    allow_hash_mismatch: bool,
    trusted: &[String],
    retired: &[String],
) -> ApiResult<UpgradeAllReport> {
    let (resolved, index) = if crate::market_remote::is_remote(repo) {
        let (base, index) = crate::market_remote::fetch_index(repo).await?;
        (base, index)
    } else {
        let index = lumen_plugins::registry::RegistryIndex::load(FsPath::new(repo)).api()?;
        (repo.to_string(), index)
    };
    let source = if crate::market_remote::is_remote(&resolved) {
        MarketSource::Remote(resolved.clone())
    } else {
        MarketSource::Local(PathBuf::from(&resolved))
    };
    let signature = lumen_plugins::registry::signature_verdict(&index, trusted, retired);
    let installed = plugins_bridge::list(host).await.api()?;
    let table: BTreeMap<String, String> = installed
        .iter()
        .map(|plugin| (plugin.id.clone(), plugin.version.clone()))
        .collect();

    let mut skipped: Vec<UpgradeSkip> = Vec::new();
    let mut candidates: Vec<String> = Vec::new();
    for entry in &index.plugins {
        let Some(current) = table.get(&entry.id) else {
            continue;
        };
        match lumen_plugins::registry::compare_versions(current, &entry.version) {
            Some(Ordering::Less) => {}
            Some(Ordering::Greater) => {
                skipped.push(UpgradeSkip {
                    id: entry.id.clone(),
                    reason: format!("本机版本更新（{current} > {}），不降级", entry.version),
                });
                continue;
            }
            // 同版本：没有可升级的东西，既不算候选也不算跳过
            _ => continue,
        }
        if let Some(min) = entry.min_lumen.as_deref() {
            if !lumen_plugins::registry::meets_min_lumen(crate::VERSION, min) {
                skipped.push(UpgradeSkip {
                    id: entry.id.clone(),
                    reason: format!("需要 Lumen ≥ {min}（当前 {}）", crate::VERSION),
                });
                continue;
            }
        }
        if !signature.allows_install() {
            skipped.push(UpgradeSkip {
                id: entry.id.clone(),
                reason: signature_skip_reason(&signature),
            });
            continue;
        }
        candidates.push(entry.id.clone());
    }
    let candidate_count = candidates.len();

    // 依赖拓扑序与「按策略执行」共用一份实现（见 `order_candidates`）
    let (order, ordering_skips) = order_candidates(&index, &table, &candidates);
    skipped.extend(ordering_skips);

    let mut upgraded: Vec<UpgradeItem> = Vec::new();
    for id in &order {
        let entry = index.entry(id).api()?;
        let from_version = table.get(id).cloned();
        if dry_run {
            upgraded.push(UpgradeItem {
                id: id.clone(),
                ok: true,
                from_version,
                to_version: entry.version.clone(),
                error: None,
            });
            continue;
        }
        match install_entry(host, &source, entry, allow_hash_mismatch, &signature).await {
            Ok(plugin) => upgraded.push(UpgradeItem {
                id: plugin.id.clone(),
                ok: true,
                from_version,
                to_version: plugin.version.clone(),
                error: None,
            }),
            Err(err) => upgraded.push(UpgradeItem {
                id: id.clone(),
                ok: false,
                from_version,
                to_version: entry.version.clone(),
                error: Some(err.message()),
            }),
        }
    }
    let ok_count = upgraded.iter().filter(|item| item.ok).count();
    let summary = UpgradeSummary {
        candidates: candidate_count,
        upgraded: ok_count,
        skipped: skipped.len(),
        failed: upgraded.len() - ok_count,
    };
    Ok(UpgradeAllReport {
        repo: resolved,
        dry_run,
        upgraded,
        skipped,
        summary,
    })
}

/// `POST /api/plugins/market/upgrade-all`：一键升级（`dryRun` 只算不装）。
async fn market_upgrade_all(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MarketUpgradeAllBody>,
) -> ApiResult<Json<Value>> {
    let raw = body.repo.trim().to_string();
    if raw.is_empty() {
        return Err(ApiError::bad_request("repo 不能为空"));
    }
    // 本地仓库走和安装一样的解析（相对路径按 data_dir 算），远程原样交给取索引
    let repo = if crate::market_remote::is_remote(&raw) {
        raw
    } else {
        market_repo(&state, Some(raw.as_str()))?
            .to_string_lossy()
            .into_owned()
    };
    let (trusted, retired) = trust_lists(&state).await;
    let report = upgrade_all(
        &state.plugins,
        &repo,
        body.dry_run,
        body.allow_hash_mismatch,
        &trusted,
        &retired,
    )
    .await?;
    Ok(Json(serde_json::to_value(report).api()?))
}

// ---------------------------------------------------------------------------
// 自动升级策略：只做建议，落盘要人点
// ---------------------------------------------------------------------------

/// 单条建议的 `action` 取值：会升 / 不升 / 被挡住。
const PLAN_UPGRADE: &str = "upgrade";
const PLAN_SKIP: &str = "skip";
const PLAN_BLOCKED: &str = "blocked";

/// 版本差落在哪一档：补丁号、次版本、主版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VersionDrift {
    Patch,
    Minor,
    Major,
}

/// 一条升级建议：`action` 是 `upgrade` / `skip` / `blocked`，`reason` 直接给人看。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradePlanItem {
    pub id: String,
    pub installed_version: String,
    pub available_version: String,
    pub action: String,
    pub reason: String,
}

/// 按策略算出来的一份建议清单（`GET /api/plugins/market/upgrade-plan`）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradePlanReport {
    pub repo: String,
    pub channel: String,
    /// 策略总开关。关着也照算清单——「预览」本身就是关着的时候最常用的动作。
    pub enabled: bool,
    pub items: Vec<UpgradePlanItem>,
    pub upgradable: usize,
    pub blocked: usize,
}

/// 真正装上去的一条：`from` → `to`。
#[derive(Debug, Serialize)]
pub struct UpgradeApplied {
    pub id: String,
    pub from: String,
    pub to: String,
}

/// 装失败的一条：失败不中断，错误原文照抄给界面 / CLI。
#[derive(Debug, Serialize)]
pub struct UpgradeFailed {
    pub id: String,
    pub error: String,
}

/// 按策略执行的结果（`POST /api/plugins/market/upgrade-plan/apply`）。
#[derive(Debug, Serialize)]
pub struct UpgradePlanApplyReport {
    pub applied: Vec<UpgradeApplied>,
    pub failed: Vec<UpgradeFailed>,
    /// 计划里没动的条目数（skip + blocked，含执行时才发现排不出顺序的）。
    pub skipped: usize,
}

/// 建议清单 + 执行时还要用的现场（索引、已经验过签的来源、本机版本表）。
struct PreparedPlan {
    report: UpgradePlanReport,
    index: lumen_plugins::registry::RegistryIndex,
    source: MarketSource,
    signature: SignatureVerdict,
    table: BTreeMap<String, String>,
}

/// `GET /api/plugins/market/upgrade-plan` 的查询参数。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketUpgradePlanQuery {
    #[serde(default)]
    repo: Option<String>,
}

/// `POST /api/plugins/market/upgrade-plan/apply` 的请求体：`dryRun` 只算不装。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketUpgradePlanApplyBody {
    repo: String,
    #[serde(default)]
    dry_run: bool,
}

/// `GET /api/plugins/market/upgrade-plan`：按 `plugins.autoUpgrade` 出建议，一个字节都不装。
async fn market_upgrade_plan(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MarketUpgradePlanQuery>,
) -> ApiResult<Json<Value>> {
    let repo = resolve_plan_repo(&state, query.repo.as_deref()).await?;
    let settings = state.store.app_settings().await.api()?;
    let report = upgrade_plan(
        &state.plugins,
        &repo,
        &settings.plugins.auto_upgrade,
        &settings.plugins.normalized_keys(),
        &settings.plugins.normalized_retired_keys(),
    )
    .await?;
    Ok(Json(serde_json::to_value(report).api()?))
}

/// `POST /api/plugins/market/upgrade-plan/apply`：只装计划里 `upgrade` 的那些。
async fn market_upgrade_plan_apply(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MarketUpgradePlanApplyBody>,
) -> ApiResult<Json<Value>> {
    let raw = body.repo.trim().to_string();
    if raw.is_empty() {
        return Err(ApiError::bad_request("repo 不能为空"));
    }
    let repo = resolve_plan_repo(&state, Some(raw.as_str())).await?;
    let settings = state.store.app_settings().await.api()?;
    let report = apply_upgrade_plan(
        &state.plugins,
        &repo,
        &settings.plugins.auto_upgrade,
        &settings.plugins.normalized_keys(),
        &settings.plugins.normalized_retired_keys(),
        body.dry_run,
    )
    .await?;
    Ok(Json(serde_json::to_value(report).api()?))
}

/// 计划用哪个仓库：显式给的优先，没给就回落设置里的第一个收藏仓库。
async fn resolve_plan_repo(state: &AppState, raw: Option<&str>) -> ApiResult<String> {
    let raw = raw.unwrap_or_default().trim().to_string();
    let raw = if raw.is_empty() {
        let settings = state.store.app_settings().await.api()?;
        settings
            .plugins
            .normalized_market_repos()
            .into_iter()
            .next()
            .ok_or_else(|| {
                ApiError::bad_request(
                    "还没有收藏插件仓库：用 `lumen plugin market add <url>` 加一个，或带上 repo 参数",
                )
            })?
    } else {
        raw
    };
    if crate::market_remote::is_remote(&raw) {
        return Ok(raw);
    }
    // 本地仓库走和安装一样的解析（相对路径按 data_dir 算）
    Ok(market_repo(state, Some(raw.as_str()))?
        .to_string_lossy()
        .into_owned())
}

/// 出建议清单（HTTP `upgrade-plan` 与 CLI `market plan` 共用同一份实现）。
pub async fn upgrade_plan(
    host: &lumen_plugins::PluginHost,
    repo: &str,
    policy: &lumen_core::models::AutoUpgrade,
    trusted: &[String],
    retired: &[String],
) -> ApiResult<UpgradePlanReport> {
    Ok(prepare_upgrade_plan(host, repo, policy, trusted, retired)
        .await?
        .report)
}

/// 按策略执行：只装计划里 `upgrade` 的条目，顺序、失败语义与一键升级一致。
pub async fn apply_upgrade_plan(
    host: &lumen_plugins::PluginHost,
    repo: &str,
    policy: &lumen_core::models::AutoUpgrade,
    trusted: &[String],
    retired: &[String],
    dry_run: bool,
) -> ApiResult<UpgradePlanApplyReport> {
    let prepared = prepare_upgrade_plan(host, repo, policy, trusted, retired).await?;
    let targets: Vec<String> = prepared
        .report
        .items
        .iter()
        .filter(|item| item.action == PLAN_UPGRADE)
        .map(|item| item.id.clone())
        .collect();
    let mut skipped = prepared
        .report
        .items
        .iter()
        .filter(|item| item.action != PLAN_UPGRADE)
        .count();
    // 排序复用一键升级那一份；执行时才发现排不出顺序的，也算「没动」
    let (order, ordering_skips) = order_candidates(&prepared.index, &prepared.table, &targets);
    skipped += ordering_skips.len();

    let mut applied: Vec<UpgradeApplied> = Vec::new();
    let mut failed: Vec<UpgradeFailed> = Vec::new();
    for id in &order {
        let entry = prepared.index.entry(id).api()?;
        let from = prepared
            .table
            .get(id)
            .cloned()
            .unwrap_or_else(|| entry.version.clone());
        if dry_run {
            applied.push(UpgradeApplied {
                id: id.clone(),
                from,
                to: entry.version.clone(),
            });
            continue;
        }
        match install_entry(host, &prepared.source, entry, false, &prepared.signature).await {
            Ok(plugin) => applied.push(UpgradeApplied {
                id: plugin.id.clone(),
                from,
                to: plugin.version.clone(),
            }),
            // 单个失败不中断：下面的条目照装，错误原文进 failed
            Err(err) => failed.push(UpgradeFailed {
                id: id.clone(),
                error: err.message(),
            }),
        }
    }
    Ok(UpgradePlanApplyReport {
        applied,
        failed,
        skipped,
    })
}

/// 算建议清单：读索引 → 判签名 → 逐条按「最新 / 通道 / 可信 / 依赖」下定论。
///
/// 判定顺序是契约的一部分：`hasUpdate` 假 → 通道不覆盖 → 策略要求可信签名却没达标 →
/// 依赖不满足 → 才轮到 `upgrade`。依赖被挡住时，下游也一律 blocked（reason 指到具体依赖）。
async fn prepare_upgrade_plan(
    host: &lumen_plugins::PluginHost,
    repo: &str,
    policy: &lumen_core::models::AutoUpgrade,
    trusted: &[String],
    retired: &[String],
) -> ApiResult<PreparedPlan> {
    let (resolved, index) = if crate::market_remote::is_remote(repo) {
        let (base, index) = crate::market_remote::fetch_index(repo).await?;
        (base, index)
    } else {
        let index = lumen_plugins::registry::RegistryIndex::load(FsPath::new(repo)).api()?;
        (repo.to_string(), index)
    };
    let source = if crate::market_remote::is_remote(&resolved) {
        MarketSource::Remote(resolved.clone())
    } else {
        MarketSource::Local(PathBuf::from(&resolved))
    };
    let signature = lumen_plugins::registry::signature_verdict(&index, trusted, retired);
    // 签名是仓库级的：策略要求可信时，整个源只有 `active` 一档能过
    let trust_gate = if policy.trust_required {
        trust_block_reason(&signature)
    } else {
        None
    };
    let table = installed_version_table(host).await?;
    let allows_minor = policy.allows_minor();

    let mut items: Vec<UpgradePlanItem> = Vec::new();
    for entry in &index.plugins {
        // 只对「本机装了」的条目出建议：没装的不叫升级，叫安装
        let Some(current) = table.get(&entry.id) else {
            continue;
        };
        let (_, has_update) = upgrade_state(Some(current.as_str()), &entry.version);
        let drift = version_drift(current, &entry.version);
        let (action, reason) = if !has_update {
            (PLAN_SKIP, "已是最新".to_string())
        } else if let Some(reason) = channel_skip_reason(drift, allows_minor) {
            (PLAN_SKIP, reason)
        } else if let Some(reason) = trust_gate.clone() {
            (PLAN_BLOCKED, reason)
        } else if let Some(reason) = dependency_block_reason(entry, &table) {
            (PLAN_BLOCKED, reason)
        } else if !compatible_with_current_lumen(entry) {
            // 契约之外的一道路障：装上去也起不来，干脆别给绿灯
            (PLAN_SKIP, min_lumen_skip_reason(entry))
        } else {
            (PLAN_UPGRADE, drift_reason(drift))
        };
        items.push(UpgradePlanItem {
            id: entry.id.clone(),
            installed_version: current.clone(),
            available_version: entry.version.clone(),
            action: action.to_string(),
            reason,
        });
    }

    // 依赖被挡住 → 下游也 blocked。多迭代几轮，把一层层的传导算干净。
    for _ in 0..items.len().max(1) {
        let blocked: BTreeSet<String> = items
            .iter()
            .filter(|item| item.action == PLAN_BLOCKED)
            .map(|item| item.id.clone())
            .collect();
        let mut changed = false;
        for item in items.iter_mut() {
            if item.action != PLAN_UPGRADE {
                continue;
            }
            let Ok(entry) = index.entry(&item.id) else {
                continue;
            };
            let hit: Vec<String> = entry
                .dependencies
                .keys()
                .filter(|dep| blocked.contains(dep.as_str()))
                .cloned()
                .collect();
            if hit.is_empty() {
                continue;
            }
            item.action = PLAN_BLOCKED.to_string();
            item.reason = format!("需要先升依赖 {}", hit.join("、"));
            changed = true;
        }
        if !changed {
            break;
        }
    }

    let upgradable = items
        .iter()
        .filter(|item| item.action == PLAN_UPGRADE)
        .count();
    let blocked = items
        .iter()
        .filter(|item| item.action == PLAN_BLOCKED)
        .count();
    let report = UpgradePlanReport {
        repo: resolved,
        channel: policy.normalized_channel().to_string(),
        enabled: policy.enabled,
        items,
        upgradable,
        blocked,
    };
    Ok(PreparedPlan {
        report,
        index,
        source,
        signature,
        table,
    })
}

/// 本机已装版本表（CLI 没有 `AppState`，所以从宿主直接取）。
async fn installed_version_table(
    host: &lumen_plugins::PluginHost,
) -> ApiResult<BTreeMap<String, String>> {
    let installed = plugins_bridge::list(host).await.api()?;
    Ok(installed
        .iter()
        .map(|plugin| (plugin.id.clone(), plugin.version.clone()))
        .collect())
}

/// 版本差落在哪一档：只读 major / minor 两位数字。
///
/// 大小比较一律交给 [`lumen_plugins::registry::compare_versions`]（`hasUpdate` 已经用过），
/// 这里只回答「差了几档」，不承担任何排序判断。
fn version_drift(installed: &str, available: &str) -> Option<VersionDrift> {
    let (installed_major, installed_minor) = major_minor(installed)?;
    let (available_major, available_minor) = major_minor(available)?;
    Some(if installed_major != available_major {
        VersionDrift::Major
    } else if installed_minor != available_minor {
        VersionDrift::Minor
    } else {
        VersionDrift::Patch
    })
}

/// 取版本号前两段数字（`2.1.0-beta` → `(2, 1)`）。
fn major_minor(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.trim().split('.');
    let major = numeric_prefix(parts.next()?)?;
    let minor = numeric_prefix(parts.next().unwrap_or("0"))?;
    Some((major, minor))
}

/// 数字前缀（`3-beta` → `3`）；没有数字就是 `None`。
fn numeric_prefix(raw: &str) -> Option<u64> {
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// 通道之外的版本差一律 skip：major 永远不自动升，patch 通道连 minor 都不碰。
fn channel_skip_reason(drift: Option<VersionDrift>, allows_minor: bool) -> Option<String> {
    match drift {
        Some(VersionDrift::Major) => Some("超出通道（major）".to_string()),
        Some(VersionDrift::Minor) if !allows_minor => Some("超出通道（minor）".to_string()),
        Some(_) => None,
        None => Some("版本号无法比较，跳过".to_string()),
    }
}

/// `upgrade` 的理由：补丁版本 / 次版本。
fn drift_reason(drift: Option<VersionDrift>) -> String {
    match drift {
        Some(VersionDrift::Minor) => "次版本".to_string(),
        _ => "补丁版本".to_string(),
    }
}

/// 策略要求可信签名时的挡路理由；签名达标的源返回 `None`。
fn trust_block_reason(signature: &SignatureVerdict) -> Option<String> {
    match signature.trust_slug() {
        // 只有 active（当前密钥验过）算达标：退役密钥虽可装，但策略要的是「可信」
        "active" => None,
        "retired" => Some("签名来自已退役密钥，策略要求可信".to_string()),
        "unsigned" => Some("未签名，策略要求可信".to_string()),
        _ => Some("签名不可信，策略要求可信".to_string()),
    }
}

/// 依赖不满足（本机没装，或版本达不到约束）时的挡路理由，指到具体依赖 id。
fn dependency_block_reason(
    entry: &RegistryEntry,
    table: &BTreeMap<String, String>,
) -> Option<String> {
    let missing: Vec<String> = entry
        .dependencies
        .iter()
        .filter(|(key, constraint)| {
            table
                .get(key.as_str())
                .map(|version| lumen_plugins::registry::satisfies(version, constraint))
                != Some(true)
        })
        .map(|(key, _)| key.clone())
        .collect();
    if missing.is_empty() {
        return None;
    }
    Some(format!("依赖缺失：{}", missing.join("、")))
}

/// 条目要求的 Lumen 版本本机够不够。
fn compatible_with_current_lumen(entry: &RegistryEntry) -> bool {
    entry
        .min_lumen
        .as_deref()
        .map(|min| lumen_plugins::registry::meets_min_lumen(crate::VERSION, min))
        .unwrap_or(true)
}

/// 「本机 Lumen 太低」的跳过理由，措辞与一键升级保持一致。
fn min_lumen_skip_reason(entry: &RegistryEntry) -> String {
    match entry.min_lumen.as_deref() {
        Some(min) => format!("需要 Lumen ≥ {min}（当前 {}）", crate::VERSION),
        None => "需要更高的 Lumen".to_string(),
    }
}

/// 取包 → 交给宿主 → 清理临时目录；单条安装、带依赖安装、一键升级都走这里。
async fn install_entry(
    host: &lumen_plugins::PluginHost,
    source: &MarketSource,
    entry: &RegistryEntry,
    allow_hash_mismatch: bool,
    signature: &SignatureVerdict,
) -> ApiResult<PluginInfo> {
    let (dir, temporary) = source.stage(entry, allow_hash_mismatch, signature).await?;
    let result = plugins_bridge::install(host, &dir).await;
    // 远程包是临时目录，装完（成功或失败）都要清理；本地仓库目录不能删
    if temporary {
        crate::market_remote::cleanup(&dir);
    }
    result.api()
}

/// 仓库签名不过信任策略时，每个候选条目的跳过理由。
fn signature_skip_reason(signature: &SignatureVerdict) -> String {
    if !signature.signed {
        return "签名不可信：仓库索引没有签名，而本机要求强制校验，不自动升级".to_string();
    }
    match signature.trust_key_prefix() {
        Some(prefix) => format!("签名不可信（keyId {prefix}…），不自动升级"),
        None => "签名不可信，不自动升级".to_string(),
    }
}

/// 安装计划查询：这次会装谁、谁已经满足、谁挡住。
///
/// 挡路（缺依赖 / 版本不满足）时**仍然 200**，把原因放在 `blocked` 里——
/// 界面要拿它解释「为什么不让装」，真正的裁决在 `install`。`order` 为空表示没得装。
async fn market_plan(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MarketPlanQuery>,
) -> ApiResult<Json<Value>> {
    let raw_repo = query.repo.as_deref().unwrap_or_default().trim().to_string();
    let id = util::required(query.id.as_deref(), "id")?;
    let (repo_label, index) = if crate::market_remote::is_remote(&raw_repo) {
        crate::market_remote::fetch_index(&raw_repo).await?
    } else {
        let repo = market_repo(&state, query.repo.as_deref())?;
        let index = lumen_plugins::registry::RegistryIndex::load(&repo).api()?;
        (repo.display().to_string(), index)
    };
    let installed = installed_versions(&state).await;
    let table = installed_table(&installed);
    // 挡路也要拿到明细，所以用 report 版；只有「id 不在仓库里」「成环」才会 Err
    let plan = lumen_plugins::registry::plan_install_report(&index, &table, &id).api()?;
    let current = crate::VERSION;
    let install: Vec<Value> = plan
        .order
        .iter()
        .filter_map(|dep| index.entry(dep).ok())
        .map(|entry| {
            json!({
                "id": entry.id,
                "name": entry.name,
                "version": entry.version,
                "description": entry.description,
                "permissions": entry.permissions,
                "tools": entry.tools.len(),
                "minLumen": entry.min_lumen,
                "compatible": entry
                    .min_lumen
                    .as_deref()
                    .map(|min| lumen_plugins::registry::meets_min_lumen(current, min))
                    .unwrap_or(true),
                "sha256": entry.sha256,
                "path": entry.path,
                "dependencies": entry.dependencies,
            })
        })
        .collect();
    let version_issues: Vec<Value> = plan
        .version_issues
        .iter()
        .map(|(dep, constraint)| {
            json!({
                "id": dep,
                "requirement": constraint,
                "installed": installed.get(dep),
            })
        })
        .collect();
    let missing: Vec<Value> = plan
        .missing
        .iter()
        .map(|(dependent, requirement)| {
            json!({
                "plugin": dependent,
                "requirement": requirement,
            })
        })
        .collect();
    let reason = plan.blocked_reason(&table);
    Ok(Json(json!({
        "repo": repo_label,
        "id": id,
        "order": plan.order,
        "already": plan.already,
        "install": install,
        "blocked": {
            "versionIssues": version_issues,
            "missing": missing,
            "reason": reason,
        },
    })))
}

/// 安装计划查询参数：仓库 + 要装的插件 id。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketPlanQuery {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

/// 读信任策略并裁决签名：不通过就 400，插件的字节一个都不下载。
async fn authorize(
    state: &AppState,
    index: &lumen_plugins::registry::RegistryIndex,
) -> ApiResult<SignatureVerdict> {
    let (active_keys, retired_keys) = trust_lists(state).await;
    lumen_plugins::registry::authorize_signature(index, &active_keys, &retired_keys).api()
}

/// 最低 Lumen 版本闸门：依赖也要过，装进去跑不起来等于白装。
fn check_min_lumen(entry: &RegistryEntry) -> Result<(), ApiError> {
    let Some(min) = entry.min_lumen.as_deref() else {
        return Ok(());
    };
    if lumen_plugins::registry::meets_min_lumen(crate::VERSION, min) {
        return Ok(());
    }
    Err(ApiError::bad_request(format!(
        "插件 `{}` 需要 Lumen ≥ {min}，当前是 {}",
        entry.id,
        crate::VERSION
    )))
}

/// 本机已装版本表：`HashMap` → 排序的 `BTreeMap`（计划按 id 排序，结果稳定）。
fn installed_table(installed: &HashMap<String, String>) -> BTreeMap<String, String> {
    installed
        .iter()
        .map(|(id, version)| (id.clone(), version.clone()))
        .collect()
}

/// 安装来源：本地仓库直接装，远程仓库每个包都要取临时目录再清理。
enum MarketSource {
    /// 本地仓库目录：`verify_entry_trusted` 直接校验仓库里的文件，目录不能删。
    Local(PathBuf),
    /// 远程仓库：`materialize` 落到临时目录，装完必须 `cleanup`。
    Remote(String),
}

impl MarketSource {
    /// 把一条索引条目落成「宿主能装的目录」，第二个返回值表示这目录用完要不要清理。
    async fn stage(
        &self,
        entry: &RegistryEntry,
        allow_hash_mismatch: bool,
        signature: &SignatureVerdict,
    ) -> ApiResult<(PathBuf, bool)> {
        match self {
            MarketSource::Local(repo) => {
                let (_, dir) = lumen_plugins::registry::verify_entry_trusted(
                    repo,
                    entry,
                    crate::VERSION,
                    allow_hash_mismatch,
                    signature,
                )
                .api()?;
                Ok((dir, false))
            }
            MarketSource::Remote(base) => {
                let dir =
                    crate::market_remote::materialize(base, entry, allow_hash_mismatch).await?;
                Ok((dir, true))
            }
        }
    }
}

/// 带依赖安装：按计划顺序逐个装，任一步失败就停下，并把「装到第几个、已装哪些」写进错误。
///
/// 不回滚：宿主是逐条落库的，把刚装好的依赖删掉只会让用户多赔一遍。但响应 / 错误必须列清楚，
/// 界面才知道现在停在哪一步（`installed` / `already`）。
async fn install_tree(
    state: &Arc<AppState>,
    source: &MarketSource,
    index: &lumen_plugins::registry::RegistryIndex,
    signature: &SignatureVerdict,
    body: &MarketInstallBody,
    target: &str,
) -> ApiResult<Json<Value>> {
    let installed = installed_versions(state).await;
    let table = installed_table(&installed);
    // 缺依赖 / 版本不满足都会在这里 400，文案直接给人看
    let plan = lumen_plugins::registry::plan_install(index, &table, target).api()?;
    // 目标本身的升级裁决沿用单条安装的逻辑；依赖都是「本机没装」的，不存在这层问题
    let target_entry = index.entry(target).api()?;
    let upgraded_from = upgrade_verdict(
        target,
        installed.get(target).map(String::as_str),
        &target_entry.version,
        body.upgrade,
    )?;
    let allow_hash_mismatch = body.allow_hash_mismatch.unwrap_or(false);
    let total = plan.order.len();
    let mut done: Vec<String> = Vec::new();
    let mut installed_plugin: Option<PluginInfo> = None;
    for (position, id) in plan.order.iter().enumerate() {
        let entry = index.entry(id).api()?;
        check_min_lumen(entry)?;
        match install_entry(
            &state.plugins,
            source,
            entry,
            allow_hash_mismatch,
            signature,
        )
        .await
        {
            Ok(plugin) => {
                done.push(plugin.id.clone());
                if plugin.id == target {
                    installed_plugin = Some(plugin);
                }
            }
            Err(err) => return Err(tree_failure(position, total, id, &done, err)),
        }
    }
    let plugin = installed_plugin
        .ok_or_else(|| ApiError::internal(format!("装完一轮却没拿到 `{target}` 的安装结果")))?;
    let mut payload = install_payload(plugin, upgraded_from, signature);
    if let Some(object) = payload.as_object_mut() {
        object.insert("installed".to_string(), json!(done));
        object.insert("already".to_string(), json!(plan.already));
    }
    Ok(Json(payload))
}

/// 按依赖安装中途失败：错误里带「第几个、哪个、已装哪些」，界面照这个把状态画对。
fn tree_failure(
    position: usize,
    total: usize,
    id: &str,
    done: &[String],
    err: ApiError,
) -> ApiError {
    let done_text = if done.is_empty() {
        "一个都没装成".to_string()
    } else {
        format!("已经装好：{}", done.join("、"))
    };
    ApiError::bad_request(format!(
        "按依赖安装失败：第 {}/{} 个 `{id}` 没装上（{}）；{done_text}（不回滚，需要的话手动卸载）",
        position + 1,
        total,
        err.message()
    ))
}
