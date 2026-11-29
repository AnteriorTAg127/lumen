//! 插件钩子的集成测试。
//!
//! 全部用 WAT 写插件（wasmi 的 `Module::new` 自带 wat 支持），不需要先跑构建脚本。
//! 覆盖：
//!
//! 1. `tool.before` 返回 `deny` → 拦下调用，文案是 `被插件 <id> 拒绝：<reason>`；
//! 2. 返回 `allow` → 放行；
//! 3. 返回非法 JSON / 缺 `action` / 未知 `action` → **视为放行**（失败即放行）；
//! 4. 清单校验：未知钩子名、重复、超过 `MAX_HOOKS`；
//! 5. 顺序：两个插件都 deny 时取 id 字典序小的那个，后面的不再调用；
//! 6. `tool.after` 的返回值被忽略、报错也不影响调用方；
//! 7. `args` 契约（`hook` / `tool` / `arguments` / `sessionId` / `result.preview`）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use lumen_core::config::AppConfig;
use lumen_plugins::hooks::{after_payload, before_payload};
use lumen_plugins::manifest::PluginManifest;
use lumen_plugins::{current_host, run_tool_after, run_tool_before, PluginHost};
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
            "lumen-plugin-hooks-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::new(store, config).expect("构造 PluginHost");
        Self { dir, host }
    }

    /// 往宿主插件目录写一个钩子插件并扫描加载。
    fn install_hook(&self, id: &str, hooks: &[&str], wat: &str) {
        let dir = self.host.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), wat).expect("写 wasm");
        std::fs::write(dir.join("plugin.toml"), hook_manifest(id, hooks)).expect("写清单");
    }

    async fn scan(&self) {
        self.host.scan().await.expect("扫描插件目录");
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 只有钩子、没有工具的清单。
fn hook_manifest(id: &str, hooks: &[&str]) -> String {
    let mut text = format!(
        "id = \"{id}\"\nname = \"{id} 钩子\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n"
    );
    for hook in hooks {
        text.push_str("\n[[hooks]]\n");
        text.push_str(&format!("name = \"{hook}\"\n"));
    }
    text
}

/// 生成一个「`lumen_invoke` 一律返回同一段文本」的 WAT 插件。
fn reply_wat(reply: &str) -> String {
    let bytes = reply.as_bytes();
    let data: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 2048) "{data}")
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.extend_i32_u (i32.const {})))))"#,
        bytes.len()
    )
}

/// 把宿主写进 guest 的 `args` 原样回传：用来验证 `args` 契约。
const ECHO_WAT: &str = r#"
(module
  (memory (export "memory") 2)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param $op_ptr i32) (param $op_len i32)
                                (param $args_ptr i32) (param $args_len i32) (result i64)
    (i64.or
      (i64.shl (i64.extend_i32_u (local.get $args_ptr)) (i64.const 32))
      (i64.extend_i32_u (local.get $args_len)))))
"#;

fn deny(reason: &str) -> String {
    reply_wat(&json!({ "action": "deny", "reason": reason }).to_string())
}

/// `{"action":"allow"}` 的 WAT 版本。
fn allow_wat() -> String {
    reply_wat(r#"{"action":"allow"}"#)
}

// ---------------------------------------------------------------------------
// tool.before：deny / allow / 非法
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deny_blocks_the_call_with_plugin_id_and_reason() {
    let env = TestEnv::new("deny");
    env.install_hook("guard", &["tool.before"], &deny("不许写这个目录"));
    env.scan().await;

    let args = json!({ "path": "secrets/key.txt", "content": "x" });
    let outcome = run_tool_before(&env.host, "fs_write", &args, "s_1").await;

    assert!(!outcome.allowed, "deny 应当拦下调用");
    assert_eq!(outcome.denied_by.as_deref(), Some("guard"));
    assert_eq!(outcome.reason.as_deref(), Some("不许写这个目录"));
    assert_eq!(outcome.message(), "被插件 guard 拒绝：不许写这个目录");
}

#[tokio::test]
async fn allow_lets_the_call_through() {
    let env = TestEnv::new("allow");
    env.install_hook("observer", &["tool.before"], &allow_wat());
    env.scan().await;

    let outcome = run_tool_before(&env.host, "fs_read", &json!({ "path": "a.md" }), "s_1").await;
    assert!(outcome.allowed);
    assert!(outcome.denied_by.is_none());
    assert!(outcome.reason.is_none());
}

#[tokio::test]
async fn invalid_json_is_treated_as_allow() {
    let env = TestEnv::new("invalid");
    env.install_hook("broken", &["tool.before"], &reply_wat("not-json"));
    env.scan().await;

    let outcome = run_tool_before(&env.host, "fs_read", &json!({}), "s_1").await;
    assert!(outcome.allowed, "非法 JSON 必须放行，不能阻断用户操作");
}

#[tokio::test]
async fn unknown_or_missing_action_is_treated_as_allow() {
    let env = TestEnv::new("weird");
    env.install_hook("weird", &["tool.before"], &reply_wat(r#"{"ok":true}"#));
    env.scan().await;
    assert!(
        run_tool_before(&env.host, "fs_read", &json!({}), "s_1")
            .await
            .allowed
    );

    // 换成未知 action，同一个插件重装一遍
    std::fs::write(
        env.host.plugins_dir().join("weird/plugin.wasm"),
        reply_wat(r#"{"action":"block"}"#),
    )
    .unwrap();
    env.scan().await;
    assert!(
        run_tool_before(&env.host, "fs_read", &json!({}), "s_1")
            .await
            .allowed,
        "未知 action 不属于契约，按放行处理"
    );
}

#[tokio::test]
async fn deny_without_reason_keeps_message_short() {
    let env = TestEnv::new("noreason");
    env.install_hook("mute", &["tool.before"], &reply_wat(r#"{"action":"deny"}"#));
    env.scan().await;

    let outcome = run_tool_before(&env.host, "shell", &json!({}), "s_1").await;
    assert!(!outcome.allowed);
    assert!(outcome.reason.is_none());
    assert_eq!(outcome.message(), "被插件 mute 拒绝");
}

// ---------------------------------------------------------------------------
// 顺序与短路
// ---------------------------------------------------------------------------

#[tokio::test]
async fn first_deny_by_plugin_id_order_wins() {
    let env = TestEnv::new("order");
    // 故意先装 z 再装 a：宿主按 id 字典序回调，a 先说话。
    env.install_hook("zhook", &["tool.before"], &deny("z 说不"));
    env.install_hook("ahook", &["tool.before"], &deny("a 说不"));
    env.scan().await;

    assert_eq!(
        env.host.hook_subscribers("tool.before"),
        vec!["ahook".to_string(), "zhook".to_string()]
    );

    let outcome = run_tool_before(&env.host, "fs_write", &json!({}), "s_1").await;
    assert!(!outcome.allowed);
    assert_eq!(outcome.denied_by.as_deref(), Some("ahook"));
    assert_eq!(outcome.reason.as_deref(), Some("a 说不"));
}

#[tokio::test]
async fn allow_then_deny_still_blocks() {
    let env = TestEnv::new("mixed");
    env.install_hook("ahook", &["tool.before"], &allow_wat());
    env.install_hook("zhook", &["tool.before"], &deny("后面那个不许"));
    env.scan().await;

    let outcome = run_tool_before(&env.host, "fs_write", &json!({}), "s_1").await;
    assert!(!outcome.allowed);
    assert_eq!(outcome.denied_by.as_deref(), Some("zhook"));
}

#[tokio::test]
async fn after_only_subscribers_do_not_gate_the_call() {
    let env = TestEnv::new("afteronly");
    env.install_hook("tail", &["tool.after"], &deny("after 不该拦"));
    env.scan().await;

    assert!(env.host.hook_subscribers("tool.before").is_empty());
    let outcome = run_tool_before(&env.host, "fs_write", &json!({}), "s_1").await;
    assert!(outcome.allowed, "tool.after 的返回值必须被忽略");
}

// ---------------------------------------------------------------------------
// tool.after
// ---------------------------------------------------------------------------

#[tokio::test]
async fn after_hook_errors_are_swallowed() {
    let env = TestEnv::new("aftererr");
    env.install_hook(
        "trailer",
        &["tool.after"],
        &reply_wat(r#"{"error":"boom"}"#),
    );
    env.scan().await;

    // 不 panic、不返回错误就够：调用方 fire-and-forget 不在乎结果。
    run_tool_after(&env.host, "fs_read", &json!({}), "s_1", false, "ok").await;
    run_tool_after(&env.host, "fs_read", &json!({}), "s_1", true, "boom").await;
}

#[tokio::test]
async fn host_rejects_hook_a_plugin_did_not_declare() {
    let env = TestEnv::new("undeclared");
    env.install_hook("onlybefore", &["tool.before"], &allow_wat());
    env.scan().await;

    match env.host.call_hook("onlybefore", "tool.after", json!({})) {
        Ok(value) => panic!("未声明的钩子不该调通：{value}"),
        Err(err) => {
            let text = err.to_string();
            assert!(text.contains("没有声明钩子 `tool.after`"), "{text}");
            assert!(text.contains("已声明：tool.before"), "{text}");
        }
    }
}

// ---------------------------------------------------------------------------
// args 契约
// ---------------------------------------------------------------------------

#[tokio::test]
async fn args_carry_hook_tool_arguments_session_and_result() {
    let env = TestEnv::new("args");
    env.install_hook("echo", &["tool.before", "tool.after"], ECHO_WAT);
    env.scan().await;

    let arguments = json!({ "path": "a.md", "content": "hi" });
    let before = before_payload("fs_write", &arguments, "s_42");
    let echoed = env
        .host
        .call_hook("echo", "tool.before", before.clone())
        .expect("echo 插件回传 args");
    assert_eq!(echoed, before, "宿主写进去的 args 就是契约里的 JSON");
    assert_eq!(echoed["hook"], json!("tool.before"));
    assert_eq!(echoed["tool"], json!("fs_write"));
    assert_eq!(echoed["sessionId"], json!("s_42"));
    assert_eq!(echoed["arguments"], arguments);

    let preview: String = "🦀".repeat(300);
    let after = after_payload("fs_write", &arguments, "s_42", true, &preview);
    assert_eq!(after["hook"], json!("tool.after"));
    assert_eq!(after["result"]["isError"], json!(true));
    assert_eq!(
        after["result"]["preview"].as_str().unwrap().chars().count(),
        200,
        "预览按字符截断到 200，不能被切坏"
    );

    let echoed = env
        .host
        .call_hook("echo", "tool.after", after.clone())
        .unwrap();
    assert_eq!(echoed, after);
}

// ---------------------------------------------------------------------------
// 清单校验
// ---------------------------------------------------------------------------

fn parse_error(text: &str) -> String {
    match PluginManifest::parse(text) {
        Ok(_) => panic!("清单本该被拒绝"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn manifest_rejects_unknown_hook_name() {
    let text = hook_manifest("bad", &["tool.middle"]);
    let err = parse_error(&text);
    assert!(
        err.contains("不支持的钩子 `tool.middle`；可用 tool.before / tool.after"),
        "{err}"
    );
}

#[test]
fn manifest_rejects_duplicate_hooks() {
    let text = hook_manifest("dup", &["tool.before", "tool.before"]);
    let err = parse_error(&text);
    assert!(err.contains("钩子 `tool.before` 重复声明"), "{err}");
}

#[test]
fn manifest_rejects_too_many_hooks() {
    // 白名单只有两个名字，超限测试得靠重复绕过查重顺序：先撞上限，再撞重复。
    let text = hook_manifest(
        "many",
        &[
            "tool.before",
            "tool.before",
            "tool.before",
            "tool.before",
            "tool.before",
        ],
    );
    let err = parse_error(&text);
    assert!(err.contains("超过上限 4"), "{err}");
}

#[test]
fn manifest_accepts_both_hooks() {
    let text = hook_manifest("ok", &["tool.before", "tool.after"]);
    let manifest = PluginManifest::parse(&text).expect("合法的钩子声明");
    assert_eq!(manifest.hook_names(), vec!["tool.before", "tool.after"]);
    assert!(manifest.hook_subscribed("tool.before"));
    assert!(!manifest.hook_subscribed("tool.middle"));
}

// ---------------------------------------------------------------------------
// 宿主登记
// ---------------------------------------------------------------------------

#[tokio::test]
async fn new_host_is_reachable_for_turn_side_hooks() {
    let env = TestEnv::new("current");
    let current = current_host().expect("PluginHost::new 会登记当前宿主");
    assert!(
        Arc::ptr_eq(&current, &env.host),
        "刚构造的宿主应当就是 current_host()"
    );
    assert!(Path::new(env.host.plugins_dir()).exists());
}

/// 未装任何钩子插件时，钩子层面完全不介入。
#[tokio::test]
async fn no_subscribers_means_allow() {
    let env = TestEnv::new("empty");
    let outcome = run_tool_before(&env.host, "fs_write", &json!({}), "s_1").await;
    assert!(outcome.allowed);
    assert_eq!(outcome, lumen_plugins::HookOutcome::allow());
    let value: Value = json!({});
    run_tool_after(&env.host, "fs_write", &value, "s_1", false, "").await;
}
