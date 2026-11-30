//! 宿主侧 WASM ABI：常量、权限模型与 `host_call` 分发。
//!
//! # ABI 概览
//!
//! ```text
//! 插件（guest）导出
//!   memory                                         线性内存
//!   lumen_alloc(len: i32) -> i32                   在 guest 线性内存里分配 len 字节，返回指针
//!   lumen_invoke(op_ptr, op_len, args_ptr, args_len) -> i64
//!                                                  返回 (结果指针 << 32) | 结果长度
//!
//! 插件（guest）导入
//!   lumen.host_call(op_ptr, op_len, args_ptr, args_len, out_ptr, out_cap) -> i32
//!      >= 0 : 写入 out_ptr 的字节数
//!      -1   : 错误，错误文本也写进 out_ptr（可能被 out_cap 截断）
//!      <=-2 : out_cap 不够，返回值绝对值 = 需要的容量
//! ```
//!
//! `op`、`args`、`返回结果` 全部是 UTF-8 JSON。`op` 就是工具名（例如 `hello_greet`）。
//!
//! # 宿主 op
//!
//! | op | 参数 | 返回 | 需要权限 |
//! | --- | --- | --- | --- |
//! | `log` | `{level, message}` | `{"ok":true}` | `log` |
//! | `kv_get` | `{key}` | `{"value": string\|null}` | `kv` |
//! | `kv_set` | `{key, value}` | `{"ok":true}` | `kv` |
//! | `kv_delete` | `{key}` | `{"ok":true}` | `kv` |
//! | `kv_list` | `{}` | `{"keys":[...]}` | `kv` |
//! | `http_request` | `{method, url, headers?, body? \| body_base64?}` | `{"status","headers","body"}` | `http` |
//! | `now` | `{timezone?}` | `{"iso","local","unix","weekday",...}` | `time` |
//! | `random_hex` | `{bytes?}` | `{"hex":"..."}` | 无 |
//!
//! 权限不足时 `host_call` 直接返回 `-1` 并写入中文错误信息，不执行任何副作用。

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tracing::debug;

use lumen_core::time;
use lumen_store::Store;

// ---------------------------------------------------------------------------
// ABI 常量
// ---------------------------------------------------------------------------

/// `host_call` 失败：错误文本写在 out 缓冲区（可能被截断）。
pub const HOST_ERR: i32 = -1;

/// `host_call` 容量不足：返回值绝对值 = 需要的容量（`<= -2` 均为容量不足）。
pub const HOST_NEED_CAPACITY: i32 = -2;

/// 单次 `op` 名字的最大字节数。
pub const MAX_OP_BYTES: usize = 512;

/// 单次 `args` 的最大字节数（1 MiB）。
pub const MAX_ARGS_BYTES: usize = 1024 * 1024;

/// 单次 `lumen_invoke` 返回值（JSON）的最大字节数（512 KiB）。
pub const MAX_RESULT_BYTES: usize = 512 * 1024;

/// `http_request` 响应体上限（1 MiB）。
pub const MAX_HTTP_BODY: usize = 1024 * 1024;

/// `kv` key 长度上限。
pub const MAX_KV_KEY_BYTES: usize = 256;

/// `kv` value 长度上限（256 KiB）。
pub const MAX_KV_VALUE_BYTES: usize = 256 * 1024;

/// 能力：插件私有 KV 存储。
pub const CAP_KV: &str = "kv";
/// 能力：读取宿主时间。
pub const CAP_TIME: &str = "time";
/// 能力：发起 HTTP 请求。
pub const CAP_HTTP: &str = "http";
/// 能力：写宿主日志。
pub const CAP_LOG: &str = "log";

// ---------------------------------------------------------------------------
// 权限
// ---------------------------------------------------------------------------

/// 插件能力集合（来自 `manifest.permissions`）。
///
/// 未知能力会被忽略（不授予），manifest 解析时会打 warn。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Permissions {
    caps: BTreeSet<String>,
}

impl Permissions {
    /// 从 manifest 的字符串列表构造。
    pub fn from_list<I, S>(list: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            caps: list.into_iter().map(Into::into).collect(),
        }
    }

    /// 授予全部已知能力（测试 / 内部信任插件用）。
    pub fn all() -> Self {
        Self::from_list([CAP_KV, CAP_TIME, CAP_HTTP, CAP_LOG])
    }

    /// 是否允许某个能力。
    pub fn allows(&self, cap: &str) -> bool {
        self.caps.contains(cap)
    }

    /// 已知能力名。
    pub fn is_known(cap: &str) -> bool {
        matches!(cap, CAP_KV | CAP_TIME | CAP_HTTP | CAP_LOG)
    }

    /// 已声明能力（按字典序）。
    pub fn as_vec(&self) -> Vec<String> {
        self.caps.iter().cloned().collect()
    }
}

/// 某个 host op 需要的能力；`None` 表示不需要额外能力。
pub fn required_permission(op: &str) -> Option<&'static str> {
    match op {
        "log" => Some(CAP_LOG),
        "kv_get" | "kv_set" | "kv_delete" | "kv_list" => Some(CAP_KV),
        "http_request" => Some(CAP_HTTP),
        "now" => Some(CAP_TIME),
        // random_hex 只依赖宿主随机源，不涉及用户数据，不需要声明。
        _ => None,
    }
}

/// 权限检查：不通过时返回中文错误信息（宿主会把这段文本写回 guest）。
pub fn check_permission(perms: &Permissions, op: &str) -> Result<(), String> {
    match required_permission(op) {
        Some(cap) if !perms.allows(cap) => Err(format!(
            "插件没有声明 `{cap}` 权限，拒绝执行 host op `{op}`（在 plugin.toml 的 permissions 里加上 \"{cap}\"）"
        )),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// 宿主状态
// ---------------------------------------------------------------------------

/// 端口：给同步代码用的专用 tokio 运行时。
///
/// 存储层是 async 的（内部 `spawn_blocking`），而插件调用是同步的（wasm 实例不能
/// 跨 `await`），所以宿主自带一个单 worker 的运行时：插件调用线程用
/// [`DbRuntime::block_on`] 同步等一次 DB 往返。
///
/// 析构时用 [`tokio::runtime::Runtime::shutdown_background`]：宿主可能在 async
/// 上下文里被 drop（测试、热重载），普通 `drop` 会 panic。
pub struct DbRuntime {
    inner: Option<tokio::runtime::Runtime>,
}

impl DbRuntime {
    /// 创建一个单 worker 的运行时。
    pub fn new() -> Result<Arc<Self>, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("lumen-plugin-db")
            .enable_all()
            .build()
            .map_err(|e| format!("创建插件宿主运行时失败: {e}"))?;
        Ok(Arc::new(Self {
            inner: Some(runtime),
        }))
    }

    /// 在专用运行时上同步执行一个 future。
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        match &self.inner {
            Some(runtime) => runtime.block_on(future),
            None => panic!("插件宿主的 tokio 运行时已关闭"),
        }
    }

    /// 是否仍然可用。
    pub fn is_running(&self) -> bool {
        self.inner.is_some()
    }
}

impl Drop for DbRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.inner.take() {
            // 可能在 async 上下文里析构，非阻塞关闭避免 "Cannot drop a runtime".
            runtime.shutdown_background();
        }
    }
}

/// 每个插件实例一份的 wasmi 宿主状态。
pub struct HostState {
    pub plugin_id: String,
    pub permissions: Permissions,
    /// 存储句柄（KV / 状态）。
    pub store: Store,
    /// 专用 tokio 运行时：插件调用发生在普通线程上，用 `block_on` 同步访问异步存储层。
    pub runtime: Arc<DbRuntime>,
    /// 用户为该插件保存的配置（合并了默认值），`config_get` 原样返回。
    pub config: Value,
    /// 本次调用的软截止时间，由 `lumen_invoke` 外层设置。
    pub deadline: Option<Instant>,
    /// 触发本次调用的回合会话 id；加载期钩子/命令等没有回合时是 `None`。
    ///
    /// 用普通 `Option<String>` 而不是 `Arc<Mutex<..>>`：wasm 实例本身被
    /// [`crate::runtime::LoadedPlugin`] 的 `Mutex` 串行化，每次 `invoke` 前设置、
    /// 返回后清空即可，不存在并发读写。
    pub session: Option<String>,
    /// wasmi 资源上限。
    pub limits: wasmi::StoreLimits,
}

impl HostState {
    pub fn new(
        plugin_id: impl Into<String>,
        permissions: Permissions,
        store: Store,
        runtime: Arc<DbRuntime>,
        config: Value,
    ) -> Self {
        let limits = wasmi::StoreLimitsBuilder::new()
            .memory_size(64 * 1024 * 1024)
            .table_elements(10_000)
            .instances(4)
            .memories(4)
            .tables(4)
            .build();
        Self {
            plugin_id: plugin_id.into(),
            permissions,
            store,
            runtime,
            config,
            deadline: None,
            session: None,
            limits,
        }
    }

    /// 带上本次调用的回合会话 id（builder 形式，构造点仍是一处）。
    ///
    /// 空串按「没有会话」处理：`ToolContext.session_id` 在临时工具调用里就是空串，
    /// 不该因此往 `plugin_logs.session_id` 写一个空值。
    pub fn with_session(mut self, session: Option<String>) -> Self {
        self.session = session
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        self
    }
}

// ---------------------------------------------------------------------------
// 分发
// ---------------------------------------------------------------------------

/// 执行一个 host op。
///
/// 注意：内部会用专用 tokio 运行时 `block_on` 同步访问存储层，因此**必须在普通线程
/// 上调用**，不要在 tokio worker 线程里直接调用（[`crate::PluginHost::call_tool`]
/// 已经把插件调用放到独立线程）。
pub fn dispatch(state: &HostState, op: &str, args: &Value) -> Result<Value, String> {
    if let Some(deadline) = state.deadline {
        if Instant::now() > deadline {
            return Err("插件调用已超过 8s 软超时，宿主中止本次 host_call".to_string());
        }
    }
    debug!(plugin = %state.plugin_id, op, "插件 host_call");
    check_permission(&state.permissions, op)?;

    match op {
        "log" => log_op(state, args),
        "kv_get" => kv_get(state, args),
        "kv_set" => kv_set(state, args),
        "kv_delete" => kv_delete(state, args),
        "kv_list" => kv_list(state),
        "http_request" => http_request(args),
        "now" => Ok(now_op(args)),
        "random_hex" => random_hex(args),
        // 配置是用户给插件自己的，不需要声明能力。
        "config_get" => Ok(state.config.clone()),
        other => Err(format!(
            "不支持的 host op `{other}`；支持：log / kv_get / kv_set / kv_delete / kv_list / http_request / now / random_hex / config_get"
        )),
    }
}

// ---------------------------------------------------------------------------
// log / kv
// ---------------------------------------------------------------------------

fn log_op(state: &HostState, args: &Value) -> Result<Value, String> {
    let level = args.get("level").and_then(|v| v.as_str()).unwrap_or("info");
    let level = lumen_store::plugin_logs::normalize_level(level);
    let message = args
        .get("message")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let plugin = state.plugin_id.as_str();
    match level {
        "error" => tracing::error!(target: "lumen_plugin", plugin, "{message}"),
        "warn" => tracing::warn!(target: "lumen_plugin", plugin, "{message}"),
        "debug" => tracing::debug!(target: "lumen_plugin", plugin, "{message}"),
        _ => tracing::info!(target: "lumen_plugin", plugin, "{message}"),
    }
    // 终端之外再落一份进库：宿主进程退出后，页面/CLI 还能查到「这个插件刚才说了什么」。
    // 写库失败只记一条 warn ——日志是旁路，绝不能让插件的 `log` 调用因此失败。
    record_plugin_log(state, level, &message);
    Ok(json!({ "ok": true }))
}

/// 把一条插件日志写进 `plugin_logs`。
///
/// `message` 按字符截到 [`lumen_store::PLUGIN_LOG_MESSAGE_MAX`]：插件偶尔会
/// 打印整个响应体，日志表不该被一行撑爆。任何错误都在这里被吞掉并降级成
/// `tracing::warn!`，调用方（[`log_op`]）永远返回成功。
fn record_plugin_log(state: &HostState, level: &str, message: &str) {
    let message: String = message
        .chars()
        .take(lumen_store::PLUGIN_LOG_MESSAGE_MAX)
        .collect();
    // 只信宿主的 `HostState.session`：插件在 `log` 参数里塞 `session_id` 也不采信，
    // 否则插件可以伪造「这条日志属于别的回合」。
    let mut entry = lumen_store::PluginLogEntry::new(state.plugin_id.clone(), level, message);
    if let Some(session) = &state.session {
        entry = entry.session(session.clone());
    }
    if let Err(err) = state.runtime.block_on(state.store.insert_plugin_log(entry)) {
        tracing::warn!(
            target: "lumen_plugin",
            plugin = state.plugin_id.as_str(),
            error = %err,
            "插件日志落库失败（不影响插件调用）"
        );
    }
}

fn kv_key(args: &Value) -> Result<String, String> {
    let key = args
        .get("key")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "缺少参数 `key`（string）".to_string())?
        .to_string();
    if key.is_empty() {
        return Err("参数 `key` 不能为空".to_string());
    }
    if key.len() > MAX_KV_KEY_BYTES {
        return Err(format!("参数 `key` 超过 {MAX_KV_KEY_BYTES} 字节"));
    }
    Ok(key)
}

fn kv_get(state: &HostState, args: &Value) -> Result<Value, String> {
    let key = kv_key(args)?;
    let value = state
        .runtime
        .block_on(state.store.plugin_kv_get(&state.plugin_id, &key))
        .map_err(|e| format!("读取插件 KV 失败: {e}"))?;
    Ok(json!({ "value": value }))
}

fn kv_set(state: &HostState, args: &Value) -> Result<Value, String> {
    let key = kv_key(args)?;
    let value = args
        .get("value")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .ok_or_else(|| "缺少参数 `value`".to_string())?;
    if value.len() > MAX_KV_VALUE_BYTES {
        return Err(format!("参数 `value` 超过 {MAX_KV_VALUE_BYTES} 字节"));
    }
    state
        .runtime
        .block_on(state.store.plugin_kv_set(&state.plugin_id, &key, &value))
        .map_err(|e| format!("写入插件 KV 失败: {e}"))?;
    Ok(json!({ "ok": true }))
}

fn kv_delete(state: &HostState, args: &Value) -> Result<Value, String> {
    let key = kv_key(args)?;
    state
        .runtime
        .block_on(state.store.plugin_kv_delete(&state.plugin_id, &key))
        .map_err(|e| format!("删除插件 KV 失败: {e}"))?;
    Ok(json!({ "ok": true }))
}

fn kv_list(state: &HostState) -> Result<Value, String> {
    let map = state
        .runtime
        .block_on(state.store.plugin_kv_list(&state.plugin_id))
        .map_err(|e| format!("列出插件 KV 失败: {e}"))?;
    let mut keys: Vec<String> = map.into_keys().collect();
    keys.sort();
    Ok(json!({ "keys": keys }))
}

// ---------------------------------------------------------------------------
// time / random
// ---------------------------------------------------------------------------

fn now_op(args: &Value) -> Value {
    let tz = args
        .get("timezone")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let info = time::time_info(tz);
    json!({
        "iso": info.iso,
        "local": info.local,
        "unix": info.unix,
        "weekday": info.weekday,
        "timezone": info.timezone,
        "offset": info.offset,
    })
}

fn random_hex(args: &Value) -> Result<Value, String> {
    let n = match args.get("bytes") {
        None | Some(Value::Null) => 16,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| "参数 `bytes` 必须是整数".to_string())? as usize,
    };
    if !(1..=256).contains(&n) {
        return Err("参数 `bytes` 必须在 1..=256 之间".to_string());
    }
    let bytes = random_bytes(n);
    Ok(json!({ "hex": hex_encode(&bytes), "bytes": n }))
}

static RNG_COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // 退化路径：系统时间 + pid + 计数器做 splitmix64，仅用于非密码学场景。
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut seed = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ RNG_COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for chunk in buf.chunks_mut(8) {
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let le = z.to_le_bytes();
        chunk.copy_from_slice(&le[..chunk.len()]);
    }
    buf
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

// ---------------------------------------------------------------------------
// http
// ---------------------------------------------------------------------------

fn agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .build();
        ureq::Agent::new_with_config(config)
    })
}

/// `http_request`：同步 ureq。任何失败都返回可读的中文错误（不 panic）。
fn http_request(args: &Value) -> Result<Value, String> {
    let method = args
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let url = args
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "缺少参数 `url`".to_string())?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("`url` 只支持 http/https：{url}"));
    }

    let mut builder = ureq::http::Request::builder()
        .method(method.as_str())
        .uri(url);
    if let Some(headers) = args.get("headers") {
        let headers = headers
            .as_object()
            .ok_or_else(|| "参数 `headers` 必须是对象".to_string())?;
        for (k, v) in headers {
            let value = v
                .as_str()
                .ok_or_else(|| format!("header `{k}` 的值必须是字符串"))?;
            builder = builder.header(k.as_str(), value);
        }
    }

    let body: Vec<u8> = if let Some(encoded) = args.get("body_base64").and_then(|v| v.as_str()) {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| format!("`body_base64` 不是合法 base64: {e}"))?
    } else {
        match args.get("body") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::String(s)) => s.as_bytes().to_vec(),
            Some(other) => {
                serde_json::to_vec(other).map_err(|e| format!("序列化 `body` 失败: {e}"))?
            }
        }
    };
    if body.len() > MAX_HTTP_BODY {
        return Err(format!("请求 body 超过 {MAX_HTTP_BODY} 字节上限"));
    }

    let request = builder
        .body(body)
        .map_err(|e| format!("构造 HTTP 请求失败: {e}"))?;
    let response = agent()
        .run(request)
        .map_err(|e| format!("HTTP 请求失败（无网络或目标不可达）: {e}"))?;

    let status = response.status().as_u16();
    let headers: BTreeMap<String, String> = response
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let bytes = response
        .into_body()
        .with_config()
        .limit(MAX_HTTP_BODY as u64)
        .read_to_vec()
        .map_err(|e| format!("读取 HTTP 响应失败（上限 {MAX_HTTP_BODY} 字节）: {e}"))?;

    Ok(json!({
        "status": status,
        "headers": headers,
        "body": String::from_utf8_lossy(&bytes),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_gate_is_chinese_and_specific() {
        let perms = Permissions::from_list(["log"]);
        assert!(check_permission(&perms, "log").is_ok());
        let err = check_permission(&perms, "kv_get").unwrap_err();
        assert!(err.contains("kv"), "错误信息应指出缺少的能力：{err}");
        assert!(check_permission(&perms, "random_hex").is_ok());
        assert!(check_permission(&perms, "nope").is_ok());
    }

    #[test]
    fn hex_encoding_matches_expected() {
        assert_eq!(hex_encode(&[0x00, 0x0f, 0xff]), "000fff");
        assert_eq!(random_bytes(8).len(), 8);
    }
}
