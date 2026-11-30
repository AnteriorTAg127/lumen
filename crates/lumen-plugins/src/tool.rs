//! 把插件工具适配成 [`lumen_tools::Tool`]，让 agent 完全不用关心工具来自哪里。

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use lumen_core::models::ToolSpec;
use lumen_core::{Error, Result};
use lumen_tools::{Tool, ToolContext, ToolOutput};

use crate::host::HostInner;
use crate::runtime::LoadedPlugin;

/// 单个插件工具的适配器。
///
/// - [`spec`](Tool::spec) 返回注册时确定的 [`ToolSpec`]（名字可能带 `{plugin_id}__` 前缀）；
/// - [`call`](Tool::call) 把参数原样传给插件，结果 `to_string_pretty` 后作为
///   [`ToolOutput::ok`] 回灌给模型。
pub struct PluginTool {
    host: Arc<HostInner>,
    plugin: Arc<LoadedPlugin>,
    /// 插件清单里的原始工具名（注册名可能被改过）。
    tool_name: String,
    spec: ToolSpec,
}

impl PluginTool {
    pub(crate) fn new(
        host: Arc<HostInner>,
        plugin: Arc<LoadedPlugin>,
        tool_name: String,
        spec: ToolSpec,
    ) -> Self {
        Self {
            host,
            plugin,
            tool_name,
            spec,
        }
    }

    /// 工具所属插件 ID。
    pub fn plugin_id(&self) -> &str {
        &self.plugin.info.id
    }

    /// 插件里声明的原始工具名（不含冲突前缀）。
    pub fn plugin_tool_name(&self) -> &str {
        &self.tool_name
    }
}

#[async_trait]
impl Tool for PluginTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let plugin_id = self.plugin.info.id.clone();
        let tool_name = self.tool_name.clone();
        let display_name = self.spec.name.clone();
        // 会话只在宿主侧给日志归属用；空串（临时工具调用）按「没有回合」处理。
        let session = Some(ctx.session_id.trim().to_string()).filter(|id| !id.is_empty());

        // 插件的 host_call 会 block_on 存储层，必须离开 tokio worker 线程。
        let result: Result<Value> = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let host = self.host.clone();
                let pid = plugin_id.clone();
                let tool = tool_name.clone();
                let call_session = session.clone();
                match handle
                    .spawn_blocking(move || {
                        host.call_tool_in(&pid, &tool, args, call_session.as_deref())
                    })
                    .await
                {
                    Ok(res) => res,
                    Err(e) => Err(Error::internal(format!(
                        "插件工具 `{display_name}` 的阻塞线程失败: {e}"
                    ))),
                }
            }
            // 没有 tokio 上下文（例如纯同步测试）：直接调用。
            Err(_) => self
                .host
                .call_tool_in(&plugin_id, &tool_name, args, session.as_deref()),
        };

        match result {
            Ok(value) => {
                let text =
                    serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
                Ok(ToolOutput::ok(text).with_display(value))
            }
            Err(e) => Ok(ToolOutput::err(format!(
                "插件工具 `{display_name}` 执行失败: {e}"
            ))),
        }
    }
}
