//! wasmi 侧的插件实例：编译、实例化、调用。
//!
//! # 资源与超时
//!
//! wasmi 2.x 没有内置超时，宿主用三层限制兜底：
//!
//! 1. **燃料**：`Config::consume_fuel(true)`，每次调用前把燃料重置为 [`FUEL_PER_CALL`]，
//!    插件里的死循环会因为燃料耗尽被抓成 trap。
//! 2. **软截止时间**：调用前把 `Instant::now() + timeout` 写进 [`HostState::deadline`]，
//!    每次 `host_call` 检查一次，超时后把错误写回 guest 并中止后续宿主调用。
//! 3. **外层硬超时**：调用在独立线程里执行，[`crate::PluginHost::call_tool`] 用
//!    `recv_timeout` 等待，超过 [`DEFAULT_CALL_TIMEOUT`] 直接返回错误（线程被弃置）。
//!
//! # 内存
//!
//! guest 通过 `lumen_alloc` 分配，宿主通过 `Memory::write` 写入 op / args，调用
//! `lumen_invoke` 之后按 `(ptr << 32) | len` 解码返回值，再从 guest 内存读取 JSON。
//! guest 侧内存不做回收（wasm 的生命周期随实例结束），这是 ABI 的既定取舍。

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::Value;
use wasmi::{Engine, Extern, Linker, Memory, Module, Store as WasmStore, TypedFunc};

use lumen_core::models::{PluginInfo, ToolSpec};
use lumen_core::{Error, Result};
use lumen_store::Store;

use crate::abi::{
    self, DbRuntime, HostState, Permissions, HOST_ERR, MAX_ARGS_BYTES, MAX_OP_BYTES,
    MAX_RESULT_BYTES,
};
use crate::manifest::{path_within, PluginManifest};

/// 单次调用的默认软超时（8s）。
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(8);

/// 单次调用允许消耗的 wasm 燃料（约几千万条指令，足够正常插件，能拦住死循环）。
pub const FUEL_PER_CALL: u64 = 200_000_000;

/// 单个 wasm 文件大小上限（32 MiB）。
pub const MAX_WASM_BYTES: u64 = 32 * 1024 * 1024;

/// 等待插件实例空闲锁的时间。
const LOCK_WAIT: Duration = Duration::from_millis(500);

/// 构造 wasmi 引擎（开启燃料计量）。
pub fn build_engine() -> Engine {
    let mut config = wasmi::Config::default();
    config.consume_fuel(true);
    Engine::new(&config)
}

struct PluginInstance {
    store: WasmStore<HostState>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    invoke: TypedFunc<(i32, i32, i32, i32), i64>,
}

/// 实例化插件时要交给 `HostState` 的那一份宿主侧上下文。
///
/// 单独成结构体有两个理由：`open` 的参数已经到了 clippy 的上限；更重要的是
/// `permissions` 必须和 `store`/`config` 一起被看到——它是**授权后**的集合
/// （能力闸门算出来的），不是清单原样，混在参数列表里最容易传错。
pub struct HostContext {
    pub store: Store,
    pub runtime: Arc<DbRuntime>,
    pub config: Value,
    pub permissions: Permissions,
}

/// 一个已加载（实例化成功）的插件。
///
/// 内部实例包在 `Mutex` 里：一次只跑一个调用（与 wasm 单实例语义一致），
/// 调用不跨 `await` 持锁。
pub struct LoadedPlugin {
    pub info: PluginInfo,
    pub manifest: PluginManifest,
    pub specs: Vec<ToolSpec>,
    timeout: Duration,
    instance: Mutex<PluginInstance>,
    /// 上一次调用把宿主线程 panicked 掉了：实例内部状态可能已经不一致（还被
    /// `Mutex` 毒化），继续用只会把同一个错误放大成「每次调用都挂」。
    /// 只有重新加载（scan/reload 会造新的 `LoadedPlugin`）才能清掉。
    broken: std::sync::atomic::AtomicBool,
    /// `mark_broken` 写进来的一句话（「在 tool 里 panic：… at file:line」）。
    broken_detail: parking_lot::Mutex<Option<String>>,
    /// 最后一次「把宿主搞挂」的记录（trap / panic），只在这个实例活着的时候有效。
    last_failure: parking_lot::Mutex<Option<lumen_core::models::PluginCrash>>,
}

impl LoadedPlugin {
    /// 编译并实例化插件。
    ///
    /// `dir` 必须已经规范化，wasm 路径必须落在 `dir` 内部。
    /// `host.permissions` 是**授权后**的集合（不是清单原样）：能力闸门算出来的结果，
    /// 交给 `HostState` 之后 `check_permission` 就以它为准。
    pub fn open(
        engine: &Engine,
        manifest: PluginManifest,
        dir: &Path,
        info: PluginInfo,
        host: HostContext,
    ) -> Result<Self> {
        let wasm_path = manifest.wasm_path(dir);
        if !path_within(dir, &wasm_path) {
            return Err(Error::bad_request(format!(
                "插件 `{}` 的 wasm 路径逃出了插件目录：{}",
                manifest.id,
                wasm_path.display()
            )));
        }
        let meta = std::fs::metadata(&wasm_path).map_err(|e| {
            Error::bad_request(format!("读取插件 wasm {} 失败: {e}", wasm_path.display()))
        })?;
        if meta.len() > MAX_WASM_BYTES {
            return Err(Error::bad_request(format!(
                "插件 `{}` 的 wasm 过大（{} 字节，上限 {}）",
                manifest.id,
                meta.len(),
                MAX_WASM_BYTES
            )));
        }
        let bytes = std::fs::read(&wasm_path)?;
        // wasmi 默认开启 `wat` 特性：这里既能吃 wasm 二进制，也能吃 WAT 文本（测试用）。
        let module = Module::new(engine, &bytes[..]).map_err(|e| {
            Error::bad_request(format!("编译插件 `{}` 的 wasm 失败: {e}", manifest.id))
        })?;

        let state = HostState::new(
            manifest.id.clone(),
            host.permissions,
            host.store,
            host.runtime,
            host.config,
        );
        let mut store = WasmStore::new(engine, state);
        store.limiter(|state: &mut HostState| &mut state.limits);
        store
            .set_fuel(FUEL_PER_CALL)
            .map_err(|e| Error::internal(format!("初始化 wasm 燃料失败: {e}")))?;

        let mut linker = Linker::new(engine);
        linker
            .func_wrap("lumen", "host_call", host_call_guest)
            .map_err(|e| Error::internal(format!("注册 host_call 失败: {e}")))?;
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|e| Error::bad_request(format!("实例化插件 `{}` 失败: {e}", manifest.id)))?;

        let memory = instance.get_memory(&store, "memory").ok_or_else(|| {
            Error::bad_request(format!("插件 `{}` 没有导出 `memory`", manifest.id))
        })?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&store, "lumen_alloc")
            .map_err(|e| {
                Error::bad_request(format!(
                    "插件 `{}` 缺少 `lumen_alloc(len: i32) -> i32`: {e}",
                    manifest.id
                ))
            })?;
        let invoke = instance
            .get_typed_func::<(i32, i32, i32, i32), i64>(&store, "lumen_invoke")
            .map_err(|e| {
                Error::bad_request(format!(
                    "插件 `{}` 缺少 `lumen_invoke(op_ptr, op_len, args_ptr, args_len) -> i64`: {e}",
                    manifest.id
                ))
            })?;

        tracing::debug!(plugin = %manifest.id, wasm = %wasm_path.display(), "插件已实例化");
        Ok(Self {
            specs: manifest.tool_specs(),
            info,
            manifest,
            timeout: DEFAULT_CALL_TIMEOUT,
            instance: Mutex::new(PluginInstance {
                store,
                memory,
                alloc,
                invoke,
            }),
            broken: std::sync::atomic::AtomicBool::new(false),
            broken_detail: parking_lot::Mutex::new(None),
            last_failure: parking_lot::Mutex::new(None),
        })
    }

    /// 上一次调用把宿主线程 panic 掉时的说明；没坏就是 `None`。
    ///
    /// 为什么整实例停用而不是继续用：panic 可能发生在 `host_call` 里（我们的代码），
    /// 那时 wasm 实例的调用栈已经半途中断、`Mutex` 也被毒化；再调一次只会把
    /// 「一次 panic」变成「每次调用都失败」，而且错误文案更难查。
    pub fn broken_reason(&self) -> Option<String> {
        if !self.broken.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        Some(self.broken_detail.lock().clone().unwrap_or_else(|| {
            "上一次调用把宿主线程 panic 了，实例状态已不可信（重载插件后恢复）".to_string()
        }))
    }

    /// 最后一次「把宿主搞挂」的记录；没挂过就是 `None`。
    ///
    /// 与 [`broken_reason`](Self::broken_reason) 的区别：那条只在实例被停用后才有值，
    /// 这里 trap 与 panic 都记——trap 用完可以继续用（燃料/越界是单次调用的问题），
    /// 但「上一次它挂在哪」值得留在清单上给人看。
    pub fn last_failure(&self) -> Option<lumen_core::models::PluginCrash> {
        self.last_failure.lock().clone()
    }

    fn note_failure(
        &self,
        kind: &str,
        op: &str,
        detail: String,
        args: Option<&Value>,
        stack: Option<Vec<String>>,
    ) {
        *self.last_failure.lock() = Some(lumen_core::models::PluginCrash {
            at: lumen_core::time::now_iso(),
            kind: kind.to_string(),
            op: op.to_string(),
            detail,
            args_preview: args.map(summarize_args),
            stack,
        });
    }

    /// 记下 panic 的说明并把这个实例标成不可用（宿主侧 `invoke_on_thread` 调用）。
    pub(crate) fn mark_broken(
        &self,
        detail: String,
        op: &str,
        args: Option<&Value>,
        stack: Option<Vec<String>>,
    ) {
        self.note_failure("panic", op, detail.clone(), args, stack);
        *self.broken_detail.lock() = Some(detail);
        self.broken
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 同步执行一次工具调用。**不要从 tokio worker 线程直接调用**（`host_call` 会 `block_on`）。
    pub fn invoke(&self, tool: &str, args: &Value) -> Result<Value> {
        self.invoke_with_session(tool, args, None)
    }

    /// 同 [`invoke`](Self::invoke)，但把「这次调用属于哪个回合」带进 wasm 宿主。
    ///
    /// `session` 只写进 `HostState.session`（guest ABI 不变）：插件调
    /// `host_call("log", …)` 时，宿主用它填 `plugin_logs.session_id`。实例本身被
    /// `Mutex` 串行化，所以设置 → 调用 → 清空之间不会被别的调用看见。
    pub fn invoke_with_session(
        &self,
        tool: &str,
        args: &Value,
        session: Option<&str>,
    ) -> Result<Value> {
        if let Some(reason) = self.broken_reason() {
            return Err(Error::tool(format!(
                "插件 `{}` 已停用：{reason}",
                self.info.id
            )));
        }
        let mut guard = self.instance.try_lock_for(LOCK_WAIT).ok_or_else(|| {
            Error::tool(format!(
                "插件 `{}` 正忙（上一次调用尚未返回，可能已超时）",
                self.info.id
            ))
        })?;
        let instance = &mut *guard;

        let deadline = Instant::now() + self.timeout;
        instance.store.data_mut().deadline = Some(deadline);
        instance.store.data_mut().session = session
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        // 每次调用重置燃料预算，避免一次长任务把后续调用饿死。
        if let Err(e) = instance.store.set_fuel(FUEL_PER_CALL) {
            tracing::warn!(plugin = %self.info.id, error = %e, "重置 wasm 燃料失败");
        }

        let result = self.invoke_inner(instance, tool, args);
        instance.store.data_mut().deadline = None;
        instance.store.data_mut().session = None;
        result
    }

    fn invoke_inner(
        &self,
        instance: &mut PluginInstance,
        tool: &str,
        args: &Value,
    ) -> Result<Value> {
        let op = tool.as_bytes();
        if op.len() > MAX_OP_BYTES {
            return Err(Error::bad_request(format!(
                "工具名超过 {MAX_OP_BYTES} 字节"
            )));
        }
        let args_bytes = serde_json::to_vec(args)?;
        if args_bytes.len() > MAX_ARGS_BYTES {
            return Err(Error::bad_request(format!(
                "工具 `{tool}` 的参数超过 {MAX_ARGS_BYTES} 字节"
            )));
        }

        let op_ptr = self.write_guest(instance, op)?;
        let args_ptr = self.write_guest(instance, &args_bytes)?;

        let packed = instance
            .invoke
            .call(
                &mut instance.store,
                (op_ptr, op.len() as i32, args_ptr, args_bytes.len() as i32),
            )
            .map_err(|e| self.exec_error(tool, Some(args), e))?;

        let packed = packed as u64;
        let ptr = (packed >> 32) as u32 as usize;
        let len = (packed & 0xFFFF_FFFF) as u32 as usize;
        if len > MAX_RESULT_BYTES {
            return Err(Error::tool(format!(
                "插件 `{}` 工具 `{tool}` 的返回值 {len} 字节，超过 {MAX_RESULT_BYTES} 字节上限",
                self.info.id
            )));
        }
        let mut buf = vec![0u8; len];
        if len > 0 {
            instance
                .memory
                .read(&instance.store, ptr, &mut buf)
                .map_err(|e| {
                    Error::tool(format!(
                        "读取插件 `{}` 返回值失败（ptr={ptr}, len={len}）: {e}",
                        self.info.id
                    ))
                })?;
        }
        let text = String::from_utf8(buf).map_err(|e| {
            Error::tool(format!(
                "插件 `{}` 工具 `{tool}` 返回的不是 UTF-8: {e}",
                self.info.id
            ))
        })?;
        let value: Value = serde_json::from_str(&text).map_err(|e| {
            let preview: String = text.chars().take(200).collect();
            Error::tool(format!(
                "插件 `{}` 工具 `{tool}` 返回的不是合法 JSON: {e}（原文：{preview}）",
                self.info.id
            ))
        })?;

        // SDK 约定：处理器返回 Err 时回 `{"error": "..."}`。
        if let Some(msg) = value.get("error").and_then(|v| v.as_str()) {
            return Err(Error::tool(format!(
                "插件 `{}` 工具 `{tool}` 执行失败: {msg}",
                self.info.id
            )));
        }
        Ok(value)
    }

    fn write_guest(&self, instance: &mut PluginInstance, bytes: &[u8]) -> Result<i32> {
        let len = i32::try_from(bytes.len())
            .map_err(|_| Error::bad_request("参数过大，无法放进 wasm i32"))?;
        let ptr = instance
            .alloc
            .call(&mut instance.store, len)
            .map_err(|e| self.exec_error("lumen_alloc", None, e))?;
        if ptr < 0 {
            return Err(Error::tool(format!(
                "插件 `{}` 的 `lumen_alloc({len})` 返回非法指针 {ptr}（guest 内存不足？）",
                self.info.id
            )));
        }
        if !bytes.is_empty() {
            instance
                .memory
                .write(&mut instance.store, ptr as usize, bytes)
                .map_err(|e| {
                    Error::tool(format!(
                        "写入插件 `{}` 内存失败（ptr={ptr}, len={len}）: {e}",
                        self.info.id
                    ))
                })?;
        }
        Ok(ptr)
    }

    /// 把 wasmi 的错误翻成一句人能看懂的话。
    ///
    /// 以前是按 `err.to_string()` 里有没有 `fuel` / `timeout` 猜的——猜错的代价不小：
    /// 插件 `unreachable`（Rust 里 `panic!`/`abort` 编译出来的那条）会被报成
    /// 「执行失败」且看不出是自己主动挂的，越界写内存也一样。现在按
    /// [`wasmi::Error::as_trap_code`] 分类，trap 码一并留在文案里，方便按码查。
    fn exec_error(&self, tool: &str, args: Option<&Value>, err: wasmi::Error) -> Error {
        let text = err.to_string();
        let trap = err.as_trap_code();
        let hint = trap_hint(trap);
        let code = match trap {
            Some(code) => format!(" [trap: {code:?}]"),
            None => String::new(),
        };
        let message = format!(
            "插件 `{}` 执行 `{tool}` 失败{hint}{code}: {text}",
            self.info.id
        );
        if trap.is_some() {
            // 只记 trap：普通 Err（插件返回 `{"error": …}`）是它在正常工作。
            self.note_failure("trap", tool, message.clone(), args, None);
        }
        Error::tool(message)
    }
}

/// 参数摘要：给界面和报告看的一行，脱敏后截断。
///
/// 崩溃记录会出现在插件页、状态报告，甚至被用户直接转发给别人，所以这里按
/// 键名抹掉明显的秘密（`api_key` / `token` / `authorization` …），再按值前缀
/// 抹掉 `sk-` / `ghp_` 这类令牌，最后按**字符**截到 200（不是字节，免得多字节
/// 字符被切半）。
fn summarize_args(args: &Value) -> String {
    fn scrubbed(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (key, value) in map {
                    let lowered = key.to_ascii_lowercase();
                    let secret_key = [
                        "key",
                        "token",
                        "secret",
                        "password",
                        "credential",
                        "authorization",
                        "cookie",
                        "signature",
                    ]
                    .iter()
                    .any(|needle| lowered.contains(needle));
                    out.insert(
                        key.clone(),
                        if secret_key {
                            Value::String("••••".to_string())
                        } else {
                            scrubbed(value)
                        },
                    );
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(scrubbed).collect()),
            Value::String(text) => {
                let lowered = text.to_ascii_lowercase();
                if ["sk-", "sk_live_", "ghp_", "gho_", "xoxb-"]
                    .iter()
                    .any(|prefix| lowered.starts_with(prefix))
                {
                    Value::String("••••".to_string())
                } else {
                    value.clone()
                }
            }
            other => other.clone(),
        }
    }

    let compact = scrubbed(args).to_string();
    summarize_text(&compact, 200)
}

/// 按字符截断并补「…（共 N 字符）」。
fn summarize_text(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}…（共 {} 字符）", text.chars().count())
}

/// trap 码 → 一句人话（空串 = 不是 trap，按普通错误报）。
fn trap_hint(code: Option<wasmi::TrapCode>) -> &'static str {
    match code {
        Some(wasmi::TrapCode::OutOfFuel) => "（wasm 燃料耗尽：插件可能死循环或单次计算量过大）",
        Some(wasmi::TrapCode::UnreachableCodeReached) => {
            "（插件执行到 unreachable：多半是它自己 panic!/abort 了）"
        }
        Some(wasmi::TrapCode::MemoryOutOfBounds) => "（插件越界访问线性内存）",
        Some(wasmi::TrapCode::TableOutOfBounds) => "（插件越界访问函数表）",
        Some(wasmi::TrapCode::BadSignature) => "（间接调用签名不匹配）",
        Some(wasmi::TrapCode::StackOverflow) => "（调用栈溢出：多半是无限递归）",
        Some(_) => "（wasm trap）",
        None => "",
    }
}

// ---------------------------------------------------------------------------
// host_call 桥
// ---------------------------------------------------------------------------

fn host_call_guest(
    mut caller: wasmi::Caller<'_, HostState>,
    op_ptr: i32,
    op_len: i32,
    args_ptr: i32,
    args_len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    let Some(memory) = caller.get_export("memory").and_then(Extern::into_memory) else {
        tracing::error!("插件没有导出 `memory`，host_call 无法回写结果");
        return HOST_ERR;
    };

    let result: std::result::Result<Vec<u8>, String> = (|| {
        let op_bytes = read_guest(&caller, memory, op_ptr, op_len, MAX_OP_BYTES, "op")?;
        let op = String::from_utf8(op_bytes).map_err(|_| "host op 不是合法 UTF-8".to_string())?;
        let args_bytes = read_guest(&caller, memory, args_ptr, args_len, MAX_ARGS_BYTES, "args")?;
        let args: Value = if args_bytes.is_empty() {
            Value::Object(Default::default())
        } else {
            serde_json::from_slice(&args_bytes)
                .map_err(|e| format!("host op `{op}` 的 args 不是合法 JSON: {e}"))?
        };
        let out = abi::dispatch(caller.data(), &op, &args)?;
        serde_json::to_vec(&out).map_err(|e| format!("序列化 host 返回值失败: {e}"))
    })();

    match &result {
        Ok(bytes) => match write_guest(&mut caller, memory, out_ptr, out_cap, bytes) {
            Ok(n) => n as i32,
            Err(needed) => capacity_ret(needed),
        },
        Err(message) => {
            tracing::debug!(
                plugin = %caller.data().plugin_id,
                error = %message,
                "host_call 失败"
            );
            match write_guest(&mut caller, memory, out_ptr, out_cap, message.as_bytes()) {
                Ok(_) => HOST_ERR,
                Err(needed) => capacity_ret(needed),
            }
        }
    }
}

fn capacity_ret(needed: usize) -> i32 {
    let needed = needed.max(2).min(i32::MAX as usize) as i32;
    -needed
}

fn read_guest(
    caller: &wasmi::Caller<'_, HostState>,
    memory: Memory,
    ptr: i32,
    len: i32,
    max: usize,
    what: &str,
) -> std::result::Result<Vec<u8>, String> {
    if ptr < 0 || len < 0 {
        return Err(format!("`{what}` 指针 / 长度非法（ptr={ptr}, len={len}）"));
    }
    let len = len as usize;
    if len > max {
        return Err(format!("`{what}` 超过上限 {max} 字节（实际 {len}）"));
    }
    let mut buf = vec![0u8; len];
    if len > 0 {
        memory
            .read(caller, ptr as usize, &mut buf)
            .map_err(|e| format!("读取 guest 内存失败（{what}）: {e}"))?;
    }
    Ok(buf)
}

/// 写入 out 缓冲区：`Ok(written)` 表示容量够，`Err(needed)` 表示容量不足。
fn write_guest(
    caller: &mut wasmi::Caller<'_, HostState>,
    memory: Memory,
    ptr: i32,
    cap: i32,
    data: &[u8],
) -> std::result::Result<usize, usize> {
    if ptr < 0 || cap < 0 {
        return Err(data.len().max(2));
    }
    let cap = cap as usize;
    let n = data.len().min(cap);
    if n > 0 && memory.write(caller, ptr as usize, &data[..n]).is_err() {
        tracing::warn!(ptr, cap, len = data.len(), "写入 guest out 缓冲区失败");
        return Err(data.len().max(2));
    }
    if data.len() <= cap {
        Ok(n)
    } else {
        Err(data.len().max(2))
    }
}

#[cfg(test)]
mod trap_tests {
    use super::trap_hint;

    #[test]
    fn trap_codes_read_like_a_human() {
        let cases = [
            (wasmi::TrapCode::OutOfFuel, "燃料耗尽"),
            (wasmi::TrapCode::UnreachableCodeReached, "unreachable"),
            (wasmi::TrapCode::MemoryOutOfBounds, "越界访问线性内存"),
            (wasmi::TrapCode::StackOverflow, "栈溢出"),
        ];
        for (code, expected) in cases {
            let hint = trap_hint(Some(code));
            assert!(
                hint.contains(expected),
                "trap {code:?} 的说明是 `{hint}`，里面没有 `{expected}`"
            );
        }
    }

    #[test]
    fn non_trap_errors_have_no_hint() {
        assert_eq!(trap_hint(None), "");
    }
}

#[cfg(test)]
mod summarize_tests {
    use super::{summarize_args, summarize_text};
    use serde_json::json;

    #[test]
    fn args_preview_redacts_secret_keys_and_tokens() {
        let args = json!({
            "path": "notes/a.md",
            "api_key": "whatever",
            "nested": {"Authorization": "Bearer abc", "count": 3},
            "plain": "sk-live-abcdef123456",
        });
        let text = summarize_args(&args);
        assert!(text.contains("notes/a.md"), "{text}");
        assert!(text.contains("••••"), "{text}");
        assert!(!text.contains("whatever"), "{text}");
        assert!(!text.contains("Bearer abc"), "{text}");
        assert!(!text.contains("sk-live-abcdef123456"), "{text}");
        assert!(text.contains("\"count\":3"), "{text}");
    }

    #[test]
    fn long_args_are_cut_by_characters_not_bytes() {
        let text = summarize_text(&"中".repeat(260), 200);
        assert!(text.starts_with(&"中".repeat(200)), "{text}");
        assert!(text.ends_with("共 260 字符）"), "{text}");
        assert_eq!(summarize_text(&"中".repeat(200), 200).chars().count(), 200);
    }
}
