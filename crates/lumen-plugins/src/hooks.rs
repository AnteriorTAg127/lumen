//! 插件钩子：宿主在工具调用前后回调插件，并允许 `tool.before` 拒绝这次调用。
//!
//! 这是 AstrBot 事件/钩子模型的最小对等物：那边是「任意事件 + 任意处理器」，
//! 这里只做两个点，理由见 `docs/features/plugin-hooks.md`——先把「插件能不能拦一次工具调用」
//! 这条最小闭环跑通，再谈消息级、回合级、生命周期级的事件。
//!
//! # 调用约定
//!
//! 复用 guest 已有的导出 `lumen_invoke(op, args)`：`op = "hook"`，`args` 是 JSON。
//!
//! ```json
//! {"hook":"tool.before","tool":"fs_write","arguments":{"path":"a.md"},"sessionId":"s_1"}
//! ```
//!
//! `tool.after` 额外带 `result`：
//!
//! ```json
//! {"hook":"tool.after","tool":"fs_write","arguments":{…},"sessionId":"s_1",
//!  "result":{"isError":false,"preview":"前 200 字符"}}
//! ```
//!
//! 插件在同一套 out 缓冲里返回：
//!
//! ```json
//! {"action":"allow"}
//! {"action":"deny","reason":"不许写这个目录"}
//! ```
//!
//! # 失败即放行
//!
//! 钩子是**旁路附加物**，不是安全边界：返回非法 JSON、超时、插件报错，一律 warn 后当作
//! `allow`。理由很简单——插件作者的一个 bug 不该让用户彻底用不了工具；真要拦，宿主有
//! 权限白名单和审批流。`tool.after` 的返回值**完全忽略**（宿主只记日志）。
//!
//! # 顺序与短路
//!
//! 按插件 id 字典序回调；第一个 `deny` 立即返回，后续订阅者不再调用。
//!
//! # 安全边界
//!
//! 钩子只拿到宿主主动塞进 `args` 的那几个字段：工具名、参数、会话 id、（after 的）结果预览。
//! 它拿不到会话历史、配置、其它插件的数据，也**不能**通过返回值改写参数或结果——
//! `deny` 是唯一的写权力，而且只能否掉，不能替换。

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::timeout;

use lumen_core::{Error, Result};

use crate::host::PluginHost;

/// 单次钩子回调（含线程调度）的硬超时。
///
/// 比工具调用的 8s 短：钩子跑在用户回合的关键路径上，卡住就是卡住用户。
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// `tool.after` 里结果预览的最大字符数（按 `char` 截，不切坏 UTF-8）。
pub const MAX_PREVIEW_CHARS: usize = 200;

/// 宿主 `lumen_invoke` 的 op：钩子回调。
pub const HOOK_OP: &str = "hook";

/// 钩子点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookPoint {
    /// 工具真正执行前；返回 `deny` 可以拦下这次调用。
    ToolBefore,
    /// 工具执行后（无论成败）；返回值被忽略。
    ToolAfter,
}

impl HookPoint {
    /// 全部钩子点，顺序即文档顺序。
    pub const ALL: [HookPoint; 2] = [HookPoint::ToolBefore, HookPoint::ToolAfter];

    /// 清单里的名字。
    pub fn as_str(self) -> &'static str {
        match self {
            HookPoint::ToolBefore => "tool.before",
            HookPoint::ToolAfter => "tool.after",
        }
    }

    /// 解析清单里的名字；不认的返回 `None`（校验层负责报错）。
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name.trim())
    }

    /// 可用名字的展示串：`tool.before / tool.after`。
    pub fn list() -> String {
        Self::ALL
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

impl std::fmt::Display for HookPoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `tool.before` 的裁决结果。
///
/// `deny` 时 [`HookOutcome::message`] 就是写进工具结果的文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// 是否放行。
    pub allowed: bool,
    /// 拒绝者（插件 id）；放行时为 `None`。
    pub denied_by: Option<String>,
    /// 拒绝理由；插件没给或给了空白时为 `None`。
    pub reason: Option<String>,
}

impl HookOutcome {
    /// 放行。
    pub fn allow() -> Self {
        Self {
            allowed: true,
            denied_by: None,
            reason: None,
        }
    }

    /// 拒绝。
    pub fn deny(plugin_id: impl Into<String>, reason: Option<String>) -> Self {
        Self {
            allowed: false,
            denied_by: Some(plugin_id.into()),
            reason,
        }
    }

    /// 拒绝时进工具结果的文案：`被插件 <id> 拒绝：<reason>`（无理由时省掉冒号部分）。
    pub fn message(&self) -> String {
        match (self.denied_by.as_deref(), self.reason.as_deref()) {
            (Some(id), Some(reason)) if !reason.trim().is_empty() => {
                format!("被插件 {id} 拒绝：{reason}")
            }
            (Some(id), _) => format!("被插件 {id} 拒绝"),
            (None, _) => "被插件拒绝".to_string(),
        }
    }
}

impl Default for HookOutcome {
    fn default() -> Self {
        Self::allow()
    }
}

// ---------------------------------------------------------------------------
// 宿主登记
// ---------------------------------------------------------------------------

/// 进程内的宿主登记。
///
/// `PluginHost` 由 server/main 构造，注入 `ToolRegistry` 后只剩 `dyn DynamicTools` 这一层，
/// 而 agent 回合（`lumen-agent/src/turn.rs`）只拿得到 `AgentService`。为了不动那两个 crate 的
/// 结构，宿主在构造时登记一个弱引用：钩子调用方用它拿回 `Arc<PluginHost>`（没有则视为未装插件，
/// 钩子空转）。服务器进程里只构造一个宿主；测试各自构造，谁最后建谁生效，但测试都显式传 host。
static CURRENT_HOST: Mutex<Option<Weak<PluginHost>>> = Mutex::new(None);

/// 记下当前宿主（`PluginHost::new` 调用）。
pub(crate) fn register_host(host: &Arc<PluginHost>) {
    if let Ok(mut slot) = CURRENT_HOST.lock() {
        *slot = Some(Arc::downgrade(host));
    }
}

/// 取回当前宿主；宿主已销毁或本进程还没有宿主时返回 `None`。
pub fn current_host() -> Option<Arc<PluginHost>> {
    CURRENT_HOST
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(Weak::upgrade))
}

// ---------------------------------------------------------------------------
// 调用
// ---------------------------------------------------------------------------

/// 在工具执行前依次回调 `tool.before` 订阅者；遇到第一个 `deny` 立即短路。
///
/// 钩子失败（非法 JSON / 超时 / 插件报错）一律视为放行并 warn。
pub async fn run_tool_before(
    host: &PluginHost,
    tool: &str,
    arguments: &Value,
    session_id: &str,
) -> HookOutcome {
    let point = HookPoint::ToolBefore;
    let subscribers = host.hook_subscribers(point.as_str());
    if subscribers.is_empty() {
        return HookOutcome::allow();
    }
    let payload = before_payload(tool, arguments, session_id);
    for plugin_id in subscribers {
        match invoke(host, &plugin_id, point, &payload).await {
            Ok(value) => match verdict(&plugin_id, point, &value) {
                Verdict::Allow => {}
                Verdict::Deny(outcome) => {
                    tracing::info!(
                        plugin = %plugin_id,
                        tool = %tool,
                        reason = outcome.reason.as_deref().unwrap_or(""),
                        "插件钩子拒绝工具调用"
                    );
                    return outcome;
                }
            },
            Err(err) => tracing::warn!(
                plugin = %plugin_id,
                hook = %point,
                tool = %tool,
                error = %err,
                "插件钩子调用失败，按放行处理"
            ),
        }
    }
    HookOutcome::allow()
}

/// `tool.before` 的 `args`（契约里写死的那几个字段）。
pub fn before_payload(tool: &str, arguments: &Value, session_id: &str) -> Value {
    json!({
        "hook": HookPoint::ToolBefore.as_str(),
        "tool": tool,
        "arguments": arguments,
        "sessionId": session_id,
    })
}

/// `tool.after` 的 `args`：在 `tool.before` 的基础上加 `result`（`isError` + 200 字符预览）。
pub fn after_payload(
    tool: &str,
    arguments: &Value,
    session_id: &str,
    is_error: bool,
    preview: &str,
) -> Value {
    json!({
        "hook": HookPoint::ToolAfter.as_str(),
        "tool": tool,
        "arguments": arguments,
        "sessionId": session_id,
        "result": {
            "isError": is_error,
            "preview": preview.chars().take(MAX_PREVIEW_CHARS).collect::<String>(),
        },
    })
}

/// 工具执行后（无论成败）通知 `tool.after` 订阅者；返回值忽略。
///
/// 调用方应当 fire-and-forget（`tokio::spawn`）或在失败时忽略错误，别让钩子拖慢回合。
pub async fn run_tool_after(
    host: &PluginHost,
    tool: &str,
    arguments: &Value,
    session_id: &str,
    is_error: bool,
    preview: &str,
) {
    let point = HookPoint::ToolAfter;
    let subscribers = host.hook_subscribers(point.as_str());
    if subscribers.is_empty() {
        return;
    }
    let payload = after_payload(tool, arguments, session_id, is_error, preview);
    for plugin_id in subscribers {
        match invoke(host, &plugin_id, point, &payload).await {
            Ok(value) => tracing::debug!(
                plugin = %plugin_id,
                tool = %tool,
                is_error = is_error,
                returned = %value,
                "tool.after 钩子已回调（返回值忽略）"
            ),
            Err(err) => tracing::warn!(
                plugin = %plugin_id,
                hook = %point,
                tool = %tool,
                error = %err,
                "插件钩子调用失败，忽略"
            ),
        }
    }
}

enum Verdict {
    Allow,
    Deny(HookOutcome),
}

/// 解析 `tool.before` 的返回值：只有明确的 `{"action":"deny"}` 才算拒绝。
fn verdict(plugin_id: &str, point: HookPoint, value: &Value) -> Verdict {
    let action = value.get("action").and_then(Value::as_str).map(str::trim);
    match action {
        Some("deny") => {
            let reason = value
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string);
            Verdict::Deny(HookOutcome::deny(plugin_id, reason))
        }
        Some("allow") => Verdict::Allow,
        Some(other) => {
            tracing::warn!(
                plugin = %plugin_id,
                hook = %point,
                action = %other,
                "钩子返回了未知 action，按放行处理（可用 allow / deny）"
            );
            Verdict::Allow
        }
        None => {
            tracing::warn!(
                plugin = %plugin_id,
                hook = %point,
                raw = %value,
                "钩子返回值缺少 action 字段，按放行处理"
            );
            Verdict::Allow
        }
    }
}

/// 真调一次 guest：阻塞部分丢进 `spawn_blocking`，外层套 5s 超时。
///
/// 复用 [`PluginHost::call_hook`] → `LoadedPlugin::invoke`：和工具调用走同一条 wasm 路径
/// （同一个实例、同一份燃料/软 deadline），没有第二套实例化逻辑。
async fn invoke(
    host: &PluginHost,
    plugin_id: &str,
    point: HookPoint,
    payload: &Value,
) -> Result<Value> {
    // 没有 tokio 上下文时（同步测试 / CLI）直接调，省掉一次线程往返。
    if tokio::runtime::Handle::try_current().is_err() {
        return host.call_hook(plugin_id, point.as_str(), payload.clone());
    }
    let host = host.clone();
    let id = plugin_id.to_string();
    let args = payload.clone();
    let name = point.as_str();
    let task = tokio::task::spawn_blocking(move || host.call_hook(&id, name, args));
    match timeout(HOOK_TIMEOUT, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(join)) => Err(Error::internal(format!(
            "插件 `{plugin_id}` 的钩子 `{point}` 调用线程失败: {join}"
        ))),
        Err(_) => Err(Error::tool(format!(
            "插件 `{plugin_id}` 的钩子 `{point}` 超过 {}s，已放弃等待",
            HOOK_TIMEOUT.as_secs()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_point_round_trip() {
        for point in HookPoint::ALL {
            assert_eq!(HookPoint::parse(point.as_str()), Some(point));
            assert_eq!(
                HookPoint::parse(&format!("  {} ", point.as_str())),
                Some(point)
            );
        }
        assert_eq!(HookPoint::parse("tool.middle"), None);
        assert_eq!(HookPoint::list(), "tool.before / tool.after");
    }

    #[test]
    fn outcome_message_shape() {
        assert_eq!(
            HookOutcome::deny("probe", Some("不许写这个目录".into())).message(),
            "被插件 probe 拒绝：不许写这个目录"
        );
        assert_eq!(
            HookOutcome::deny("probe", Some("   ".into())).message(),
            "被插件 probe 拒绝"
        );
        assert_eq!(
            HookOutcome::deny("probe", None).message(),
            "被插件 probe 拒绝"
        );
        assert!(HookOutcome::default().allowed);
    }

    #[test]
    fn verdict_reads_action_and_reason() {
        assert!(matches!(
            verdict("p", HookPoint::ToolBefore, &json!({"action":"allow"})),
            Verdict::Allow
        ));
        // 没有 action → 放行（失败即放行）
        assert!(matches!(
            verdict("p", HookPoint::ToolBefore, &json!({"reason":"x"})),
            Verdict::Allow
        ));
        // 未知 action → 放行
        assert!(matches!(
            verdict("p", HookPoint::ToolBefore, &json!({"action":"block"})),
            Verdict::Allow
        ));
        match verdict(
            "p",
            HookPoint::ToolBefore,
            &json!({"action":"deny","reason":" 越界 "}),
        ) {
            Verdict::Deny(outcome) => {
                assert!(!outcome.allowed);
                assert_eq!(outcome.denied_by.as_deref(), Some("p"));
                assert_eq!(outcome.reason.as_deref(), Some("越界"));
            }
            Verdict::Allow => panic!("deny 被当成放行"),
        }
    }

    #[test]
    fn preview_is_truncated_on_char_boundary() {
        let long: String = "钩".repeat(MAX_PREVIEW_CHARS + 50);
        let preview: String = long.chars().take(MAX_PREVIEW_CHARS).collect();
        assert_eq!(preview.chars().count(), MAX_PREVIEW_CHARS);
        assert!(long.starts_with(&preview));
    }
}
