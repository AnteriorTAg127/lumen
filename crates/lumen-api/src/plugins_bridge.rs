//! 插件宿主适配层。
//!
//! `lumen-plugins` 由另一个 agent 并行实现；所有对 `PluginHost` 的调用都收敛在这里，
//! 宿主签名若有微调，只需要改这一个文件，路由层不受影响。

use std::path::Path;
use std::sync::Arc;

use lumen_core::config::AppConfig;
use lumen_core::models::PluginInfo;
use lumen_core::Result;
use lumen_plugins::PluginHost;
use lumen_store::Store;

use crate::plugin_grants::StoreGrants;

/// 构造插件宿主（接持久化能力授权：`plugin_grants` 表 + 200ms 读缓存）。
pub fn new(store: &Store, config: &AppConfig) -> Result<Arc<PluginHost>> {
    let grants = StoreGrants::new(store.clone());
    PluginHost::with_grants(store.clone(), config.clone(), grants)
}

/// 扫描插件目录并同步到数据库。
pub async fn scan(host: &PluginHost) -> Result<Vec<PluginInfo>> {
    host.scan().await
}

/// 列出全部插件（读数据库/内存缓存）。
pub async fn list(host: &PluginHost) -> Result<Vec<PluginInfo>> {
    host.list().await
}

/// 按 id 取插件；不存在时 `PluginHost` 返回 `Error::NotFound`。
pub async fn get(host: &PluginHost, id: &str) -> Result<PluginInfo> {
    host.get(id).await
}

/// 安装本地插件目录/文件。
pub async fn install(host: &PluginHost, path: &Path) -> Result<PluginInfo> {
    host.install(path).await
}

/// 启用/禁用插件，返回更新后的信息。
pub async fn set_enabled(host: &PluginHost, id: &str, enabled: bool) -> Result<PluginInfo> {
    host.set_enabled(id, enabled).await
}

/// 卸载插件。
pub async fn remove(host: &PluginHost, id: &str) -> Result<()> {
    host.remove(id).await
}

/// 重新加载全部插件。
pub async fn reload(host: &PluginHost) -> Result<Vec<PluginInfo>> {
    host.reload().await
}

/// 插件注册的工具集（与 `ToolRegistry::with_builtins()` 合并用）。
pub fn tools(host: &PluginHost) -> lumen_tools::ToolRegistry {
    host.tools()
}
