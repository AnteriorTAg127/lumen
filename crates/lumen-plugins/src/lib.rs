//! Lumen 的 WASM 插件宿主。
//!
//! Lumen 的设计原则是「一切皆插件」：内置工具与 WASM 插件工具共用同一个
//! [`lumen_tools::Tool`] trait，agent 侧完全看不出区别。
//!
//! # 组成
//!
//! | 模块 | 职责 |
//! | --- | --- |
//! | [`manifest`] | 解析 / 校验 `plugin.toml`，产出 [`PluginInfo`] 与 [`ToolSpec`] |
//! | [`lint`] | 插件清单体检：只读目录，产出 [`LintReport`]（错文件 / 漏声明 / 版本过高） |
//! | [`abi`] | ABI 常量、权限模型、`host_call` 分发（log / kv / http / time / random_hex） |
//! | [`runtime`] | wasmi 引擎、实例化、`lumen_invoke` 调用、guest 内存读写 |
//! | [`host`] | [`PluginHost`]：扫描、安装、启停、卸载、工具注册、同步调用 |
//! | [`tool`] | [`PluginTool`]：把插件工具适配成 [`lumen_tools::Tool`] |
//!
//! # WASM ABI
//!
//! 插件（guest）导出：
//!
//! ```text
//! memory
//! lumen_alloc(len: i32) -> i32
//! lumen_invoke(op_ptr: i32, op_len: i32, args_ptr: i32, args_len: i32) -> i64
//!     // 返回值 = (结果指针 << 32) | 结果长度
//! ```
//!
//! 插件（guest）导入（宿主只提供一个函数）：
//!
//! ```text
//! lumen.host_call(op_ptr, op_len, args_ptr, args_len, out_ptr, out_cap) -> i32
//!     >= 0 : 写入 out_ptr 的字节数
//!     -1   : 错误，错误文本也写入 out_ptr（写入失败则返回容量需求）
//!     <=-2 : out_cap 不够，返回值绝对值 = 需要容量
//! ```
//!
//! `op` 就是工具名，`op` / `args` / 返回值全部是 UTF-8 JSON。
//!
//! # 超时与限额
//!
//! wasmi 2.x 没有内置墙钟超时，宿主用三层机制兜底：
//!
//! 1. **燃料**：每次调用前重置 [`runtime::FUEL_PER_CALL`] 燃料，死循环会被抓成 trap；
//! 2. **软截止时间**：8s 截止时间写进 `HostState`，每次 `host_call` 检查一次；
//! 3. **硬超时**：调用跑在独立线程，外层 `recv_timeout` 8.5s 后放弃等待。
//!
//! 另外单次结果上限 512 KiB、参数上限 1 MiB、HTTP 响应体上限 1 MiB、插件 wasm
//! 上限 32 MiB、guest 线性内存上限 64 MiB（[`wasmi::StoreLimits`]）。
//!
//! # 示例
//!
//! ```no_run
//! use lumen_core::config::AppConfig;
//! use lumen_plugins::PluginHost;
//! use lumen_store::Store;
//!
//! # async fn demo() -> lumen_core::Result<()> {
//! let store = Store::open("/tmp/lumen.db")?;
//! let config = AppConfig::resolve(Some("/tmp/lumen-data".into()), None)?;
//! let host = PluginHost::new(store, config)?;
//! host.scan().await?;
//! for plugin in host.list().await? {
//!     println!("{} {}", plugin.id, plugin.status);
//! }
//! let registry = host.tools();          // 交给 agent 的工具注册表
//! # Ok(()) }
//! ```
//!
//! # 调用必须在普通线程上
//!
//! `host_call` 内部用专用 tokio 运行时 `block_on` 访问异步存储层，因此
//! [`PluginHost::call_tool`] 是同步 API，且不能从 tokio worker 线程直接调用。
//! [`PluginTool`] 已经把它包进 `spawn_blocking`，正常走 [`lumen_tools::Tool`]
//! 的调用链不需要关心这一点。

pub mod abi;
pub mod bundle;
pub mod config_history;
pub mod grants;
pub mod hook_log;
pub mod hooks;
pub mod host;
pub mod lint;
pub mod manifest;
pub mod runtime;
pub mod stats;
pub mod tool;

pub mod registry;

pub use abi::{HOST_ERR, HOST_NEED_CAPACITY, MAX_RESULT_BYTES};
pub use config_history::{
    diff_against_current, diff_against_current_with_secrets, diff_versions,
    diff_versions_with_secrets, export_versions, export_versions_with_secrets, import_versions,
    is_diff_file_name, list_versions, read_version, rollback, ConfigVersion, FieldChange,
    VersionDiff, CURRENT_LABEL, MAX_VERSIONS,
};
pub use grants::{
    blocked_message, declared_known, declared_of, default_granted, is_risky, DefaultGrants,
    GrantResolver, GrantView, DEFAULT_CAPABILITIES, RISKY_CAPABILITIES,
};
pub use hooks::{
    collect_turn_notes, current_host, registered_hosts, run_tool_after, run_tool_before,
    run_turn_after, turn_after_payload, turn_before_payload, HookOutcome, HookPoint, ALWAYS_READS,
    HOOK_FIELDS, HOOK_KINDS, HOOK_TIMEOUT, MAX_NOTE_CHARS, MAX_TURN_NOTES,
};
pub use host::{is_plugin_tool, symbol_hint, usage_line, CommandOutcome, CommandSpec, PluginHost};
pub use lint::{lint_dir, LintIssue, LintLevel, LintReport};
pub use manifest::{
    check_dependency, PluginCommandDecl, PluginConfigField, PluginHookDecl, PluginManifest,
    PluginToolDecl, CONFIG_KINDS, MAX_COMMANDS, MAX_COMMAND_ARGS, MAX_COMMAND_ARG_NAME_LEN,
    MAX_COMMAND_NAME_LEN, MAX_DEPENDENCIES, MAX_HOOKS, MAX_HOOK_DESCRIPTION_LEN,
};
pub use registry::{
    check_constraint, cycle_message, dependency_graph, dependency_graph_nodes, dependency_nodes,
    missing_dependencies, missing_details, parse_constraint, requirement_label, resolve_order,
    resolve_order_nodes, satisfies, ConstraintError, DependencyGap, DependencyNode, Graph,
    HookEntry, RegistryEntry, RegistryIndex, VersionConstraint,
};
pub use runtime::{build_engine, HostContext, LoadedPlugin, DEFAULT_CALL_TIMEOUT, FUEL_PER_CALL};
pub use stats::{CallOutcome, HookOutcomeKind, PluginStats, StatsDelta, StatsRegistry};
pub use tool::PluginTool;
