//! 插件页面动作（`PluginHost::call_page_action`）的集成测试。
//!
//! 覆盖四条边界：
//!
//! 1. 页面没声明动作 → `BadRequest`，请求根本到不了 wasm；
//! 2. 动作指向不存在的工具 → 清单硬错误；非只读工具没写进 `confirm` 也是硬错误；
//! 3. 只读动作：走真实的 `lumen_invoke` 链路，返回 `ToolOutput` 文本 + `display`；
//! 4. 非只读动作：宿主层不做确认，`call_page_action` 一律 `BadRequest`（确认在 API 层）。
//!
//! 夹具与 `tests/host.rs` 同构：临时目录 + 真 `Store` + 手写 WAT 插件。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use lumen_core::config::AppConfig;
use lumen_core::{Error, Result};
use lumen_plugins::manifest::PluginManifest;
use lumen_plugins::PluginHost;
use lumen_store::Store;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

struct TestEnv {
    dir: PathBuf,
    host: Arc<PluginHost>,
}

impl TestEnv {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lumen-page-actions-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::new(store, config).expect("构造 PluginHost");
        Self { dir, host }
    }

    /// 写一个 WAT 插件（清单带 `[[pages]]`），返回源目录。
    fn write_page_plugin(
        &self,
        id: &str,
        tools: &[(&str, bool)],
        actions: &[&str],
        confirm: &[&str],
    ) -> PathBuf {
        let dir = self.dir.join("src").join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), PROBE_WAT).expect("写 wasm");
        std::fs::write(dir.join("page.html"), "<!doctype html><title>t</title>").expect("写页面");
        std::fs::write(
            dir.join("plugin.toml"),
            manifest_text(id, tools, actions, confirm),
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

fn manifest_text(id: &str, tools: &[(&str, bool)], actions: &[&str], confirm: &[&str]) -> String {
    let mut text = String::new();
    text.push_str(&format!("id = \"{id}\"\n"));
    text.push_str(&format!("name = \"{id} 页面探针\"\n"));
    text.push_str("version = \"0.1.0\"\n");
    text.push_str("wasm = \"plugin.wasm\"\n");
    text.push_str("permissions = [\"log\"]\n");
    for (name, read_only) in tools {
        text.push_str("\n[[tools]]\n");
        text.push_str(&format!("name = \"{name}\"\n"));
        text.push_str(&format!("description = \"{name} 描述\"\n"));
        text.push_str(&format!("read_only = {read_only}\n"));
        text.push_str("dangerous = false\n");
        text.push_str("parameters = { type = \"object\", properties = {}, required = [] }\n");
    }
    let actions = actions
        .iter()
        .map(|action| format!("\"{action}\""))
        .collect::<Vec<_>>()
        .join(", ");
    text.push_str("\n[[pages]]\n");
    text.push_str("name = \"overview\"\n");
    text.push_str("title = \"概览\"\n");
    text.push_str("entry = \"page.html\"\n");
    text.push_str(&format!("actions = [{actions}]\n"));
    if !confirm.is_empty() {
        let confirm = confirm
            .iter()
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!("confirm = [{confirm}]\n"));
    }
    text
}

/// 最小可用插件：`lumen_invoke` 里调一次 `host_call("log")`，成功回 `{"ok":true}`，
/// 失败回 `{"error":"denied"}`（内存布局同 `tests/host.rs`）。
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

fn bad_request_message(err: Error) -> String {
    match err {
        Error::BadRequest(message) => message,
        other => panic!("应该是 BadRequest，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 1. 页面没声明动作
// ---------------------------------------------------------------------------

#[tokio::test]
async fn undeclared_page_action_is_rejected() {
    let env = TestEnv::new("undeclared");
    let source = env.write_page_plugin("hello", &[("hello_greet", true)], &[], &[]);
    env.host.install(&source).await.expect("安装页面插件");

    // 工具声明了、但页面没把它列进 actions：同样拒绝。
    let err = env
        .host
        .call_page_action("hello", "overview", "hello_greet", json!({}), None)
        .expect_err("未声明的动作必须被拒");
    let message = bad_request_message(err);
    assert!(
        message.contains("页面 `overview` 没有声明动作 `hello_greet`"),
        "错误文案要指名页面与动作：{message}"
    );

    // 页面名也会被校验：不存在的页面没有动作表。
    let err = env
        .host
        .call_page_action("hello", "nope", "hello_greet", json!({}), None)
        .expect_err("不存在的页面必须被拒");
    let message = bad_request_message(err);
    assert!(
        message.contains("没有页面 `nope`"),
        "错误文案要指名页面：{message}"
    );
}

// ---------------------------------------------------------------------------
// 2. 动作必须存在；非只读动作必须写进 confirm
// ---------------------------------------------------------------------------

#[test]
fn mutating_page_action_requires_confirm_entry() {
    // `hello_write` 存在，但 `read_only = false` 且没写进 confirm：清单硬错误。
    let text = manifest_text("hello", &[("hello_write", false)], &["hello_write"], &[]);
    let message = bad_request_message(PluginManifest::parse(&text).expect_err("可写动作必须确认"));
    assert!(
        message.contains("页面 `overview` 的动作 `hello_write` 会改动机器，必须同时写进 confirm"),
        "错误文案要直说缺什么：{message}"
    );

    // 写进 confirm 之后清单通过，confirm 原样保留。
    let text = manifest_text(
        "hello",
        &[("hello_write", false), ("hello_greet", true)],
        &["hello_write", "hello_greet"],
        &["hello_write"],
    );
    let manifest = PluginManifest::parse(&text).expect("非只读动作 + confirm 是合法清单");
    assert_eq!(manifest.pages[0].confirm, vec!["hello_write".to_string()]);
    assert_eq!(
        manifest.pages[0].actions,
        vec!["hello_write".to_string(), "hello_greet".to_string()]
    );

    // confirm 只能收紧 actions：不在 actions 里的条目没有意义。
    let text = manifest_text(
        "hello",
        &[("hello_greet", true), ("hello_write", false)],
        &["hello_greet"],
        &["hello_write"],
    );
    let message = bad_request_message(PluginManifest::parse(&text).expect_err("confirm 越界"));
    assert!(
        message.contains("confirm 条目 `hello_write` 不在 actions 里"),
        "错误文案要指认越界条目：{message}"
    );

    // 根本不是本插件的工具。
    let text = manifest_text("hello", &[("hello_greet", true)], &["hello_nope"], &[]);
    let message = bad_request_message(PluginManifest::parse(&text).expect_err("未知工具必须被拒"));
    assert!(
        message.contains("动作 `hello_nope` 不存在"),
        "错误文案要能直接读懂：{message}"
    );

    // 同一个动作不能写两遍（上限 8 由 MAX_PAGE_ACTIONS 卡，重复单独报）。
    let text = manifest_text(
        "hello",
        &[("hello_greet", true)],
        &["hello_greet", "hello_greet"],
        &[],
    );
    let message = bad_request_message(PluginManifest::parse(&text).expect_err("重复动作必须被拒"));
    assert!(message.contains("的动作 `hello_greet` 重复"), "{message}");

    // 只读工具 + 已声明：清单必须通过，且不需要 confirm。
    let text = manifest_text("hello", &[("hello_greet", true)], &["hello_greet"], &[]);
    let manifest = PluginManifest::parse(&text).expect("合法页面动作");
    assert_eq!(manifest.pages[0].actions, vec!["hello_greet".to_string()]);
    assert!(manifest.pages[0].confirm.is_empty());
}

/// 宿主层不做确认：即使清单写了 confirm，`call_page_action` 也只回「需要确认」；
/// 真正的执行走 `call_page_action_confirmed`（API 层拿到用户确认后才会调）。
#[tokio::test]
async fn mutating_page_action_needs_host_confirmation() -> Result<()> {
    let env = TestEnv::new("mutating");
    let source = env.write_page_plugin(
        "hello",
        &[("hello_write", false)],
        &["hello_write"],
        &["hello_write"],
    );
    env.host.install(&source).await.expect("安装页面插件");

    let err = env
        .host
        .call_page_action("hello", "overview", "hello_write", json!({}), None)
        .expect_err("非只读动作不能直接执行");
    let message = bad_request_message(err);
    assert!(
        message.contains("需要确认"),
        "宿主层要把确认责任交给 API 层：{message}"
    );

    let output = env
        .host
        .call_page_action_confirmed("hello", "overview", "hello_write", json!({}), None)
        .expect("已确认的动作应该执行");
    assert!(!output.is_error, "探针正常返回：{output:?}");
    assert_eq!(output.display, Some(json!({ "ok": true })));
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. 正常动作
// ---------------------------------------------------------------------------

#[tokio::test]
async fn declared_read_only_action_returns_tool_output() -> Result<()> {
    let env = TestEnv::new("declared");
    let source = env.write_page_plugin(
        "hello",
        &[("hello_greet", true), ("hello_counter", false)],
        &["hello_greet"],
        &[],
    );
    env.host.install(&source).await.expect("安装页面插件");

    let output = env
        .host
        .call_page_action(
            "hello",
            "overview",
            "hello_greet",
            json!({ "name": "Lumen" }),
            Some("sess-page"),
        )
        .expect("合法动作应该执行成功");
    assert!(!output.is_error, "探针正常返回时不是错误：{output:?}");
    assert!(
        output.content.contains("\"ok\": true"),
        "content 是工具返回值的 JSON 文本：{}",
        output.content
    );
    assert_eq!(
        output.display,
        Some(json!({ "ok": true })),
        "display 保留结构化返回值"
    );

    // 同页里未声明的可写工具仍然进不来（这次是运行期动作表拒绝）。
    let err = env
        .host
        .call_page_action("hello", "overview", "hello_counter", json!({}), None)
        .expect_err("可写工具不能当页面动作");
    assert!(bad_request_message(err).contains("没有声明动作 `hello_counter`"));

    Ok(())
}
