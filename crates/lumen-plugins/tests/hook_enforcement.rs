//! `reads` / `writes` 的运行时约束（「声明即边界」）集成测试。
//!
//! 覆盖：
//!
//! 1. 声明了非空 `reads` → 插件只收到声明过的顶层键（外加 `hook` / `sessionId`）；
//! 2. 没声明 `reads` → 照旧收到全量载荷（0.35 之前的清单不能因此变哑）；
//! 3. 未知字段、这个点读不到的字段、写字段混进 `reads` → 一律忽略，只剩上下文；
//! 4. `turn.before` 没声明 `writes = ["turn.note"]` → note 被丢弃；
//! 5. 声明了 `turn.note` → note 生效；
//! 6. 裁剪不改变 gate 语义：`tool.before` 仍能按声明过的字段拒绝调用。
//!
//! 插件怎么把「它实际收到的载荷」交出来？宿主把 args 写在 `lumen_alloc` 返回的
//! 缓冲区里，插件用 `kv_set` 把 `{"key":"capture","value":<收到的载荷>}` 写回
//! 插件 KV，测试再从 `plugin_kv` 里读出来逐字段断言——比「在 Rust 里重复一遍
//! 裁剪逻辑」可信得多。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use lumen_core::config::AppConfig;
use lumen_plugins::hooks::filter_payload;
use lumen_plugins::{collect_turn_notes, run_tool_before, HookPoint, PluginHost};
use lumen_store::Store;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

const CAPTURE_KEY: &str = "capture";

struct TestEnv {
    dir: PathBuf,
    host: Arc<PluginHost>,
    store: Store,
}

impl TestEnv {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lumen-hook-enforce-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::new(store.clone(), config).expect("构造 PluginHost");
        Self { dir, host, store }
    }

    /// 装一个只有一个钩子的插件：`body` 是 `[[hooks]]` 表里 `name` 之后的字段。
    fn install(&self, id: &str, hook: &str, body: &str, wat: &str) {
        let dir = self.host.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), wat).expect("写 wasm");
        let manifest = format!(
            "id = \"{id}\"\nname = \"{id} 回显\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n\
             permissions = [\"kv\"]\n\n[[hooks]]\nname = \"{hook}\"\n{body}"
        );
        std::fs::write(dir.join("plugin.toml"), manifest).expect("写清单");
    }

    async fn scan(&self) {
        self.host.scan().await.expect("扫描插件目录");
    }

    /// 取回插件通过 `kv_set` 交出来的那份载荷。
    async fn captured(&self, id: &str) -> Value {
        let raw = self
            .store
            .plugin_kv_get(id, CAPTURE_KEY)
            .await
            .expect("读插件 KV")
            .expect("插件没有把收到的载荷写回 KV");
        serde_json::from_str(&raw).expect("回写的载荷不是 JSON")
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// ---------------------------------------------------------------------------
// WAT：把收到的 args 包成 `{"key":"capture","value":…}` 写进插件 KV
// ---------------------------------------------------------------------------

/// `{"key":"capture","value":` 的长度（25 字节），WAT 里直接写死偏移。
/// 这段前缀后面紧跟宿主写进 guest 的原始 args，再补一个 `}`：整体仍是合法 JSON，
/// 所以 `value` 就是插件实际看到的那份载荷对象，不需要任何转义。
const WRAPPER_AT: usize = 16384;
const WRAPPER_LEN: usize = 25;

fn capture_wat() -> String {
    let value_at = WRAPPER_AT + WRAPPER_LEN;
    format!(
        r#"(module
  (import "lumen" "host_call" (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 2)
  (data (i32.const 1024) "kv_set")
  (data (i32.const 2048) "{{\"action\":\"allow\"}}")
  (data (i32.const {WRAPPER_AT}) "{{\"key\":\"capture\",\"value\":")
  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param $op i32) (param $op_len i32)
                                (param $args i32) (param $len i32) (result i64)
    (local $i i32)
    (block $done
      (loop $copy
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (i32.store8
          (i32.add (i32.const {value_at}) (local.get $i))
          (i32.load8_u (i32.add (local.get $args) (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $copy)))
    (i32.store8 (i32.add (i32.const {value_at}) (local.get $len)) (i32.const 125))
    (drop (call $host_call
      (i32.const 1024) (i32.const 6)
      (i32.const {WRAPPER_AT}) (i32.add (i32.const {args_end}) (local.get $len))
      (i32.const 32768) (i32.const 256)))
    (i64.or (i64.shl (i64.const 2048) (i64.const 32)) (i64.const 18))))"#,
        args_end = WRAPPER_LEN + 1
    )
}

/// 回固定文本（`deny` / `allow` / `note` 都用它）。
fn reply_wat(reply: &str) -> String {
    let bytes = reply.as_bytes();
    let data: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 2048) "{data}")
  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.extend_i32_u (i32.const {})))))"#,
        bytes.len()
    )
}

fn note_wat(note: &str) -> String {
    reply_wat(&json!({ "action": "allow", "note": note }).to_string())
}

// ---------------------------------------------------------------------------
// reads：载荷裁剪
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reads_trim_the_payload_to_declared_fields() {
    let env = TestEnv::new("trim");
    env.install(
        "recorder",
        "tool.before",
        "reads = [\"tool.name\"]\n",
        &capture_wat(),
    );
    env.scan().await;

    let args = json!({ "path": "a.txt", "content": "不该给插件看的内容" });
    let outcome = run_tool_before(&env.host, "fs_write", &args, "s_1").await;
    assert!(outcome.allowed, "回显插件返回 allow，调用应放行");

    assert_eq!(
        env.captured("recorder").await,
        json!({ "hook": "tool.before", "tool": "fs_write", "sessionId": "s_1" }),
        "只声明了 tool.name，插件就只能收到工具名与宿主注入的上下文"
    );
}

#[tokio::test]
async fn undeclared_reads_still_get_the_full_payload() {
    let env = TestEnv::new("full");
    env.install("recorder", "tool.before", "", &capture_wat());
    env.scan().await;

    let args = json!({ "path": "a.txt" });
    let _ = run_tool_before(&env.host, "fs_read", &args, "s_2").await;

    assert_eq!(
        env.captured("recorder").await,
        json!({
            "hook": "tool.before",
            "tool": "fs_read",
            "arguments": { "path": "a.txt" },
            "sessionId": "s_2",
        }),
        "没写 reads 的老清单继续收全量，否则升级会把它们弄哑"
    );
}

#[tokio::test]
async fn unknown_or_unreadable_declarations_are_ignored() {
    let env = TestEnv::new("ignore");
    // `turn.note` 是写字段、`tool.result` 在 tool.before 读不到、`tool.nope` 根本不存在。
    env.install(
        "recorder",
        "tool.before",
        "reads = [\"turn.note\", \"tool.result\", \"tool.nope\"]\n",
        &capture_wat(),
    );
    env.scan().await;

    let args = json!({ "path": "a.txt", "content": "x" });
    let _ = run_tool_before(&env.host, "fs_write", &args, "s_3").await;

    assert_eq!(
        env.captured("recorder").await,
        json!({ "hook": "tool.before", "sessionId": "s_3" }),
        "声明全都不作数时，插件仍应拿到 hook / sessionId，其余一概不给"
    );
}

#[test]
fn filter_payload_keeps_context_and_drops_the_rest() {
    let payload = json!({
        "hook": "tool.after",
        "tool": "fs_read",
        "arguments": { "path": "a.txt" },
        "result": { "isError": false, "preview": "hi" },
        "sessionId": "s_4",
    });

    // 空声明 → 原样返回（老清单）。
    let none: Vec<String> = Vec::new();
    assert_eq!(
        filter_payload(HookPoint::ToolAfter, &none, &payload),
        payload
    );

    // 合法但这一点读不到（`turn.text`）与非字段字符串都被忽略。
    let declared = vec![
        "tool.name".to_string(),
        "turn.text".to_string(),
        "nonsense".to_string(),
    ];
    assert_eq!(
        filter_payload(HookPoint::ToolAfter, &declared, &payload),
        json!({ "hook": "tool.after", "tool": "fs_read", "sessionId": "s_4" })
    );

    // 声明 `session.id` 不会把 `hook` 挤掉，也不会重复。
    let declared = vec!["session.id".to_string(), "session.id".to_string()];
    assert_eq!(
        filter_payload(HookPoint::ToolAfter, &declared, &payload),
        json!({ "hook": "tool.after", "sessionId": "s_4" })
    );

    // `tool.result` 在 tool.after 可读。
    let declared = vec!["tool.result".to_string()];
    assert_eq!(
        filter_payload(HookPoint::ToolAfter, &declared, &payload),
        json!({
            "hook": "tool.after",
            "result": { "isError": false, "preview": "hi" },
            "sessionId": "s_4",
        })
    );
}

#[tokio::test]
async fn gate_still_works_while_payload_is_trimmed() {
    let env = TestEnv::new("gate");
    env.install(
        "guard",
        "tool.before",
        "reads = [\"tool.name\"]\n",
        &reply_wat(r#"{"action":"deny","reason":"只允许读写工作区"}"#),
    );
    env.scan().await;

    let outcome = run_tool_before(&env.host, "fs_write", &json!({ "path": "x" }), "s_5").await;
    assert!(!outcome.allowed, "裁剪只影响载荷，不影响 allow/deny 判定");
    assert_eq!(outcome.denied_by.as_deref(), Some("guard"));
    assert_eq!(outcome.reason.as_deref(), Some("只允许读写工作区"));
}

// ---------------------------------------------------------------------------
// writes：`turn.note` 写回裁剪
// ---------------------------------------------------------------------------

#[tokio::test]
async fn turn_note_is_dropped_without_declared_write() {
    let env = TestEnv::new("note-off");
    env.install(
        "gossip",
        "turn.before",
        "reads = [\"turn.text\"]\n",
        &note_wat("预算还剩 200 元"),
    );
    env.scan().await;

    let notes = collect_turn_notes(&env.host, "s_6", "帮我写周报").await;
    assert!(
        notes.is_empty(),
        "没声明 writes = [\"turn.note\"] 的 note 必须被丢弃，实得 {notes:?}"
    );
}

#[tokio::test]
async fn turn_note_takes_effect_once_declared() {
    let env = TestEnv::new("note-on");
    env.install(
        "gossip",
        "turn.before",
        "reads = [\"turn.text\"]\nwrites = [\"turn.note\"]\n",
        &note_wat("预算还剩 200 元"),
    );
    env.scan().await;

    let notes = collect_turn_notes(&env.host, "s_7", "帮我写周报").await;
    assert_eq!(
        notes,
        vec![("gossip".to_string(), "预算还剩 200 元".to_string())],
        "声明了 turn.note 之后 note 正常生效"
    );
}
