//! lumen-plugins 的集成测试。
//!
//! 覆盖：
//!
//! 1. `plugin.toml` 解析（内联表写的 JSON Schema、权限、工具 spec）；
//! 2. 清单校验的拒绝路径（非法 semver / 绝对 wasm 路径 / 非法 id）；
//! 3. 权限门（`kv` / `http` / `log` 的通与不通）；
//! 4. 未加载插件 / 未知插件的错误路径；
//! 5. **端到端**：手写一个 WAT 插件（wasmi 2 的 `Module::new` 自带 wat 支持），
//!    走真实的 `lumen_alloc` / `lumen_invoke` / `lumen.host_call` 链路；
//! 6. 启停、卸载、工具名冲突加前缀；
//! 7. `#[ignore]` 的真 wasm 冒烟测试（需要先跑 `scripts/build-plugins.sh`）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use lumen_core::config::AppConfig;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use lumen_plugins::abi::{check_permission, Permissions};
use lumen_plugins::manifest::PluginManifest;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::{Tool, ToolContext, ToolOutput, ToolRegistry};

// ---------------------------------------------------------------------------
// 测试夹具
// ---------------------------------------------------------------------------

/// 每个测试一个临时目录，Drop 时清理。
struct TestEnv {
    dir: PathBuf,
    host: Arc<PluginHost>,
    plugins_dir: PathBuf,
    /// 留给 `ToolContext` 用（Tool 适配器的调用需要 store/config）。
    store: Store,
    config: AppConfig,
}

impl TestEnv {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lumen-plugins-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let plugins_dir = config.plugins_dir.clone();
        let host = PluginHost::new(store.clone(), config.clone()).expect("构造 PluginHost");
        Self {
            dir,
            host,
            plugins_dir,
            store,
            config,
        }
    }

    fn ctx(&self) -> ToolContext {
        ToolContext::new(self.store.clone(), self.config.clone(), "test-session")
    }

    /// 在 `<tmp>/src/<id>/` 写一个 WAT 插件（文件名叫 `plugin.wasm`，内容是 WAT 文本）。
    fn write_wat_plugin(&self, id: &str, permissions: &[&str], tools: &[(&str, &str)]) -> PathBuf {
        let dir = self.dir.join("src").join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), PROBE_WAT).expect("写 wasm");
        std::fs::write(
            dir.join("plugin.toml"),
            manifest_text(id, permissions, tools),
        )
        .expect("写 plugin.toml");
        dir
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn manifest_text(id: &str, permissions: &[&str], tools: &[(&str, &str)]) -> String {
    let perms = permissions
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = String::new();
    text.push_str(&format!("id = \"{id}\"\n"));
    text.push_str(&format!("name = \"{id} 探针\"\n"));
    text.push_str("version = \"0.1.0\"\n");
    text.push_str("wasm = \"plugin.wasm\"\n");
    text.push_str(&format!("permissions = [{perms}]\n"));
    for (name, description) in tools {
        text.push_str("\n[[tools]]\n");
        text.push_str(&format!("name = \"{name}\"\n"));
        text.push_str(&format!("description = \"{description}\"\n"));
        text.push_str("read_only = true\n");
        text.push_str("dangerous = false\n");
        text.push_str("parameters = { type = \"object\", properties = {}, required = [] }\n");
    }
    text
}

/// 一个最小可用的插件：`lumen_invoke` 里调一次 `lumen.host_call("log", {})`，
/// 成功返回 `{"ok":true}`，失败返回 `{"error":"denied"}`。
///
/// 内存布局：1024=op、1040=args、2048=成功结果（11 字节）、2100=错误结果（18 字节）、
/// 3000=host_call 的 out 缓冲区（512 字节）。
const PROBE_WAT: &str = r#"
(module
  (import "lumen" "host_call"
    (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))

  (memory (export "memory") 2)
  (global $bump (mut i32) (i32.const 4096))

  (data (i32.const 1024) "log")
  (data (i32.const 1040) "{}")
  (data (i32.const 2048) "{\22ok\22:true}")
  (data (i32.const 2100) "{\22error\22:\22denied\22}")

  (func (export "lumen_alloc") (param $len i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (global.get $bump))
    (global.set $bump (i32.add (global.get $bump) (local.get $len)))
    (local.get $ptr))

  (func (export "lumen_invoke")
    (param $op_ptr i32) (param $op_len i32) (param $args_ptr i32) (param $args_len i32)
    (result i64)
    (local $rc i32)
    (local.set $rc
      (call $host_call
        (i32.const 1024) (i32.const 3)
        (i32.const 1040) (i32.const 2)
        (i32.const 3000) (i32.const 512)))
    (if (result i64) (i32.lt_s (local.get $rc) (i32.const 0))
      (then
        (i64.or
          (i64.shl (i64.extend_i32_u (i32.const 2100)) (i64.const 32))
          (i64.extend_i32_u (i32.const 18))))
      (else
        (i64.or
          (i64.shl (i64.extend_i32_u (i32.const 2048)) (i64.const 32))
          (i64.extend_i32_u (i32.const 11))))))
)
"#;

/// 直接 `unreachable` 的插件：验证宿主把 wasm trap 分类成一句人能看懂的话。
///
/// Rust 里 `panic!` / `abort()` / `assert!` 失败编译到 wasm 之后就是这个指令，
/// 所以这条用例代表「插件自己挂了」，不是「宿主编码出错」。
const TRAP_WAT: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke")
    (param i32) (param i32) (param i32) (param i32) (result i64)
    unreachable)
)
"#;

/// 读配置的探针：`lumen_invoke` 调 `host_call("config_get")`，把 out 缓冲区原样回给宿主。
const CONFIG_WAT: &str = r#"
(module
  (import "lumen" "host_call"
    (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 2)
  (global $bump (mut i32) (i32.const 4096))
  (data (i32.const 1024) "config_get")
  (data (i32.const 1040) "{}")
  (func (export "lumen_alloc") (param $len i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (global.get $bump))
    (global.set $bump (i32.add (global.get $bump) (local.get $len)))
    (local.get $ptr))
  (func (export "lumen_invoke")
    (param i32) (param i32) (param i32) (param i32) (result i64)
    (local $rc i32)
    (local.set $rc
      (call $host_call
        (i32.const 1024) (i32.const 10)
        (i32.const 1040) (i32.const 2)
        (i32.const 3000) (i32.const 1024)))
    (i64.or
      (i64.shl (i64.const 3000) (i64.const 32))
      (i64.extend_i32_u (local.get $rc))))
)
"#;

/// 把 `lumen_invoke` 收到的参数原样转给 `host_call("log")`：这样测试能从工具参数
/// 控制 `level` / `message`，验证宿主的等级归一、消息截断与落库。
const LOG_FORWARD_WAT: &str = r#"
(module
  (import "lumen" "host_call"
    (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))

  (memory (export "memory") 2)
  (global $bump (mut i32) (i32.const 4096))

  (data (i32.const 1024) "log")
  (data (i32.const 2048) "{\22ok\22:true}")
  (data (i32.const 2100) "{\22error\22:\22denied\22}")

  (func (export "lumen_alloc") (param $len i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (global.get $bump))
    (global.set $bump (i32.add (global.get $bump) (local.get $len)))
    (local.get $ptr))

  (func (export "lumen_invoke")
    (param $op_ptr i32) (param $op_len i32) (param $args_ptr i32) (param $args_len i32)
    (result i64)
    (local $rc i32)
    (local.set $rc
      (call $host_call
        (i32.const 1024) (i32.const 3)
        (local.get $args_ptr) (local.get $args_len)
        (i32.const 3000) (i32.const 512)))
    (if (result i64) (i32.lt_s (local.get $rc) (i32.const 0))
      (then
        (i64.or
          (i64.shl (i64.extend_i32_u (i32.const 2100)) (i64.const 32))
          (i64.extend_i32_u (i32.const 18))))
      (else
        (i64.or
          (i64.shl (i64.extend_i32_u (i32.const 2048)) (i64.const 32))
          (i64.extend_i32_u (i32.const 11))))))
)
"#;

// ---------------------------------------------------------------------------
// 1. 清单解析
// ---------------------------------------------------------------------------

#[test]
fn manifest_parses_inline_parameter_schema() {
    let text = r#"
id = "hello"
name = "Hello 插件"
version = "0.1.0"
description = "示例插件"
author = "Lumen"
homepage = ""
wasm = "hello.wasm"
permissions = ["kv", "time"]

[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"
read_only = true
dangerous = false
parameters = { type = "object", properties = { name = { type = "string", description = "名字" } }, required = ["name"] }

[[tools]]
name = "hello_counter"
"#;
    let manifest = PluginManifest::parse(text).expect("解析 plugin.toml");
    assert_eq!(manifest.id, "hello");
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.wasm, "hello.wasm");
    assert_eq!(manifest.permissions, vec!["kv", "time"]);
    assert_eq!(manifest.tools.len(), 2);
    // 第二个工具没写 parameters，走默认 schema
    assert_eq!(
        manifest.tools[1].parameters["type"],
        json!("object"),
        "缺省 parameters 应该是 object schema"
    );

    let specs = manifest.tool_specs();
    assert_eq!(specs[0].name, "hello_greet");
    assert_eq!(specs[0].description, "向指定名字打招呼");
    assert!(specs[0].read_only);
    assert!(!specs[0].dangerous);
    // 内联 TOML 表 → JSON Schema 的关键断言
    assert_eq!(specs[0].parameters["type"], json!("object"));
    assert_eq!(
        specs[0].parameters["properties"]["name"]["type"],
        json!("string")
    );
    assert_eq!(
        specs[0].parameters["properties"]["name"]["description"],
        json!("名字")
    );
    assert_eq!(specs[0].parameters["required"], json!(["name"]));
    match &specs[0].source {
        ToolSource::Plugin {
            plugin_id,
            plugin_name,
        } => {
            assert_eq!(plugin_id, "hello");
            assert_eq!(plugin_name, "Hello 插件");
        }
        other => panic!("插件工具的 source 应该是 Plugin，实际 {other:?}"),
    }
    // kv / time 都在白名单内
    let perms = manifest.permissions();
    assert!(perms.allows("kv") && perms.allows("time"));
    assert!(!perms.allows("http"));
}

#[test]
fn manifest_rejects_invalid_versions_and_paths() {
    let base = |version: &str, wasm: &str, id: &str| {
        format!("id = \"{id}\"\nname = \"X\"\nversion = \"{version}\"\nwasm = \"{wasm}\"\n")
    };

    let err = PluginManifest::parse(&base("not-a-version", "x.wasm", "x")).unwrap_err();
    assert!(
        matches!(err, Error::BadRequest(_)),
        "非法 semver 应该是 BadRequest，实际 {err:?}"
    );

    for bad_wasm in ["/tmp/x.wasm", "../escape.wasm", "sub/../../x.wasm", "x.txt"] {
        let parsed = PluginManifest::parse(&base("0.1.0", bad_wasm, "x"));
        assert!(parsed.is_err(), "wasm={bad_wasm} 应该被拒绝");
        assert!(matches!(parsed, Err(Error::BadRequest(_))));
    }

    let err = PluginManifest::parse(&base("0.1.0", "x.wasm", "bad id")).unwrap_err();
    assert!(matches!(err, Error::BadRequest(_)));

    // 合法清单必须通过
    let ok = PluginManifest::parse(&base("0.1.0", "x.wasm", "good_id-1")).expect("合法清单");
    assert_eq!(ok.permissions.len(), 0);
}

// ---------------------------------------------------------------------------
// 2. 权限门
// ---------------------------------------------------------------------------

#[test]
fn permission_gate_blocks_undeclared_capabilities() {
    let perms = Permissions::from_list(["log"]);
    assert!(check_permission(&perms, "log").is_ok());
    assert!(
        check_permission(&perms, "random_hex").is_ok(),
        "random_hex 不需要权限"
    );

    let err = check_permission(&perms, "kv_get").expect_err("没有 kv 权限");
    assert!(err.contains("kv"), "错误信息要指明缺哪个权限: {err}");
    assert!(err.contains("kv_get"), "错误信息要指明是哪个 op: {err}");

    let err = check_permission(&perms, "http_request").expect_err("没有 http 权限");
    assert!(err.contains("http"));
    let err = check_permission(&perms, "now").expect_err("没有 time 权限");
    assert!(err.contains("time"));

    // 未知 op 不受权限门限制，交给 dispatch 报"未知 op"
    assert!(check_permission(&perms, "no_such_op").is_ok());
    assert!(
        !Permissions::from_list(["kv", "TIME"]).allows("time"),
        "能力名大小写敏感"
    );
}

// ---------------------------------------------------------------------------
// 3. 未加载 / 未知插件
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unknown_plugin_returns_not_found() {
    let env = TestEnv::new("unknown");

    match env.host.call_tool("nope", "any_tool", json!({})) {
        Err(Error::NotFound(msg)) => assert!(msg.contains("nope"), "{msg}"),
        other => panic!("未加载插件应该 NotFound，实际 {other:?}"),
    }
    match env.host.get("nope").await {
        Err(Error::NotFound(_)) => {}
        other => panic!("get 未加载插件应该 NotFound，实际 {other:?}"),
    }
    assert!(env.host.list().await.expect("list").is_empty());
    assert_eq!(env.host.tools().len(), 0, "没有插件就不该有工具");

    // 已安装但工具名不存在 → BadRequest / NotFound 都算合理，但必须是错误
    let info = install_probe(&env, "probe", &["log"], &[("probe", "探针")]).await;
    assert_eq!(info.id, "probe");
    assert!(env
        .host
        .call_tool("probe", "no_such_tool", json!({}))
        .is_err());
    assert!(env.host.call_tool("probe", "probe", json!({})).is_ok());
}

// ---------------------------------------------------------------------------
// 4. WAT 插件端到端
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wat_plugin_runs_through_host_call() {
    let env = TestEnv::new("wat-ok");
    let info = install_probe(&env, "probe", &["log"], &[("probe", "探针工具")]).await;
    assert_eq!(info.status, "loaded", "last_error={:?}", info.last_error);
    assert!(info.enabled);
    assert_eq!(info.tools.len(), 1);
    assert_eq!(info.tools[0].name, "probe");

    let value = env
        .host
        .call_tool("probe", "probe", json!({ "hello": "world" }))
        .expect("插件应该成功");
    assert_eq!(value, json!({ "ok": true }), "返回值要原样穿过 ABI");

    // 走 Tool 适配器
    let registry = env.host.tools();
    assert_eq!(registry.len(), 1, "只有一个插件工具");
    let spec = registry.specs().remove(0);
    assert_eq!(spec.name, "probe");
    assert!(matches!(spec.source, ToolSource::Plugin { .. }));
    let ctx = env.ctx();
    let output = registry
        .call(&ctx, "probe", json!({}))
        .await
        .expect("registry 调用");
    assert!(!output.is_error);
    assert!(output.content.contains("\"ok\""), "{}", output.content);
}

#[tokio::test]
async fn wat_plugin_permission_denied_is_a_tool_error() {
    let env = TestEnv::new("wat-denied");
    // 没声明 log 权限，插件里的 host_call("log") 会被返回 -1
    let info = install_probe(&env, "probe", &[], &[("probe", "探针工具")]).await;
    assert_eq!(info.status, "loaded");

    match env.host.call_tool("probe", "probe", json!({})) {
        Err(Error::Tool(msg)) => {
            assert!(
                msg.contains("denied"),
                "插件返回的 error 文本要带出来: {msg}"
            );
        }
        other => panic!("权限被拒应该是工具错误，实际 {other:?}"),
    }

    // Tool 适配器把这层错误变成 ToolOutput::err，而不是 panic
    let registry = env.host.tools();
    let ctx = env.ctx();
    let output = registry
        .call(&ctx, "probe", json!({}))
        .await
        .expect("不应 panic");
    assert!(output.is_error);
    assert!(output.content.contains("denied"), "{}", output.content);
}

// ---------------------------------------------------------------------------
// 4b. 插件日志落库
// ---------------------------------------------------------------------------

/// 插件调一次 `host_call("log")`，宿主就应该在 `plugin_logs` 里留下一行：
/// 等级归一（`WARN` → `warn`，认不出的 → `info`），消息按字符截到 2000。
#[tokio::test]
async fn log_host_call_persists_a_row() {
    let env = TestEnv::new("wat-log-persist");
    let dir = env.dir.join("src").join("probe");
    std::fs::create_dir_all(&dir).expect("创建插件目录");
    std::fs::write(dir.join("plugin.wasm"), LOG_FORWARD_WAT).expect("写 wasm");
    std::fs::write(
        dir.join("plugin.toml"),
        manifest_text("probe", &["log"], &[("probe", "日志探针")]),
    )
    .expect("写 plugin.toml");
    let info = env.host.install(&dir).await.expect("安装日志探针");
    assert_eq!(info.status, "loaded", "last_error={:?}", info.last_error);
    assert!(env.store.plugin_log_counts(None).await.unwrap().is_empty());

    let value = env
        .host
        .call_tool(
            "probe",
            "probe",
            json!({ "level": "WARN", "message": "kv 写入被拒" }),
        )
        .expect("插件应该成功");
    assert_eq!(value, json!({ "ok": true }));

    let rows = env.store.list_plugin_logs("probe", 10, None).await.unwrap();
    assert_eq!(rows.len(), 1, "一次 log 调用落一行");
    assert_eq!(rows[0].plugin_id, "probe");
    assert_eq!(rows[0].level, "warn", "等级写入时归一");
    assert_eq!(rows[0].message, "kv 写入被拒");
    assert!(rows[0].session_id.is_none(), "宿主还没接回合，不该编造 id");
    assert_eq!(
        env.store
            .plugin_log_counts(None)
            .await
            .unwrap()
            .get("probe"),
        Some(&1)
    );

    // 认不出的等级归 info；超长消息按字符截到 2000。
    let long = "日".repeat(2500);
    env.host
        .call_tool(
            "probe",
            "probe",
            json!({ "level": "fatal", "message": long }),
        )
        .expect("插件应该成功");
    let rows = env.store.list_plugin_logs("probe", 10, None).await.unwrap();
    assert_eq!(rows[0].level, "info", "只认四个等级，其余归 info");
    assert_eq!(rows[0].message.chars().count(), 2000);
}

/// 会话上下文只走宿主侧：`call_tool_in(..., Some("s_demo"))` 落的日志带 session_id，
/// 普通 `call_tool` 仍写 NULL；插件在 `log` 参数里伪造 `session_id` 不被采信。
#[tokio::test]
async fn call_tool_in_attributes_logs_to_the_session() {
    let env = TestEnv::new("wat-log-session");
    let dir = env.dir.join("src").join("probe");
    std::fs::create_dir_all(&dir).expect("创建插件目录");
    std::fs::write(dir.join("plugin.wasm"), LOG_FORWARD_WAT).expect("写 wasm");
    std::fs::write(
        dir.join("plugin.toml"),
        manifest_text("probe", &["log"], &[("probe", "日志探针")]),
    )
    .expect("写 plugin.toml");
    let info = env.host.install(&dir).await.expect("安装日志探针");
    assert_eq!(info.status, "loaded", "last_error={:?}", info.last_error);

    env.host
        .call_tool_in(
            "probe",
            "probe",
            json!({
                "level": "info",
                "message": "会话里的调用",
                // 插件自己塞的 session_id 不该生效：以宿主为准。
                "session_id": "s_forged",
            }),
            Some("s_demo"),
        )
        .expect("带会话的调用应该成功");
    let rows = env.store.list_plugin_logs("probe", 10, None).await.unwrap();
    let with_session = rows
        .iter()
        .find(|row| row.message == "会话里的调用")
        .expect("会话日志已落库");
    assert_eq!(
        with_session.session_id.as_deref(),
        Some("s_demo"),
        "session_id 来自宿主，不是插件参数"
    );

    env.host
        .call_tool(
            "probe",
            "probe",
            json!({ "level": "info", "message": "没有会话的调用" }),
        )
        .expect("普通调用应该成功");
    let rows = env.store.list_plugin_logs("probe", 10, None).await.unwrap();
    let without = rows
        .iter()
        .find(|row| row.message == "没有会话的调用")
        .expect("普通日志已落库");
    assert!(
        without.session_id.is_none(),
        "call_tool 没有会话，必须写 NULL"
    );
    assert_eq!(
        env.store
            .plugin_log_sessions("probe", 20, None)
            .await
            .unwrap()
            .sessions
            .len(),
        1
    );

    // 每次调用结束都要清掉会话，避免串到下一次调用。
    env.host
        .call_tool(
            "probe",
            "probe",
            json!({ "level": "info", "message": "第三次调用" }),
        )
        .expect("第三次调用应该成功");
    let sessions = env
        .store
        .plugin_log_sessions("probe", 20, None)
        .await
        .unwrap()
        .sessions;
    assert_eq!(sessions[0].session_id, "s_demo");
    assert_eq!(sessions[0].total, 1, "后两次调用不该复用 s_demo");
}

// ---------------------------------------------------------------------------
// 5. 启停 / 卸载 / 冲突前缀
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disable_unloads_and_remove_deletes_files() {
    let env = TestEnv::new("lifecycle");
    let source = env.write_wat_plugin("probe", &["log"], &[("probe", "探针工具")]);
    let info = env.host.install(&source).await.expect("install");
    assert_eq!(info.id, "probe");
    assert_eq!(env.host.tools().len(), 1);
    // install 会把目录复制到 plugins_dir/{id}
    let installed = env.plugins_dir.join("probe");
    assert!(
        installed.join("plugin.toml").exists(),
        "install 应该复制清单"
    );

    let disabled = env.host.set_enabled("probe", false).await.expect("禁用");
    assert!(!disabled.enabled);
    assert_eq!(disabled.status, "disabled");
    assert_eq!(env.host.tools().len(), 0, "禁用后不该注册工具");
    assert!(env.host.call_tool("probe", "probe", json!({})).is_err());

    let enabled = env.host.set_enabled("probe", true).await.expect("启用");
    assert!(enabled.enabled);
    assert_eq!(enabled.status, "loaded");
    assert_eq!(env.host.tools().len(), 1);

    env.host.remove("probe").await.expect("卸载");
    assert!(!installed.exists(), "remove 应该删掉插件目录");
    assert!(env.host.list().await.expect("list").is_empty());
    assert_eq!(env.host.tools().len(), 0);
    assert!(matches!(
        env.host.call_tool("probe", "probe", json!({})),
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn scan_reports_broken_plugin_without_crashing() {
    let env = TestEnv::new("broken");
    // 一个坏清单 + 一个正常插件
    let broken = env.plugins_dir.join("broken");
    std::fs::create_dir_all(&broken).expect("建目录");
    std::fs::write(
        broken.join("plugin.toml"),
        "id = \"broken\"\nversion = \"x\"\n",
    )
    .expect("写坏清单");

    let source = env.write_wat_plugin("good", &["log"], &[("probe", "探针工具")]);
    // 直接把 WAT 插件放进 plugins_dir（scan 只扫 plugins_dir/*/plugin.toml）
    let good = env.plugins_dir.join("good");
    copy_dir(&source, &good);

    let plugins = env.host.scan().await.expect("scan");
    assert_eq!(plugins.len(), 2, "坏插件也要出现在列表里: {plugins:?}");
    let broken = plugins
        .iter()
        .find(|p| p.id == "broken")
        .expect("坏插件记录");
    assert_eq!(broken.status, "error");
    assert!(
        broken
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("version")
            || broken
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("plugin.toml"),
        "last_error 要说明原因: {:?}",
        broken.last_error
    );
    let good = plugins.iter().find(|p| p.id == "good").expect("好插件");
    assert_eq!(good.status, "loaded");
    assert_eq!(env.host.tools().len(), 1, "只有好插件的工具可用");
}

/// 插件能读到用户在面板里保存的配置（`[[config]]` → `config_get`）。
#[tokio::test]
async fn plugin_reads_saved_config() {
    let env = TestEnv::new("config");
    let dir = env.dir.join("src").join("cfg");
    std::fs::create_dir_all(&dir).expect("创建插件目录");
    std::fs::write(dir.join("plugin.wasm"), CONFIG_WAT).expect("写 wasm");
    std::fs::write(
        dir.join("plugin.toml"),
        r#"
id = "cfg"
name = "配置探针"
version = "0.1.0"
wasm = "plugin.wasm"

[[tools]]
name = "echo_config"
description = "回显配置"
read_only = true
parameters = { type = "object", properties = {}, required = [] }

[[config]]
key = "greeting"
kind = "string"
default = "hi"

[[config]]
key = "retries"
kind = "number"
default = 3
"#,
    )
    .expect("写 plugin.toml");

    // 安装前先落一份用户配置：装好后加载时应带上
    let manifest = PluginManifest::from_dir(&dir).expect("读清单");
    lumen_plugins::manifest::save_values(
        &env.config.data_dir,
        &manifest,
        &json!({ "greeting": "你好，世界" }),
    )
    .expect("保存配置");

    env.host.install(&dir).await.expect("安装插件");
    let value = env
        .host
        .call_tool("cfg", "echo_config", json!({}))
        .expect("调用插件工具");
    assert_eq!(
        value["greeting"],
        json!("你好，世界"),
        "插件应读到自己保存的配置"
    );
    assert_eq!(value["retries"], json!(3), "未填的项要补默认值");
}

#[tokio::test]
async fn tool_name_conflict_gets_plugin_prefix() {
    let env = TestEnv::new("conflict");
    install_probe(
        &env,
        "probe",
        &["log"],
        &[("hello_greet", "和内置工具重名")],
    )
    .await;

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(DummyTool {
        spec: ToolSpec {
            name: "hello_greet".into(),
            description: "内置的同名工具".into(),
            parameters: json!({ "type": "object", "properties": {} }),
            read_only: true,
            dangerous: false,
            source: ToolSource::Builtin,
        },
    }));
    env.host.register_into(&mut registry);

    assert!(registry.has("hello_greet"), "内置工具保留原名");
    assert!(
        registry.has("probe__hello_greet"),
        "冲突的插件工具要加插件前缀，实际 {:?}",
        registry.names()
    );
    assert_eq!(registry.len(), 2);
    // 前缀版仍然调用到插件本体
    let ctx = env.ctx();
    let output = registry
        .call(&ctx, "probe__hello_greet", json!({}))
        .await
        .expect("调用前缀工具");
    assert!(!output.is_error);

    // 不冲突时保持原名
    let env2 = TestEnv::new("noc-onflict");
    install_probe(&env2, "probe", &["log"], &[("only_tool", "不重名")]).await;
    let mut registry2 = ToolRegistry::new();
    env2.host.register_into(&mut registry2);
    assert!(registry2.has("only_tool"), "{:?}", registry2.names());
}

async fn install_probe(
    env: &TestEnv,
    id: &str,
    permissions: &[&str],
    tools: &[(&str, &str)],
) -> lumen_core::models::PluginInfo {
    let source = env.write_wat_plugin(id, permissions, tools);
    env.host.install(&source).await.expect("安装 WAT 插件")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("建目标目录");
    for entry in std::fs::read_dir(from).expect("读源目录") {
        let entry = entry.expect("目录项");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("文件类型").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("复制文件");
        }
    }
}

/// 只用来占住一个工具名，验证前缀逻辑。
struct DummyTool {
    spec: ToolSpec,
}

#[async_trait::async_trait]
impl Tool for DummyTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn call(&self, _ctx: &ToolContext, _args: serde_json::Value) -> Result<ToolOutput> {
        Ok(ToolOutput::ok("builtin"))
    }
}

// ---------------------------------------------------------------------------
// 6. 真 wasm 冒烟测试（默认忽略）
// ---------------------------------------------------------------------------

/// 用 `plugins/hello/hello.wasm` 跑真插件。
///
/// ```bash
/// scripts/build-plugins.sh hello          # 需要 wasm32-unknown-unknown
/// cargo test -p lumen-plugins --test host -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "需要先 cargo/scripts 构建 plugins/hello/hello.wasm"]
async fn hello_wasm_plugin_end_to_end() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root");
    let plugin_dir = repo.join("plugins/hello");
    if !plugin_dir.join("hello.wasm").exists() {
        eprintln!(
            "跳过：{} 不存在，先跑 scripts/build-plugins.sh hello",
            plugin_dir.join("hello.wasm").display()
        );
        return;
    }

    let env = TestEnv::new("hello-wasm");
    let info = env
        .host
        .install(&plugin_dir)
        .await
        .expect("安装 hello 插件");
    assert_eq!(info.id, "hello");
    assert_eq!(info.status, "loaded", "last_error={:?}", info.last_error);
    assert_eq!(info.tools.len(), 2);

    let greeted = env
        .host
        .call_tool("hello", "hello_greet", json!({ "name": "Lumen" }))
        .expect("hello_greet");
    assert_eq!(greeted["message"], json!("你好，Lumen！"));

    let first = env
        .host
        .call_tool("hello", "hello_counter", json!({}))
        .expect("hello_counter");
    let second = env
        .host
        .call_tool("hello", "hello_counter", json!({}))
        .expect("hello_counter");
    assert_eq!(first["count"], json!(1));
    assert_eq!(second["count"], json!(2));
    assert_eq!(second["previous"], json!(1));

    // 未知工具 → 请求无效（清单里没有这个工具）
    let err = env
        .host
        .call_tool("hello", "nope", json!({}))
        .expect_err("未知工具");
    assert!(matches!(err, Error::BadRequest(_)), "{err:?}");
    assert!(format!("{err}").contains("nope"), "{err}");
}

#[tokio::test]
async fn plugin_below_min_lumen_is_not_loaded() {
    let env = TestEnv::new("min-lumen");
    let dir = env.plugins_dir.join("future");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.wasm"), b"\0asm\x01\0\0\0").unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        "id = \"future\"\nname = \"未来插件\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\nmin_lumen = \"99.0.0\"\n",
    )
    .unwrap();

    let items = env.host.scan().await.unwrap();
    let info = items
        .iter()
        .find(|item| item.id == "future")
        .expect("应被扫描到");
    assert_eq!(info.status, "error");
    let message = info.last_error.clone().unwrap_or_default();
    assert!(message.contains("需要 Lumen ≥ 99.0.0"), "实际：{message}");
}

/// 声明面写错（`kind` 与实际能力不符）要收进 `PluginInfo.warnings`：
/// 插件照样 `loaded`——这是「说得不对」，不是「跑不起来」。
#[tokio::test]
async fn scan_collects_hook_kind_mismatch_as_warning() {
    let env = TestEnv::new("warn-kind");
    let dir = env.plugins_dir.join("polite-gate");
    std::fs::create_dir_all(&dir).expect("建目录");
    std::fs::write(dir.join("plugin.wasm"), PROBE_WAT).expect("写 wasm");
    std::fs::write(
        dir.join("plugin.toml"),
        r#"
id = "polite-gate"
name = "把门写成通知"
version = "0.1.0"
wasm = "plugin.wasm"

[[tools]]
name = "probe"
description = "探针工具"
read_only = true
parameters = { type = "object", properties = {}, required = [] }

# 声明成 notify，但 tool.before 是 gate：宿主会采纳它的 deny。
[[hooks]]
name = "tool.before"
description = "想拦工具调用，却把自己写成了通知"
kind = "notify"
"#,
    )
    .expect("写清单");

    let plugins = env.host.scan().await.expect("scan");
    let info = plugins
        .iter()
        .find(|item| item.id == "polite-gate")
        .expect("应被扫描到");
    assert_eq!(info.status, "loaded", "声明写错不影响加载: {info:?}");
    assert!(
        info.warnings
            .iter()
            .any(|warning| warning.contains("tool.before")
                && warning.contains("notify")
                && warning.contains("gate")),
        "warnings 里要有 kind 不符的说明: {:?}",
        info.warnings
    );

    // 重读也要有：`warnings` 不落库，靠 list() 现算，不能只在 scan 的返回值里出现一次。
    let listed = env.host.list().await.expect("list");
    let again = listed
        .iter()
        .find(|item| item.id == "polite-gate")
        .expect("list 里也要有");
    assert_eq!(again.warnings, info.warnings, "list() 要重算出同一份告警");
}

/// `reads` 里写了白名单外的字段：告警要指名道姓，插件仍然是 `loaded`（运行时按读不到处理）。
#[tokio::test]
async fn scan_collects_unknown_reads_field_as_warning() {
    let env = TestEnv::new("warn-reads");
    let dir = env.plugins_dir.join("greedy-reader");
    std::fs::create_dir_all(&dir).expect("建目录");
    std::fs::write(dir.join("plugin.wasm"), PROBE_WAT).expect("写 wasm");
    std::fs::write(
        dir.join("plugin.toml"),
        r#"
id = "greedy-reader"
name = "多读了一个字段"
version = "0.1.0"
wasm = "plugin.wasm"

[[tools]]
name = "probe"
description = "探针工具"
read_only = true
parameters = { type = "object", properties = {}, required = [] }

# tool.secret 不在钩子字段白名单里，运行时会被静默裁掉。
[[hooks]]
name = "tool.before"
description = "想读一个不存在的字段"
reads = ["tool.name", "tool.secret"]
"#,
    )
    .expect("写清单");

    let plugins = env.host.scan().await.expect("scan");
    let info = plugins
        .iter()
        .find(|item| item.id == "greedy-reader")
        .expect("应被扫描到");
    assert_eq!(info.status, "loaded", "白名单外字段不挡加载: {info:?}");
    assert!(
        info.warnings
            .iter()
            .any(|warning| warning.contains("tool.secret") && warning.contains("reads")),
        "warnings 里要指出是哪个字段越界: {:?}",
        info.warnings
    );
    // 写对的那个字段不该被顺带点名。
    assert!(
        !info
            .warnings
            .iter()
            .any(|warning| warning.contains("`tool.name`")),
        "合法字段不该告警: {:?}",
        info.warnings
    );
}

#[tokio::test]
async fn trap_reports_which_kind_of_failure() {
    let env = TestEnv::new("trap-kind");
    let dir = env.dir.join("src").join("trapdemo");
    std::fs::create_dir_all(&dir).expect("创建插件目录");
    std::fs::write(dir.join("plugin.wasm"), TRAP_WAT).expect("写 wasm");
    std::fs::write(
        dir.join("plugin.toml"),
        manifest_text("trapdemo", &[], &[("boom", "故意 unreachable 的探针")]),
    )
    .expect("写 plugin.toml");
    env.host.install(&dir).await.expect("安装 trap 插件");

    let error = env
        .host
        .call_tool("trapdemo", "boom", serde_json::json!({}))
        .expect_err("unreachable 必须失败");
    let text = error.to_string();
    assert!(
        text.contains("unreachable"),
        "文案没有点出 unreachable：{text}"
    );
    assert!(
        text.contains("[trap: UnreachableCodeReached]"),
        "文案没有带上 trap 码：{text}"
    );

    // 清单上要留下「上一次挂在哪」：kind 区分 trap / panic，detail 带原因。
    let info = env.host.get("trapdemo").await.expect("插件记录还在");
    let crash = info.last_crash.expect("trap 之后应当留下崩溃记录");
    assert_eq!(crash.kind, "trap");
    // 「哪一次调用挂了」也要留下：只说「插件坏了」用户没法自查。
    assert_eq!(crash.op, "boom", "崩溃记录没写是哪个操作");
    assert!(crash.args_preview.is_some(), "崩溃记录没留参数摘要");
    assert!(
        crash.detail.contains("unreachable"),
        "崩溃记录没写清原因：{}",
        crash.detail
    );
    assert!(!crash.at.is_empty(), "崩溃记录没有时间");

    // 重载后是新实例，旧崩溃不该继续挂在清单上。
    let _ = env.host.reload().await.expect("重载");
    let fresh = env.host.get("trapdemo").await.expect("插件记录");
    assert!(fresh.last_crash.is_none(), "重载后不该还留着旧崩溃");
}
