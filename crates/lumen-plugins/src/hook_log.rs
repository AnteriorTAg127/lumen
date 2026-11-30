//! 钩子调用记录：最近若干次「宿主 → 插件」回调的**逐条证据**。
//!
//! [`crate::stats`] 只回答汇总数字（跑了多少趟、失败几次、平均多久）；这个模块回答
//! 「上一次 `tool.before` 到底看到了哪些字段、有没有拦住、花了多久」。两者口径一致
//! （同一个 `Instant` 量出来的微秒、同一份 [`HookPoint`]），但用途不同：
//!
//! - 台账是仪表盘，进程内、按插件聚合；
//! - 这里是信封，进程内、按时间倒序，**只保留最近 [`HOOK_LOG_CAP`] 条**。
//!
//! # 为什么只记键名和字节数
//!
//! payload 里有用户文本（`turn.text`）、工具参数（`tool.args`，可能含路径、密钥）和工具
//! 结果预览（`tool.result`）。把整份 payload 收进内存环，等于给宿主开了一个「最近 500 次
//! 用户输入」的快照口子，而排查「钩子到底读到了什么」并不需要内容——需要的是
//! 「裁剪后交给它的顶层键是哪些、有多大」。所以这里只存
//! [`HookCall::payload_keys`]（排序去重）与 [`HookCall::payload_bytes`]（JSON 字节数），
//! 内容一律不落、不缓存、不打印。
//!
//! # 结局分类
//!
//! `verdict` 只有四种：`allow` / `deny` / `error` / `timeout`。
//!
//! - `deny`：只有 `tool.before` 真的会拦住调用（`hooks::verdict` 只认 `action == "deny"`），
//!   `note` 是插件给的 `reason`；
//! - `error`：宿主或 guest 报错，`note` 是错误摘要；
//! - `timeout`：等了 5 秒（`hooks::HOOK_TIMEOUT`）还没回来。它和 `error` 分开记，是因为
//!   「插件慢」和「插件坏」要能分开看。
//!
//! # 5s 超时怎么记上钩子点
//!
//! 5s 超时发生在 `hooks::invoke` 的 `spawn_blocking` 外层：那一层只有插件 id 和耗时，
//! 拿不到钩子点与载荷形状（`hooks.rs` 不归这个模块改）。所以真正执行前用
//! [`begin`] 登记一张「在飞票」，正常返回时 [`finish`] 取回形状；超时分支用
//! [`HookLog::record_timeout`] 认领同一张票——票里已经带着钩子点、会话、工具名与载荷形状，
//! 于是超时那条记录和放行那条一样完整。
//!
//! 被放弃的线程稍后仍然可能返回：那时 [`finish`] 拿不到票（已被超时分支认领），
//! 调用方据此**不重复记一条**。台账（`stats`）那边的重复计数是既有行为，这里不复刻。
//!
//! 在飞票与 id 都是进程级静态量：一个进程里可能有多个 [`HookLog`]（测试就是），
//! 票据用插件 id 认领，够用且不需要宿主多存一个字段。

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::hooks::HookPoint;

/// 环形缓冲容量：最近 500 次。再多就该看台账或插件日志了。
pub const HOOK_LOG_CAP: usize = 500;

/// [`HookCall::recent`] 一次最多交出的条数（下界 1，上界 200）。
pub const MAX_RECENT: usize = 200;

/// `note` 的最大字符数（按 `char` 截，不切坏 UTF-8）。
pub const NOTE_MAX_CHARS: usize = 200;

/// 放行。
pub const VERDICT_ALLOW: &str = "allow";
/// 拦截（只有 `tool.before` 的 `deny` 会真的拦下调用）。
pub const VERDICT_DENY: &str = "deny";
/// 出错（宿主或 guest）。
pub const VERDICT_ERROR: &str = "error";
/// 超时（5s 硬超时）。
pub const VERDICT_TIMEOUT: &str = "timeout";

/// 超时记录的固定说明：没有插件文案可抄，宿主自己说清楚发生了什么。
pub const TIMEOUT_NOTE: &str = "钩子 5s 内没有返回，宿主放弃等待并按放行继续";

/// 一次钩子回调的记录。
///
/// 只描述「形状」：交给插件的顶层键、载荷字节数、结局、耗时——**不含载荷内容**。
/// 字段顺序即序列化顺序，`id` 是进程内自增，进程重启从 1 重新数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCall {
    /// 进程内自增序号（越大越新）。
    pub id: u64,
    /// 插件 id。
    pub plugin: String,
    /// 钩子点。
    pub point: HookPoint,
    /// `allow` / `deny` / `error` / `timeout`。
    pub verdict: String,
    /// 宿主等插件花的墙钟时间（微秒）。
    pub micros: u64,
    /// RFC3339 时间串（`time::now_iso()`）。
    pub at: String,
    /// 载荷里的 `sessionId`；没有就是 `None`。
    pub session_id: Option<String>,
    /// 载荷里的工具名（`tool.before` / `tool.after` 有）；没有就是 `None`。
    pub tool: Option<String>,
    /// `deny` 的 `reason`，或 `error` / `timeout` 的错误摘要；截 [`NOTE_MAX_CHARS`] 字符。
    pub note: Option<String>,
    /// 裁剪后真正交给插件的 payload 顶层键，排序去重。
    pub payload_keys: Vec<String>,
    /// 那份 payload 的 JSON 字节数。
    pub payload_bytes: usize,
}

/// 序列化视图：`point` 出清单名、`verdict` 出英文原值、时间与形状字段原样。
///
/// 单独一个视图是为了让 `HookPoint` 不必为「HTTP 长什么样」实现 `Serialize`
/// （它已经靠 `as_str()` 表达自己），也让 `ms` 这类派生字段留在出口一处算。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HookCallView<'a> {
    id: u64,
    plugin: &'a str,
    point: &'a str,
    verdict: &'a str,
    micros: u64,
    ms: f64,
    at: &'a str,
    session_id: Option<&'a str>,
    tool: Option<&'a str>,
    note: Option<&'a str>,
    payload_keys: &'a [String],
    payload_bytes: usize,
}

impl HookCall {
    /// 空记录（`id` 由 [`HookLog::record`] 填）。
    pub fn new(plugin: impl Into<String>, point: HookPoint, verdict: &str) -> Self {
        Self {
            id: 0,
            plugin: plugin.into(),
            point,
            verdict: verdict.to_string(),
            micros: 0,
            at: String::new(),
            session_id: None,
            tool: None,
            note: None,
            payload_keys: Vec::new(),
            payload_bytes: 0,
        }
    }

    fn view(&self) -> HookCallView<'_> {
        HookCallView {
            id: self.id,
            plugin: &self.plugin,
            point: self.point.as_str(),
            verdict: &self.verdict,
            micros: self.micros,
            ms: (self.micros as f64 / 10.0).round() / 100.0,
            at: &self.at,
            session_id: self.session_id.as_deref(),
            tool: self.tool.as_deref(),
            note: self.note.as_deref(),
            payload_keys: &self.payload_keys,
            payload_bytes: self.payload_bytes,
        }
    }
}

impl Serialize for HookCall {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // 字段数固定：改视图记得同步这一行。
        let mut state = serializer.serialize_struct("HookCall", 12)?;
        let view = self.view();
        state.serialize_field("id", &view.id)?;
        state.serialize_field("plugin", view.plugin)?;
        state.serialize_field("point", view.point)?;
        state.serialize_field("verdict", view.verdict)?;
        state.serialize_field("micros", &view.micros)?;
        state.serialize_field("ms", &view.ms)?;
        state.serialize_field("at", view.at)?;
        state.serialize_field("sessionId", &view.session_id)?;
        state.serialize_field("tool", &view.tool)?;
        state.serialize_field("note", &view.note)?;
        state.serialize_field("payloadKeys", view.payload_keys)?;
        state.serialize_field("payloadBytes", &view.payload_bytes)?;
        state.end()
    }
}

/// 载荷形状：排序去重的顶层键 + 整份 JSON 的字节数。
///
/// 载荷不是对象（试跑面板允许填标量）时键为空，字节数照算。
pub fn payload_shape(payload: &Value) -> (Vec<String>, usize) {
    let keys: Vec<String> = match payload {
        Value::Object(map) => map
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        _ => Vec::new(),
    };
    let bytes = serde_json::to_vec(payload)
        .map(|raw| raw.len())
        .unwrap_or(0);
    (keys, bytes)
}

/// 把一句话截到 [`NOTE_MAX_CHARS`] 字符（末尾加省略号）；空白先 trim。
pub fn clip_note(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= NOTE_MAX_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(NOTE_MAX_CHARS).collect();
    out.push('…');
    out
}

/// 从钩子返回值里取 `deny` 的 `reason`（截断、可缺省）。
pub fn denial_reason(value: &Value) -> Option<String> {
    value
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(clip_note)
}

/// 一次调用的载荷形状 + 会话 / 工具名；5s 超时那条记录复用它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookShape {
    /// 载荷里的 `sessionId`。
    pub session_id: Option<String>,
    /// 载荷里的工具名。
    pub tool: Option<String>,
    /// 裁剪后的顶层键。
    pub payload_keys: Vec<String>,
    /// 载荷 JSON 字节数。
    pub payload_bytes: usize,
}

impl HookShape {
    /// 从真正要交给插件的 payload 里抽形状（不保留内容）。
    pub fn of(payload: &Value) -> Self {
        let (payload_keys, payload_bytes) = payload_shape(payload);
        Self {
            session_id: payload
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string),
            tool: payload
                .get("tool")
                .and_then(Value::as_str)
                .map(str::to_string),
            payload_keys,
            payload_bytes,
        }
    }
}

/// 在飞票：钩子已经开始执行、还没返回。
#[derive(Debug, Clone)]
struct InFlight {
    ticket: u64,
    plugin: String,
    point: HookPoint,
    shape: HookShape,
}

/// 记录 id 的进程内自增序号：**只**给落盘的记录用，所以它是连号的。
///
/// 连号本身就是证据：读到 7、8、9 就说明这三条之间没有漏记；
/// 要是把它和在飞票共用，每调一次就白烧一个号，看起来总像丢了记录。
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 在飞票的进程内自增序号（和记录 id 分开，不图好读，只图唯一）。
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// 正在执行的钩子调用；`begin` 入、`finish` 出、`take_timed_out` 认领。
static IN_FLIGHT: Mutex<Vec<InFlight>> = Mutex::new(Vec::new());

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

fn next_ticket() -> u64 {
    NEXT_TICKET.fetch_add(1, Ordering::Relaxed)
}

/// 登记一次即将执行的钩子调用，返回票据号。
///
/// 必须在真正调 wasm **之前**调用：超时分支就是靠这张票认出「是哪个钩子点超时了」。
pub fn begin(plugin: &str, point: HookPoint, payload: &Value) -> u64 {
    let ticket = next_ticket();
    IN_FLIGHT.lock().push(InFlight {
        ticket,
        plugin: plugin.to_string(),
        point,
        shape: HookShape::of(payload),
    });
    ticket
}

fn take_ticket(ticket: u64) -> Option<InFlight> {
    let mut queue = IN_FLIGHT.lock();
    let index = queue.iter().position(|flight| flight.ticket == ticket)?;
    Some(queue.remove(index))
}

/// 钩子返回了：取回票据里的形状。
///
/// `None` 表示这张票已经被超时分支认领（这次调用早就被放弃了），调用方**不要**再记一条。
pub fn finish(ticket: u64) -> Option<(HookPoint, HookShape)> {
    take_ticket(ticket).map(|flight| (flight.point, flight.shape))
}

/// 5s 超时认领：取这个插件最早的那张在飞票（超时的那次调用必然还在飞）。
pub fn take_timed_out(plugin: &str) -> Option<(HookPoint, HookShape)> {
    let mut queue = IN_FLIGHT.lock();
    let index = queue.iter().position(|flight| flight.plugin == plugin)?;
    let flight = queue.remove(index);
    Some((flight.point, flight.shape))
}

/// 最近 N 次钩子调用（环形缓冲，超容量丢最旧）。
///
/// 进程内、不落库、不跨实例共享：和 [`crate::stats`] 一样跟着宿主生灭。
#[derive(Debug, Default)]
pub struct HookLog {
    inner: Mutex<VecDeque<HookCall>>,
}

impl HookLog {
    /// 空记录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一条，返回分配到的 id。
    ///
    /// `call.id` 由这里覆盖：序号只在一个地方发，调用方不必（也不该）自己数。
    pub fn record(&self, mut call: HookCall) -> u64 {
        let id = next_id();
        call.id = id;
        let mut queue = self.inner.lock();
        queue.push_back(call);
        if queue.len() > HOOK_LOG_CAP {
            queue.pop_front();
        }
        id
    }

    /// 记一条 5s 超时；返回 `false` 表示没有对应的在飞票（调用不在这个进程里）。
    ///
    /// 这条记录和放行那条同样完整：钩子点、会话、工具名、载荷形状都从票据里来。
    pub fn record_timeout(&self, plugin: &str, micros: u64, at: &str) -> bool {
        let Some((point, shape)) = take_timed_out(plugin) else {
            return false;
        };
        let mut call = HookCall::new(plugin, point, VERDICT_TIMEOUT);
        call.micros = micros;
        call.at = at.to_string();
        call.session_id = shape.session_id;
        call.tool = shape.tool;
        call.note = Some(clip_note(TIMEOUT_NOTE));
        call.payload_keys = shape.payload_keys;
        call.payload_bytes = shape.payload_bytes;
        self.record(call);
        true
    }

    /// 最近若干条，**倒序**（最新在前）。
    ///
    /// `plugin` / `point` 都是可选过滤；`limit` clamp 到 `1..=MAX_RECENT`，
    /// 传 0 也至少给你一条——「最近」没有「最近零条」这种问法。
    pub fn recent(
        &self,
        plugin: Option<&str>,
        point: Option<HookPoint>,
        limit: usize,
    ) -> Vec<HookCall> {
        let limit = limit.clamp(1, MAX_RECENT);
        self.inner
            .lock()
            .iter()
            .rev()
            .filter(|call| plugin.is_none_or(|id| call.plugin == id))
            .filter(|call| point.is_none_or(|p| call.point == p))
            .take(limit)
            .cloned()
            .collect()
    }

    /// 清空（可按插件），返回删掉的条数。
    ///
    /// 幂等：本来就没有记录也返回 0，不报错。
    pub fn clear(&self, plugin: Option<&str>) -> usize {
        let mut queue = self.inner.lock();
        let before = queue.len();
        match plugin {
            None => queue.clear(),
            Some(id) => queue.retain(|call| call.plugin != id),
        }
        before - queue.len()
    }

    /// 当前条数。
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// 是否一条都没有。
    pub fn is_empty(&self) -> bool {
        self.inner.lock().is_empty()
    }
}
