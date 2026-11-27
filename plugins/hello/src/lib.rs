//! Lumen 示例插件：两个工具，演示 SDK 的最小用法。
//!
//! - `hello_greet`：读参数、写一条宿主日志；
//! - `hello_counter`：读写插件私有 KV（`kv` 权限）。
//!
//! 构建：`scripts/build-plugins.sh`，产物会被拷到 `plugins/hello/hello.wasm`。

use lumen_plugin_sdk as sdk;

fn handle(op: &str, args: sdk::Value) -> Result<sdk::Value, String> {
    match op {
        "hello_greet" => greet(args),
        "hello_counter" => counter(),
        other => Err(format!("未知工具: {other}")),
    }
}

fn greet(args: sdk::Value) -> Result<sdk::Value, String> {
    let name = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("世界");
    sdk::log("info", &format!("hello_greet name={name}"))?;
    Ok(sdk::json!({ "message": format!("你好，{name}！") }))
}

fn counter() -> Result<sdk::Value, String> {
    const KEY: &str = "counter";
    let previous = sdk::kv_get(KEY)?
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let count = previous + 1;
    sdk::kv_set(KEY, &count.to_string())?;
    Ok(sdk::json!({ "count": count, "previous": previous }))
}

sdk::lumen_plugin!(handle);
