//! 插件宿主：扫描、安装、启停、加载与工具注册。
//!
//! ```no_run
//! # async fn demo() -> lumen_core::Result<()> {
//! use lumen_core::config::AppConfig;
//! use lumen_plugins::PluginHost;
//! use lumen_store::Store;
//! # let store = Store::open("/tmp/x.db")?;
//! # let config = AppConfig::resolve(Some("/tmp/x".into()), None)?;
//! let host = PluginHost::new(store, config)?;
//! host.scan().await?;                       // 扫 plugins_dir/*/plugin.toml
//! let plugins = host.list().await?;
//! let tools = host.tools();                 // 适配成 lumen_tools::ToolRegistry
//! # Ok(()) }
//! ```
//!
//! # 失败处理
//!
//! 单个插件清单解析失败 / wasm 编译失败 / 缺导出符号，都**不会**中断宿主：
//! DB 里记 `status = "error"` + `last_error`，[`PluginHost::list`] 会原样带出。
//! 只有数据库本身的错误才会让 `scan` 返回 `Err`。
//!
//! # 状态取值
//!
//! - `loaded`：已实例化，工具可用；
//! - `disabled`：用户手动禁用，不加载；
//! - `blocked`：清单声明的风险能力还没被授权（`last_error` 说明缺哪一项），
//!   不实例化、工具不注册、页面 409；授权后立刻重载即变 `loaded`；
//! - `error`：加载失败，`last_error` 说明原因。
//!
//! # 超时
//!
//! 每次工具调用在独立线程里执行，外层 8s 硬超时（[`crate::runtime::DEFAULT_CALL_TIMEOUT`]），
//! 内层 8s 软截止时间由 `host_call` 检查，wasm 死循环由燃料上限拦截。
//! 详见 [`crate::runtime`] 模块文档。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde_json::Value;
use wasmi::Engine;

use lumen_core::config::AppConfig;
use lumen_core::models::{PluginInfo, ToolSource, ToolSpec};
use lumen_core::{time, Error, Result};
use lumen_store::Store;
use lumen_tools::{ToolOutput, ToolRegistry};

use crate::abi::{DbRuntime, Permissions};
use crate::grants::{self, DefaultGrants, GrantResolver};
use crate::hook_log::{
    self, HookCall, HookLog, VERDICT_ALLOW, VERDICT_DENY, VERDICT_ERROR, VERDICT_TIMEOUT,
};
use crate::hooks::HookPoint;
use crate::manifest::{path_within, PluginManifest};
use crate::runtime::{build_engine, LoadedPlugin, DEFAULT_CALL_TIMEOUT};
use crate::stats::{
    CallOutcome, HookOutcomeKind, PluginStats, StatsDelta, StatsDeltaBatch, StatsRegistry,
};
use crate::tool::PluginTool;

/// 插件宿主。
///
/// 内部状态挂在 `Arc` 上，`PluginHost` 可以廉价 `Clone`；`new` 按契约返回
/// `Arc<PluginHost>`。
#[derive(Clone)]
pub struct PluginHost {
    inner: Arc<HostInner>,
}

/// 页面动作的静态说明（供 API 层判断是否需要二次确认）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageActionSpec {
    pub name: String,
    pub description: String,
    pub read_only: bool,
}

impl PageActionSpec {
    /// 非只读动作必须经宿主界面确认；只读动作永远不需要。
    pub fn needs_confirmation(&self) -> bool {
        !self.read_only
    }
}

pub(crate) struct HostInner {
    store: Store,
    config: AppConfig,
    plugins_dir: PathBuf,
    engine: Engine,
    /// 专用 tokio 运行时：插件调用发生在普通线程，用 `block_on` 访问异步存储层。
    runtime: Arc<DbRuntime>,
    loaded: RwLock<BTreeMap<String, Arc<LoadedPlugin>>>,
    /// 能力授权查询口子。默认实现不落库（只按策略过滤），见 [`crate::grants`]。
    grants: Arc<dyn GrantResolver>,
    /// 运行时台账：调用 / 失败 / 钩子 / 超时 / 耗时 / 最近错误，进程内，重启清零。
    stats: Arc<StatsRegistry>,
    /// 钩子调用记录：最近 [`crate::hook_log::HOOK_LOG_CAP`] 次的逐条证据，进程内，重启清零。
    /// 只存键名与字节数，不存载荷内容（见 [`crate::hook_log`]）。
    hook_log: Arc<HookLog>,
}

impl PluginHost {
    /// 只构造宿主对象，不扫描、不加载。`plugins_dir` 不存在时会创建。
    ///
    /// 用默认的 [`DefaultGrants`]：常规能力生效，风险能力（`http`）一律未授权。
    /// 需要持久化授权的调用方改用 [`PluginHost::with_grants`]。
    pub fn new(store: Store, config: AppConfig) -> Result<Arc<Self>> {
        Self::with_grants(store, config, Arc::new(DefaultGrants))
    }

    /// 同 [`PluginHost::new`]，但由调用方提供授权查询实现（服务侧读存储 + 缓存）。
    pub fn with_grants(
        store: Store,
        config: AppConfig,
        grants: Arc<dyn GrantResolver>,
    ) -> Result<Arc<Self>> {
        let plugins_dir = config.plugins_dir.clone();
        std::fs::create_dir_all(&plugins_dir).map_err(|e| {
            Error::config(format!("创建插件目录 {} 失败: {e}", plugins_dir.display()))
        })?;
        let runtime = DbRuntime::new().map_err(Error::internal)?;
        let host = Arc::new(Self {
            inner: Arc::new(HostInner {
                store,
                config,
                plugins_dir,
                engine: build_engine(),
                runtime,
                loaded: RwLock::new(BTreeMap::new()),
                grants,
                stats: Arc::new(StatsRegistry::new()),
                hook_log: Arc::new(HookLog::new()),
            }),
        });
        // 登记给钩子调用方（agent 回合拿不到宿主引用，见 `crate::hooks::current_host`）。
        crate::hooks::register_host(&host);
        Ok(host)
    }

    /// 插件目录（`AppConfig.plugins_dir`）。
    pub fn plugins_dir(&self) -> &Path {
        &self.inner.plugins_dir
    }

    /// 运行配置。
    pub fn config(&self) -> &AppConfig {
        &self.inner.config
    }

    /// 扫描 `plugins_dir/*/plugin.toml`，upsert 进 DB 并尝试加载。
    pub async fn scan(&self) -> Result<Vec<PluginInfo>> {
        self.inner.scan().await
    }

    /// 列出全部插件（读 DB，附带加载状态与错误信息）。
    pub async fn list(&self) -> Result<Vec<PluginInfo>> {
        self.inner.list().await
    }

    pub async fn get(&self, id: &str) -> Result<PluginInfo> {
        self.inner.get(id).await
    }

    /// 安装插件目录（复制到 `plugins_dir/{id}` 后加载）。
    pub async fn install(&self, path: &Path) -> Result<PluginInfo> {
        self.inner.install(path).await
    }

    /// 启用 / 禁用插件，返回更新后的信息。
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginInfo> {
        self.inner.set_enabled(id, enabled).await
    }

    /// 卸载插件：删除目录（若在 `plugins_dir` 内）、DB 记录，并移出内存。
    pub async fn remove(&self, id: &str) -> Result<()> {
        self.inner.remove(id).await
    }

    /// 卸载全部内存实例后重新扫描。
    pub async fn reload(&self) -> Result<Vec<PluginInfo>> {
        self.inner.reload().await
    }

    /// 只重载一个插件：清掉内存实例 → 重新同步它的目录。
    ///
    /// 授权/撤销之后走这里——不用全量扫描，也就不用重启进程。
    /// 插件目录已经不在时返回 not_found（DB 里的记录留给 `scan` 的 `prune_stale`）。
    pub async fn reload_one(&self, id: &str) -> Result<PluginInfo> {
        self.inner.reload_one(id).await
    }

    /// 该插件当前的授权视图（声明 / 已授权 / 待授权），按策略过滤掉未知能力。
    ///
    /// resolver 出错时按「什么都没授予」处理，界面会看到整份 `pending`——
    /// 这比悄悄显示「已授权」安全。
    pub async fn grant_view(&self, plugin: &PluginInfo) -> crate::grants::GrantView {
        let declared = grants::declared_of(plugin);
        let granted = match self.inner.grants.granted(&plugin.id, &declared).await {
            Ok(granted) => granted,
            Err(e) => {
                tracing::warn!(plugin = %plugin.id, error = %e, "读取能力授权失败");
                Vec::new()
            }
        };
        crate::grants::GrantView::new(plugin.id.clone(), declared, granted)
    }

    /// 授予/撤销一项能力，并**立刻重载**该插件（授权 = 生效，不用重启进程）。
    ///
    /// 只接受清单里声明过、宿主认识的能力；其它一律 `bad_request`——
    /// 给没声明的能力授权没有任何效果，只会让人误以为放开了什么。
    ///
    /// 撤销不打断正在跑的工具调用：旧实例里的 `Permissions` 是加载时的快照，
    /// 下次边界（重载 / 下一次调用）就按新集合判定。
    pub async fn set_grant(
        &self,
        id: &str,
        capability: &str,
        grant: bool,
        note: &str,
    ) -> Result<(PluginInfo, crate::grants::GrantView)> {
        let plugin = self.get(id).await?;
        let declared = grants::declared_of(&plugin);
        if !Permissions::is_known(capability) {
            return Err(Error::bad_request(format!(
                "插件 `{id}` 的能力 `{capability}` 不在宿主已知能力里（kv/time/http/log）"
            )));
        }
        if !declared.iter().any(|c| c == capability) {
            return Err(Error::bad_request(format!(
                "插件 `{id}` 没有声明能力 `{capability}`，先改 plugin.toml 再重载"
            )));
        }
        let changed = self
            .inner
            .grants
            .set_grant(id, capability, grant, note)
            .await?;
        tracing::info!(plugin = %id, capability, grant, changed, "插件能力授权变更");
        let info = match self.reload_one(id).await {
            Ok(info) => info,
            Err(e) => {
                // 目录没了 / 重载失败：授权已经落库，至少把最新记录还回去。
                tracing::warn!(plugin = %id, error = %e, "授权后重载插件失败");
                self.get(id).await?
            }
        };
        let view = self.grant_view(&info).await;
        Ok((info, view))
    }

    /// 为每个已启用插件的每个工具生成 [`Tool`](lumen_tools::Tool) 适配器。
    ///
    /// 工具名冲突时加前缀 `{plugin_id}__`。
    pub fn tools(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        self.register_into(&mut registry);
        registry
    }

    /// 把插件工具注册进已有 registry（与内置工具合并时同样做冲突改名）。
    pub fn register_into(&self, registry: &mut ToolRegistry) {
        let mut used: BTreeSet<String> = registry.names().into_iter().collect();
        let plugins: Vec<Arc<LoadedPlugin>> = self.inner.loaded.read().values().cloned().collect();
        for plugin in plugins {
            if !plugin.info.enabled {
                continue;
            }
            for decl in &plugin.manifest.tools {
                let mut name = decl.name.clone();
                if used.contains(&name) {
                    let mut candidate = format!("{}__{}", plugin.info.id, decl.name);
                    while used.contains(&candidate) {
                        candidate.push('_');
                    }
                    tracing::debug!(
                        plugin = %plugin.info.id,
                        tool = %decl.name,
                        renamed = %candidate,
                        "插件工具名与已有工具冲突，已加插件前缀"
                    );
                    name = candidate;
                }
                used.insert(name.clone());
                let mut spec = decl.to_spec(&plugin.info.id, &plugin.info.name);
                spec.name = name;
                registry.register(Arc::new(PluginTool::new(
                    self.inner.clone(),
                    plugin.clone(),
                    decl.name.clone(),
                    spec,
                )));
            }
        }
    }

    /// 同步执行插件工具。内部按 ABI 把 `args` 原样传给 `lumen_invoke`。
    ///
    /// 这是同步 API：不要从 tokio worker 线程直接调用（`host_call` 会 `block_on`），
    /// `PluginTool` 已经把它放到 `spawn_blocking` 里。
    pub fn call_tool(&self, plugin_id: &str, tool: &str, args: Value) -> Result<Value> {
        self.inner.call_tool(plugin_id, tool, args)
    }

    /// 同 [`call_tool`](Self::call_tool)，但告诉插件「这次调用属于哪个回合」。
    ///
    /// 会话 id 不进 guest ABI，只写进宿主侧的 `HostState.session`，插件随后调的
    /// `host_call("log", …)` 会把它落到 `plugin_logs.session_id`。`None` / 空串表示
    /// 没有回合（例如 `/api/tools/{name}/call` 的临时调用、加载期钩子）。
    pub fn call_tool_in(
        &self,
        plugin_id: &str,
        tool: &str,
        args: Value,
        session: Option<&str>,
    ) -> Result<Value> {
        self.inner.call_tool_in(plugin_id, tool, args, session)
    }

    /// 读取页面动作的静态说明：插件已加载、页面存在、动作已在 `actions` 里、工具已声明。
    ///
    /// 这是 API 层决定「直接执行还是发确认令牌」的依据；不执行任何工具。
    pub fn page_action_spec(
        &self,
        plugin_id: &str,
        page_name: &str,
        tool: &str,
    ) -> Result<PageActionSpec> {
        let plugin = self.inner.loaded(plugin_id)?;
        let page = plugin
            .manifest
            .pages
            .iter()
            .find(|page| page.name == page_name)
            .ok_or_else(|| {
                Error::bad_request(format!("插件 `{plugin_id}` 没有页面 `{page_name}`"))
            })?;
        if !page.actions.iter().any(|action| action == tool) {
            return Err(Error::bad_request(format!(
                "页面 `{page_name}` 没有声明动作 `{tool}`"
            )));
        }
        let decl = plugin
            .manifest
            .tool(tool)
            .ok_or_else(|| Error::bad_request(format!("插件 `{plugin_id}` 没有工具 `{tool}`")))?;
        Ok(PageActionSpec {
            name: decl.name.clone(),
            description: decl.description.clone(),
            read_only: decl.read_only,
        })
    }

    /// 执行一个「插件页面动作」：只有**该页面声明过**、且工具本身 `read_only = true` 时才放行。
    ///
    /// 页面在 sandbox iframe 里跑，唯一的写入口就是这个方法：它不给页面任何能改动机器的能力，
    /// 校验失败一律 [`Error::bad_request`]（HTTP 层会翻成 400 并回给页面）。非只读动作不在这里
    /// 执行——确认在 API 层，宿主层只回「需要确认」，避免页面绕过宿主界面。
    pub fn call_page_action(
        &self,
        plugin_id: &str,
        page_name: &str,
        tool: &str,
        args: Value,
        session: Option<&str>,
    ) -> Result<ToolOutput> {
        let spec = self.page_action_spec(plugin_id, page_name, tool)?;
        if !spec.read_only {
            return Err(Error::bad_request(format!(
                "动作 `{tool}` 会改动机器，需要确认：请在宿主界面完成二次确认"
            )));
        }
        self.run_page_action(plugin_id, tool, args, session)
    }

    /// 执行一个已经由宿主界面确认过的页面动作。
    ///
    /// 只复核清单边界（页面、动作、`confirm` 子集）；令牌的一次性、TTL 与归属由 API 层负责。
    /// 只读动作也允许走这里，方便确认接口统一调用。
    pub fn call_page_action_confirmed(
        &self,
        plugin_id: &str,
        page_name: &str,
        tool: &str,
        args: Value,
        session: Option<&str>,
    ) -> Result<ToolOutput> {
        let plugin = self.inner.loaded(plugin_id)?;
        let page = plugin
            .manifest
            .pages
            .iter()
            .find(|page| page.name == page_name)
            .ok_or_else(|| {
                Error::bad_request(format!("插件 `{plugin_id}` 没有页面 `{page_name}`"))
            })?;
        if !page.actions.iter().any(|action| action == tool) {
            return Err(Error::bad_request(format!(
                "页面 `{page_name}` 没有声明动作 `{tool}`"
            )));
        }
        let decl = plugin
            .manifest
            .tool(tool)
            .ok_or_else(|| Error::bad_request(format!("插件 `{plugin_id}` 没有工具 `{tool}`")))?;
        if !decl.read_only && !page.confirm.iter().any(|name| name == tool) {
            return Err(Error::bad_request(format!(
                "动作 `{tool}` 会改动机器，但没有写进页面 `{page_name}` 的 confirm"
            )));
        }
        self.run_page_action(plugin_id, tool, args, session)
    }

    fn run_page_action(
        &self,
        plugin_id: &str,
        tool: &str,
        args: Value,
        session: Option<&str>,
    ) -> Result<ToolOutput> {
        match self.inner.call_tool_in(plugin_id, tool, args, session) {
            Ok(value) => {
                let text =
                    serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
                Ok(ToolOutput::ok(text).with_display(value))
            }
            Err(e) => Ok(ToolOutput::err(format!(
                "插件页面动作 `{tool}` 执行失败: {e}"
            ))),
        }
    }

    /// 订阅了某个钩子的已加载插件 id，按 id 字典序（`loaded` 是 `BTreeMap`）。
    ///
    /// 只算启用的插件；钩子白名单已在清单校验里挡过，这里按去空白后的名字比较。
    pub fn hook_subscribers(&self, hook: &str) -> Vec<String> {
        self.inner
            .loaded
            .read()
            .values()
            .filter(|plugin| plugin.info.enabled && plugin.manifest.hook_subscribed(hook))
            .map(|plugin| plugin.info.id.clone())
            .collect()
    }

    /// 回调插件钩子：`op = "hook"`，走和工具调用同一条 wasm 调用路径。
    ///
    /// 同步 API，语义与 [`PluginHost::call_tool`] 一致（独立线程 + 8.5s 硬超时）。
    pub fn call_hook(&self, plugin_id: &str, hook: &str, args: Value) -> Result<Value> {
        self.inner.call_hook(plugin_id, hook, args)
    }

    /// 全部插件的运行时台账，按插件 id 升序。
    ///
    /// 台账在进程内存里（[`StatsRegistry`]）：进程重启清零，也不进库。
    /// 快照是克隆出来的，调用方随便怎么改都不会影响宿主。
    pub fn stats(&self) -> BTreeMap<String, PluginStats> {
        self.inner.stats.snapshot()
    }

    /// 单个插件的运行时台账；这个进程里没跑过（或刚清零）返回 `None`。
    pub fn stats_of(&self, id: &str) -> Option<PluginStats> {
        self.inner.stats.snapshot_of(id)
    }

    /// 清空一个插件的台账，返回「原来有没有记录」（`false` = 本来就没有）。
    pub fn reset_stats(&self, id: &str) -> bool {
        self.inner.stats.reset(id)
    }

    /// 取走「上次调用以来」的台账增量，交给 `plugin_stats_daily` 按天落库。
    ///
    /// 宿主每 60 秒调一次（见 `crates/lumen-server/src/main.rs`）：两次调用之间的增量
    /// 互不重叠，落库失败丢掉的是「最后一分钟」而不是整天的数。`reset_stats` 会把
    /// 游标一起清零，所以清零之后新跑出来的调用仍然从 1 开始计。
    pub fn take_stats_delta(&self) -> BTreeMap<String, StatsDelta> {
        self.inner.stats.take_delta()
    }

    /// 取当前未提交的台账增量（**不推进水位**）。
    ///
    /// 与 [`take_stats_delta`](Self::take_stats_delta) 的区别：这里取完之后水位不动，
    /// 写库失败的话下一轮 `delta_batch` 还会把同一批（连同新流量）再交一遍——
    /// 落库方必须在写成功之后调 [`commit_stats_delta`](Self::commit_stats_delta)。
    pub fn stats_delta_batch(&self) -> StatsDeltaBatch {
        self.inner.stats.delta_batch()
    }

    /// 提交某一批增量（`generation` 由 [`stats_delta_batch`](Self::stats_delta_batch) 给出）。
    ///
    /// 返回 `false` 表示这批已经过期（期间有人 `reset_stats`，或已经提交过一次）。
    pub fn commit_stats_delta(&self, generation: u64) -> bool {
        self.inner.stats.commit_delta(generation)
    }

    /// 最近的钩子调用记录，**倒序**（最新在前）。
    ///
    /// `plugin` / `point` 都是可选过滤；`limit` clamp 到 `1..=200`。
    /// 记录只在进程内存里（[`HookLog`]）：重启清零，也不进库。
    pub fn hook_calls(
        &self,
        plugin: Option<&str>,
        point: Option<HookPoint>,
        limit: usize,
    ) -> Vec<HookCall> {
        self.inner.hook_log.recent(plugin, point, limit)
    }

    /// 清空钩子调用记录（可按插件），返回删掉的条数；幂等，0 也正常返回。
    pub fn clear_hook_calls(&self, plugin: Option<&str>) -> usize {
        self.inner.hook_log.clear(plugin)
    }

    /// 钩子超时的外部记账口子：`hooks::invoke` 的 5s 超时用。
    pub(crate) fn note_hook_timeout(&self, plugin_id: &str, micros: u64) {
        self.inner.note_hook_timeout(plugin_id, micros);
    }

    /// 某个插件对某钩子声明的 `reads`；插件没加载或没订阅这个点返回 `None`。
    ///
    /// 空 `Vec` 与 `None` 在裁剪上等价（都表示「没声明，收全量」）：区别只在调试日志。
    pub fn hook_declared_reads(&self, plugin_id: &str, hook: &str) -> Option<Vec<String>> {
        self.inner
            .loaded
            .read()
            .get(plugin_id)
            .and_then(|plugin| plugin.manifest.hook(hook))
            .map(|decl| decl.reads.clone())
    }

    /// 插件是否在清单里给这个钩子声明了某个写字段（目前只有 `turn.note`）。
    ///
    /// 写回裁剪用它：没声明就丢，不让「清单说改不了、运行时却能改」的事发生。
    pub fn hook_declares_write(&self, plugin_id: &str, hook: &str, field: &str) -> bool {
        self.inner
            .loaded
            .read()
            .get(plugin_id)
            .and_then(|plugin| plugin.manifest.hook(hook))
            .is_some_and(|decl| decl.writes.iter().any(|item| item.trim() == field))
    }

    /// 已注册的斜杠指令，按指令名升序。
    ///
    /// 全局唯一性在这里判定：重名时按插件 id 字典序先到先得，后者被跳过并 warn，
    /// 不报错——装了两个都叫 `/hello` 的插件时，先装的继续可用。
    pub fn commands(&self) -> Vec<CommandSpec> {
        let mut specs = collect_commands(&self.inner.loaded.read());
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }

    /// 按名字执行一条指令；没注册这个指令返回 `None`（调用方按普通消息继续）。
    ///
    /// 参数形状由清单决定：
    /// - 没声明 `args`：`{"text": "<args 原文>", "args": [按空白切分的词]}`，插件自己解析；
    /// - 声明了 `args`：按位置映射成具名键，再附上全部词与 `raw` 原文；参数少于声明数时
    ///   返回 [`CommandOutcome::Usage`]，**不调用工具**。
    ///
    /// 工具执行失败是 `Some(CommandOutcome::Done(Err(..)))`，不会吞成 `None`。
    pub async fn run_command(&self, name: &str, args: &str) -> Option<CommandOutcome> {
        let spec = collect_commands(&self.inner.loaded.read())
            .into_iter()
            .find(|spec| spec.name == name)?;
        let Some(payload) = command_payload(&spec, args) else {
            return Some(CommandOutcome::Usage(usage_line(&spec)));
        };
        let inner = Arc::clone(&self.inner);
        let plugin_id = spec.plugin.clone();
        let tool = spec.tool.clone();
        // wasm 调用会 block_on 存储层，必须离开 tokio worker。
        let joined =
            tokio::task::spawn_blocking(move || inner.call_tool(&plugin_id, &tool, payload)).await;
        Some(CommandOutcome::Done(match joined {
            Ok(Ok(value)) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&value).unwrap_or_default(),
            )
            .with_display(value)),
            Ok(Err(err)) => Err(err),
            Err(err) => Err(Error::tool(format!("插件指令 `/{name}` 执行失败：{err}"))),
        }))
    }
}

/// 指令执行结果：真的跑了工具，还是参数不够只回一行用法。
#[derive(Debug)]
pub enum CommandOutcome {
    /// 参数少于清单声明，**没有调用工具**；内容是要回给用户的用法行。
    Usage(String),
    /// 工具已执行（成功或失败）。
    Done(Result<ToolOutput>),
}

/// 一条已注册的斜杠指令（AstrBot「Star 注册命令」的宿主侧视图）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// 指令名，不含前导 `/`。
    pub name: String,
    pub description: String,
    /// 归属插件 id。
    pub plugin: String,
    /// 命中后执行的工具名。
    pub tool: String,
    /// 清单声明的参数名（顺序即位置）；空表示不解析位置，整段原文交给插件。
    pub args: Vec<String>,
}

impl CommandSpec {
    /// API / CLI 的 JSON 形态：`{name, description, plugin, tool, args}`。
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "plugin": self.plugin,
            "tool": self.tool,
            "args": self.args,
        })
    }
}

/// 用法行：`用法：/deploy <env> <replicas>`；没声明参数时只有 `/deploy`。
///
/// 放在宿主层而不是清单层：它必须跟着**实际生效**的 [`CommandSpec`] 走。两个插件声明同名
/// 指令时只有 id 字典序在前的那条生效，用法提示不能指向被跳过的那条。
pub fn usage_line(spec: &CommandSpec) -> String {
    let placeholders: String = spec
        .args
        .iter()
        .map(|arg| format!(" <{}>", arg.trim()))
        .collect();
    format!("用法：/{}{placeholders}", spec.name)
}

/// 指令入参。声明了 `args` 才有具名键；否则保持旧的 `{text, args}`。
///
/// 返回 `None` 表示「参数少于声明数」——调用方应回用法行且**不执行工具**。
fn command_payload(spec: &CommandSpec, args: &str) -> Option<Value> {
    if spec.args.is_empty() {
        return Some(serde_json::json!({
            "text": args,
            "args": args.split_whitespace().collect::<Vec<_>>(),
        }));
    }
    let raw = args.trim();
    let words: Vec<&str> = raw.split_whitespace().collect();
    if words.len() < spec.args.len() {
        return None;
    }
    let mut payload = serde_json::Map::new();
    for (index, name) in spec.args.iter().enumerate() {
        payload.insert(
            name.trim().to_string(),
            Value::String(words[index].to_string()),
        );
    }
    payload.insert("args".into(), serde_json::json!(words));
    payload.insert("raw".into(), Value::String(raw.to_string()));
    Some(Value::Object(payload))
}

/// 收集已启用插件的指令，重名先到先得（插件 id 字典序）并 warn。
fn collect_commands(loaded: &BTreeMap<String, Arc<LoadedPlugin>>) -> Vec<CommandSpec> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut specs = Vec::new();
    for plugin in loaded.values() {
        if !plugin.info.enabled {
            continue;
        }
        for command in &plugin.manifest.commands {
            if !seen.insert(command.name.clone()) {
                tracing::warn!(
                    plugin = %plugin.info.id,
                    command = %command.name,
                    "指令重名，按插件 id 字典序先到先得，本次跳过"
                );
                continue;
            }
            specs.push(CommandSpec {
                name: command.name.clone(),
                description: command.description.clone(),
                plugin: plugin.info.id.clone(),
                tool: command.tool.clone(),
                args: command.args.clone(),
            });
        }
    }
    specs
}

// ---------------------------------------------------------------------------
// HostInner
// ---------------------------------------------------------------------------

impl HostInner {
    /// 磁盘上能解析的插件清单（按目录排序；坏清单跳过——它自己都加载不了，
    /// 既不能给别人当依赖，也不该参与环检测）。
    fn manifests_on_disk(&self) -> Vec<PluginManifest> {
        let Ok(entries) = std::fs::read_dir(&self.plugins_dir) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("plugin.toml").is_file())
            .collect();
        dirs.sort();
        dirs.iter()
            .filter_map(|dir| PluginManifest::from_dir(dir).ok())
            .collect()
    }

    /// 磁盘上已安装插件的 `(id, version)`：读每个子目录的 `plugin.toml`。
    fn installed_on_disk(&self) -> Vec<(String, String)> {
        self.manifests_on_disk()
            .into_iter()
            .map(|manifest| (manifest.id, manifest.version.trim().to_string()))
            .collect()
    }

    /// 依赖不满足时的错误文案；依赖齐全（或没声明依赖）返回 `None`。
    ///
    /// 文案形如：``缺少依赖 `base-tools >=0.2.0`（当前未安装）``。
    fn dependency_problem(&self, manifest: &PluginManifest) -> Option<String> {
        if manifest.dependencies.is_empty() {
            return None;
        }
        let installed: Vec<(String, String)> = self
            .installed_on_disk()
            .into_iter()
            .filter(|(id, _)| id != &manifest.id)
            .collect();
        let gaps = crate::registry::missing_details(manifest, &installed);
        if gaps.is_empty() {
            return None;
        }
        let list: Vec<String> = gaps.iter().map(|gap| gap.describe()).collect();
        Some(format!("缺少依赖 {}", list.join("、")))
    }

    /// 依赖成环时的错误文案；不在任何环里返回 `None`。
    ///
    /// 环是**整张图**的性质（`a` 指着 `b`、`b` 指着 `a`，两边都得是 `error`），所以只能把
    /// 磁盘上的清单拼成一张图再找。自依赖在清单校验阶段就被拒了（`不能依赖自己`），
    /// 能走到这里的一定是两个以上的插件互相指。
    fn cycle_problem(&self, manifest: &PluginManifest) -> Option<String> {
        if manifest.dependencies.is_empty() {
            return None; // 没声明依赖不可能在环里，省掉一次全目录解析
        }
        let nodes: Vec<crate::registry::DependencyNode> = self
            .manifests_on_disk()
            .into_iter()
            .map(|m| (m.id, m.version.trim().to_string(), m.dependencies))
            .collect();
        let graph = crate::registry::dependency_graph_nodes(&nodes);
        graph
            .cycles
            .iter()
            .find(|cycle| cycle.iter().any(|id| id == &manifest.id))
            .map(|cycle| crate::registry::cycle_message(cycle))
    }

    async fn scan(&self) -> Result<Vec<PluginInfo>> {
        std::fs::create_dir_all(&self.plugins_dir)?;
        let mut dirs: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(&self.plugins_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() && path.join("plugin.toml").is_file() {
                dirs.push(path);
            }
        }
        dirs.sort();

        let mut seen = BTreeSet::new();
        for dir in &dirs {
            match self.sync_one(dir).await {
                Ok(info) => {
                    seen.insert(info.id.clone());
                }
                Err(e) => {
                    // 只有数据库层面的错误才会走到这里；记日志但不中断整轮扫描。
                    tracing::error!(dir = %dir.display(), error = %e, "同步插件失败");
                }
            }
        }
        self.prune_stale(&seen).await?;
        self.list().await
    }

    /// 同步单个插件目录：解析 → 加载 → upsert。清单 / wasm 错误记为 `status = "error"`。
    async fn sync_one(&self, dir: &Path) -> Result<PluginInfo> {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let folder = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed")
            .to_string();

        let parsed = PluginManifest::from_dir(&dir);
        let id = match &parsed {
            Ok(m) => m.id.clone(),
            Err(_) => folder.clone(),
        };
        let existing = self.store.get_plugin(&id).await.ok();
        let enabled = existing.as_ref().map(|p| p.enabled).unwrap_or(true);

        let mut status = "loaded".to_string();
        let mut last_error: Option<String> = None;
        let mut loaded: Option<Arc<LoadedPlugin>> = None;

        let manifest = match parsed {
            Ok(m) => Some(m),
            Err(e) => {
                status = "error".to_string();
                last_error = Some(e.to_string());
                None
            }
        };

        if let Some(m) = &manifest {
            // 钩子声明面与钩子点能力不符：只警告，不影响加载（未知字段在 lint 里是 Error）。
            // 声明不只用来展示：读了 `reads` 宿主就裁剪，`writes` 才允许写回；
            // 它仍然不是安全边界——能力授权与钩子点本身的动作才是。
            for warning in load_warnings(m, &dir) {
                tracing::warn!(plugin = %m.id, warning = %warning, "插件声明与实际不符");
            }
            let incompatible = match m.min_lumen.as_deref() {
                Some(min) => !crate::registry::meets_min_lumen(env!("CARGO_PKG_VERSION"), min),
                None => false,
            };
            if !enabled {
                status = "disabled".to_string();
            } else if incompatible {
                status = "error".to_string();
                last_error = Some(format!(
                    "需要 Lumen ≥ {}，当前是 {}",
                    m.min_lumen.as_deref().unwrap_or_default(),
                    env!("CARGO_PKG_VERSION")
                ));
            } else if let Some(problem) =
                self.dependency_problem(m).or_else(|| self.cycle_problem(m))
            {
                // 依赖没装 / 版本不够 / 成环：不加载，但保留记录，
                // 界面与 `GET /api/plugins/graph` 能看到「缺谁、环在哪」。
                status = "error".to_string();
                last_error = Some(problem);
            } else {
                // 能力闸门：声明了风险能力但没被授权 → blocked，wasm 不实例化、
                // 工具不注册、页面 409。常规能力由 resolver 自动授予（落一条 auto 事件）。
                let declared = grants::declared_known(&m.id, &m.permissions);
                match self.grants.granted(&m.id, &declared).await {
                    Err(e) => {
                        // 闸门自己坏了：宁可少加载一个插件，也不静默放行。
                        status = "error".to_string();
                        last_error = Some(format!("读取能力授权失败: {e}"));
                    }
                    Ok(granted) => {
                        let pending: Vec<String> = declared
                            .iter()
                            .filter(|cap| !granted.iter().any(|g| g == *cap))
                            .cloned()
                            .collect();
                        if !pending.is_empty() {
                            tracing::info!(
                                plugin = %m.id,
                                pending = %pending.join(","),
                                "插件等待能力授权，暂不加载"
                            );
                            status = "blocked".to_string();
                            last_error = Some(grants::blocked_message(&m.id, &pending));
                        } else {
                            // 交给 wasm 的是「授权集合」，不是清单——两道闸门用同一份事实。
                            let permissions = Permissions::from_list(granted);
                            let base = self.make_info(
                                m,
                                &dir,
                                true,
                                "loaded",
                                (None, existing.as_ref().and_then(|e| e.last_crash.clone())),
                                existing.as_ref(),
                            );
                            let config = crate::manifest::load_values(&self.config.data_dir, &m.id)
                                .unwrap_or_else(|err| {
                                    tracing::warn!(plugin = %m.id, error = %err, "读取插件配置失败，按空配置加载");
                                    serde_json::json!({})
                                });
                            let host = crate::runtime::HostContext {
                                store: self.store.clone(),
                                runtime: self.runtime.clone(),
                                config,
                                permissions,
                            };
                            match LoadedPlugin::open(&self.engine, m.clone(), &dir, base, host) {
                                Ok(plugin) => loaded = Some(Arc::new(plugin)),
                                Err(e) => {
                                    tracing::warn!(plugin = %m.id, error = %e, "插件加载失败");
                                    status = "error".to_string();
                                    last_error = Some(e.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        // 崩溃记录跟着「这个实例」走：刚加载的实例还没挂过，那就没有；
        // 加载失败（`loaded == None`）时保留上一次已知的那条，别把线索弄丢。
        let crash = loaded
            .as_ref()
            .and_then(|plugin| plugin.last_failure())
            .or_else(|| existing.as_ref().and_then(|e| e.last_crash.clone()));
        let info = match &manifest {
            Some(m) => self.make_info(
                m,
                &dir,
                enabled,
                &status,
                (last_error.clone(), crash),
                existing.as_ref(),
            ),
            None => self.make_error_info(&id, &dir, enabled, last_error.clone(), existing.as_ref()),
        };
        let info = self.store.upsert_plugin(info).await?;

        let mut guard = self.loaded.write();
        match loaded {
            Some(plugin) => {
                guard.insert(id.clone(), plugin);
            }
            None => {
                guard.remove(&id);
            }
        }
        drop(guard);

        let mut info = info;
        stamp_sources(&mut info);
        Ok(info)
    }

    /// 目录已消失（或不再有 `plugin.toml`）的插件从 DB 与内存里清理掉。
    async fn prune_stale(&self, seen: &BTreeSet<String>) -> Result<()> {
        let existing = self.store.list_plugins().await?;
        for plugin in existing {
            if seen.contains(&plugin.id) {
                continue;
            }
            let path = PathBuf::from(&plugin.path);
            if !path.starts_with(&self.plugins_dir) {
                continue; // 外部路径安装的插件不主动删
            }
            if path.join("plugin.toml").is_file() {
                continue; // 目录还在，只是这轮没扫到（理论上不会发生）
            }
            tracing::info!(plugin = %plugin.id, path = %path.display(), "插件目录已消失，清理记录");
            self.loaded.write().remove(&plugin.id);
            self.store.delete_plugin(&plugin.id).await?;
        }
        Ok(())
    }

    async fn list(&self) -> Result<Vec<PluginInfo>> {
        let mut plugins = self.store.list_plugins().await?;
        let loaded = self.loaded.read();
        for plugin in &mut plugins {
            if let Some(l) = loaded.get(&plugin.id) {
                plugin.tools = l.specs.clone();
                // 崩溃记录只在内存实例上：DB 里没有，重载后自然清掉。
                plugin.last_crash = l.last_failure();
            }
            recompute_warnings(plugin);
            stamp_sources(plugin);
        }
        Ok(plugins)
    }

    async fn get(&self, id: &str) -> Result<PluginInfo> {
        let mut info = self.store.get_plugin(id).await?;
        if let Some(l) = self.loaded.read().get(id) {
            info.tools = l.specs.clone();
            info.last_crash = l.last_failure();
        }
        recompute_warnings(&mut info);
        stamp_sources(&mut info);
        Ok(info)
    }

    async fn install(&self, path: &Path) -> Result<PluginInfo> {
        let src = path
            .canonicalize()
            .map_err(|e| Error::bad_request(format!("插件目录 {} 不可用: {e}", path.display())))?;
        let manifest = PluginManifest::from_dir(&src)?;
        let wasm_path = manifest.wasm_path(&src);
        if !path_within(&src, &wasm_path) || !wasm_path.is_file() {
            return Err(Error::bad_request(format!(
                "插件 `{}` 的 wasm 文件不存在: {}",
                manifest.id,
                wasm_path.display()
            )));
        }

        let target = self.plugins_dir.join(&manifest.id);
        let copied = target != src;
        // 覆盖安装时先把旧目录挪到一边：依赖没满足就把它原样还原，
        // 不让「装一半」既留下坏插件、又抹掉能用的旧版本。
        let backup = if copied && target.exists() {
            let bak =
                self.plugins_dir
                    .join(format!(".{}-rollback-{}", manifest.id, std::process::id()));
            let _ = std::fs::remove_dir_all(&bak);
            std::fs::rename(&target, &bak)?;
            Some(bak)
        } else {
            None
        };
        if copied {
            copy_dir_all(&src, &target)?;
        }

        // 装完核对依赖：缺东西就把刚装进来的目录回滚删掉。
        let installed: Vec<(String, String)> = self
            .installed_on_disk()
            .into_iter()
            .filter(|(id, _)| id != &manifest.id)
            .collect();
        let gaps = crate::registry::missing_details(&manifest, &installed);
        if !gaps.is_empty() {
            if copied {
                let _ = std::fs::remove_dir_all(&target);
                if let Some(bak) = &backup {
                    let _ = std::fs::rename(bak, &target);
                }
            }
            let list: Vec<String> = gaps.iter().map(|gap| gap.describe()).collect();
            return Err(Error::bad_request(format!(
                "缺少依赖 {}，已回滚安装；先装依赖，或用 `lumen plugin deps {}` 看依赖树",
                list.join("、"),
                manifest.id
            )));
        }
        if let Some(bak) = &backup {
            let _ = std::fs::remove_dir_all(bak);
        }

        let info = self.sync_one(&target).await?;
        if info.status == "error" {
            // 安装记录保留（list 里能看到 error 原因），但安装动作本身算失败。
            return Err(Error::bad_request(format!(
                "插件 `{}` 安装后加载失败: {}",
                info.id,
                info.last_error.unwrap_or_default()
            )));
        }
        Ok(info)
    }

    async fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginInfo> {
        let info = self.store.get_plugin(id).await?;
        self.store.set_plugin_enabled(id, enabled).await?;

        if !enabled {
            self.loaded.write().remove(id);
            self.store.set_plugin_status(id, "disabled", None).await?;
        } else {
            let dir = PathBuf::from(&info.path);
            self.loaded.write().remove(id);
            if !dir.join("plugin.toml").is_file() {
                self.store
                    .set_plugin_status(
                        id,
                        "error",
                        Some(format!(
                            "插件目录不存在或缺少 plugin.toml: {}",
                            dir.display()
                        )),
                    )
                    .await?;
            } else {
                self.sync_one(&dir).await?;
            }
        }
        self.get(id).await
    }

    async fn remove(&self, id: &str) -> Result<()> {
        let info = self.store.get_plugin(id).await?;
        let dir = PathBuf::from(&info.path);
        self.loaded.write().remove(id);
        if dir.exists() {
            if path_within(&self.plugins_dir, &dir) {
                std::fs::remove_dir_all(&dir)?;
            } else {
                tracing::warn!(
                    plugin = %id,
                    path = %dir.display(),
                    "插件不在 plugins_dir 内，仅删除记录，不删除文件"
                );
            }
        }
        self.store.delete_plugin(id).await?;
        Ok(())
    }

    async fn reload(&self) -> Result<Vec<PluginInfo>> {
        self.loaded.write().clear();
        self.scan().await
    }

    /// 单个插件的重载：只清它自己的实例再同步，其它插件不动。
    async fn reload_one(&self, id: &str) -> Result<PluginInfo> {
        self.loaded.write().remove(id);
        let dir = self.plugins_dir.join(id);
        if !dir.join("plugin.toml").is_file() {
            // 目录没了：把内存清理干净，再交给调用方一个明确的 not_found。
            self.loaded.write().remove(id);
            return Err(Error::not_found(format!("插件 {id} 不存在")));
        }
        self.sync_one(&dir).await
    }

    fn make_info(
        &self,
        manifest: &PluginManifest,
        dir: &Path,
        enabled: bool,
        status: &str,
        // 「上次为什么没成」两件事：加载错误（字符串）与最近一次崩溃（trap/panic）。
        // 合成一个参数是为了不越过 clippy 的 7 参上限——它俩本来就总是一起传。
        outcome: (Option<String>, Option<lumen_core::models::PluginCrash>),
        existing: Option<&PluginInfo>,
    ) -> PluginInfo {
        let (last_error, last_crash) = outcome;
        PluginInfo {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            author: manifest.author.clone(),
            path: dir.to_string_lossy().to_string(),
            enabled,
            kind: "wasm".to_string(),
            tools: manifest.tool_specs(),
            permissions: serde_json::to_value(&manifest.permissions).unwrap_or(Value::Null),
            manifest: manifest.to_json(),
            status: status.to_string(),
            last_error,
            warnings: load_warnings(manifest, dir),
            last_crash,
            installed_at: existing
                .map(|e| e.installed_at.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(time::now_iso),
            updated_at: time::now_iso(),
        }
    }

    fn make_error_info(
        &self,
        id: &str,
        dir: &Path,
        enabled: bool,
        last_error: Option<String>,
        existing: Option<&PluginInfo>,
    ) -> PluginInfo {
        PluginInfo {
            id: id.to_string(),
            name: existing
                .map(|e| e.name.clone())
                .unwrap_or_else(|| id.to_string()),
            version: existing
                .map(|e| e.version.clone())
                .unwrap_or_else(|| "0.0.0".to_string()),
            description: existing.and_then(|e| e.description.clone()),
            author: existing.and_then(|e| e.author.clone()),
            path: dir.to_string_lossy().to_string(),
            enabled,
            kind: "wasm".to_string(),
            tools: Vec::new(),
            permissions: existing
                .map(|e| e.permissions.clone())
                .unwrap_or(Value::Null),
            manifest: existing
                .map(|e| e.manifest.clone())
                .unwrap_or_else(|| Value::Object(Default::default())),
            status: "error".to_string(),
            last_error,
            // 清单都没解析出来：声明面无从比对，告警留空；原因在 `last_error` 里。
            warnings: Vec::new(),
            // 清单都读不出来时不会有实例，也就没有新的崩溃记录：保留上一次已知的那条。
            last_crash: existing.and_then(|e| e.last_crash.clone()),
            installed_at: existing
                .map(|e| e.installed_at.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(time::now_iso),
            updated_at: time::now_iso(),
        }
    }

    pub(crate) fn call_tool(&self, plugin_id: &str, tool: &str, args: Value) -> Result<Value> {
        self.call_tool_in(plugin_id, tool, args, None)
    }

    /// 工具调用的统一入口：`session` 只为日志归属服务，不改变 wasm 调用协议。
    ///
    /// 这里也是**唯一**的调用记账点：`call_tool`、两个页面动作入口、斜杠指令
    /// 全都落到这个方法，所以只记一次就不会重复计数。
    /// `loaded()` 之前的宿主校验（未加载 / 已禁用）不记账——插件压根没跑起来。
    pub(crate) fn call_tool_in(
        &self,
        plugin_id: &str,
        tool: &str,
        args: Value,
        session: Option<&str>,
    ) -> Result<Value> {
        let plugin = self.loaded(plugin_id)?;
        let started = Instant::now();
        // 插件调用放到独立线程：host_call 里要 block_on 存储层，不能占用 tokio worker；
        // 同时给外层一个硬超时。
        let outcome = self.dispatch_tool(plugin, plugin_id, tool, &args, session);
        let micros = started.elapsed().as_micros() as u64;
        self.record_call(plugin_id, &outcome, micros);
        outcome.map_err(|failure| failure.error)
    }

    /// 工具调用本体：清单里没声明的工具在这里被拒（算一次失败的调用）。
    fn dispatch_tool(
        &self,
        plugin: Arc<LoadedPlugin>,
        plugin_id: &str,
        tool: &str,
        args: &Value,
        session: Option<&str>,
    ) -> std::result::Result<Value, InvokeFailure> {
        if plugin.manifest.tool(tool).is_none() {
            let names: Vec<&str> = plugin
                .manifest
                .tools
                .iter()
                .map(|t| t.name.as_str())
                .collect();
            return Err(InvokeFailure::error(Error::bad_request(format!(
                "插件 `{plugin_id}` 没有工具 `{tool}`；可用工具：{}",
                if names.is_empty() {
                    "（无）".to_string()
                } else {
                    names.join(", ")
                }
            ))));
        }
        self.invoke_on_thread(plugin, tool, args, session)
    }

    /// 钩子回调：`op` 固定 `"hook"`，其余与工具调用同一条路径。
    ///
    /// 结局按 `hooks::verdict` 的同一口径记：只有明确的 `{"action":"deny"}` 算拦截，
    /// 其余（含缺 `action`、未知 `action`）都是放行。
    pub(crate) fn call_hook(&self, plugin_id: &str, hook: &str, args: Value) -> Result<Value> {
        let plugin = self.loaded(plugin_id)?;
        // 先登记一张在飞票：5s 超时那条路径上只有插件 id 和耗时（`hooks::invoke` 不归
        // 这个模块改），钩子点与载荷形状全靠这张票认领，见 `crate::hook_log`。
        let point = HookPoint::parse(hook);
        let ticket = point.map(|point| hook_log::begin(plugin_id, point, &args));
        let started = Instant::now();
        let outcome = self.dispatch_hook(plugin, plugin_id, hook, &args);
        let micros = started.elapsed().as_micros() as u64;
        let at = time::now_iso();
        match &outcome {
            Ok(value) => {
                let kind = if hook_denied(value) {
                    HookOutcomeKind::Deny
                } else {
                    HookOutcomeKind::Allow
                };
                self.stats.record_hook(plugin_id, kind, micros, &at);
            }
            // 超时单独记：钩子的超时现场也可能在 `hooks::invoke` 的 5s 那层。
            Err(failure) if failure.timed_out => {
                self.stats.record_hook_timeout(plugin_id, micros, &at);
            }
            Err(_) => self
                .stats
                .record_hook(plugin_id, HookOutcomeKind::Error, micros, &at),
        }
        // 逐条证据：只记形状（键名 + 字节数）与结局，不记载荷内容。
        // 票据已被 5s 超时分支认领时 `finish` 给 `None`——那条路径已经记过超时，不重复记。
        if let (Some(point), Some(ticket)) = (point, ticket) {
            if let Some((_, shape)) = hook_log::finish(ticket) {
                let (verdict, note) = match &outcome {
                    Ok(value) if hook_denied(value) => {
                        (VERDICT_DENY, hook_log::denial_reason(value))
                    }
                    Ok(_) => (VERDICT_ALLOW, None),
                    Err(failure) => {
                        let note = Some(hook_log::clip_note(&failure.error.to_string()));
                        if failure.timed_out {
                            (VERDICT_TIMEOUT, note)
                        } else {
                            (VERDICT_ERROR, note)
                        }
                    }
                };
                let mut call = HookCall::new(plugin_id, point, verdict);
                call.micros = micros;
                call.at = at.clone();
                call.session_id = shape.session_id;
                call.tool = shape.tool;
                call.note = note;
                call.payload_keys = shape.payload_keys;
                call.payload_bytes = shape.payload_bytes;
                self.hook_log.record(call);
            }
        }
        outcome.map_err(|failure| failure.error)
    }

    /// 钩子回调本体：没声明该钩子的插件在这里被拒（算一次失败的钩子）。
    fn dispatch_hook(
        &self,
        plugin: Arc<LoadedPlugin>,
        plugin_id: &str,
        hook: &str,
        args: &Value,
    ) -> std::result::Result<Value, InvokeFailure> {
        if !plugin.manifest.hook_subscribed(hook) {
            let names = plugin.manifest.hook_names();
            return Err(InvokeFailure::error(Error::bad_request(format!(
                "插件 `{plugin_id}` 没有声明钩子 `{hook}`；已声明：{}",
                if names.is_empty() {
                    "（无）".to_string()
                } else {
                    names.join(", ")
                }
            ))));
        }
        self.invoke_on_thread(plugin, crate::hooks::HOOK_OP, args, None)
    }

    /// 把一次工具调用的结局摊成台账的一行。
    fn record_call(
        &self,
        plugin_id: &str,
        outcome: &std::result::Result<Value, InvokeFailure>,
        micros: u64,
    ) {
        let recorded = match outcome {
            Ok(_) => CallOutcome::Ok,
            Err(failure) if failure.timed_out => CallOutcome::Timeout,
            Err(failure) => CallOutcome::Error {
                message: failure.error.to_string(),
            },
        };
        self.stats
            .record_call(plugin_id, recorded, micros, &time::now_iso());
    }

    /// 钩子被 `hooks::invoke` 的 5s 超时放弃时，从那一层补记一笔。
    ///
    /// 那条路径上 `call_hook` 还没返回（wasm 线程被弃置），所以代价是：同一趟钩子
    /// 若之后真的返回，`call_hook` 还会再记一次——`hook_runs` 会看到两趟。
    /// 这是「弃置线程」语义的固有重复，宁可多记一条超时也不假装没发生。
    ///
    /// 逐条记录这边不复刻重复：超时分支在这里认领在飞票并记 `timeout`，
    /// 被弃置的线程稍后返回时票已经没了，`call_hook` 不会再记第二条。
    pub(crate) fn note_hook_timeout(&self, plugin_id: &str, micros: u64) {
        let at = time::now_iso();
        self.stats.record_hook_timeout(plugin_id, micros, &at);
        self.hook_log.record_timeout(plugin_id, micros, &at);
    }

    /// 取已加载且启用的插件。
    fn loaded(&self, plugin_id: &str) -> Result<Arc<LoadedPlugin>> {
        let plugin = match self.loaded.read().get(plugin_id).cloned() {
            Some(p) => p,
            None => {
                return Err(Error::not_found(format!(
                    "插件 `{plugin_id}` 未加载（未安装、已禁用或加载失败）"
                )))
            }
        };
        if !plugin.info.enabled {
            return Err(Error::bad_request(format!("插件 `{plugin_id}` 已禁用")));
        }
        Ok(plugin)
    }

    /// 把一次 guest 调用丢到独立线程 + 外层硬超时。
    ///
    /// `op` 是 `lumen_invoke` 的第一个参数：工具名，或钩子回调的 `"hook"`。
    /// 返回值里的 [`InvokeFailure::timed_out`] 让调用方把「超时」和「出错」分开记账。
    fn invoke_on_thread(
        &self,
        plugin: Arc<LoadedPlugin>,
        op: &str,
        args: &Value,
        session: Option<&str>,
    ) -> std::result::Result<Value, InvokeFailure> {
        let plugin_id = plugin.info.id.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let task_plugin = plugin.clone();
        let op_name = op.to_string();
        let thread_args = args.clone();
        let thread_session = session.map(str::to_string);
        let thread_name = format!("lumen-plugin-{plugin_id}");
        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                install_panic_recorder();
                // 插件是别人的代码，宿主这侧（`host_call` 的实现）也在同一条调用栈上：
                // 任何一处 panic 都会打断这次调用。以前 panic 只会让线程死掉、上游拿到
                // 「调用线程异常退出」——什么线索都没有。现在接住 panic，把消息和位置
                // 一起带出去，并把这个实例标成不可用（见 `LoadedPlugin::broken_reason`）。
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    task_plugin.invoke_with_session(
                        &op_name,
                        &thread_args,
                        thread_session.as_deref(),
                    )
                }));
                let out = match outcome {
                    Ok(result) => result,
                    Err(payload) => {
                        let detail = panic_detail(&payload);
                        tracing::error!(
                            plugin = %task_plugin.info.id,
                            op = %op_name,
                            panic = %detail,
                            "插件调用把宿主线程 panic 了，实例已标记为不可用"
                        );
                        // 栈在崩溃记录里（`lastCrash.stack`），帧里是 `lumen+0x…` 偏移：
                        // 多打一行怎么把偏移换回函数名，免得用户拿着裸地址去猜。
                        tracing::error!(
                            plugin = %task_plugin.info.id,
                            op = %op_name,
                            "{}",
                            symbol_hint()
                        );
                        task_plugin.mark_broken(
                            format!("在 `{op_name}` 里 panic：{detail}（重载插件后恢复）"),
                            &op_name,
                            Some(&thread_args),
                            panic_stack(),
                        );
                        Err(Error::tool(format!(
                            "插件 `{}` 执行 `{op_name}` 时宿主线程 panic：{detail}",
                            task_plugin.info.id
                        )))
                    }
                };
                let _ = tx.send(out);
            })
            .map_err(|e| {
                InvokeFailure::error(Error::internal(format!("启动插件调用线程失败: {e}")))
            })?;

        let wait = DEFAULT_CALL_TIMEOUT + Duration::from_millis(500);
        match rx.recv_timeout(wait) {
            Ok(result) => result.map_err(InvokeFailure::error),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                tracing::error!(
                    plugin = %plugin_id,
                    op = %op,
                    "插件调用超过硬超时，线程被弃置"
                );
                Err(InvokeFailure::timeout(Error::tool(format!(
                    "插件 `{plugin_id}` 的 `{op}` 超过 {}s 硬超时，已放弃等待（插件线程可能仍在运行）",
                    wait.as_secs()
                ))))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(InvokeFailure::error(
                Error::tool(format!("插件 `{plugin_id}` 的 `{op}` 调用线程异常退出")),
            )),
        }
    }
}

thread_local! {
    /// 本线程最近一次 panic 的「位置 + 消息」。
    ///
    /// 用 thread-local 而不是全局表：插件调用各占一条线程，互不覆盖；`catch_unwind`
    /// 之后紧接着读，不会被别的线程抢走。
    static LAST_PANIC: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// 同一次 panic 的调用栈（`None` = 这次没抓到，例如不是我们装的钩子记的）。
    static LAST_PANIC_STACK: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// panic 栈只留这么多帧：再多界面放不下，再少分不清宿主代码与插件触发点。
const PANIC_STACK_FRAMES: usize = 8;
/// 单帧文本上限，防止某帧把整个函数签名与泛型参数全打出来。
const PANIC_FRAME_CHARS: usize = 220;

static PANIC_HOOK: std::sync::Once = std::sync::Once::new();

/// 装一次 panic 钩子：记下位置与消息，然后照常交给原来的钩子（日志里还得有）。
fn install_panic_recorder() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let location = info
                .location()
                .map(|loc| format!("{}:{}", loc.file(), loc.line()))
                .unwrap_or_else(|| "位置未知".to_string());
            let message = panic_message(info);
            LAST_PANIC.with(|slot| {
                *slot.borrow_mut() = Some(format!("{message} at {location}"));
            });
            LAST_PANIC_STACK.with(|slot| *slot.borrow_mut() = Some(capture_stack()));
            previous(info);
        }));
    });
}

/// 从 `PanicHookInfo` 里抠出可读消息（`&str` / `String` / 其它类型）。
fn panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "panic（payload 不是字符串）".to_string()
    }
}

/// `catch_unwind` 的 payload → 一句话：优先用钩子记下的「消息 at 位置」。
fn panic_detail(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(recorded) = LAST_PANIC.with(|slot| slot.borrow_mut().take()) {
        return recorded;
    }
    if let Some(text) = payload.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "panic（payload 不是字符串）".to_string()
}

/// 可执行文件在内存里的落点：装载基址与文件长度。
///
/// 基址要用来把栈里的绝对地址（`0x55d0…`）折成模块内偏移；长度用来判「这个地址根本
/// 不在可执行文件里」（多半是 libc / 另一个 `.so` 的帧），那种地址原样留着更有用。
#[derive(Debug, Clone, Copy)]
struct ExeImage {
    /// 可执行文件最低的那个映射段起点（PIE 下 ASLR 每次启动都不同）。
    base: u64,
    /// 可执行文件本身的字节数。
    len: u64,
}

/// 取当前可执行文件的落点；拿不到就是 `None`（调用方原样保留地址）。
fn exe_image() -> Option<ExeImage> {
    image_from_proc()
}

/// Linux：读 `/proc/self/maps`，找映射到 `current_exe()` 的那几段，取最小的 `start`。
///
/// PIE 可执行文件会同时有 `r--p` / `r-xp` / `r--p` 三段（偏移 0 那段才是基址），所以
/// 不能取第一条命中的——取所有命中段里最低的 `start`。
#[cfg(target_os = "linux")]
fn image_from_proc() -> Option<ExeImage> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let len = std::fs::metadata(&exe).ok()?.len();
    let want = exe.to_string_lossy();
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let mut base: Option<u64> = None;
    for line in maps.lines() {
        // 形如 `55d0c2ff0000-55d0c3200000 r--p 00000000 08:02 1234567 /path/to/lumen`
        let Some((range, rest)) = line.split_once(' ') else {
            continue;
        };
        let Some((start, _end)) = range.split_once('-') else {
            continue;
        };
        let Ok(start) = u64::from_str_radix(start, 16) else {
            continue;
        };
        // 权限、文件偏移、设备号、inode 固定四个字段，剩下全是路径（可能为空、带空格）。
        let mut fields = rest.split_whitespace();
        for _ in 0..4 {
            fields.next();
        }
        let path = fields.collect::<Vec<_>>().join(" ");
        // 被删掉/替换过的可执行文件在 maps 里带 ` (deleted)` 后缀，仍然算同一个映像。
        let path = path.trim_end_matches(" (deleted)");
        if path.is_empty() || path != want {
            continue;
        }
        base = Some(base.map_or(start, |best: u64| best.min(start)));
    }
    base.map(|base| ExeImage { base, len })
}

/// 非 Linux：没有 `/proc/self/maps`，`current_exe()` 只能给路径、给不出装载基址。
///
/// 按约定直接返回 `None`（栈里保持裸地址），不猜、不 unwrap、不 panic：
/// 猜错一个基址比留着裸地址更难查。
#[cfg(not(target_os = "linux"))]
fn image_from_proc() -> Option<ExeImage> {
    None
}

/// 把一帧里**所有**能算的绝对地址换成 `lumen+0x<偏移>`。
///
/// release 是 `strip = true` 的，`Backtrace` 拿不到符号，只剩 `0x55d0c3a1f2a0` 这种
/// 每次启动都变的地址（ASLR）。折成「相对模块基址的偏移」后同一版本二进制里就固定了，
/// 可以直接喂 `addr2line`。
///
/// 几个刻意的保留：
/// - `base` 为 `None`（非 Linux / 读不到 maps）→ 整行原样，一个字节都不动。
/// - `0x` 后面没有十六进制字符（`0xZZZ` / 孤零零的 `0x`）→ 原样。
/// - 解析失败、地址小于基址、或偏移超过可执行文件长度（那是 libc 之类的帧）→ 原样；
///   **绝不因为「算不出来」把整帧丢掉**。
fn rewrite_addresses(line: &str, image: Option<&ExeImage>) -> String {
    let Some(image) = image else {
        return line.to_string();
    };
    let mut out = String::with_capacity(line.len() + 8);
    let mut rest = line;
    loop {
        let Some(pos) = rest.find("0x") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        // 只吃连续的十六进制字符：`0x55d0… (deleted)` 里的空格/括号不算地址的一部分。
        let digits_len = after
            .char_indices()
            .take_while(|(_, ch)| ch.is_ascii_hexdigit())
            .map(|(index, ch)| index + ch.len_utf8())
            .last()
            .unwrap_or(0);
        let rewritten = u64::from_str_radix(&after[..digits_len], 16)
            .ok()
            .and_then(|addr| addr.checked_sub(image.base))
            .filter(|offset| *offset < image.len)
            .map(|offset| format!("lumen+0x{offset:x}"));
        match rewritten {
            Some(text) => {
                out.push_str(&text);
                rest = &after[digits_len..];
            }
            None => {
                out.push_str("0x");
                rest = after;
            }
        }
    }
}

/// 一句可复制的话：怎么把栈里的 `lumen+0x…` 换回函数名。
///
/// 路径不写死（安装包、`target/release/lumen`、别处的副本都可能），只给占位符
/// `<lumen 可执行文件>`；偏移也用一个示例值——真正要填的是崩溃栈里那一帧。
pub fn symbol_hint() -> &'static str {
    "符号化：addr2line -f -C -e <lumen 可执行文件> 0x1a2f2a0（把 0x1a2f2a0 换成栈里 lumen+0x 后面的偏移）"
}

/// 抓当前调用栈并裁成人能看的样子。
///
/// `Backtrace::force_capture()` 不依赖 `RUST_BACKTRACE`：插件 panic 时我们总要一段栈，
/// 否则用户只看到一行「index out of bounds」而无从下手。裁剪规则：
/// 丢掉 `std::panicking` / `backtrace` 自己的帧，去重相邻重复，最多 `PANIC_STACK_FRAMES` 帧；
/// 每帧先把绝对地址折成 `lumen+0x…`（见 [`rewrite_addresses`]），再按 `PANIC_FRAME_CHARS` 截断。
fn capture_stack() -> Vec<String> {
    let backtrace = std::backtrace::Backtrace::force_capture();
    // 必须用 `{:#}`（alternate）：默认格式在 strip 过的 release 里对每一帧只吐
    // `<unknown>`，连地址都不给，拿它去 addr2line 无从下手。alternate 才带绝对地址
    // （`0x55d0… - <unknown>`），那也正是用户在日志里看到的裸地址。
    let rendered = format!("{backtrace:#}");
    // 一次 panic 里只读一次 maps：8 帧以内各帧用的是同一个基址。
    let image = exe_image();
    let mut frames = Vec::new();
    for line in rendered.lines() {
        let text = line.trim();
        if text.is_empty() || !text.contains(": ") {
            continue;
        }
        let (index, rest) = text.split_once(": ").unwrap_or(("", text));
        if !index.trim().chars().all(|c| c.is_ascii_digit()) {
            continue; // 「stack backtrace:」表头，以及 `at file:line` 续行
        }
        let rest = frame_text(rest.trim(), image.as_ref());
        if is_std_noise(&rest) {
            continue;
        }
        let frame = if rest.chars().count() <= PANIC_FRAME_CHARS {
            rest
        } else {
            rest.chars().take(PANIC_FRAME_CHARS).collect::<String>() + "…"
        };
        if frames.last() != Some(&frame) {
            frames.push(frame);
        }
        if frames.len() >= PANIC_STACK_FRAMES {
            break;
        }
    }
    frames
}

/// `{:#}` 的一帧（去掉行号后）→ 给人看的文本。
///
/// alternate 格式的帧形如 `0x55d0c3a1f2a0 - <unknown>` 或 `0x55d0c3a1f2a0 - crate::f`：
/// - **解得出符号**：只留符号名。地址是冗余的，还白占 `PANIC_FRAME_CHARS` 的字符预算；
/// - **解不出符号**（release + strip 的常态）：把地址折成 `lumen+0x…`，折不动就原样留着。
///
/// 没有 ` - `（老格式、或本来就只有符号名）时整行只做地址折算，其余不动。
fn frame_text(rest: &str, image: Option<&ExeImage>) -> String {
    let Some((addr, symbol)) = rest.split_once(" - ") else {
        return rewrite_addresses(rest, image);
    };
    let addr = addr.trim();
    let symbol = symbol.trim();
    let looks_like_address = addr.len() > 2
        && addr.starts_with("0x")
        && addr[2..].chars().all(|c| c.is_ascii_hexdigit());
    if !looks_like_address {
        return rewrite_addresses(rest, image);
    }
    if !symbol.is_empty() && symbol != "<unknown>" {
        return symbol.to_string();
    }
    rewrite_addresses(addr, image)
}

/// panic 机制自己的帧（`panicking` / `backtrace` / `rust_begin_unwind`）——留着只会挤掉
/// 真正有用的那几层。std 的符号带 hash（`std[c60ef17cbf7de79f]::panicking::…`），
/// 所以按子串判，不做前缀匹配。
fn is_std_noise(frame: &str) -> bool {
    frame.contains("::panicking::")
        || frame.contains("backtrace_rs")
        || frame.contains("::backtrace::Backtrace")
        || frame.contains("rust_begin_unwind")
}

/// 取走本线程最近一次 panic 的栈（没有就 `None`）。
fn panic_stack() -> Option<Vec<String>> {
    LAST_PANIC_STACK.with(|slot| slot.borrow_mut().take())
}

/// `invoke_on_thread` 的失败：把「超时」和「其它错误」分开，台账要分别计数。
struct InvokeFailure {
    error: Error,
    /// 是不是撞上了外层硬超时（`Timeout` 变体只在这个分支里用）。
    timed_out: bool,
}

impl InvokeFailure {
    fn error(error: Error) -> Self {
        Self {
            error,
            timed_out: false,
        }
    }

    fn timeout(error: Error) -> Self {
        Self {
            error,
            timed_out: true,
        }
    }
}

/// 钩子返回值算不算「拦截」：口径与 [`crate::hooks`] 的 `verdict` 完全一致，
/// 只认 `{"action":"deny"}`，其它一律按放行。
fn hook_denied(value: &Value) -> bool {
    value.get("action").and_then(Value::as_str).map(str::trim) == Some("deny")
}

/// 把工具来源校正为 `ToolSource::Plugin{..}`。
///
/// 存储层从 `manifest.tools` 反序列化 [`ToolSpec`] 时无法得知插件身份（`source`
/// 默认 `Builtin`），所以在宿主侧统一打标签。
fn stamp_sources(info: &mut PluginInfo) {
    let plugin_id = info.id.clone();
    let plugin_name = info.name.clone();
    for tool in &mut info.tools {
        tool.source = ToolSource::Plugin {
            plugin_id: plugin_id.clone(),
            plugin_name: plugin_name.clone(),
        };
    }
}

/// 加载期的「声明与实际不符」告警：把清单说的和宿主真有的对一遍。
///
/// 这些**不是**错误——插件照样加载、工具照样注册，所以不进 `status` / `last_error`；
/// 致命问题（清单解析失败、wasm 编译失败、依赖缺失、能力未授权）继续走那两个字段。
///
/// 覆盖范围：
/// - 钩子 `kind` 与钩子点的真实能力不符、`reads` / `writes` 里越界或未知的字段
///   （[`PluginManifest::hook_warnings`]）；
/// - 清单声明了 `[[pages]]`，但 `entry` 指向的文件不在（界面上点了只会 404）；
/// - `min_lumen` 比较不了（空串或非法 semver）：宿主按「放行」处理，这里说一声；
/// - 目录里有未声明的 `.wasm` / `.html`（和 lint 的 `files` 规则同一条判据）。
///
/// 每次 scan / reload / list 都重新算，不缓存：改了 `plugin.toml` 重载就跟着变。
/// 运行期才知道的事（插件声明了 `writes` 却一次都没写、wasm panic 的栈）不在其中，
/// 见 `docs/features/known-gaps.md`。
pub(crate) fn load_warnings(manifest: &PluginManifest, dir: &Path) -> Vec<String> {
    let mut warnings = manifest.hook_warnings();

    for page in &manifest.pages {
        let entry = page.entry.trim();
        if !entry.is_empty() && !dir.join(entry).is_file() {
            warnings.push(format!(
                "页面 `{}` 的 entry `{entry}` 不存在，界面上打不开",
                page.name.trim()
            ));
        }
    }

    // `meets_min_lumen` 比较不了时放行（见 `registry::meets_min_lumen`）：说一声，
    // 免得以为「声明了 min_lumen」就等于校验过了。
    if let Some(raw) = manifest.min_lumen.as_deref() {
        let min = raw.trim();
        if min.is_empty() {
            warnings.push(
                "min_lumen 是空字符串：没法比较版本，已按「不限制」放行加载；写清 `>=x.y.z` 或删掉这个字段"
                    .to_string(),
            );
        } else if crate::registry::compare_versions(crate::lint::HOST_VERSION, min).is_none() {
            warnings.push(format!(
                "min_lumen `{min}` 不是合法 semver：没法比较版本，已放行加载"
            ));
        }
    }

    let declared_wasm = manifest.wasm.trim();
    let declared_pages: Vec<&str> = manifest
        .pages
        .iter()
        .map(|page| page.entry.trim())
        .collect();
    let mut stray: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            let undeclared = if lower.ends_with(".wasm") {
                name != declared_wasm
            } else {
                lower.ends_with(".html") && !declared_pages.contains(&name.as_str())
            };
            if undeclared {
                stray.push(name);
            }
        }
    }
    stray.sort();
    for name in stray {
        warnings.push(format!(
            "目录里有未声明的文件 `{name}`：宿主不会加载它，界面里也看不到（打包漏了？删掉或写进清单）"
        ));
    }

    warnings
}

/// 从落库的清单 JSON 重算告警。
///
/// `warnings` 不落库（存储层没有这一列，也不需要：它只由清单 + 目录决定），
/// 所以 [`HostInner::list`] / [`HostInner::get`] 每次读出来都重算一遍。
fn recompute_warnings(info: &mut PluginInfo) {
    info.warnings = serde_json::from_value::<PluginManifest>(info.manifest.clone())
        .map(|manifest| load_warnings(&manifest, Path::new(&info.path)))
        .unwrap_or_default();
}

/// 递归复制插件目录（跳过 VCS / 构建产物 / 符号链接）。
fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | "node_modules" | ".DS_Store" | ".idea"
        ) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            tracing::warn!(path = %from.display(), "插件目录里的符号链接被跳过");
            continue;
        }
        if file_type.is_dir() {
            if to == src {
                continue;
            }
            copy_dir_all(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// 给外部调用方用的工具名辅助：判断某个 spec 是否来自插件。
pub fn is_plugin_tool(spec: &ToolSpec) -> bool {
    matches!(spec.source, ToolSource::Plugin { .. })
}
// ---------------------------------------------------------------------------
// 动态工具源：让注册表在运行期看到插件的安装/启停
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl lumen_tools::DynamicTools for PluginHost {
    fn dynamic_specs(&self) -> Vec<ToolSpec> {
        // 重新构建一次快照：插件可能刚被安装/禁用/卸载。
        self.tools().specs()
    }

    fn has_dynamic(&self, name: &str) -> bool {
        self.tools().has(name)
    }

    async fn call_dynamic(
        &self,
        ctx: &lumen_tools::ToolContext,
        name: &str,
        arguments: Value,
    ) -> Option<Result<lumen_tools::ToolOutput>> {
        let registry = self.tools();
        if !registry.has(name) {
            return None;
        }
        Some(registry.call(ctx, name, arguments).await)
    }
}

#[cfg(test)]
mod panic_tests {
    use super::{
        capture_stack, frame_text, install_panic_recorder, is_std_noise, panic_detail, panic_stack,
        rewrite_addresses, symbol_hint, ExeImage, PANIC_FRAME_CHARS, PANIC_STACK_FRAMES,
    };

    /// 测试用的假映像：基址 `0x55d0c2ff0000`、长度 32 MiB（和真实 PIE 的落点同数量级）。
    fn image() -> ExeImage {
        ExeImage {
            base: 0x55d0_c2ff_0000,
            len: 32 * 1024 * 1024u64,
        }
    }

    #[test]
    fn relative_offsets_are_stable_across_runs() {
        let image = image();
        let line = "0x55d0c3a1f2a0 lumen_plugins::host::PluginHost::invoke";
        let first = rewrite_addresses(line, Some(&image));
        assert_eq!(
            first, "lumen+0xa2f2a0 lumen_plugins::host::PluginHost::invoke",
            "同一基址下偏移必须只由输入决定"
        );
        // 同一个输入再来一次必须逐字节相同：偏移可以比较、可以贴进报告。
        assert_eq!(rewrite_addresses(line, Some(&image)), first);
        // 真跑两次 `capture_stack`：带地址的帧（release 下才有）也必须是 `lumen+0x…`
        // 形状，而不是每次不同的裸地址。debug 下 Backtrace 自带符号、没有地址，这时跳过。
        let a = capture_stack();
        let b = capture_stack();
        let has_offset = |frames: &[String]| frames.iter().any(|frame| frame.contains("lumen+0x"));
        if has_offset(&a) || has_offset(&b) {
            for frame in a.iter().chain(b.iter()) {
                // 折过之后只可能出现 `lumen+0x…`，不该再有 `0x55d0…` 这种绝对地址。
                assert!(
                    !frame.contains("0x55d0"),
                    "绝对地址必须被折成模块内偏移：{frame}"
                );
            }
        }
    }

    #[test]
    fn unparsable_addresses_are_left_alone() {
        let image = image();
        let cases = [
            // 十六进制里没有 `0x` 后面的合法数字
            "0xZZZ 不是地址",
            // 孤零零的 `0x`
            "0x",
            // 「mini 地址」：比基址小，折出来是负数 → 原样
            "0x1 小数字",
            // 比可执行文件还大：那是 libc / 另一个 .so 的帧，原样保留
            "0x7f3c9a1b2c30 libc::start_main",
            // 超长串：里面那个地址照换，其余一个字节不动
            "0x55d0c3a1f2a0 后面跟着很长很长很长很长很长很长很长很长很长很长很长很长的说明",
        ];
        for case in cases {
            let expected = case;
            let got = rewrite_addresses(case, Some(&image));
            if case.starts_with("0x55d0c3a1f2a0") {
                assert!(got.starts_with("lumen+0xa2f2a0 "), "前缀该被换掉：{got}");
                assert!(got.ends_with("很长的说明"), "其余部分不该动：{got}");
            } else {
                assert_eq!(got, expected, "算不出来的地址必须原样保留");
            }
        }
        // 没有基址（非 Linux / 读不到 maps）→ 整行原样，连 `0x55…` 都不碰。
        assert_eq!(
            rewrite_addresses("0x55d0c3a1f2a0 f", None),
            "0x55d0c3a1f2a0 f"
        );
    }

    #[test]
    fn frames_without_symbols_show_module_offsets() {
        let image = image();
        // release + strip 的常态：只有地址，没有符号名 → 折成偏移。
        assert_eq!(
            frame_text("0x55d0c3a1f2a0 - <unknown>", Some(&image)),
            "lumen+0xa2f2a0"
        );
        // 有符号名时只留符号名：地址冗余，还白占字符预算。
        assert_eq!(
            frame_text(
                "0x55d0c3a1f2a0 - lumen_plugins::host::PluginHost",
                Some(&image)
            ),
            "lumen_plugins::host::PluginHost"
        );
        // 折不动的（libc / 另一个 .so）→ 原样。
        assert_eq!(
            frame_text("0x7f3c9a1b2c30 - <unknown>", Some(&image)),
            "0x7f3c9a1b2c30"
        );
        // 没有基址（非 Linux）→ 原样。
        assert_eq!(
            frame_text("0x55d0c3a1f2a0 - <unknown>", None),
            "0x55d0c3a1f2a0"
        );
    }

    #[test]
    fn std_noise_is_recognised_with_and_without_hashes() {
        assert!(is_std_noise("std::panicking::rust_panic_with_hook"));
        assert!(is_std_noise("std[c60ef17cbf7de79f]::panicking::rust_panic"));
        assert!(is_std_noise(
            "<std[c60ef17cbf7de79f]::backtrace::Backtrace>::create"
        ));
        assert!(is_std_noise("rust_begin_unwind"));
        assert!(!is_std_noise("lumen+0xa2f2a0"));
        assert!(!is_std_noise("lumen_plugins::host::capture_stack"));
    }

    #[test]
    fn frames_without_addresses_pass_through() {
        let image = image();
        let line = "lumen_plugins::runtime::LoadedPlugin::invoke_with_session";
        assert_eq!(rewrite_addresses(line, Some(&image)), line);
        // 帧里有两个地址：两个都要换（`0x` 后面的十六进制按最长连续段取）。
        assert_eq!(
            rewrite_addresses("0x55d0c2ff0100 与 0x55d0c2ff0200", Some(&image)),
            "lumen+0x100 与 lumen+0x200"
        );
    }

    #[test]
    fn symbol_hint_names_addr2line_and_says_same_binary() {
        let hint = symbol_hint();
        assert!(hint.contains("addr2line"), "得给出具体命令：{hint}");
        assert!(hint.contains("<lumen"), "路径要用占位符，不能写死：{hint}");
    }

    #[test]
    fn panic_payload_carries_message_and_location() {
        install_panic_recorder();
        let caught = std::panic::catch_unwind(|| panic!("插件把宿主弄哭了"));
        let payload = caught.expect_err("panic 必须被接住");
        let detail = panic_detail(&payload);
        assert!(detail.contains("插件把宿主弄哭了"), "缺少消息：{detail}");
        assert!(
            detail.contains("host.rs:"),
            "缺少位置（应当是 file:line）：{detail}"
        );
    }

    #[test]
    fn panic_records_a_short_stack() {
        install_panic_recorder();
        let caught = std::panic::catch_unwind(|| panic!("记一下这一栈"));
        let _ = caught.expect_err("panic 必须被接住");
        let stack = panic_stack().expect("装过钩子就该抓到栈");

        assert!(!stack.is_empty(), "栈不该是空的");
        assert!(
            stack.len() <= PANIC_STACK_FRAMES,
            "栈被裁到 {PANIC_STACK_FRAMES} 帧以内，实际 {} 帧",
            stack.len()
        );
        // 不钉「栈里必须有触发它的函数名」：8 帧预算在不同 rustc / 内联策略下可能被
        // `capture_stack` 与 std 的短回溯垫满（实测 rustc 1.100 就会把测试函数挤出去）。
        // 这里要保证的是「栈能读、被裁短、每帧不失控」，具体帧内容属诊断信息，不作契约。
        // 裁断时补一个省略号，所以上限是「预算 + 1 个字符」。Windows 的帧名比 Linux 长得多，
        // 这条断言就是在那儿第一次真的踩到。
        assert!(
            stack
                .iter()
                .all(|frame| frame.chars().count() <= PANIC_FRAME_CHARS + 1),
            "每帧都要被裁到 {PANIC_FRAME_CHARS} 字符（+省略号）以内：{stack:#?}"
        );
        assert!(
            panic_stack().is_none(),
            "取过一次就该清掉，避免串到下一次 panic"
        );
    }

    #[test]
    fn panic_detail_falls_back_to_payload_when_hook_missed() {
        // 钩子可能已经被别的测试消费过：payload 自己带的消息仍然要能读出来。
        let caught = std::panic::catch_unwind(|| panic!("没有钩子也要能说清"));
        let payload = caught.expect_err("panic 必须被接住");
        let detail = panic_detail(&payload);
        assert!(detail.contains("没有钩子也要能说清"), "缺少消息：{detail}");
    }
}
