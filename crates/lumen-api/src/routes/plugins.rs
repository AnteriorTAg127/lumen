//! 插件管理：列表、详情、扫描、安装、启停、卸载、重载。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, SecondsFormat, Utc};
use lumen_core::models::PluginInfo;
use lumen_core::time;
use lumen_plugins::config_history;
use lumen_plugins::registry::{sha256_hex, RegistryEntry, SignatureVerdict};
use lumen_plugins::HookEntry;
use lumen_plugins::HookPoint;
use lumen_store::plugin_logs::{
    normalize_log_search, AggregateLogEntry, AggregateLogFilter, LogLevel, LogSearch,
    PluginLogFilter, AGGREGATE_PLUGIN_MAX, PLUGIN_LOG_EXPORT_MAX, SESSION_FILTER_MAX,
};
use lumen_store::{
    normalize_log_since, PluginLogSession, PLUGIN_LOG_PAGE_MAX, PLUGIN_LOG_SESSION_LIMIT,
};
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
        // 跨插件聚合：一个页面看全部插件的 warn/error，静态段排在 `{id}` 之前只为好读
        .route("/plugins/logs", get(aggregate_logs))
        // 导出留档：同一套筛选，一次拿一屏装不下的量（CSV / JSON 附件）
        .route("/plugins/logs/export", get(aggregate_logs_export))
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
        // 上次定期检查的结果：只读内存快照，**不触发**新检查、不装任何东西
        .route(
            "/plugins/market/upgrade-plan/last",
            get(market_upgrade_plan_last),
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
    /// 只看这个时间**之前**的日志（RFC3339）；和 `since` 一起用就是闭区间。
    pub until: Option<String>,
    /// 只保留消息里包含这段文字的日志：大小写不敏感，`%` / `_` 按**字面**匹配
    /// （不是通配符），首尾空白忽略，空串等于不筛，超长按字符截断（看
    /// `searchTruncated`）。
    pub search: Option<String>,
    /// 等级阈值，只认 `debug` / `info` / `warn` / `error`；其它值 400。
    /// 语义是「≥ 该级别」（`warn` = `warn` + `error`）。
    pub level: Option<String>,
    /// 游标：上一页最后一条的 id，翻「更早的一页」。空串与省略等价（第一页）。
    pub before_id: Option<String>,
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

/// 聚合列表 / 导出的会话筛选：空白同样视为没传，超过 [`SESSION_FILTER_MAX`] → 400。
///
/// 与单插件端点共用 [`log_session`] 的「空白等于没给」；这里多一道长度上限，因为
/// 会话 id 是宿主生成的短标识，几百个字符的输入只可能是拼错了。超限**不截断**：
/// 截断会静默换成一个别的（或不存在的）会话，导出照样「成功」，只是少了几行——
/// 那比一句 400 难查得多。
///
/// 会话不存在**不是**错误：日志是历史事实，会话删了、归档了，按 id 仍然要能查到。
fn aggregate_session(raw: Option<&str>) -> ApiResult<Option<String>> {
    match log_session(raw) {
        None => Ok(None),
        Some(id) if id.chars().count() > SESSION_FILTER_MAX => Err(ApiError::bad_request(format!(
            "session 最多 {SESSION_FILTER_MAX} 个字符"
        ))),
        Some(id) => Ok(Some(id.to_string())),
    }
}

/// 时间范围参数归一：空白视为没传；非 RFC3339 → 400。
///
/// `at` 存的是 `2026-11-30T02:52:32.880Z` 这种定长 UTC 毫秒串，归一后 SQL 直接做
/// 字符串比较即可（和 `audit.rs` 的 `since` 同一个解析入口）。
fn log_since(raw: Option<String>) -> ApiResult<Option<String>> {
    log_bound(raw, "since")
}

/// 同 [`log_since`]，但错误文案带上参数名（`until 需要 RFC3339 时间`）。
///
/// `since` 与 `until` 走同一个归一函数是有意的：两端必须是**同一种**定长 UTC 串，
/// SQL 里的 `at >= ?` / `at <= ?` 字符串比较才和语义一致；分开实现迟早会漂。
fn log_bound(raw: Option<String>, name: &str) -> ApiResult<Option<String>> {
    match util::non_empty(raw) {
        Some(raw) => normalize_log_since(&raw)
            .map(Some)
            .ok_or_else(|| ApiError::bad_request(format!("{name} 需要 RFC3339 时间"))),
        None => Ok(None),
    }
}

/// 等级阈值参数：空白视为没传，其余只认四个等级名，其它 → 400。
///
/// 这里**不做**「未知等级按 info 兜底」——那是写入路径的 [`lumen_store`] 归一规则；
/// 查询参数拼错时静默降级只会让人以为「warn 的日志丢了」，所以直接给出可选值。
fn log_level(raw: Option<&str>) -> ApiResult<Option<LogLevel>> {
    match log_session(raw) {
        Some(raw) => LogLevel::parse(raw).map(Some).ok_or_else(|| {
            ApiError::bad_request(format!("未知的日志级别：{raw}（可选 {}）", LogLevel::NAMES))
        }),
        None => Ok(None),
    }
}

/// 搜索词参数归一：trim、空白等于不搜、超长按字符截断。两条 `/logs` 路由**共用**
/// 这一个入口（它只是存储层 [`normalize_log_search`] 的别名），所以同一个词在单插件
/// 和聚合视图里命中同一批行，`400` 的口径也一致：**搜索词永远不报错**，超长只截断。
fn log_search(raw: Option<&str>) -> LogSearch {
    normalize_log_search(raw)
}

/// 一次 `/logs` 请求解析出来的东西：存储层的过滤器 + 真正回给客户端的每页条数。
struct LogQueryPlan {
    filter: PluginLogFilter,
    /// 页大小（夹到 `1..=PLUGIN_LOG_PAGE_MAX`）。`filter.limit` 比它多 1，
    /// 多出来的那一行只用来判断 `hasMore`。
    page: i64,
    /// 归一后的搜索词，原样回显给客户端（`search` / `searchTruncated`）。
    search: LogSearch,
}

/// 查询串 → 过滤器。所有参数校验都在这里，非法值一律 400（纯函数，方便直接测）。
fn log_query_plan(id: &str, query: &PluginLogQuery) -> ApiResult<LogQueryPlan> {
    let page = query
        .limit
        .unwrap_or(PLUGIN_LOG_LIMIT)
        .clamp(1, PLUGIN_LOG_PAGE_MAX);
    let since = log_bound(query.since.clone(), "since")?;
    let until = log_bound(query.until.clone(), "until")?;
    // 归一之后两端都是定长 UTC 串，字符串比较就是时间比较——所以这里能直接比。
    if let (Some(since), Some(until)) = (since.as_deref(), until.as_deref()) {
        if since > until {
            return Err(ApiError::bad_request("since 不能晚于 until"));
        }
    }
    let search = log_search(query.search.as_deref());
    Ok(LogQueryPlan {
        filter: PluginLogFilter {
            plugin_id: id.to_string(),
            session_id: log_session(query.session_id.as_deref()).map(str::to_string),
            min_level: log_level(query.level.as_deref())?,
            since,
            until,
            search: search.search.clone(),
            // 多取一条：`hasMore` = 「回来的行数 > page」，省掉一条额外的 EXISTS 查询。
            limit: page + 1,
            before_id: log_session(query.before_id.as_deref()).map(str::to_string),
        },
        page,
        search,
    })
}

/// `GET /api/plugins/logs` 的查询参数：和单插件版同一套（含 `session`），插件换成
/// 逗号分隔的 `plugin`。
///
/// 会话筛选在这里叫 `session`（单插件版叫 `sessionId`），与导出的 `?session=` 逐字
/// 相同：导出是列表的对等物，参数名不该在两个端点上分叉。会话是**范围**不是过滤
/// 条件——`items`、`levels`、`plugins` 三块都跟着它收窄，否则「这个会话 3 条」和
/// 「全部会话 4213 条」会同时出现在屏幕上。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AggregateLogQuery {
    /// 只看这个会话写的日志；空白与省略等价（全部会话，含 `sessionId` 为 `null` 的
    /// 加载期日志）。会话不存在不报 404，只是查不到行。
    pub session: Option<String>,
    /// 等级阈值，只认 `debug` / `info` / `warn` / `error`；其它值 400。
    /// 语义是「≥ 该级别」（`warn` = `warn` + `error`）。
    pub level: Option<String>,
    /// 只看这个时间之后的日志（RFC3339，如 `2026-11-30T00:00:00.000Z`）。
    pub since: Option<String>,
    /// 只看这个时间**之前**的日志（RFC3339）；和 `since` 一起用就是闭区间。
    pub until: Option<String>,
    /// 插件集合，逗号分隔（`?plugin=alpha,beta`）。空串、空白项、重复项都被忽略，
    /// **一项不剩就等于不筛**（全部插件）——`?plugin=` 不该把页面筛成 0 条。
    pub plugin: Option<String>,
    /// 只保留消息里包含这段文字的日志；口径与单插件版**完全一致**（同一个
    /// [`log_search`]：大小写不敏感、`%`/`_` 按字面、空串不筛、超长截断）。
    pub search: Option<String>,
    /// 游标：上一页最后一条的 id，翻「更早的一页」。空串与省略等价（第一页）。
    pub before_id: Option<String>,
    pub limit: Option<i64>,
}

/// 逗号分隔的插件集合：去空白、丢空项、按首次出现去重，最多
/// [`AGGREGATE_PLUGIN_MAX`] 个。
///
/// 超上限**不报错**、只截断：列表型参数多到离谱时，静默截断比 400 更能保住页面——
/// 界面上点出来的插件最多十几个，手写 URL 写多了也只该看到「前 64 个」。
/// 返回 `None` 表示不筛。
fn log_plugin_list(raw: Option<&str>) -> Option<Vec<String>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let id = part.trim();
        if id.is_empty() || out.iter().any(|seen| seen == id) {
            continue;
        }
        out.push(id.to_string());
        if out.len() >= AGGREGATE_PLUGIN_MAX {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// 一次 `/plugins/logs` 请求解析出来的东西：存储层的过滤器 + 每页条数。
struct AggregateLogPlan {
    filter: AggregateLogFilter,
    /// 页大小（夹到 `1..=PLUGIN_LOG_PAGE_MAX`）；`filter.limit` 比它多 1，
    /// 多出来的那一行只用来判断 `hasMore`。
    page: i64,
    /// 归一后的搜索词，原样回显（`search` / `searchTruncated`）。
    search: LogSearch,
}

/// 聚合列表与导出**共用**的那部分筛选归一结果。
///
/// 抽出来是因为导出的校验必须和列表**逐字一致**：同一个拼错的 `level`、同一个
/// `since > until`、同一套 RFC3339 归一，在哪个端点上都是同一句 400——两套文案是
/// 之后必然对不上的第二份真相。差别的只有 `limit` 的语义（页大小 vs 导出行数上限）
/// 和要不要游标，那部分留在各自的 `*_plan` 里。
struct AggregateFilterParts {
    session: Option<String>,
    since: Option<String>,
    until: Option<String>,
    min_level: Option<LogLevel>,
    plugins: Option<Vec<String>>,
    search: LogSearch,
}

/// 查询串 → 归一后的筛选条件（校验规则见 [`log_bound`] / [`log_level`]）。
fn aggregate_filter_parts(query: &AggregateLogQuery) -> ApiResult<AggregateFilterParts> {
    let since = log_bound(query.since.clone(), "since")?;
    let until = log_bound(query.until.clone(), "until")?;
    // 两端都归一成定长 UTC 串了，字符串比较就是时间比较。
    if let (Some(since), Some(until)) = (since.as_deref(), until.as_deref()) {
        if since > until {
            return Err(ApiError::bad_request("since 不能晚于 until"));
        }
    }
    Ok(AggregateFilterParts {
        session: aggregate_session(query.session.as_deref())?,
        since,
        until,
        min_level: log_level(query.level.as_deref())?,
        plugins: log_plugin_list(query.plugin.as_deref()),
        search: log_search(query.search.as_deref()),
    })
}

/// 查询串 → 聚合过滤器。校验规则与单插件版**完全复用**（[`log_bound`] / [`log_level`]）：
/// 同一个拼错的级别在哪个端点上都是同一句 400，不该有两套文案。
fn aggregate_log_plan(query: &AggregateLogQuery) -> ApiResult<AggregateLogPlan> {
    let page = query
        .limit
        .unwrap_or(PLUGIN_LOG_LIMIT)
        .clamp(1, PLUGIN_LOG_PAGE_MAX);
    let parts = aggregate_filter_parts(query)?;
    Ok(AggregateLogPlan {
        filter: AggregateLogFilter {
            session_id: parts.session,
            min_level: parts.min_level,
            since: parts.since,
            until: parts.until,
            plugins: parts.plugins,
            search: parts.search.search.clone(),
            // 多取一条：`hasMore` = 「回来的行数 > page」。
            limit: page + 1,
            before_id: log_session(query.before_id.as_deref()).map(str::to_string),
        },
        page,
        search: parts.search,
    })
}

/// `GET /api/plugins/logs?level=&since=&until=&plugin=a,b&search=&beforeId=&limit=`：
/// **跨插件**的日志视图（新的在前）。
///
/// 返回 `{items, levels, plugins:[{id, total, warn, error}], hasMore, since, until,
/// search, searchTruncated}`：
/// - `items` 是本页明细，每项 `{id, pluginId, level, message, at, sessionId}`；
/// - `levels` 是**当前会话 + 时间窗 + 插件集合**下的四级全量计数，**不吃 `level`、
///   也不吃 `search`**——页面顶上那四张卡切到「≥ warn」或搜一个词时仍要显示这个窗口
///   里各有多少条，否则 debug/info 永远是 0、搜索没命中时四张卡全变 0，用户就分不清
///   「真没日志」和「都被筛掉了」；
/// - `plugins` 是每个插件的 `{total, warn, error}`，**吃**会话、时间窗、等级阈值、插件
///   集合与 `search`（「哪个插件在刷错」必须在当前筛选下回答，不然 tally 的 total 和
///   下面的明细对不上），按 `error DESC, warn DESC, total DESC` 排；`beforeId`/`limit`
///   不影响它；
/// - `since`/`until` 回显归一后的时间串（没传就是 `null`），前端据此确认窗口；
/// - `search` 回显**归一后**（trim + 截断）的搜索词，没搜就是 `null`；
///   `searchTruncated` 是 `true` 表示原词超过 200 字符被截过——搜索不因此报错，但
///   客户端要能看出「我搜的词跟你实际用的不是同一个」；
/// - `hasMore` 表示这个筛选下还有更早的行。
///
/// 这里**没有** `total`：单插件版有它是因为页面要写「共 N 条」，而聚合页的 N 就是
/// `levels` 的四级之和（同一个窗口、同一批插件），再给一个 `total` 是第二份真相。
/// 明细的条数仍然可数——把 `items` 长度和 `hasMore` 一起看就够了。
///
/// 插件不存在**不报 404**：这是一个跨插件视图，传一个已卸载插件的 id 进来，正确的回答
/// 是「这个插件没有日志」（空 tally），而不是让整页 404。会话同理：日志是历史事实，
/// `?session=` 指向一个已删除/已归档的会话时，回答是它当年写过的行（或空），不是 404。
async fn aggregate_logs(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AggregateLogQuery>,
) -> ApiResult<Json<Value>> {
    let plan = aggregate_log_plan(&query)?;
    let mut entries = state.store.list_aggregate_logs(&plan.filter).await.api()?;
    // 存储层按 `plan.filter.limit`（page + 1）抓：多出来那一行只说明「还有更早的」。
    let has_more = entries.len() as i64 > plan.page;
    entries.truncate(plan.page as usize);
    let levels = state.store.aggregate_log_levels(&plan.filter).await.api()?;
    let plugins = state
        .store
        .aggregate_log_plugins(&plan.filter)
        .await
        .api()?;
    Ok(Json(json!({
        "items": entries,
        "levels": levels,
        "plugins": plugins,
        "hasMore": has_more,
        "session": plan.filter.session_id,
        "since": plan.filter.since,
        "until": plan.filter.until,
        "search": plan.search.search,
        "searchTruncated": plan.search.truncated,
    })))
}

// ---------------------------------------------------------------------------
// 插件日志导出
// ---------------------------------------------------------------------------

/// 导出一次最多带走的行数。`limit` 只能往小里给，超过这个数按这个数处理。
///
/// 数值本身在存储层（`PLUGIN_LOG_EXPORT_MAX`）：夹取发生在那里，两处各写一个
/// 5000 迟早会漂移。这里引用它，是为了让「端点最多给多少行」这件事在端点旁边
/// 就能读到。
const EXPORT_ROW_LIMIT: i64 = PLUGIN_LOG_EXPORT_MAX;

/// 导出的两种格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    /// 解析 `format`：缺省（含空串）是 `csv`，大小写与首尾空白不敏感，其它一律 400。
    ///
    /// 空串按「没传」处理，和这个路由里的 `plugin=` / `search=` / `level=` 一个口径：
    /// 手写 URL 时多一个 `format=` 不该让整个导出失败。
    fn parse(raw: Option<&str>) -> ApiResult<Self> {
        let raw = raw.map(|value| value.trim().to_ascii_lowercase());
        match raw.as_deref() {
            None | Some("") | Some("csv") => Ok(Self::Csv),
            Some("json") => Ok(Self::Json),
            Some(_) => Err(ApiError::bad_request(
                "format 只能是 csv 或 json（缺省 csv）",
            )),
        }
    }

    /// 文件名后缀，同时也是响应里的格式名。
    fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }

    /// 响应的 `content-type`。带 `charset=utf-8` 是必须的：中文日志不带声明，
    /// 有些客户端会按 latin-1 猜。
    fn content_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv; charset=utf-8",
            Self::Json => "application/json; charset=utf-8",
        }
    }
}

/// 解析 `meta`：缺省关，只认「开」与「关」两组字面量。
///
/// 空串按「没传」处理（和本路由里 `plugin=` / `search=` / `format=` 一个口径）；
/// 别的值一律 400——把 `meta=yes` 静默当成开或关，都会让人以为头「该在却不在」，
/// 而这类事只有等到事后核对口径时才会发现。
fn parse_meta_flag(raw: Option<&str>) -> ApiResult<bool> {
    let raw = raw.map(|value| value.trim().to_ascii_lowercase());
    match raw.as_deref() {
        None | Some("") | Some("0") | Some("false") => Ok(false),
        Some("1") | Some("true") => Ok(true),
        Some(_) => Err(ApiError::bad_request("meta 只能是 1 或 true（缺省关）")),
    }
}

/// `GET /api/plugins/logs/export` 的查询参数：列表那套筛选 + `format`。
///
/// 字段是**显式列出来**的，不是 `#[serde(flatten)]` 一个 [`AggregateLogQuery`]：
/// `flatten` 得靠中间 map，`serde_urlencoded` 那条路上不稳；而且这里多一个
/// `format`、其中 `beforeId` 只是「收下但不理」，摆明白比省几行更要紧。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AggregateLogExportQuery {
    /// `csv`（缺省）或 `json`；其它值 400。
    pub format: Option<String>,
    /// `meta=1`：给 CSV 导出加一个 `x-lumen-meta-sha256` 响应头（缺省关，见
    /// [`parse_meta_flag`] 与 [`aggregate_logs_export`] 的注释）。**不产第二个文件**：
    /// 浏览器下载突然变成两个文件会被拦，所以 HTTP 侧只给一个布尔和一个摘要头。
    pub meta: Option<String>,
    /// 只导出这个会话写的日志；空白与省略等价（全部会话）。会话不存在不报 404。
    /// 与列表端的 `?session=`、单插件端的 `?sessionId=` 是同一个存储层条件。
    pub session: Option<String>,
    /// 等级阈值，口径与 `/plugins/logs` **逐字一致**（≥ 该级别）。
    pub level: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    /// 逗号分隔的插件集合，规则同 [`log_plugin_list`]。
    pub plugin: Option<String>,
    /// 搜索词，规则同 [`log_search`]。
    pub search: Option<String>,
    /// **收下但不理**：导出的是「当前筛选下最新的一批」，不是可以续传的分片。
    /// 报错会打断「从列表页带着当前地址栏的 query 直接导出」这条最自然的路径。
    pub before_id: Option<String>,
    /// 导出行数；缺省且上限都是 [`EXPORT_ROW_LIMIT`]，只会往下夹。
    pub limit: Option<i64>,
}

impl AggregateLogExportQuery {
    /// 转成列表端点那套查询，好让筛选校验走同一个 [`aggregate_filter_parts`]。
    fn as_log_query(&self) -> AggregateLogQuery {
        AggregateLogQuery {
            session: self.session.clone(),
            level: self.level.clone(),
            since: self.since.clone(),
            until: self.until.clone(),
            plugin: self.plugin.clone(),
            search: self.search.clone(),
            before_id: self.before_id.clone(),
            limit: self.limit,
        }
    }
}

/// 一次导出请求解析出来的东西：过滤器 + 导出行数。
struct AggregateLogExportPlan {
    filter: AggregateLogFilter,
    /// 导出行数上限（夹到 `1..=EXPORT_ROW_LIMIT`）；真正取数时多要一行判 `hasMore`。
    rows: i64,
    /// 归一后的搜索词，回显进 JSON 的 `filters`。
    search: LogSearch,
}

/// 查询串 → 导出的过滤器。筛选部分复用 [`aggregate_filter_parts`]，所以「导出的行
/// 集合 = 同一筛选下页面第一屏看到的那批」是结构上成立的，不是靠两处代码巧合。
fn aggregate_log_export_plan(query: &AggregateLogExportQuery) -> ApiResult<AggregateLogExportPlan> {
    let rows = query
        .limit
        .unwrap_or(EXPORT_ROW_LIMIT)
        .clamp(1, EXPORT_ROW_LIMIT);
    let parts = aggregate_filter_parts(&query.as_log_query())?;
    Ok(AggregateLogExportPlan {
        filter: AggregateLogFilter {
            session_id: parts.session,
            min_level: parts.min_level,
            since: parts.since,
            until: parts.until,
            plugins: parts.plugins,
            search: parts.search.search.clone(),
            // 这里的 `limit` 只是为了让过滤器自身自洽（真正的行数走
            // `Store::export_aggregate_logs` 的显式参数——那条路不会被
            // `normalized()` 夹到分页的 501）。
            limit: rows + 1,
            // 导出不接游标：见 `AggregateLogExportQuery::before_id` 的注释。
            before_id: None,
        },
        rows,
        search: parts.search,
    })
}

/// CSV 的一个字段：只有含分隔符/引号/换行时才加引号，引号按 RFC4180 双写。
///
/// 和 `routes/audit.rs` 里的 `csv_field` 是同一条规则的另一份实现：两个路由各管一种
/// 导出，共用的话得把它搬到某个公共模块里，为六行代码多一层依赖不划算——所以
/// **改口径时两处一起改**（测试各自钉着）。
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// 导出的 CSV 正文：UTF-8 BOM + 固定表头 + CRLF 行尾。
///
/// - **BOM 是刚需**：Excel 见到没有 BOM 的 UTF-8 会按本地代码页读，中文全变乱码；
/// - **CRLF 也是刚需**：RFC4180 这么要求的，而且用 Excel 打开时行尾不带 `\r` 的
///   文件偶尔会多出一整行空行；
/// - `message` 里的换行**原样保留**（引号内换行是合法的 CSV），压成空格会改掉
///   日志原文——导出的意义就是留档，不是给眼睛看的摘要；
/// - 列固定为 `at,plugin,level,session,message`，顺序即表头顺序；没有 `id`：
///   留档给的是人看的时间线，`id` 是宿主的内部游标。
fn export_csv(entries: &[AggregateLogEntry]) -> String {
    /// 表头，同时钉住列序（文档、冒烟、前端模板都按这个顺序）。
    const COLUMNS: [&str; 5] = ["at", "plugin", "level", "session", "message"];
    let mut body = String::from("\u{feff}");
    body.push_str(&COLUMNS.join(","));
    body.push_str("\r\n");
    for entry in entries {
        let row = [
            csv_field(&entry.at),
            csv_field(&entry.plugin_id),
            csv_field(&entry.level),
            // 未归属回合的日志导出成空列，而不是字面量 `null`：这一列在 Excel 里
            // 要能直接当「有没有会话」来筛。
            csv_field(entry.session_id.as_deref().unwrap_or("")),
            csv_field(&entry.message),
        ];
        body.push_str(&row.join(","));
        body.push_str("\r\n");
    }
    body
}

/// `GET /api/plugins/logs/export?format=csv|json&session=&level=&since=&until=&plugin=&search=&limit=`：
/// 把**当前筛选下最新的一批**日志导成附件（页面上的「导出留档」用它）。
///
/// 与 `GET /api/plugins/logs` 共用同一套筛选（同一个 [`aggregate_filter_parts`]），
/// 但行为按「留档」而不是「浏览」来定：
/// - `session`：只导出这个会话写的行；空白与省略等价（全部会话）。会话不存在不报
///   404——日志是历史事实，会话删了档案还得能查；
/// - `format`：`csv`（缺省）或 `json`，其它值 400；
/// - `limit` 只能往小里给：缺省 `EXPORT_ROW_LIMIT`，超过也按它处理，**并在响应头
///   `x-lumen-truncated: 1` 说明「还有更多」**（没截断时不带这个头，客户端只看
///   头在不在，不用解析正文）；
/// - **不接 `beforeId`**：导出给的是快照，不是可续传的分片。接了游标，用户会以为
///   下一个文件能接着上一个导，而页面的「加载更早」又是另一套游标——两条语义打架
///   的地方迟早会导出一份带洞的档案。传了也不报错，直接忽略（见
///   [`AggregateLogExportQuery::before_id`]）；
/// - **没有 `levels` / `plugins` tally**：那是「视图」，回答「这个窗口里谁多谁少」；
///   导出的是「数据」，一张 tally 表混在两个格式里只会让 CSV 多出几行不属于日志的
///   东西；
/// - `content-disposition` 的文件名用 UTC 日期（`lumen-plugin-logs-2026-11-30.csv`），
///   和 audit 导出的 `lumen-audit-<date>.<ext>` 同一套写法。
///
/// CSV 与 JSON 的差别只在**正文**：JSON 额外带上 `exportedAt` / `filters`（归一后的
/// 筛选条件，便于事后核对「这份档案是按什么条件导的」）/ `count` / `hasMore`，
/// `items` 与列表端点的 item 同形同序（新 → 旧）。
///
/// `meta=1`（只对 `csv` 生效，配 `json` 是 400）**不改正文一个字节**，只多一个
/// `x-lumen-meta-sha256: <hex>` 响应头：它是「这份 CSV 的口径 JSON」的 sha256——
/// 也就是把 `{exportedAt, filters, count, hasMore}`（与 `format=json` 的正文同形，
/// 只是没有 `items`）按**紧凑 JSON / 键按字典序 / 非 ASCII 原样 UTF-8** 序列化出来的
/// 那串字节。客户端照文档自己拼一份、算一遍，就知道口径对不对得上（序列化口径见
/// `docs/API.md` 的「插件日志导出」）。
///
/// 为什么不是 `x-lumen-meta: <base64url(JSON)>`：头里塞大对象会被网关截断，而
/// `filters.plugin` 装满 64 个 id 时能撑到几 KB；为什么 HTTP 侧**不产第二个文件**：
/// 一个 URL 突然下两个文件，浏览器（和 `curl -O`）会拦掉第二个，用户手里只剩一个
/// 没有旁挂的 CSV。要真文件请用 CLI 的 `--meta`。
async fn aggregate_logs_export(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AggregateLogExportQuery>,
) -> ApiResult<Response> {
    let format = ExportFormat::parse(query.format.as_deref())?;
    let want_meta = parse_meta_flag(query.meta.as_deref())?;
    // JSON 正文自己就带着 `exportedAt`/`filters`/`count`/`hasMore`，再挂一个摘要头是
    // 同一件事说两遍；更糟的是客户端会以为「还有一个 meta 文件要下」。直接说清楚。
    if want_meta && format == ExportFormat::Json {
        return Err(ApiError::bad_request(
            "meta 只对 csv 生效（json 自带 filters）",
        ));
    }
    let plan = aggregate_log_export_plan(&query)?;
    let mut entries = state
        .store
        .export_aggregate_logs(&plan.filter, plan.rows + 1)
        .await
        .api()?;
    // 多要的那一行只说明「还有更多」，不进文件。
    let has_more = entries.len() as i64 > plan.rows;
    entries.truncate(plan.rows as usize);

    let exported_at = time::now_iso();
    let date = exported_at.get(..10).unwrap_or("logs");
    let filename = format!("lumen-plugin-logs-{date}.{}", format.extension());
    // 回显**归一后**的条件（`level` 的大小写、`since` 的毫秒串、搜索词的 trim +
    // 截断都在这一层生效），和列表端点一个口径。JSON 正文与 `meta` 的指纹共用这一份：
    // 两处各拼一遍 JSON，迟早会在某个字段名上分叉。
    let filters = json!({
        "session": plan.filter.session_id,
        "level": plan.filter.min_level.map(LogLevel::as_str),
        "since": plan.filter.since,
        "until": plan.filter.until,
        "plugin": plan.filter.plugins,
        "search": plan.search.search,
    });
    let body = match format {
        ExportFormat::Csv => export_csv(&entries),
        ExportFormat::Json => json!({
            "exportedAt": exported_at,
            "filters": filters,
            "count": entries.len(),
            "hasMore": has_more,
            "items": entries,
        })
        // `Value` 的 Display 就是紧凑 JSON，不会失败，所以这里是纯字符串拼装。
        .to_string(),
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    if has_more {
        headers.insert(
            HeaderName::from_static("x-lumen-truncated"),
            HeaderValue::from_static("1"),
        );
    }
    if want_meta {
        // 算的是「客户端照着文档自己拼出来的那份口径 JSON」，**不是** CSV 正文的哈希：
        // 正文里没有 `exportedAt`/`filters`/`count`，正文哈希对客户端核对口径毫无用处。
        let meta_body = json!({
            "exportedAt": exported_at,
            "filters": filters,
            "count": entries.len(),
            "hasMore": has_more,
        })
        .to_string();
        headers.insert(
            HeaderName::from_static("x-lumen-meta-sha256"),
            HeaderValue::from_str(&sha256_hex(meta_body.as_bytes()))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
    Ok((headers, body).into_response())
}

/// `GET /api/plugins/{id}/logs`：最近的插件日志（新的在前）+ 当前筛选下的总条数
/// + 全量等级计数 + 会话汇总。
///
/// 返回 `{id, items, entries, total, levels, since, until, hasMore, sessions,
/// search, searchTruncated}`：
/// - `items` 是本页明细（新 → 旧），`entries` 是同内容的旧字段名（web 端与
///   `scripts/e2e-web.mjs` 读的都是它，两个名字指向同一个数组，不算两份数据）；
/// - `total` 是**当前筛选下**的条数（`sessionId` + `level` + `since`/`until` +
///   `search` 都算），**不含** `beforeId`/`limit`——翻页时它必须不动；
/// - `levels` 是该插件**全量**的四级计数，不受任何筛选影响（见存储层
///   `PluginLogLevelCounts` 的注释：下拉里的「≥ warn（12）」不能自己也被筛过）；
/// - `since`/`until` 回显归一后的时间串（没传就是 `null`），前端据此确认窗口；
/// - `search` 回显归一后（trim + 截断到 200 字符）的搜索词，没搜就是 `null`；
///   `searchTruncated` 为 `true` 时说明原词被截断了（**不报错**，但要能看见）；
/// - `hasMore` 表示在这个筛选下还有更早的行，页面据此决定「加载更早」是否可点。
///
/// `sessions` 仍只受 `since` 影响（不受当前 `sessionId`/`level` 影响）——下拉选项
/// 不能因为选中某一项就只剩一项。插件不存在时 404：空列表会被误读成「它从来没打过日志」。
async fn plugin_logs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<PluginLogQuery>,
) -> ApiResult<Json<Value>> {
    let _ = plugins_bridge::get(&state.plugins, &id).await.api()?;
    let plan = log_query_plan(&id, &query)?;
    let mut entries = state
        .store
        .list_plugin_logs_filtered(&plan.filter)
        .await
        .api()?;
    // 存储层按 `plan.filter.limit`（page + 1）抓：多出来那一行只说明「还有更早的」。
    let has_more = entries.len() as i64 > plan.page;
    entries.truncate(plan.page as usize);
    let total = state
        .store
        .count_plugin_logs_filtered(&plan.filter)
        .await
        .api()?;
    let levels = state.store.plugin_log_levels(&id).await.api()?;
    let summaries = state
        .store
        .plugin_log_sessions(&id, PLUGIN_LOG_SESSION_LIMIT, plan.filter.since.as_deref())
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
        "items": entries,
        "entries": entries,
        "total": total,
        "levels": levels,
        "since": plan.filter.since,
        "until": plan.filter.until,
        "hasMore": has_more,
        "sessions": sessions,
        "search": plan.search.search,
        "searchTruncated": plan.search.truncated,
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

/// `GET /api/plugins/market/upgrade-plan/last`：上一次定期检查的结果。
///
/// **纯读**：只读设置（拿当前间隔）与进程内快照，既不调度也不装东西。后台任务没开
/// （间隔 0）或还没跑过时，`checkedAt` 是 `null`、`sources` 是空数组——客户端据此
/// 显示「未开启自动检查」而不是编一个时间。
async fn market_upgrade_plan_last(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let settings = state.store.app_settings().await.api()?;
    let view = scheduled_report_view(
        settings.plugins.auto_upgrade.check_every_hours,
        scheduled_report(),
    );
    Ok(Json(serde_json::to_value(view).api()?))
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

// ---------------------------------------------------------------------------
// 定期检查（默认关闭）：只算建议，结果只活在进程内存里
// ---------------------------------------------------------------------------

/// 后台循环醒着的节奏：60 秒看一眼「到点没有」，到点才真算。具体间隔由设置决定。
pub const SCHEDULED_CHECK_TICK_SECS: u64 = 60;

/// 一个收藏源在该轮里的结论。单个源失败只写进自己的 `error`，不影响别的源。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledSourceReport {
    /// 被问的那个仓库（远程原样，本地已是绝对路径）。
    pub repo: String,
    /// 这一源算成功了吗。`false` 时 `upgradable` / `blocked` 都是 0。
    pub ok: bool,
    pub upgradable: usize,
    pub blocked: usize,
    /// 失败原文（`ok=true` 时不出现，省得客户端判断空串）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ScheduledSourceReport {
    /// 单源失败：计数归零，错误原文照抄给界面 / CLI。
    fn failed(repo: &str, error: String) -> Self {
        Self {
            repo: repo.to_string(),
            ok: false,
            upgradable: 0,
            blocked: 0,
            error: Some(error),
        }
    }
}

/// 一轮检查的合计：`sources` 是问过的源数（含失败的那些）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledSummary {
    pub upgradable: usize,
    pub blocked: usize,
    pub sources: usize,
}

/// 一次定期检查的结果。
///
/// **为什么放内存不落库**：它是「派生视图」——同一份数据随时能用
/// `GET /api/plugins/market/upgrade-plan` 重算出来，落库只会多出一张要迁移、要清理、
/// 还可能和真实索引对不上的表。时间戳（`checkedAt` / `nextCheckAt`）是 UTC、秒级 RFC3339，
/// 与 API 其它时间戳同形。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledReport {
    /// 这一轮是什么时候算的。
    pub checked_at: String,
    /// 算这一轮时生效的间隔（小时）。
    pub every_hours: u32,
    /// 按这个间隔算的下一轮时间：`checkedAt + everyHours`。
    pub next_check_at: String,
    pub sources: Vec<ScheduledSourceReport>,
    pub summary: ScheduledSummary,
}

/// 快照本体：进程内一份，重启清零（重启后第一轮就是「到点」，见 [`scheduled_decision`]）。
static SCHEDULED_REPORT: OnceLock<RwLock<Option<ScheduledReport>>> = OnceLock::new();

fn scheduled_slot() -> &'static RwLock<Option<ScheduledReport>> {
    SCHEDULED_REPORT.get_or_init(|| RwLock::new(None))
}

/// 读快照（克隆一份出去，锁只在这里待着）。只读，绝不触发检查。
pub fn scheduled_report() -> Option<ScheduledReport> {
    scheduled_slot()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 写入快照：后台任务与测试共用同一个入口。
pub fn store_scheduled_report(report: ScheduledReport) {
    *scheduled_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(report);
}

/// 清掉快照（只给测试与「关掉自动检查」用；生产路径上重启即清空）。
pub fn clear_scheduled_report() {
    store_scheduled_report_opt(None)
}

fn store_scheduled_report_opt(report: Option<ScheduledReport>) {
    *scheduled_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = report;
}

/// `GET …/upgrade-plan/last` 的响应体：**当前设置**的开关与间隔 + 上一次的结论。
///
/// - `enabled` 只看间隔（`0` = 关）；没有收藏源时后台不动手，但开关本身还是「开着的」，
///   界面要能显示「每 N 小时检查（还没有收藏源）」。
/// - `nextCheckAt` 用**当前**间隔重算：改过间隔之后，快照里那个旧值已经不作数了。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledReportView {
    pub enabled: bool,
    pub every_hours: u32,
    pub checked_at: Option<String>,
    pub next_check_at: Option<String>,
    pub sources: Vec<ScheduledSourceReport>,
    pub summary: ScheduledSummary,
}

/// 把「当前设置 + 快照」拼成响应体；从没跑过时 `checkedAt`/`nextCheckAt` 都是 `null`。
pub fn scheduled_report_view(
    every_hours: u32,
    snapshot: Option<ScheduledReport>,
) -> ScheduledReportView {
    let enabled = every_hours != 0;
    let Some(report) = snapshot else {
        return ScheduledReportView {
            enabled,
            every_hours,
            checked_at: None,
            next_check_at: None,
            sources: Vec::new(),
            summary: ScheduledSummary::default(),
        };
    };
    let next_check_at = if enabled {
        hours_after(&report.checked_at, every_hours)
    } else {
        None
    };
    ScheduledReportView {
        enabled,
        every_hours,
        checked_at: Some(report.checked_at),
        next_check_at,
        sources: report.sources,
        summary: report.summary,
    }
}

/// `iso` 之后 `hours` 小时的 RFC3339（UTC、秒级）；解析不了就返回 `None`。
fn hours_after(iso: &str, hours: u32) -> Option<String> {
    let base = DateTime::parse_from_rfc3339(iso).ok()?.with_timezone(&Utc);
    Some(
        (base + chrono::Duration::hours(i64::from(hours)))
            .to_rfc3339_opts(SecondsFormat::Secs, true),
    )
}

/// 后台这一轮该干什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduledDecision {
    /// 没开：间隔为 0，或一个收藏源都没有（没地方出建议）。
    Off,
    /// 开着，但还没到点。
    NotDue,
    /// 到点，该算一轮。
    Due,
}

/// 调度判据：`上次检查 + 设置里的间隔` 是否已过。
///
/// - 间隔 0 → [`ScheduledDecision::Off`]；没有收藏源 → 也是 `Off`（算了也是空单）。
/// - 从没算过（进程刚起来、或刚打开开关）→ `Due`：重启后内存快照清零，第一轮立刻补一次。
/// - 时间戳解析不了 → 按 `Due` 处理：宁可多算一次只读计划，也别永远不跑。
///
/// 「到点」只看 `checkedAt` 与**当前**间隔，所以把间隔从小改大、从大改小都立刻按新
/// 间隔重排下次时间（改小 = 下次更早，不必等旧周期走完）。
pub fn scheduled_decision(
    every_hours: u32,
    repos: &[String],
    last_checked_at: Option<&str>,
    now: DateTime<Utc>,
) -> ScheduledDecision {
    if every_hours == 0 || repos.is_empty() {
        return ScheduledDecision::Off;
    }
    let Some(last) = last_checked_at else {
        return ScheduledDecision::Due;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(last) else {
        return ScheduledDecision::Due;
    };
    let due = last.with_timezone(&Utc) + chrono::Duration::hours(i64::from(every_hours));
    if now >= due {
        ScheduledDecision::Due
    } else {
        ScheduledDecision::NotDue
    }
}

/// 跑一轮：逐源 [`upgrade_plan`]（只读索引 + 本机版本表），**绝不调用安装器**。
///
/// 单源失败不进 `Result`：错误落到那一项的 `error` 里，其它源照算——一份报告里
/// 「A 源通了、B 源挂了」比整轮失败有用得多。
pub async fn run_scheduled_check(
    host: &lumen_plugins::PluginHost,
    repos: &[String],
    policy: &lumen_core::models::AutoUpgrade,
    trusted: &[String],
    retired: &[String],
    now: DateTime<Utc>,
) -> ScheduledReport {
    let mut sources = Vec::with_capacity(repos.len());
    for repo in repos {
        match upgrade_plan(host, repo, policy, trusted, retired).await {
            Ok(plan) => sources.push(ScheduledSourceReport {
                repo: plan.repo,
                ok: true,
                upgradable: plan.upgradable,
                blocked: plan.blocked,
                error: None,
            }),
            Err(err) => sources.push(ScheduledSourceReport::failed(repo, err.message())),
        }
    }
    let summary = ScheduledSummary {
        upgradable: sources.iter().map(|item| item.upgradable).sum(),
        blocked: sources.iter().map(|item| item.blocked).sum(),
        sources: sources.len(),
    };
    let checked_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let next_check_at =
        hours_after(&checked_at, policy.check_every_hours).unwrap_or_else(|| checked_at.clone());
    ScheduledReport {
        checked_at,
        every_hours: policy.check_every_hours,
        next_check_at,
        sources,
        summary,
    }
}

/// 后台那一轮到底做了什么：给 `main.rs` 记日志用（也方便测试断言「没开」）。
#[derive(Debug, Clone)]
pub enum ScheduledTick {
    /// 没开：间隔 0，或一个收藏源都没有。
    Off,
    /// 开着，但没到点。
    NotDue,
    /// 算完并写进快照了。
    Done(ScheduledReport),
}

/// 后台循环的一轮：判到点 → 逐源算计划 → 记快照。**不装任何东西、不写库。**
///
/// 时间取的是这一刻的 `Utc::now()`；测试直接调 [`scheduled_decision`] /
/// [`run_scheduled_check`] 注入自己喜欢的「现在」，不必等真实时间流过。
pub async fn scheduled_check_tick(
    host: &lumen_plugins::PluginHost,
    plugins: &lumen_core::models::PluginSettings,
) -> ScheduledTick {
    let policy = &plugins.auto_upgrade;
    let repos = plugins.normalized_market_repos();
    let last = scheduled_report().map(|report| report.checked_at);
    let decision = scheduled_decision(
        policy.check_every_hours,
        &repos,
        last.as_deref(),
        Utc::now(),
    );
    let ScheduledDecision::Due = decision else {
        return if decision == ScheduledDecision::Off {
            ScheduledTick::Off
        } else {
            ScheduledTick::NotDue
        };
    };
    let trusted = plugins.normalized_keys();
    let retired = plugins.normalized_retired_keys();
    let report = run_scheduled_check(host, &repos, policy, &trusted, &retired, Utc::now()).await;
    store_scheduled_report(report.clone());
    ScheduledTick::Done(report)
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

#[cfg(test)]
mod scheduled_check_tests {
    //! 定期检查的三件事：没开时的形状、到点判据、跑一轮之后的摘要。
    //!
    //! 全部走可注入的「现在」和临时目录，绝不真睡 6 小时、也绝不碰网络。

    use super::{
        clear_scheduled_report, run_scheduled_check, scheduled_decision, scheduled_report,
        scheduled_report_view, store_scheduled_report, ScheduledDecision,
    };
    use chrono::{DateTime, SecondsFormat, Utc};
    use lumen_core::{config::AppConfig, ids, models::AutoUpgrade};
    use lumen_plugins::{registry::RegistryIndex, PluginHost};
    use lumen_store::Store;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("lumen-{tag}-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// 一个把数据目录钉在临时目录里的宿主：只用来查本机版本表，不装任何东西。
    fn host(root: &Path) -> std::sync::Arc<PluginHost> {
        let config = AppConfig::resolve(Some(root.to_path_buf()), None).unwrap();
        let store = Store::open(config.db_path()).unwrap();
        PluginHost::new(store, config).unwrap()
    }

    fn policy(hours: u32) -> AutoUpgrade {
        AutoUpgrade {
            enabled: true,
            channel: "patch".to_string(),
            trust_required: false,
            check_every_hours: hours,
        }
    }

    fn iso(now: DateTime<Utc>) -> String {
        now.to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    #[test]
    fn last_view_before_any_check_is_off_and_empty() {
        clear_scheduled_report();
        let view = scheduled_report_view(0, scheduled_report());
        assert!(!view.enabled);
        assert_eq!(view.every_hours, 0);
        assert!(view.checked_at.is_none(), "从没跑过就没有时间戳");
        assert!(view.next_check_at.is_none());
        assert!(view.sources.is_empty());
        assert_eq!(view.summary.sources, 0);
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::json!({
                "enabled": false,
                "everyHours": 0,
                "checkedAt": null,
                "nextCheckAt": null,
                "sources": [],
                "summary": { "upgradable": 0, "blocked": 0, "sources": 0 },
            })
        );
        assert!(scheduled_report().is_none(), "读视图不能顺手写快照");
    }

    #[test]
    fn decision_follows_last_check_plus_current_interval() {
        let repos = vec!["/srv/lumen/plugin-repo".to_string()];
        let now = Utc::now();
        let hours_ago = |hours: i64| iso(now - chrono::Duration::hours(hours));

        // 关着、或一个源都没收藏 → 没开（算了也是空单）。
        assert_eq!(
            scheduled_decision(0, &repos, Some(&hours_ago(1000)), now),
            ScheduledDecision::Off
        );
        assert_eq!(
            scheduled_decision(6, &[], Some(&hours_ago(1000)), now),
            ScheduledDecision::Off
        );
        // 进程刚起来（内存里没有快照）→ 立刻补一轮，别等满 6 小时。
        assert_eq!(
            scheduled_decision(6, &repos, None, now),
            ScheduledDecision::Due
        );
        // 差了 5 小时 → 还不到点；满 6 小时 → 到点。
        assert_eq!(
            scheduled_decision(6, &repos, Some(&hours_ago(5)), now),
            ScheduledDecision::NotDue
        );
        assert_eq!(
            scheduled_decision(6, &repos, Some(&hours_ago(6)), now),
            ScheduledDecision::Due
        );
        // 时间戳坏了按「到点」处理：宁可多算一次只读计划。
        assert_eq!(
            scheduled_decision(6, &repos, Some("不是时间"), now),
            ScheduledDecision::Due
        );
        // 间隔从大改小：下次时间按新间隔重排，所以 7 小时前的检查在 6 小时制下立刻到点。
        assert_eq!(
            scheduled_decision(6, &repos, Some(&hours_ago(7)), now),
            ScheduledDecision::Due
        );
    }

    #[tokio::test]
    async fn one_scheduled_round_summarizes_each_source_and_keeps_going_after_a_failure() {
        clear_scheduled_report();
        let dir = temp_dir("scheduled-check");
        let host = host(&dir.0);

        // 一个好源（空索引：本机什么都没装 → 0 可升、0 挡住）。
        let good = dir.0.join("repo");
        std::fs::create_dir_all(&good).unwrap();
        RegistryIndex::build(&good, Some("定期检查测试源".to_string()))
            .unwrap()
            .write(&good.join("index.json"))
            .unwrap();
        // 一个坏源：目录不存在。它只该弄脏自己那一项。
        let missing = dir.0.join("missing-repo");
        let repos = vec![
            good.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
        ];

        let now = Utc::now();
        let report = run_scheduled_check(&host, &repos, &policy(6), &[], &[], now).await;

        assert_eq!(report.every_hours, 6);
        assert_eq!(report.checked_at, iso(now));
        assert_eq!(report.sources.len(), 2, "每个收藏源都要有自己的结论");
        let first = &report.sources[0];
        assert!(first.ok, "空索引不该失败：{:?}", first.error);
        assert_eq!((first.upgradable, first.blocked), (0, 0));
        assert!(first.error.is_none(), "成功的那项不该带 error 字段");
        let second = &report.sources[1];
        assert!(!second.ok);
        assert_eq!(second.repo, repos[1]);
        assert!(second
            .error
            .as_deref()
            .is_some_and(|message| !message.is_empty()));
        assert_eq!(
            report.summary,
            super::ScheduledSummary {
                upgradable: 0,
                blocked: 0,
                sources: 2,
            }
        );
        // 下一轮 = 这一轮 + 间隔；两个时间戳都是秒级 RFC3339。
        let checked = DateTime::parse_from_rfc3339(&report.checked_at).unwrap();
        let next = DateTime::parse_from_rfc3339(&report.next_check_at).unwrap();
        assert_eq!(
            next.signed_duration_since(checked),
            chrono::Duration::hours(6)
        );
        assert_eq!(report.next_check_at, iso(now + chrono::Duration::hours(6)));

        // 快照写进去之后：开着 → 有下次时间；关掉 → 保留结论但 nextCheckAt 变 null。
        store_scheduled_report(report.clone());
        let on = scheduled_report_view(6, scheduled_report());
        assert!(on.enabled);
        assert_eq!(on.checked_at.as_deref(), Some(report.checked_at.as_str()));
        assert!(on.next_check_at.is_some());
        assert_eq!(on.summary.sources, 2);
        let off = scheduled_report_view(0, scheduled_report());
        assert!(!off.enabled);
        assert!(off.next_check_at.is_none());
        assert_eq!(off.sources.len(), 2, "关掉开关不抹掉上次结论");
        clear_scheduled_report();
        assert!(scheduled_report().is_none());
    }
}

/// `/logs` 的查询串解析：**参数校验**是这一层唯一的脏活，所以单独拿出来直接测，
/// 不必起整套路由（`tests/plugin_logs.rs` 覆盖的是 HTTP 形状）。
#[cfg(test)]
mod log_filter_tests {
    use super::*;
    use lumen_store::plugin_logs::PLUGIN_LOG_SEARCH_MAX;

    /// 期待 400 的用例统一从这里取错误，顺手断言状态码。
    fn bad(query: PluginLogQuery) -> ApiError {
        let err = log_query_plan("demo", &query)
            .err()
            .expect("这个查询串应当被拒");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{}", err.message());
        assert_eq!(err.code(), "bad_request");
        err
    }

    #[test]
    fn unknown_level_is_400_and_names_the_choices() {
        let err = bad(PluginLogQuery {
            level: Some("verbose".into()),
            ..Default::default()
        });
        assert_eq!(
            err.message(),
            "未知的日志级别：verbose（可选 debug / info / warn / error）"
        );

        // 大小写与空白归一；空串等于没传（不是错误）。
        let plan = log_query_plan(
            "demo",
            &PluginLogQuery {
                level: Some(" WARN ".into()),
                ..Default::default()
            },
        )
        .expect("WARN 是合法等级");
        assert_eq!(plan.filter.min_level, Some(LogLevel::Warn));
        assert_eq!(plan.page, PLUGIN_LOG_LIMIT);
        assert_eq!(
            plan.filter.limit,
            PLUGIN_LOG_LIMIT + 1,
            "存储层要多取一条用来判断 hasMore"
        );
        let plan = log_query_plan(
            "demo",
            &PluginLogQuery {
                level: Some("   ".into()),
                ..Default::default()
            },
        )
        .expect("空白等级等于不筛");
        assert_eq!(plan.filter.min_level, None);
    }

    #[test]
    fn non_rfc3339_bounds_are_400_and_the_window_must_be_ordered() {
        let err = bad(PluginLogQuery {
            since: Some("2026-11-30".into()),
            ..Default::default()
        });
        assert_eq!(err.message(), "since 需要 RFC3339 时间");

        let err = bad(PluginLogQuery {
            until: Some("昨天".into()),
            ..Default::default()
        });
        assert_eq!(err.message(), "until 需要 RFC3339 时间");

        let err = bad(PluginLogQuery {
            since: Some("2026-12-02T00:00:00Z".into()),
            until: Some("2026-12-01T00:00:00Z".into()),
            ..Default::default()
        });
        assert_eq!(err.message(), "since 不能晚于 until");

        // 合法输入：时间归一成定长 UTC 毫秒串，空白等于没传，游标只去空白。
        let plan = log_query_plan(
            "demo",
            &PluginLogQuery {
                since: Some("2026-11-30T17:00:00+08:00".into()),
                until: Some("   ".into()),
                session_id: Some("  ".into()),
                before_id: Some(" ab12 ".into()),
                limit: Some(0),
                level: None,
                search: None,
            },
        )
        .expect("合法查询");
        assert_eq!(
            plan.filter.since.as_deref(),
            Some("2026-11-30T09:00:00.000Z")
        );
        assert_eq!(plan.filter.until, None);
        assert_eq!(plan.filter.session_id, None);
        assert_eq!(plan.filter.before_id.as_deref(), Some("ab12"));
        assert_eq!(plan.page, 1, "limit=0 夹到 1 条");
        assert_eq!(plan.filter.limit, 2);

        // 超上限夹到 500；多取的那一条仍在上限内（501 == PLUGIN_LOG_FETCH_MAX）。
        let plan = log_query_plan(
            "demo",
            &PluginLogQuery {
                limit: Some(10_000),
                ..Default::default()
            },
        )
        .expect("合法查询");
        assert_eq!(plan.page, PLUGIN_LOG_PAGE_MAX);
        assert_eq!(plan.filter.limit, PLUGIN_LOG_PAGE_MAX + 1);
    }

    /// 聚合端点复用同一套校验：拼错的级别在哪个端点上都是同一句 400。
    fn bad_aggregate(query: AggregateLogQuery) -> ApiError {
        let err = aggregate_log_plan(&query)
            .err()
            .expect("这个查询串应当被拒");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{}", err.message());
        assert_eq!(err.code(), "bad_request");
        err
    }

    #[test]
    fn aggregate_reuses_the_same_level_and_window_errors() {
        let err = bad_aggregate(AggregateLogQuery {
            level: Some("verbose".into()),
            ..Default::default()
        });
        assert_eq!(
            err.message(),
            "未知的日志级别：verbose（可选 debug / info / warn / error）",
            "聚合端点的文案必须和单插件版一字不差"
        );

        let err = bad_aggregate(AggregateLogQuery {
            since: Some("2026-11-30".into()),
            ..Default::default()
        });
        assert_eq!(err.message(), "since 需要 RFC3339 时间");
        let err = bad_aggregate(AggregateLogQuery {
            until: Some("昨天".into()),
            ..Default::default()
        });
        assert_eq!(err.message(), "until 需要 RFC3339 时间");
        let err = bad_aggregate(AggregateLogQuery {
            since: Some("2026-12-02T00:00:00Z".into()),
            until: Some("2026-12-01T00:00:00Z".into()),
            ..Default::default()
        });
        assert_eq!(err.message(), "since 不能晚于 until");

        // 合法输入：时间和单插件版归一到同一形状，`limit` 夹取 + 多取一条。
        let plan = aggregate_log_plan(&AggregateLogQuery {
            since: Some("2026-11-30T17:00:00+08:00".into()),
            level: Some(" WARN ".into()),
            limit: Some(0),
            ..Default::default()
        })
        .expect("合法查询");
        assert_eq!(
            plan.filter.since.as_deref(),
            Some("2026-11-30T09:00:00.000Z")
        );
        assert_eq!(plan.filter.min_level, Some(LogLevel::Warn));
        assert_eq!(plan.page, 1);
        assert_eq!(plan.filter.limit, 2);

        let plan = aggregate_log_plan(&AggregateLogQuery {
            limit: Some(10_000),
            ..Default::default()
        })
        .expect("合法查询");
        assert_eq!(plan.page, PLUGIN_LOG_PAGE_MAX);
        assert_eq!(plan.filter.limit, PLUGIN_LOG_PAGE_MAX + 1);
    }

    #[test]
    fn aggregate_plugin_csv_is_split_deduped_and_empty_means_all() {
        let plugins = |raw: Option<&str>| {
            aggregate_log_plan(&AggregateLogQuery {
                plugin: raw.map(str::to_string),
                ..Default::default()
            })
            .expect("")
            .filter
            .plugins
        };

        // `plugin=a,b` 生效：逗号分隔、两侧空白吃掉、重复只留一次（保序）。
        assert_eq!(
            plugins(Some("alpha,beta")),
            Some(vec!["alpha".to_string(), "beta".to_string()])
        );
        assert_eq!(
            plugins(Some(" beta , alpha ,beta")),
            Some(vec!["beta".to_string(), "alpha".to_string()])
        );
        // 空串 / 全空白 / 全是逗号 = 不筛（不是「一个都不要」）。
        assert_eq!(plugins(None), None);
        assert_eq!(plugins(Some("")), None);
        assert_eq!(plugins(Some("   ")), None);
        assert_eq!(plugins(Some(" , ,, ")), None);
        // 上限之外只截断，不报错；`bench,` 这种尾巴不会被当成一个插件。
        let many: Vec<String> = (0..(AGGREGATE_PLUGIN_MAX + 5))
            .map(|i| format!("p{i}"))
            .collect();
        let got = plugins(Some(&format!("{},", many.join(",")))).unwrap();
        assert_eq!(got.len(), AGGREGATE_PLUGIN_MAX);
        assert_eq!(got[0], "p0");
        assert_eq!(
            got[AGGREGATE_PLUGIN_MAX - 1],
            format!("p{}", AGGREGATE_PLUGIN_MAX - 1)
        );
    }

    /// `?session=` 的三条规则：空白等于没给、首尾空白吃掉、超过
    /// [`SESSION_FILTER_MAX`] 是 400；而「会话不存在」不是错误——这里只校验参数
    /// 形状，查不到行由存储层回答。
    #[test]
    fn aggregate_session_is_trimmed_capped_and_never_404s() {
        let filter_session = |raw: Option<&str>| {
            aggregate_log_plan(&AggregateLogQuery {
                session: raw.map(str::to_string),
                ..Default::default()
            })
            .expect("合法查询")
            .filter
            .session_id
        };

        assert_eq!(filter_session(None), None);
        assert_eq!(filter_session(Some("")), None);
        assert_eq!(filter_session(Some("   ")), None);
        assert_eq!(filter_session(Some(" s1 ")), Some("s1".to_string()));

        // 上限本身合法，不用缩短。
        let max = "x".repeat(SESSION_FILTER_MAX);
        assert_eq!(filter_session(Some(&max)), Some(max.clone()));
        let err = bad_aggregate(AggregateLogQuery {
            session: Some(format!("{max}y")),
            ..Default::default()
        });
        assert_eq!(
            err.message(),
            format!("session 最多 {SESSION_FILTER_MAX} 个字符")
        );

        // 不存在的会话不会在解析层被拒：日志是历史事实，删掉的会话也要能查。
        let plan = aggregate_log_plan(&AggregateLogQuery {
            session: Some("deleted-session".into()),
            ..Default::default()
        })
        .expect("未知会话不是 400");
        assert_eq!(plan.filter.session_id.as_deref(), Some("deleted-session"));
    }

    #[test]
    fn search_is_trimmed_truncated_and_never_400() {
        // 两条路由共用同一个归一：同一个词、同一批字段名。
        let single = log_query_plan(
            "demo",
            &PluginLogQuery {
                search: Some("  kv flush  ".into()),
                ..Default::default()
            },
        )
        .expect("");
        assert_eq!(single.filter.search.as_deref(), Some("kv flush"));
        assert_eq!(single.search.search.as_deref(), Some("kv flush"));
        assert!(!single.search.truncated);

        let aggregate = aggregate_log_plan(&AggregateLogQuery {
            search: Some("  kv flush  ".into()),
            ..Default::default()
        })
        .expect("");
        assert_eq!(aggregate.filter.search, single.filter.search);

        // 空白 = 不搜（和 `?level=` / `?sessionId=` 一个口径）。
        let blank = log_query_plan(
            "demo",
            &PluginLogQuery {
                search: Some("   ".into()),
                ..Default::default()
            },
        )
        .expect("");
        assert_eq!(blank.filter.search, None);
        assert_eq!(blank.search.search, None);
        assert!(!blank.search.truncated);

        // 超长：**不报错**，按字符截到 200，但把「截过」这件事回显出去。
        let long = "错".repeat(PLUGIN_LOG_SEARCH_MAX + 1);
        let plan = log_query_plan(
            "demo",
            &PluginLogQuery {
                search: Some(long.clone()),
                ..Default::default()
            },
        )
        .expect("搜索词超长不是 400");
        let search = plan.filter.search.expect("");
        assert_eq!(search.chars().count(), PLUGIN_LOG_SEARCH_MAX);
        assert!(plan.search.truncated, "searchTruncated 必须是 true");
        assert_eq!(plan.search.search.as_deref(), Some(search.as_str()));

        // 正好 200 不算截断（边界只越界一次）。
        let exact = "错".repeat(PLUGIN_LOG_SEARCH_MAX);
        let plan = log_query_plan(
            "demo",
            &PluginLogQuery {
                search: Some(exact),
                ..Default::default()
            },
        )
        .expect("");
        assert!(!plan.search.truncated);

        // 搜索不吃其它参数的校验口径：非法的 level / since 照旧 400。
        let err = bad(PluginLogQuery {
            search: Some("x".into()),
            level: Some("verbose".into()),
            ..Default::default()
        });
        assert_eq!(
            err.message(),
            "未知的日志级别：verbose（可选 debug / info / warn / error）"
        );

        // 聚合侧：search 只落到 filter，不会顺带把 plugins 解释坏。
        let plan = aggregate_log_plan(&AggregateLogQuery {
            search: Some("timeout".into()),
            plugin: Some("alpha,beta".into()),
            ..Default::default()
        })
        .expect("");
        assert_eq!(plan.filter.search.as_deref(), Some("timeout"));
        assert_eq!(
            plan.filter.plugins,
            Some(vec!["alpha".to_string(), "beta".to_string()])
        );
    }

    // -----------------------------------------------------------------------
    // 导出（`/plugins/logs/export`）
    // -----------------------------------------------------------------------

    /// 导出侧期待 400 的用例（`format` 的校验不在这里，它不走 plan）。
    fn export_bad(query: AggregateLogExportQuery) -> ApiError {
        let err = aggregate_log_export_plan(&query)
            .err()
            .expect("这个导出查询串应当被拒");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{}", err.message());
        assert_eq!(err.code(), "bad_request");
        err
    }

    #[test]
    fn export_format_defaults_to_csv_and_names_the_choices_in_the_400() {
        assert_eq!(ExportFormat::parse(None).unwrap(), ExportFormat::Csv);
        // 空串按「没传」处理（和 plugin= / search= 一个口径），大小写与空白不敏感。
        assert_eq!(ExportFormat::parse(Some("")).unwrap(), ExportFormat::Csv);
        assert_eq!(ExportFormat::parse(Some("  ")).unwrap(), ExportFormat::Csv);
        assert_eq!(
            ExportFormat::parse(Some(" CSV ")).unwrap(),
            ExportFormat::Csv
        );
        assert_eq!(
            ExportFormat::parse(Some("Json")).unwrap(),
            ExportFormat::Json
        );

        let err = ExportFormat::parse(Some("xml")).expect_err("xml 不是可选格式");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert_eq!(err.code(), "bad_request");
        assert_eq!(
            err.message(),
            "format 只能是 csv 或 json（缺省 csv）",
            "400 必须点名可选值"
        );

        assert_eq!(ExportFormat::Csv.extension(), "csv");
        assert_eq!(ExportFormat::Json.extension(), "json");
        assert_eq!(ExportFormat::Csv.content_type(), "text/csv; charset=utf-8");
        assert_eq!(
            ExportFormat::Json.content_type(),
            "application/json; charset=utf-8"
        );
    }

    /// `meta` 是真/假两种取值：缺省关、空串算没传、大小写与空白不敏感、别的值 400。
    #[test]
    fn meta_flag_accepts_only_yes_and_no() {
        assert!(!parse_meta_flag(None).unwrap(), "缺省关");
        assert!(!parse_meta_flag(Some("")).unwrap(), "空串按没传");
        assert!(!parse_meta_flag(Some("0")).unwrap());
        assert!(!parse_meta_flag(Some(" FALSE ")).unwrap());
        assert!(parse_meta_flag(Some("1")).unwrap());
        assert!(parse_meta_flag(Some("True")).unwrap());

        let err = parse_meta_flag(Some("yes")).expect_err("别的值一律 400");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn export_limit_can_only_go_down_and_before_id_is_dropped() {
        assert_eq!(EXPORT_ROW_LIMIT, 5000, "上限就是文档里写死的 5000");

        let plan = aggregate_log_export_plan(&AggregateLogExportQuery::default()).expect("");
        assert_eq!(plan.rows, EXPORT_ROW_LIMIT, "缺省就导满");
        assert_eq!(
            plan.filter.limit,
            EXPORT_ROW_LIMIT + 1,
            "存储层多取一条判 hasMore"
        );
        assert_eq!(plan.filter.before_id, None);

        // 往小里给照办……
        let plan = aggregate_log_export_plan(&AggregateLogExportQuery {
            limit: Some(7),
            ..Default::default()
        })
        .expect("");
        assert_eq!(plan.rows, 7);
        assert_eq!(plan.filter.limit, 8);
        // ……往大里给按上限（不是 400：导出只想多要，不该因此拿不到文件）。
        let plan = aggregate_log_export_plan(&AggregateLogExportQuery {
            limit: Some(999_999),
            ..Default::default()
        })
        .expect("");
        assert_eq!(plan.rows, EXPORT_ROW_LIMIT);
        // 非正数夹到 1：`limit=0` 不该变成「空文件」这种看不出原因的结果。
        for limit in [0, -3] {
            let plan = aggregate_log_export_plan(&AggregateLogExportQuery {
                limit: Some(limit),
                ..Default::default()
            })
            .expect("");
            assert_eq!(plan.rows, 1);
        }

        // 游标收下但不理（列表页的地址栏里带着 `beforeId` 时，导出也不该 400）。
        let plan = aggregate_log_export_plan(&AggregateLogExportQuery {
            before_id: Some(" 01j9zabc ".into()),
            ..Default::default()
        })
        .expect("");
        assert_eq!(
            plan.filter.before_id, None,
            "导出是快照，不接游标；传了也忽略"
        );
        // 而列表那条路照旧认游标，这里顺手钉住两边的差别。
        let page = aggregate_log_plan(&AggregateLogQuery {
            before_id: Some(" 01j9zabc ".into()),
            ..Default::default()
        })
        .expect("");
        assert_eq!(page.filter.before_id.as_deref(), Some("01j9zabc"));
    }

    #[test]
    fn export_shares_every_filter_and_every_error_with_the_list() {
        // 同一份筛选在两条路上必须逐字等价——导出的行集合是「页面第一屏那批」。
        let export = aggregate_log_export_plan(&AggregateLogExportQuery {
            session: Some(" s1 ".into()),
            level: Some(" WARN ".into()),
            since: Some("2026-11-29T00:00:00Z".into()),
            until: Some("2026-11-30T23:00:00+08:00".into()),
            plugin: Some("alpha, beta,alpha,, ".into()),
            search: Some("  kv 写入  ".into()),
            ..Default::default()
        })
        .expect("");
        let page = aggregate_log_plan(&AggregateLogQuery {
            session: Some(" s1 ".into()),
            level: Some(" WARN ".into()),
            since: Some("2026-11-29T00:00:00Z".into()),
            until: Some("2026-11-30T23:00:00+08:00".into()),
            plugin: Some("alpha, beta,alpha,, ".into()),
            search: Some("  kv 写入  ".into()),
            ..Default::default()
        })
        .expect("");
        assert_eq!(export.filter.session_id, page.filter.session_id);
        assert_eq!(
            export.filter.session_id.as_deref(),
            Some("s1"),
            "导出与列表共用同一个 session 归一"
        );
        assert_eq!(export.filter.min_level, page.filter.min_level);
        assert_eq!(export.filter.since, page.filter.since);
        assert_eq!(export.filter.until, page.filter.until);
        assert_eq!(export.filter.plugins, page.filter.plugins);
        assert_eq!(export.filter.search, page.filter.search);
        assert_eq!(export.search.search, page.search.search);
        assert_eq!(
            export.filter.since.as_deref(),
            Some("2026-11-29T00:00:00.000Z"),
            "since 归一成定长 UTC 毫秒串"
        );

        // 错误也是同一句：拼错的级别、倒序的时间窗。
        assert_eq!(
            export_bad(AggregateLogExportQuery {
                level: Some("verbose".into()),
                ..Default::default()
            })
            .message(),
            "未知的日志级别：verbose（可选 debug / info / warn / error）"
        );
        assert_eq!(
            export_bad(AggregateLogExportQuery {
                since: Some("2026-11-30".into()),
                ..Default::default()
            })
            .message(),
            "since 需要 RFC3339 时间"
        );
        assert_eq!(
            export_bad(AggregateLogExportQuery {
                since: Some("2026-12-02T00:00:00Z".into()),
                until: Some("2026-12-01T00:00:00Z".into()),
                ..Default::default()
            })
            .message(),
            "since 不能晚于 until"
        );
    }

    #[test]
    fn csv_is_bom_crlf_and_rfc4180_quoted() {
        let entries = vec![
            AggregateLogEntry {
                id: "a1".into(),
                plugin_id: "logdemo".into(),
                level: "warn".into(),
                message: "有逗号, 和\"引号\"".into(),
                at: "2026-11-30T08:01:02.123Z".into(),
                session_id: Some("s1".into()),
            },
            AggregateLogEntry {
                id: "a2".into(),
                plugin_id: "hello".into(),
                level: "error".into(),
                // 日志原文里的换行必须原样留着（引号内换行是合法 CSV）。
                message: "第一行\n第二行".into(),
                at: "2026-11-30T08:00:58.004Z".into(),
                session_id: None,
            },
        ];
        let body = export_csv(&entries);
        assert!(body.starts_with('\u{feff}'), "首字符必须是 BOM");
        assert_eq!(
            body,
            "\u{feff}at,plugin,level,session,message\r\n\
             2026-11-30T08:01:02.123Z,logdemo,warn,s1,\"有逗号, 和\"\"引号\"\"\"\r\n\
             2026-11-30T08:00:58.004Z,hello,error,,\"第一行\n第二行\"\r\n",
            "表头固定、CRLF 行尾、逗号/引号/换行按 RFC4180 转义、无会话是空列"
        );

        // 空表也要有 BOM + 表头 + CRLF：导一个空结果不该给一个 0 字节文件。
        assert_eq!(
            export_csv(&[]),
            "\u{feff}at,plugin,level,session,message\r\n"
        );

        // 不用引号的两类边界：无特殊字符、只有单个 `"` 时按需包裹。
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field(""), "");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("a\r\nb"), "\"a\r\nb\"");
    }
}
