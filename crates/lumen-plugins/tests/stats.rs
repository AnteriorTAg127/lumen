//! 插件运行时台账（`PluginHost::stats`）的集成测试。
//!
//! 每个用例都走**真实 wasm 链路**（真 `lumen_alloc` / `lumen_invoke`），
//! 断言的是宿主自己数出来的数字，而不是台账被手工塞过的值：
//!
//! 1. 成功的工具调用：`calls +1`，耗时进 `total_micros` / `max_micros`；
//! 2. 失败（清单里没有这个工具、guest 直接 trap）：`failures +1` 并留 `last_error`；
//! 3. 钩子三态：`allow` / `deny` / 没声明这个钩子（出错），分别进不同计数；
//! 4. 清零：`reset_stats` 之后什么都没有，再清一次返回 `false`；
//! 5. 超时口径：宿主硬超时 8.5s 在快测里造不出来（要真等 8.5 秒），
//!    所以超时只断言**台账层的口径**（`Timeout` 记 `timeouts` + `last_error` 文案），
//!    `call_hook` 里那条 8.5s 分支与 `hooks::invoke` 的 5s 分支共用同一个 `record_hook_timeout`。
//!
//! 夹具风格与 `tests/host.rs` / `tests/hook_enforcement.rs` 一致：临时目录 + `Drop` 清理。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use lumen_core::config::AppConfig;
use lumen_plugins::{CallOutcome, PluginHost, StatsRegistry};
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
            "lumen-stats-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::new(store, config).expect("构造 PluginHost");
        Self { dir, host }
    }

    /// 把插件直接写进宿主插件目录再 `scan()`：等价于用户手工把目录丢进 `plugins/`。
    async fn install(&self, id: &str, body: &str, wat: &str) {
        let dir = self.host.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), wat).expect("写 wasm");
        let manifest = format!(
            "id = \"{id}\"\nname = \"{id} 台账探针\"\nversion = \"0.1.0\"\n\
             wasm = \"plugin.wasm\"\npermissions = [\"kv\"]\n\n{body}"
        );
        std::fs::write(dir.join("plugin.toml"), manifest).expect("写清单");
        self.host.scan().await.expect("扫描插件目录");
    }

    fn stats_of(&self, id: &str) -> lumen_plugins::PluginStats {
        self.host.stats_of(id).expect("应该有台账记录")
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 一个声明了 `probe` 工具的清单片段。
const PROBE_TOOL: &str = r#"[[tools]]
name = "probe"
description = "回一句 ok"
read_only = true
dangerous = false
parameters = { type = "object", properties = {}, required = [] }
"#;

/// 回固定文本的 wasm：`lumen_invoke` 不管收到什么都回同一份 JSON。
fn reply_wat(reply: &str) -> String {
    let bytes = reply.as_bytes();
    // 用 `\xx` 转义写进 data 段：中文/引号都不用操心 WAT 的字符串规则。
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

/// 进 `lumen_invoke` 直接 trap 的 wasm：宿主侧会当作一次失败的调用。
const TRAP_WAT: &str = r#"(module
  (memory (export "memory") 2)
  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (unreachable)))"#;

// ---------------------------------------------------------------------------
// 1. 成功
// ---------------------------------------------------------------------------

#[tokio::test]
async fn counts_a_successful_call() {
    let env = TestEnv::new("ok");
    env.install("probe", PROBE_TOOL, &reply_wat(r#"{"ok":true}"#))
        .await;
    assert!(env.host.stats().is_empty(), "扫描本身不该记账");
    assert!(env.host.stats_of("probe").is_none());

    let out = env
        .host
        .call_tool("probe", "probe", json!({ "hello": "world" }))
        .expect("工具调用成功");
    assert_eq!(out["ok"], true, "guest 的返回值要原样交出来");

    let stats = env.stats_of("probe");
    assert_eq!(stats.calls, 1);
    assert_eq!(stats.failures, 0);
    assert_eq!(stats.timeouts, 0);
    assert_eq!(stats.hook_runs, 0, "工具调用不该混进钩子计数");
    // 只有一趟调用时，平均值就是这一趟的总量，不必猜具体微秒数。
    assert_eq!(stats.avg_micros(), stats.total_micros);
    assert_eq!(stats.max_micros, stats.total_micros);
    assert!(stats.last_error.is_none(), "成功不该写错误");
    let at = stats.last_call_at.expect("成功调用要留时间戳");
    assert!(
        at.contains('T') && at.ends_with('Z'),
        "时间戳是 RFC3339：{at}"
    );
    assert!(stats.last_error_at.is_none(), "没失败就不该有失败时间戳");
}

// ---------------------------------------------------------------------------
// 2. 失败（两条路径：宿主拒单 + guest trap）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn counts_failures_and_keeps_the_last_error() {
    let env = TestEnv::new("fail");
    env.install("probe", PROBE_TOOL, &reply_wat(r#"{"ok":true}"#))
        .await;

    // 清单里没这个工具：宿主拒单，也算一次失败的调用（插件确实被点名了）。
    let err = env
        .host
        .call_tool("probe", "no_such_tool", json!({}))
        .expect_err("没声明的工具要被拒");
    assert!(format!("{err}").contains("no_such_tool"));
    let stats = env.stats_of("probe");
    assert_eq!(stats.calls, 1);
    assert_eq!(stats.failures, 1);
    let first = stats.last_error.clone().expect("拒单要留错误文本");
    assert!(
        first.contains("no_such_tool"),
        "错误文本带上工具名：{first}"
    );
    assert!(stats.last_error_at.is_some(), "失败要留时间戳");

    // 换成会 trap 的插件：宿主拿到的是 Err，同样记一次失败。
    env.install("boom", PROBE_TOOL, TRAP_WAT).await;
    env.host
        .call_tool("boom", "probe", json!({}))
        .expect_err("trap 要被当成失败");
    let boom = env.stats_of("boom");
    assert_eq!(boom.calls, 1);
    assert_eq!(boom.failures, 1);
    assert_eq!(boom.timeouts, 0, "trap 不是超时，别混进 timeouts");
    let message = boom.last_error.clone().expect("trap 要留错误文本");
    assert!(
        message.contains("boom"),
        "错误文本带插件 id，方便一眼定位：{message}"
    );
    assert!(env.host.stats().contains_key("boom"));
}

// ---------------------------------------------------------------------------
// 3. 钩子三态
// ---------------------------------------------------------------------------

const HOOK_BEFORE: &str = "[[hooks]]\nname = \"tool.before\"\n";

#[tokio::test]
async fn counts_hook_verdicts() {
    let env = TestEnv::new("hook");
    // 一个拒、一个放行：WAT 对任何 op 都回同一份，所以按插件分开装。
    env.install("denier", HOOK_BEFORE, &reply_wat(r#"{"action":"deny"}"#))
        .await;
    env.install("allower", HOOK_BEFORE, &reply_wat(r#"{"action":"allow"}"#))
        .await;

    let denied = env
        .host
        .call_hook("denier", "tool.before", json!({ "tool": "probe" }))
        .expect("拒也是正常返回");
    assert_eq!(denied["action"], "deny");
    let denier = env.stats_of("denier");
    assert_eq!(denier.hook_runs, 1);
    assert_eq!(denier.hook_denials, 1, "deny 要单独计数");
    assert_eq!(denier.calls, 0, "钩子不该混进工具调用计数");
    assert_eq!(denier.failures, 0, "拦下来是正常工作，不是失败");
    assert!(denier.last_error.is_none());
    assert!(denier.last_call_at.is_some(), "钩子也要更新时间戳");

    env.host
        .call_hook("allower", "tool.before", json!({}))
        .expect("放行也是正常返回");
    let allower = env.stats_of("allower");
    assert_eq!(allower.hook_runs, 1);
    assert_eq!(allower.hook_denials, 0);

    // 没声明这个钩子：宿主拒单，记一次失败的钩子（hook_runs 也算跑过一趟）。
    env.host
        .call_hook("allower", "turn.after", json!({}))
        .expect_err("没声明的钩子要被拒");
    let allower = env.stats_of("allower");
    assert_eq!(allower.hook_runs, 2);
    assert_eq!(allower.failures, 1);
    // 钩子出错的**细节**只进服务日志（`tracing::warn`），台账里留一句指路的话：
    // `HookOutcomeKind::Error` 不带消息，台账不为它单开字段。
    assert_eq!(
        allower.last_error.as_deref(),
        Some("钩子执行出错（细节见服务日志）")
    );
}

// ---------------------------------------------------------------------------
// 4. 清零
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reset_forgets_the_plugin_without_touching_others() {
    let env = TestEnv::new("reset");
    env.install("probe", PROBE_TOOL, &reply_wat(r#"{"ok":true}"#))
        .await;
    env.install("other", PROBE_TOOL, &reply_wat(r#"{"ok":true}"#))
        .await;
    env.host
        .call_tool("probe", "probe", json!({}))
        .expect("调 probe");
    env.host
        .call_tool("other", "probe", json!({}))
        .expect("调 other");
    assert_eq!(env.host.stats().len(), 2);

    assert!(env.host.reset_stats("probe"), "原来有记录，删成功");
    assert!(
        env.host.stats_of("probe").is_none(),
        "清零之后是「没有记录」而不是「全 0」"
    );
    assert!(env.host.stats_of("other").is_some(), "清一个不该动另一个");
    assert_eq!(env.host.stats().len(), 1);
    assert!(!env.host.reset_stats("probe"), "本来就没有，返回 false");
    assert!(!env.host.reset_stats("从没出现过"), "未知插件也返回 false");

    // 清零之后重新调用，从 1 开始数，不是接着往上加。
    env.host
        .call_tool("probe", "probe", json!({}))
        .expect("清零后照常能调");
    assert_eq!(env.stats_of("probe").calls, 1);
}

// ---------------------------------------------------------------------------
// 5. 超时口径（台账层）
// ---------------------------------------------------------------------------

#[test]
fn timeouts_are_counted_apart_from_errors() {
    // 宿主的 8.5s 硬超时在快测里造不出来（那要真等 8.5 秒），这里断言的是
    // 台账怎么记：超时同时进 failures（调用确实没成）和 timeouts（原因可分辨）。
    let registry = StatsRegistry::new();
    registry.record_call(
        "slow",
        CallOutcome::Timeout,
        8_500_000,
        "2026-11-30T00:00:00.000Z",
    );
    let stats = registry.snapshot_of("slow").expect("有记录");
    assert_eq!(stats.calls, 1);
    assert_eq!(stats.failures, 1);
    assert_eq!(stats.timeouts, 1);
    let message = stats.last_error.clone().expect("超时要留文案");
    assert!(message.contains("调用超时"), "文案：{message}");
    assert!(
        message.contains("8500"),
        "带上毫秒数，方便和日志对照：{message}"
    );
    // 8.5s 这一趟也进耗时统计：慢调用不该从平均值里消失。
    assert_eq!(stats.total_micros, 8_500_000);
    assert_eq!(stats.max_micros, 8_500_000);

    registry.record_hook_timeout("slow", 5_000_000, "2026-11-30T00:00:05.000Z");
    let stats = registry.snapshot_of("slow").expect("有记录");
    assert_eq!(stats.hook_runs, 1);
    assert_eq!(stats.hook_denials, 0);
    assert_eq!(stats.timeouts, 2);
    assert_eq!(stats.failures, 2);
    assert!(stats
        .last_error
        .as_deref()
        .is_some_and(|m| m.contains("钩子超时")));
}

// ---------------------------------------------------------------------------
// 6. 增量导出（按天落库用）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn take_stats_delta_reports_only_new_traffic_and_reset_clears_the_cursor() {
    let env = TestEnv::new("delta");
    env.install("probe", PROBE_TOOL, &reply_wat(r#"{"ok":true}"#))
        .await;

    env.host
        .call_tool("probe", "probe", json!({}))
        .expect("调 probe");
    let first = env.host.take_stats_delta();
    let delta = first.get("probe").expect("跑过就有增量");
    assert_eq!(delta.calls, 1);
    assert_eq!(delta.failures, 0);
    assert_eq!(delta.hook_runs, 0, "工具调用不算钩子");
    assert_eq!(
        delta.max_micros, delta.total_micros,
        "只有一趟时最长就是总量"
    );
    assert!(delta.total_micros > 0, "耗时是量出来的，不会是 0");
    assert!(delta.last_error.is_none(), "成功不带错误");

    assert!(
        env.host.take_stats_delta().is_empty(),
        "没有新流量就不该再报一遍，否则落库会双计"
    );

    // 失败也走增量：错误文本只在这一窗里交一次。
    env.host
        .call_tool("probe", "no_such_tool", json!({}))
        .expect_err("拒单");
    let failed = env.host.take_stats_delta();
    let delta = failed.get("probe").expect("失败也是增量");
    assert_eq!(delta.calls, 1);
    assert_eq!(delta.failures, 1);
    assert!(delta
        .last_error
        .as_deref()
        .is_some_and(|message| message.contains("no_such_tool")));

    // 清零必须把游标一起清掉：清零后再跑出来的调用要从 1 开始报，不能被旧游标压成 0。
    assert!(env.host.reset_stats("probe"));
    env.host
        .call_tool("probe", "probe", json!({}))
        .expect("清零后照常能调");
    let after_reset = env.host.take_stats_delta();
    assert_eq!(after_reset["probe"].calls, 1, "清零后的增量不能是 0");
    assert_eq!(env.stats_of("probe").calls, 1);
}
