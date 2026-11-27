//! Lumen 插件作者 SDK。
//!
//! 插件编译成 `wasm32-unknown-unknown` 的 cdylib，由 Lumen 宿主（[`lumen_plugins`]）
//! 加载。作者只需要写一个 `fn(&str, Value) -> Result<Value, String>`，然后用
//! [`lumen_plugin!`] 宏导出 ABI：
//!
//! ```
//! use lumen_plugin_sdk as sdk;
//!
//! fn handle(op: &str, args: sdk::Value) -> Result<sdk::Value, String> {
//!     match op {
//!         "hello_greet" => {
//!             let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("世界");
//!             Ok(sdk::json!({ "message": format!("你好，{name}！") }))
//!         }
//!         other => Err(format!("未知工具: {other}")),
//!     }
//! }
//!
//! sdk::lumen_plugin!(handle);
//! ```
//!
//! # ABI
//!
//! | 方向 | 名字 | 签名 |
//! | --- | --- | --- |
//! | 导出 | `memory` | 由 wasm 模块自己导出 |
//! | 导出 | `lumen_alloc` | `(len: i32) -> i32`，分配 len 字节，返回指针 |
//! | 导出 | `lumen_invoke` | `(op_ptr, op_len, args_ptr, args_len: i32) -> i64`，高 32 位结果指针、低 32 位结果长度 |
//! | 导入 | `lumen.host_call` | `(op_ptr, op_len, args_ptr, args_len, out_ptr, out_cap: i32) -> i32` |
//!
//! `host_call` 返回值：
//!
//! - `>= 0`：写入 `out_ptr` 的字节数，结果是 UTF-8 JSON；
//! - `-1`（[`HOST_ERR`]）：出错，错误文本也写进 `out_ptr`；
//! - `<= -2`（[`HOST_NEED_CAPACITY`] 起）：`out_cap` 不够，返回值绝对值是需要的容量，换大缓冲重试。
//!
//! 错误文本没有单独的长度返回值，本 SDK 的约定是：缓冲区剩余部分保持为 `0`，
//! 读取时截断到第一个 NUL。宿主侧实现遵守这一约定。
//!
//! # 内存
//!
//! 宿主用 `lumen_alloc` 要内存，`lumen_invoke` 的返回值也由 SDK 分配。ABI 里没有
//! `free`，这些块在实例生命周期内不回收（一个插件实例的调用次数有限，泄漏量可控）。
//! 想自己管理内存的插件可以不实现 `lumen_alloc` 而直接从宿主拿到指针——但那就得
//! 自己解析整段 ABI，一般没必要。
//!
//! # 处理器约定
//!
//! - `op` 是工具名（`plugin.toml` 里 `[[tools]] name`）；
//! - `args` 是模型传来的参数 JSON，宿主原样透传，不做校验；
//! - 返回 `Err(msg)` 时 SDK 会回 `{"error": msg}`，宿主把它转成工具错误展示给模型；
//!   因此**成功结果的最外层不要用 `error` 字段**；
//! - 返回值会被 `serde_json::to_string_pretty` 化后交给模型，单次上限 512 KiB。

#![warn(missing_docs)]

/// `host_call` 返回 `-1`：宿主拒绝执行，错误文本已写进 out 缓冲区。
pub const HOST_ERR: i32 = -1;

/// `host_call` 返回值的容量不足下界：`<= -2` 表示需要的容量是 `-rc`。
pub const HOST_NEED_CAPACITY: i32 = -2;

/// `host_call` 缓冲区初始大小。
const CALL_BUFFER: usize = 8 * 1024;

/// `host_call` 缓冲区最大值（宿主单次结果上限 512 KiB，留些余量）。
const MAX_CALL_BUFFER: usize = 1024 * 1024;

/// `host_call` 最多重试次数（容量不足时换大缓冲）。
const MAX_RETRIES: usize = 4;

/// 重导出的 JSON 值类型，插件不必直接依赖 `serde_json`。
pub use serde_json::Value;

/// 重导出 `json!` 宏，插件不必直接依赖 `serde_json`。
pub use serde_json::json;

/// 重导出 `Deserialize` / `Serialize`，方便插件定义自己的参数结构体。
pub use serde::{Deserialize, Serialize};

#[cfg(target_arch = "wasm32")]
mod sys {
    #[link(wasm_import_module = "lumen")]
    extern "C" {
        pub fn host_call(
            op_ptr: i32,
            op_len: i32,
            args_ptr: i32,
            args_len: i32,
            out_ptr: i32,
            out_cap: i32,
        ) -> i32;
    }
}

/// 与宿主 `lumen.host_call` 的直接绑定（只在 wasm32 上可用）。
pub mod abi {
    use super::{MAX_CALL_BUFFER, MAX_RETRIES};
    use serde_json::Value;

    #[cfg(target_arch = "wasm32")]
    fn raw_host_call(
        op_ptr: i32,
        op_len: i32,
        args_ptr: i32,
        args_len: i32,
        out_ptr: i32,
        out_cap: i32,
    ) -> i32 {
        unsafe { super::sys::host_call(op_ptr, op_len, args_ptr, args_len, out_ptr, out_cap) }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn raw_host_call(
        _op_ptr: i32,
        _op_len: i32,
        _args_ptr: i32,
        _args_len: i32,
        _out_ptr: i32,
        _out_cap: i32,
    ) -> i32 {
        super::HOST_ERR // 非 wasm 构建没有宿主
    }

    /// 在 guest 线性内存里分配 `len` 字节并返回指针（ABI 无 free，不回收）。
    pub fn alloc(len: i32) -> i32 {
        let len = len.max(0) as usize;
        let mut buf: Vec<u8> = Vec::with_capacity(len);
        let ptr = buf.as_mut_ptr();
        std::mem::forget(buf);
        ptr as i32
    }

    /// `lumen_invoke` 的实现：解析 op/args，调用户处理器，打包返回值。
    pub fn invoke(
        handler: fn(&str, Value) -> Result<Value, String>,
        op_ptr: i32,
        op_len: i32,
        args_ptr: i32,
        args_len: i32,
    ) -> i64 {
        let op = read_str(op_ptr, op_len);
        let args_bytes = read_slice(args_ptr, args_len);
        let bytes = dispatch_bytes(handler, &op, args_bytes);
        let ptr = alloc(bytes.len() as i32);
        if !bytes.is_empty() {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            }
        }
        pack(ptr, bytes.len())
    }

    /// 纯逻辑部分：`op` + 参数字节 → 结果字节（已包含 Err → `{"error": ...}` 包装）。
    ///
    /// 不碰指针，方便在非 wasm 目标上单测。
    pub fn dispatch_bytes(
        handler: fn(&str, Value) -> Result<Value, String>,
        op: &str,
        args_bytes: &[u8],
    ) -> Vec<u8> {
        let args: Value = if args_bytes.is_empty() {
            Value::Object(Default::default())
        } else {
            serde_json::from_slice(args_bytes).unwrap_or(Value::Null)
        };
        let value = match handler(op, args) {
            Ok(value) => value,
            Err(message) => serde_json::json!({ "error": message }),
        };
        serde_json::to_vec(&value)
            .unwrap_or_else(|_| "{\"error\":\"SDK: 序列化返回值失败\"}".as_bytes().to_vec())
    }

    /// 从 guest 线性内存里读一段（越界/负值返回空）。
    fn read_slice(ptr: i32, len: i32) -> &'static [u8] {
        if ptr < 0 || len <= 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(ptr as usize as *const u8, len as usize) }
    }

    fn read_str(ptr: i32, len: i32) -> String {
        if ptr < 0 || len <= 0 {
            return String::new();
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn pack(ptr: i32, len: usize) -> i64 {
        ((ptr as u32 as u64) << 32 | (len as u32 as u64)) as i64
    }

    /// 调一次宿主能力。
    ///
    /// 首次用 8 KiB 缓冲；容量不足（返回 `<= -2`）时按宿主提示扩容重试。
    pub fn host_call(op: &str, args: &Value) -> Result<Value, String> {
        let args_bytes = serde_json::to_vec(args).map_err(|e| format!("序列化参数失败: {e}"))?;
        let mut capacity = super::CALL_BUFFER;
        for _ in 0..MAX_RETRIES {
            let mut out = vec![0u8; capacity];
            let rc = raw_host_call(
                op.as_ptr() as i32,
                op.len() as i32,
                args_bytes.as_ptr() as i32,
                args_bytes.len() as i32,
                out.as_mut_ptr() as i32,
                capacity as i32,
            );
            if rc >= 0 {
                out.truncate(rc as usize);
                let text = String::from_utf8_lossy(&out).into_owned();
                return serde_json::from_str(&text)
                    .map_err(|e| format!("宿主 `{op}` 返回的不是合法 JSON: {e}（原文：{text}）"));
            }
            if rc == super::HOST_ERR {
                return Err(decode_error(&out, op));
            }
            let needed = rc.unsigned_abs() as usize;
            if needed > MAX_CALL_BUFFER {
                return Err(format!(
                    "宿主 `{op}` 需要 {needed} 字节缓冲区，超过 {MAX_CALL_BUFFER} 字节上限"
                ));
            }
            capacity = needed.max(capacity * 2);
        }
        Err(format!("宿主 `{op}` 连续 {MAX_RETRIES} 次提示容量不足"))
    }

    /// 错误文本按 NUL 截断（缓冲区剩余部分是 0）。
    pub(crate) fn decode_error(buffer: &[u8], op: &str) -> String {
        let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
        let text = String::from_utf8_lossy(&buffer[..end]).trim().to_string();
        if text.is_empty() {
            format!("宿主 `{op}` 调用失败（无错误信息）")
        } else {
            text
        }
    }
}

/// 调宿主能力，返回解析后的 JSON。
///
/// 可用的 op 见宿主文档：`log` / `kv_get` / `kv_set` / `kv_delete` / `kv_list` /
/// `http_request` / `now` / `random_hex`。需要 `plugin.toml` 里声明对应权限
/// （`kv` / `time` / `http` / `log`）。
pub fn host_call(op: &str, args: Value) -> Result<Value, String> {
    abi::host_call(op, &args)
}

/// 写宿主日志。需要 `log` 权限。
pub fn log(level: &str, message: &str) -> Result<(), String> {
    host_call("log", json!({ "level": level, "message": message }))?;
    Ok(())
}

/// 读插件私有 KV。需要 `kv` 权限。
pub fn kv_get(key: &str) -> Result<Option<String>, String> {
    let value = host_call("kv_get", json!({ "key": key }))?;
    Ok(match value.get("value") {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    })
}

/// 写插件私有 KV。需要 `kv` 权限。
pub fn kv_set(key: &str, value: &str) -> Result<(), String> {
    host_call("kv_set", json!({ "key": key, "value": value }))?;
    Ok(())
}

/// 删除插件私有 KV。需要 `kv` 权限。
pub fn kv_delete(key: &str) -> Result<(), String> {
    host_call("kv_delete", json!({ "key": key }))?;
    Ok(())
}

/// 列出插件私有 KV 的全部 key。需要 `kv` 权限。
pub fn kv_list() -> Result<Vec<String>, String> {
    let value = host_call("kv_list", json!({}))?;
    Ok(value
        .get("keys")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// 读宿主时间。需要 `time` 权限。
///
/// 返回 `{"iso","local","unix","weekday","timezone","offset"}`。
pub fn now(timezone: Option<&str>) -> Result<Value, String> {
    host_call("now", json!({ "timezone": timezone }))
}

/// 生成 `n` 字节随机数的十六进制串（不需要额外权限）。
pub fn random_hex(bytes: usize) -> Result<String, String> {
    let value = host_call("random_hex", json!({ "bytes": bytes }))?;
    value
        .get("hex")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| "宿主 random_hex 没有返回 hex 字段".to_string())
}

/// 发起 HTTP 请求。需要 `http` 权限。
///
/// 返回 `{"status": u16, "headers": {...}, "body": string}`。
pub fn http_request(
    method: &str,
    url: &str,
    headers: Option<&Value>,
    body: Option<&str>,
) -> Result<Value, String> {
    let mut args = serde_json::Map::new();
    args.insert("method".into(), Value::String(method.to_string()));
    args.insert("url".into(), Value::String(url.to_string()));
    if let Some(headers) = headers {
        args.insert("headers".into(), headers.clone());
    }
    if let Some(body) = body {
        args.insert("body".into(), Value::String(body.to_string()));
    }
    host_call("http_request", Value::Object(args))
}

/// 导出插件 ABI。
///
/// 参数是一个 `fn(&str, Value) -> Result<Value, String>`：第一个参数是工具名，
/// 第二个是参数 JSON。宏会展开出 `lumen_alloc` 与 `lumen_invoke` 两个导出函数。
///
/// ```
/// use lumen_plugin_sdk as sdk;
///
/// fn handle(op: &str, _args: sdk::Value) -> Result<sdk::Value, String> {
///     match op {
///         "ping" => Ok(sdk::json!({ "pong": true })),
///         other => Err(format!("未知工具: {other}")),
///     }
/// }
///
/// sdk::lumen_plugin!(handle);
/// ```
#[macro_export]
macro_rules! lumen_plugin {
    ($handler:expr) => {
        /// 在 guest 线性内存里分配 `len` 字节，返回指针（ABI 导出）。
        #[unsafe(no_mangle)]
        pub extern "C" fn lumen_alloc(len: i32) -> i32 {
            $crate::abi::alloc(len)
        }

        /// 执行一次插件调用（ABI 导出）。
        ///
        /// 返回 `(结果指针 << 32) | 结果长度`。
        #[unsafe(no_mangle)]
        pub extern "C" fn lumen_invoke(
            op_ptr: i32,
            op_len: i32,
            args_ptr: i32,
            args_len: i32,
        ) -> i64 {
            $crate::abi::invoke($handler, op_ptr, op_len, args_ptr, args_len)
        }
    };
}

/// 未使用的类型断言：确保 `Deserialize`/`Serialize` 重导出可用。
#[allow(dead_code)]
fn _assert_traits<T: Serialize + for<'de> Deserialize<'de>>() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_success_serializes_value() {
        fn handler(op: &str, args: Value) -> Result<Value, String> {
            Ok(json!({ "op": op, "name": args["name"] }))
        }
        let bytes = abi::dispatch_bytes(handler, "hello_greet", br#"{"name":"Lumen"}"#);
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["op"], json!("hello_greet"));
        assert_eq!(value["name"], json!("Lumen"));
    }

    #[test]
    fn dispatch_empty_args_is_empty_object() {
        fn handler(_op: &str, args: Value) -> Result<Value, String> {
            Ok(json!({ "isObject": args.is_object() }))
        }
        let bytes = abi::dispatch_bytes(handler, "x", b"");
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["isObject"], json!(true));
    }

    #[test]
    fn handler_error_is_wrapped_in_error_field() {
        fn handler(_op: &str, _args: Value) -> Result<Value, String> {
            Err("boom".into())
        }
        let bytes = abi::dispatch_bytes(handler, "x", b"{}");
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"], json!("boom"));
    }

    #[test]
    fn error_text_is_cut_at_first_nul() {
        let mut buffer = vec![0u8; 32];
        let text = "插件没有声明 `kv` 权限".as_bytes();
        buffer[..text.len()].copy_from_slice(text);
        let decoded = abi::decode_error(&buffer, "kv_get");
        assert_eq!(decoded, "插件没有声明 `kv` 权限");
        assert_eq!(
            abi::decode_error(&[0u8; 8], "kv_get"),
            "宿主 `kv_get` 调用失败（无错误信息）"
        );
    }

    /// 非 wasm 构建没有宿主，`host_call` 必须返回可读错误而不是 panic。
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn host_call_without_host_is_an_error() {
        let err = host_call("log", json!({ "level": "info", "message": "hi" })).unwrap_err();
        assert!(err.contains("log"), "{err}");
    }
}
