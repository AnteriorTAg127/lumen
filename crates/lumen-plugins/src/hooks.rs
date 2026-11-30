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
//! # 回合级两个点：`turn.before` / `turn.after`
//!
//! 它们**不碰 system prompt**：`turn.before` 只能贡献一段「插件提示」，宿主把它追加到
//! `<runtime_state>` 动态段的末尾，随本轮最后一条用户消息发出。这样 system 与历史消息
//! 字节不变，Anthropic 的三断点与 OpenAI 兼容前缀缓存都不受影响。
//!
//! ```json
//! {"hook":"turn.before","sessionId":"s_1","userText":"前 2000 字符"}
//! {"hook":"turn.after","sessionId":"s_1","assistantPreview":"前 200 字符"}
//! ```
//!
//! `turn.before` 的返回**只认 `note`**（自由文本）：
//!
//! ```json
//! {"action":"allow","note":"用户正在写 Rust，把示例都写成 Rust"}
//! {"action":"deny"}          // 语义是「本插件本轮不参与」，note 一并忽略
//! ```
//!
//! `deny` 在回合层**不阻断回合**，只是插件显式声明不参与；没有 `action` / 未知 `action` /
//! 非法 JSON / 超时都按「没有 note」处理。`turn.after` 的返回值同样被忽略。
//!
//! # 失败即放行
//!
//! 钩子是**旁路附加物**，不是安全边界：返回非法 JSON、超时、插件报错，一律 warn 后当作
//! `allow`。理由很简单——插件作者的一个 bug 不该让用户彻底用不了工具；真要拦，宿主有
//! 权限白名单和审批流。`tool.after` 的返回值**完全忽略**（宿主只记日志）。
//!
//! # 顺序与短路
//!
//! 按插件 id 字典序回调；`tool.before` 里第一个 `deny` 立即返回，后续订阅者不再调用。
//! `turn.before` 不短路（每个插件都可能带自己的 note），只按条数/长度上限收集。
//!
//! # 声明即边界（0.40 起）
//!
//! 清单里的 `reads` / `writes` 不再只是展示面，宿主按它们裁剪：
//!
//! - 某个钩子在清单里写了非空 `reads`，payload 只留声明过的顶层键（[`filter_payload`]）；
//!   留空 = 老清单语义，收全量。
//! - [`ALWAYS_VISIBLE`] 里的键（钩子名与会话 id）是宿主注入的上下文，不用声明也永远可见；
//!   `plugin.config` / `plugin.kv` 走 ABI 读，同样不用声明（受能力授权约束）。
//! - `turn.before` 的 `note` 只有声明了 `writes = ["turn.note"]` 才被采纳，否则丢弃并 warn。
//!   `tool.before` 目前不支持改写参数（只有 allow / deny），将来支持也按同一规则。
//!
//! **裁剪不是沙箱**：声明过的字段仍然整份交给插件（参数、结果预览原样），插件在自己的
//! wasm 里想怎么处理就怎么处理；真正的能力边界仍然是 `permissions` 授权。裁剪解决的是
//! 「插件没声明也能看到全部载荷」这件事，让清单所说的和宿主所做的对上。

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

/// `turn.before` 里 `userText` 的最大字符数：只给插件一个「用户在问什么」的窗口，
/// 不把整段会话抖出去。
pub const MAX_USER_TEXT_CHARS: usize = 2000;

/// 单条插件提示（`note`）的最大字符数；超出的按 `char` 截断。
///
/// 800 字符足够写两三句行为约束，又能让 4 条 note 挤进动态段而不至于把上下文撑爆。
pub const MAX_NOTE_CHARS: usize = 800;

/// 每回合最多注入的 note 条数。
///
/// 按插件 id 字典序取前 4 条：顺序确定才可复现，上限确定才不会因为装了一堆插件
/// 把每一轮的 `<runtime_state>` 撑成另一份 system prompt。
pub const MAX_TURN_NOTES: usize = 4;

/// 宿主 `lumen_invoke` 的 op：钩子回调。
pub const HOOK_OP: &str = "hook";

/// 钩子点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookPoint {
    /// 工具真正执行前；返回 `deny` 可以拦下这次调用。
    ToolBefore,
    /// 工具执行后（无论成败）；返回值被忽略。
    ToolAfter,
    /// 回合开始前（组装提示词时）；返回 `note` 进入本轮动态段。
    TurnBefore,
    /// 回合结束后（成功或失败）；返回值被忽略。
    TurnAfter,
}

impl HookPoint {
    /// 全部钩子点，顺序即文档顺序。
    pub const ALL: [HookPoint; 4] = [
        HookPoint::ToolBefore,
        HookPoint::ToolAfter,
        HookPoint::TurnBefore,
        HookPoint::TurnAfter,
    ];

    /// 清单里的名字。
    pub fn as_str(self) -> &'static str {
        match self {
            HookPoint::ToolBefore => "tool.before",
            HookPoint::ToolAfter => "tool.after",
            HookPoint::TurnBefore => "turn.before",
            HookPoint::TurnAfter => "turn.after",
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

    /// 中文名：市场条目与插件页直接展示这个。
    pub fn label(self) -> &'static str {
        match self {
            HookPoint::ToolBefore => "工具调用前",
            HookPoint::ToolAfter => "工具调用后",
            HookPoint::TurnBefore => "回合开始前",
            HookPoint::TurnAfter => "回合结束后",
        }
    }

    /// 这个点**实际**能不能拦：只有 `tool.before` 的 `deny` 会被采纳。
    ///
    /// 清单里的 `kind` 只是作者的声明；宿主永远按这个函数决定是否拦截
    /// （见 `docs/features/plugin-hook-contract.md`）。
    pub fn can_deny(self) -> bool {
        matches!(self, HookPoint::ToolBefore)
    }

    /// 实际能力：`gate`（会拦）/ `notify`（返回值被忽略）。
    pub fn kind(self) -> &'static str {
        if self.can_deny() {
            "gate"
        } else {
            "notify"
        }
    }

    /// 这个点能读到的 payload 字段（[`ALWAYS_READS`] 对所有点都成立）。
    ///
    /// 字段名与 [`before_payload`] / [`after_payload`] / [`turn_before_payload`] /
    /// [`turn_after_payload`] 里真正塞进去的键一一对应，不含「将来可能有」的东西。
    pub fn reads(self) -> &'static [&'static str] {
        match self {
            HookPoint::ToolBefore => &["tool.name", "tool.args", "session.id"],
            HookPoint::ToolAfter => &["tool.name", "tool.args", "tool.result", "session.id"],
            HookPoint::TurnBefore => &["turn.text", "session.id"],
            // `turn.after` 的 payload 里是 `assistantPreview`，白名单里没有对应的字段名，
            // 所以这个点只能声明 `session.id`（回复预览读得到，但声明不出来）。
            HookPoint::TurnAfter => &["session.id"],
        }
    }

    /// 这个点能改写的宿主状态。
    ///
    /// 只有 `turn.before` 能贡献一条 `note`；其余点的返回值被宿主丢弃，
    /// `tool.before` 的 `deny` 是「否决」而不是「改写」，所以也不算写。
    pub fn writes(self) -> &'static [&'static str] {
        match self {
            HookPoint::TurnBefore => &["turn.note"],
            _ => &[],
        }
    }
}

/// 清单里 `kind` 的两个取值。
pub const HOOK_KINDS: [&str; 2] = ["gate", "notify"];

/// `reads` / `writes` 允许出现的字段名。
///
/// 0.40 起这张表就是**裁剪依据**：清单里声明了非空 `reads` 时，只有这里列出的字段能进载荷
/// （[`filter_payload`]），写错名字等于没声明 —— 所以 lint 对未知字段直接报错。
/// 表本身仍不是安全边界：它决定「给不给」，给了就是整份内容，能力边界还是 `permissions`。
pub const HOOK_FIELDS: [&str; 8] = [
    "tool.name",
    "tool.args",
    "tool.result",
    "turn.text",
    "turn.note",
    "session.id",
    "plugin.config",
    "plugin.kv",
];

/// 任何钩子点都能碰到的东西：插件自己的配置与键值（受能力授权约束，与钩子点无关）。
pub const ALWAYS_READS: [&str; 2] = ["plugin.config", "plugin.kv"];

/// 宿主注入、不用声明也永远出现在 payload 里的顶层键。
///
/// `hook` 让插件知道自己被哪个点回调（一次 wasm 调用里也靠它分支），`sessionId` 是
/// 日志与幂等的锚点——这两样是「谁在什么上下文里被调用」，不是业务数据，藏起来只会
/// 让插件没法工作。`plugin.config` / `plugin.kv` 通过 ABI 读，同样不用写进 `reads`。
pub const ALWAYS_VISIBLE: [&str; 2] = ["hook", "sessionId"];

/// 字段名是否在白名单里（大小写敏感，与 [`HOOK_FIELDS`] 逐字比对）。
pub fn field_known(field: &str) -> bool {
    let field = field.trim();
    HOOK_FIELDS.contains(&field)
}

/// 声明字段 → payload 顶层键。
///
/// 只映射真正在 payload 里出现的读字段：`turn.note` 是写、`plugin.config` / `plugin.kv`
/// 走 ABI，`turn.after` 的 `assistantPreview` 没有可声明的名字——它们都不在这里。
fn payload_key(field: &str) -> Option<&'static str> {
    match field.trim() {
        "tool.name" => Some("tool"),
        "tool.args" => Some("arguments"),
        "tool.result" => Some("result"),
        "turn.text" => Some("userText"),
        "session.id" => Some("sessionId"),
        _ => None,
    }
}

/// 按清单声明的 `reads` 裁剪钩子载荷（`reads` 生效的落点）。
///
/// `declared` 为空 → 原样返回：0.35 之前的清单没有 `reads`，它们继续看到全量。
/// 非空 → 只保留声明过的顶层键：
///
/// - 未知声明（不在 [`HOOK_FIELDS`] 里）与这个点读不到的字段直接忽略，不报错；
/// - [`ALWAYS_VISIBLE`] 永远保留（`hook` / `sessionId`），插件不用声明也能拿到上下文；
/// - 裁剪后是空对象也照发：插件可以据此判断「这次什么都没给它」，而不是拿到一份
///   看起来像「没有数据」的全量载荷。
pub fn filter_payload(point: HookPoint, declared: &[String], payload: &Value) -> Value {
    if declared.is_empty() {
        return payload.clone();
    }
    let Some(object) = payload.as_object() else {
        return payload.clone();
    };
    let readable = point.reads();
    let mut keys: Vec<&str> = ALWAYS_VISIBLE.to_vec();
    for field in declared {
        let field = field.trim();
        if !field_known(field) || !readable.contains(&field) {
            continue;
        }
        if let Some(key) = payload_key(field) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        if keys.contains(&key.as_str()) {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

/// 读某个插件在这个点的 `reads` 并裁剪载荷；查不到声明时按「没声明」处理（收全量）。
fn payload_for(host: &PluginHost, plugin_id: &str, point: HookPoint, raw: &Value) -> Value {
    let declared = host
        .hook_declared_reads(plugin_id, point.as_str())
        .unwrap_or_default();
    filter_payload(point, &declared, raw)
}

/// `kind` 的中文说法：`gate` → 拦截，`notify` → 通知。
pub fn kind_label(kind: &str) -> &'static str {
    if kind.trim() == "gate" {
        "拦截"
    } else {
        "通知"
    }
}

/// 钩子点的中文名；未知名字原样返回（老清单/手写索引不该因此崩）。
pub fn label(name: &str) -> String {
    match HookPoint::parse(name) {
        Some(point) => point.label().to_string(),
        None => name.trim().to_string(),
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
/// 钩子空转）。服务器进程里只构造一个宿主，于是「最近登记的那个」就是它。
///
/// 测试会在同一个进程里并行构造多个宿主，**不能**断言「current_host() 就是我」——那样等于
/// 要求测试串行。需要断言登记本身时用 [`registered_hosts`]，判断「我在不在名单里」。
static HOSTS: Mutex<Vec<Weak<PluginHost>>> = Mutex::new(Vec::new());

/// 记下宿主（`PluginHost::new` 调用）。顺带清掉已经销毁的那些，别让名单无限长。
pub(crate) fn register_host(host: &Arc<PluginHost>) {
    if let Ok(mut slots) = HOSTS.lock() {
        slots.retain(|slot| slot.strong_count() > 0);
        slots.push(Arc::downgrade(host));
    }
}

/// 取回当前宿主；宿主已销毁或本进程还没有宿主时返回 `None`。
pub fn current_host() -> Option<Arc<PluginHost>> {
    registered_hosts().pop()
}

/// 还活着的所有宿主（按登记顺序）。生产进程里只有一个，测试用来断言登记成功。
pub fn registered_hosts() -> Vec<Arc<PluginHost>> {
    HOSTS
        .lock()
        .map(|mut slots| {
            slots.retain(|slot| slot.strong_count() > 0);
            slots.iter().filter_map(Weak::upgrade).collect()
        })
        .unwrap_or_default()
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
    let raw = before_payload(tool, arguments, session_id);
    for plugin_id in subscribers {
        let payload = payload_for(host, &plugin_id, point, &raw);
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
    let raw = after_payload(tool, arguments, session_id, is_error, preview);
    for plugin_id in subscribers {
        let payload = payload_for(host, &plugin_id, point, &raw);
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

/// `turn.before` 的 `args`：会话 id + 本轮用户文本（截断 2000 字符）。
///
/// 故意**不给**会话历史、system、工具清单：turn.before 的产出会进动态段，
/// 它只需要知道「用户这轮在问什么」。
pub fn turn_before_payload(session_id: &str, user_text: &str) -> Value {
    json!({
        "hook": HookPoint::TurnBefore.as_str(),
        "sessionId": session_id,
        "userText": clip_chars(user_text, MAX_USER_TEXT_CHARS),
    })
}

/// `turn.after` 的 `args`：会话 id + 助手文本预览（截断 200 字符）。
pub fn turn_after_payload(session_id: &str, assistant_preview: &str) -> Value {
    json!({
        "hook": HookPoint::TurnAfter.as_str(),
        "sessionId": session_id,
        "assistantPreview": clip_chars(assistant_preview, MAX_PREVIEW_CHARS),
    })
}

/// 问一遍 `turn.before` 订阅者，收集本回合要注入动态段的 `note`。
///
/// 返回 `(插件 id, note)`，已按插件 id 升序、去空白、单条截到 800 字符、最多 4 条。
/// 任何失败（非法 JSON、缺 `action`、未知 `action`、超时、wasm trap）都当「没有 note」，
/// 绝不让插件的错误挡住一个回合。`{"action":"deny"}` 的语义是「本插件本轮不参与」，
/// 它带的 `note` 也被忽略——回合层没有「拦下整个回合」这种权力。
///
/// 写回受 `writes` 约束：清单里没写 `turn.note` 的插件返回 note 会被丢弃并 warn。
pub async fn collect_turn_notes(
    host: &PluginHost,
    session_id: &str,
    user_text: &str,
) -> Vec<(String, String)> {
    let point = HookPoint::TurnBefore;
    let mut subscribers = host.hook_subscribers(point.as_str());
    if subscribers.is_empty() {
        return Vec::new();
    }
    // 宿主侧本来就在 BTreeMap 上遍历（已是有序的），这里再显式排一次：
    // 「按插件 id 升序」是注入顺序契约，不依赖 host 内部容器实现。
    subscribers.sort();
    let raw = turn_before_payload(session_id, user_text);
    let mut notes: Vec<(String, String)> = Vec::new();
    for plugin_id in subscribers {
        if notes.len() >= MAX_TURN_NOTES {
            break;
        }
        let payload = payload_for(host, &plugin_id, point, &raw);
        match invoke(host, &plugin_id, point, &payload).await {
            Ok(value) => {
                let Some(note) = turn_note(&plugin_id, &value) else {
                    continue;
                };
                // 写回同样要声明：`writes = ["turn.note"]` 才采纳。
                if !host.hook_declares_write(&plugin_id, point.as_str(), "turn.note") {
                    tracing::warn!(
                        plugin = %plugin_id,
                        hook = %point,
                        "钩子 `turn.before` 返回了没声明写权限的 `turn.note`，已忽略"
                    );
                    continue;
                }
                notes.push((plugin_id, note));
            }
            Err(err) => tracing::warn!(
                plugin = %plugin_id,
                hook = %point,
                error = %err,
                "turn.before 钩子调用失败，按「没有 note」处理"
            ),
        }
    }
    notes
}

/// 回合结束后通知 `turn.after` 订阅者；返回值忽略，失败只 warn。
///
/// 调用方应当 fire-and-forget（`tokio::spawn`），别让钩子挡住收尾事件。
pub async fn run_turn_after(host: &PluginHost, session_id: &str, assistant_preview: &str) {
    let point = HookPoint::TurnAfter;
    let subscribers = host.hook_subscribers(point.as_str());
    if subscribers.is_empty() {
        return;
    }
    let raw = turn_after_payload(session_id, assistant_preview);
    for plugin_id in subscribers {
        let payload = payload_for(host, &plugin_id, point, &raw);
        match invoke(host, &plugin_id, point, &payload).await {
            Ok(value) => tracing::debug!(
                plugin = %plugin_id,
                session = %session_id,
                returned = %value,
                "turn.after 钩子已回调（返回值忽略）"
            ),
            Err(err) => tracing::warn!(
                plugin = %plugin_id,
                hook = %point,
                error = %err,
                "turn.after 钩子调用失败，忽略"
            ),
        }
    }
}

/// 解析 `turn.before` 的返回值：只有 `action = "allow"` 且带非空 `note` 才算数。
fn turn_note(plugin_id: &str, value: &Value) -> Option<String> {
    match value.get("action").and_then(Value::as_str).map(str::trim) {
        Some("allow") => {}
        Some("deny") => {
            tracing::debug!(
                plugin = %plugin_id,
                "turn.before 返回 deny：本插件本轮不参与，note 一并忽略"
            );
            return None;
        }
        Some(other) => {
            tracing::warn!(
                plugin = %plugin_id,
                action = %other,
                "turn.before 返回了未知 action，按「没有 note」处理（可用 allow / deny）"
            );
            return None;
        }
        None => {
            tracing::warn!(
                plugin = %plugin_id,
                raw = %value,
                "turn.before 返回值缺少 action 字段，按「没有 note」处理"
            );
            return None;
        }
    }
    let note = value
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())?;
    Some(clip_chars(note, MAX_NOTE_CHARS))
}

/// 按字符（不是字节）截断，避免切坏 UTF-8。
fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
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
    // 再来一份给阻塞线程：超时分支还要用 `host` 记账，不能把它 move 走。
    let task_host = host.clone();
    let task = tokio::task::spawn_blocking(move || task_host.call_hook(&id, name, args));
    match timeout(HOOK_TIMEOUT, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(join)) => Err(Error::internal(format!(
            "插件 `{plugin_id}` 的钩子 `{point}` 调用线程失败: {join}"
        ))),
        Err(_) => {
            // 超时现场只在这里：`call_hook` 还没返回（线程被弃置），台账从这儿补一笔，
            // 否则「钩子跑超时了」在运行时台账里会整段消失。
            host.note_hook_timeout(plugin_id, HOOK_TIMEOUT.as_micros() as u64);
            Err(Error::tool(format!(
                "插件 `{plugin_id}` 的钩子 `{point}` 超过 {}s，已放弃等待",
                HOOK_TIMEOUT.as_secs()
            )))
        }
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
        assert_eq!(
            HookPoint::list(),
            "tool.before / tool.after / turn.before / turn.after"
        );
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

    #[test]
    fn turn_note_takes_only_allowed_notes() {
        // allow + note：trim 后原样收下
        assert_eq!(
            turn_note("p", &json!({"action":"allow","note":"  写成 Rust  "})),
            Some("写成 Rust".to_string())
        );
        // allow 但没 note / 空 note：没有可注入的东西
        assert_eq!(turn_note("p", &json!({"action":"allow"})), None);
        assert_eq!(
            turn_note("p", &json!({"action":"allow","note":"   "})),
            None
        );
        assert_eq!(turn_note("p", &json!({"action":"allow","note":42})), None);
        // deny：语义是「本插件不参与」，note 一并忽略
        assert_eq!(
            turn_note("p", &json!({"action":"deny","note":"别注入我"})),
            None
        );
        // 未知 / 缺失 action：按没有 note 处理
        assert_eq!(turn_note("p", &json!({"action":"block","note":"x"})), None);
        assert_eq!(turn_note("p", &json!({"note":"x"})), None);
        // 非对象返回值也不能炸
        assert_eq!(turn_note("p", &json!("allow")), None);
    }

    #[test]
    fn turn_note_is_clipped_to_char_cap() {
        let long: String = "钩".repeat(MAX_NOTE_CHARS + 200);
        let note = turn_note("p", &json!({"action":"allow","note":long})).expect("应当收下");
        assert_eq!(note.chars().count(), MAX_NOTE_CHARS);
        assert!(long.starts_with(&note));
    }

    #[test]
    fn turn_payloads_are_trimmed_to_contract() {
        let text: String = "问".repeat(MAX_USER_TEXT_CHARS + 500);
        let payload = turn_before_payload("s_1", &text);
        assert_eq!(payload["hook"], "turn.before");
        assert_eq!(payload["sessionId"], "s_1");
        assert_eq!(
            payload["userText"].as_str().unwrap().chars().count(),
            MAX_USER_TEXT_CHARS
        );

        let reply: String = "答".repeat(MAX_PREVIEW_CHARS + 10);
        let payload = turn_after_payload("s_1", &reply);
        assert_eq!(payload["hook"], "turn.after");
        assert_eq!(
            payload["assistantPreview"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            MAX_PREVIEW_CHARS
        );
    }
}
