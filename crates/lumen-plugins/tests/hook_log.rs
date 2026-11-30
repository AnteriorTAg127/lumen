//! 钩子调用记录（`crate::hook_log` / `PluginHost::hook_calls`）的集成测试。
//!
//! 覆盖的是「证据长什么样」，不是 wasm 行为——所以每个用例都用最省的夹具：
//!
//! 1. `allow` / `deny` 走**真实 wasm 链路**（真 `call_hook`）：结局、`note`（`deny` 的
//!    `reason`）、耗时、会话、工具名、裁剪后的键名与字节数都要对得上，而且要能序列化成
//!    前端认得的那份 JSON；
//! 2. `timeout` 不真等 5 秒（和 `tests/stats.rs` 同一个理由）：`hooks::invoke` 的 5s 分支
//!    只交出插件 id 与耗时，钩子点与载荷形状靠 `hook_log::begin` 的在飞票认领——这里直接
//!    走这两个公开函数，断言那条记录和放行记录一样完整，且被弃置的线程不会补记第二条；
//! 3. cap：超过 [`HOOK_LOG_CAP`] 条后最旧的被挤掉，`len()` 不涨；
//! 4. `recent` 的过滤、倒序与 `limit` 的 clamp，以及 `clear` 的幂等。
//!
//! 夹具风格与 `tests/stats.rs` 一致：临时目录 + `Drop` 清理。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use lumen_core::config::AppConfig;
use lumen_plugins::hook_log::{self, HookCall, HookLog, HOOK_LOG_CAP, MAX_RECENT, VERDICT_ALLOW};
use lumen_plugins::{HookPoint, PluginHost};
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
            "lumen-hook-log-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::new(store, config).expect("构造 PluginHost");
        Self { dir, host }
    }

    /// 把插件直接写进宿主插件目录再 `scan()`。
    async fn install(&self, id: &str, body: &str, wat: &str) {
        let dir = self.host.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), wat).expect("写 wasm");
        let manifest = format!(
            "id = \"{id}\"\nname = \"{id} 钩子记录探针\"\nversion = \"0.1.0\"\n\
             wasm = \"plugin.wasm\"\npermissions = [\"kv\"]\n\n{body}"
        );
        std::fs::write(dir.join("plugin.toml"), manifest).expect("写清单");
        self.host.scan().await.expect("扫描插件目录");
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 只声明 `tool.before` 的清单片段。
const HOOK_BEFORE: &str = "[[hooks]]\nname = \"tool.before\"\n";

/// 回固定文本的 wasm：`lumen_invoke` 不管收到什么都回同一份 JSON。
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

// ---------------------------------------------------------------------------
// 1. allow / deny
// ---------------------------------------------------------------------------

#[tokio::test]
async fn records_allow_and_deny_with_shape_only() {
    let env = TestEnv::new("allow-deny");
    env.install("allow", HOOK_BEFORE, &reply_wat(r#"{"action":"allow"}"#))
        .await;
    env.install(
        "deny",
        HOOK_BEFORE,
        &reply_wat(r#"{"action":"deny","reason":"夹具拒绝：参数里有密钥"}"#),
    )
    .await;
    assert!(
        env.host.hook_calls(None, None, 10).is_empty(),
        "扫描不该记一条"
    );

    let payload = json!({
        "hook": "tool.before",
        "sessionId": "sess-1",
        "tool": "probe",
        "tool.args": { "path": "/tmp/x", "token": "不应进记录的凭据" },
    });
    env.host
        .call_hook("allow", "tool.before", payload.clone())
        .expect("allow 的钩子要正常返回");
    env.host
        .call_hook("deny", "tool.before", payload)
        .expect("deny 也是一次正常返回（拦截由调用方按 verdict 处理）");

    let calls = env.host.hook_calls(None, None, 10);
    assert_eq!(calls.len(), 2, "两次回调 = 两条记录");

    let denied = &calls[0];
    assert_eq!(denied.plugin, "deny");
    assert_eq!(denied.point, HookPoint::ToolBefore);
    assert_eq!(denied.verdict, "deny");
    assert_eq!(denied.note.as_deref(), Some("夹具拒绝：参数里有密钥"));
    assert_eq!(denied.session_id.as_deref(), Some("sess-1"));
    assert_eq!(denied.tool.as_deref(), Some("probe"));
    assert_eq!(
        denied.payload_keys,
        vec![
            "hook".to_string(),
            "sessionId".to_string(),
            "tool".to_string(),
            "tool.args".to_string(),
        ],
        "键名排序去重，且只存顶层键"
    );
    assert!(denied.payload_bytes > 0, "载荷字节数要算出来");
    assert!(
        denied.micros < 5_000_000,
        "真调用不会超过钩子硬超时：{}",
        denied.micros
    );
    assert!(
        denied.at.contains('T') && denied.at.ends_with('Z'),
        "RFC3339：{}",
        denied.at
    );

    let allowed = &calls[1];
    assert_eq!(allowed.plugin, "allow");
    assert_eq!(allowed.verdict, "allow");
    assert!(allowed.note.is_none(), "allow 没有 note");
    assert!(allowed.id < denied.id, "id 自增，越新越大");
    assert_eq!(
        denied.id,
        allowed.id + 1,
        "id 连号：中间没有白烧的号，读到 7、8 就知道没漏记"
    );

    // 序列化成前端那份：钩子点出清单名、ms 是微秒换来的、载荷内容一个字节都不在里面。
    let json = serde_json::to_value(denied).expect("记录要能序列化");
    assert_eq!(json["point"], "tool.before");
    assert_eq!(json["verdict"], "deny");
    assert_eq!(json["plugin"], "deny");
    assert_eq!(json["payloadKeys"][3], "tool.args");
    let ms = json["ms"].as_f64().expect("ms 是数字");
    assert!((0.0..5000.0).contains(&ms), "ms 由 micros 折算：{ms}");
    let text = json.to_string();
    assert!(
        !text.contains("/tmp/x") && !text.contains("不应进记录的凭据"),
        "记录里不能有载荷内容：{text}"
    );
}

// ---------------------------------------------------------------------------
// 2. timeout（5s 分支的在飞票）
// ---------------------------------------------------------------------------

#[test]
fn records_timeout_from_abandoned_ticket() {
    let log = HookLog::new();
    let payload = json!({
        "hook": "tool.before",
        "sessionId": "sess-slow",
        "tool": "probe",
        "tool.args": {},
    });
    // 真调用开始前宿主会登记一张票；5s 超时那条路径只有插件 id 和耗时。
    let ticket = hook_log::begin("slow", HookPoint::ToolBefore, &payload);
    assert_eq!(log.len(), 0, "在飞不算记录");

    assert!(
        log.record_timeout("slow", 5_000_123, "2026-11-30T00:00:00Z"),
        "有在飞票才能记超时"
    );

    let calls = log.recent(None, None, 10);
    assert_eq!(calls.len(), 1);
    let slow = &calls[0];
    assert_eq!(slow.verdict, "timeout");
    assert_eq!(slow.point, HookPoint::ToolBefore, "钩子点从票据里认领");
    assert_eq!(slow.plugin, "slow");
    assert_eq!(slow.micros, 5_000_123);
    assert_eq!(slow.session_id.as_deref(), Some("sess-slow"));
    assert_eq!(slow.tool.as_deref(), Some("probe"));
    assert!(slow.payload_bytes > 0, "载荷字节数从票据里带过来");
    assert!(
        slow.note.as_deref().unwrap_or_default().contains("5s"),
        "超时要自己解释清楚：{:?}",
        slow.note
    );

    // 被弃置的线程稍后返回时票已经没了：`finish` 给 `None`，宿主据此不补记第二条。
    assert!(hook_log::finish(ticket).is_none(), "票已被超时分支认领");
    assert_eq!(log.len(), 1, "不重复记");

    // 没有在飞票的超时（别的进程 / 已被认领）记不下来，也不造空记录。
    assert!(!log.record_timeout("ghost", 1_000, "2026-11-30T00:00:01Z"));
    assert_eq!(log.len(), 1);
}

// ---------------------------------------------------------------------------
// 3. cap
// ---------------------------------------------------------------------------

#[test]
fn cap_drops_oldest() {
    let log = HookLog::new();
    for index in 0..100u64 {
        let mut call = HookCall::new("old", HookPoint::ToolBefore, VERDICT_ALLOW);
        call.micros = index;
        log.record(call);
    }
    for _ in 0..HOOK_LOG_CAP {
        log.record(HookCall::new("new", HookPoint::ToolBefore, VERDICT_ALLOW));
    }

    assert_eq!(log.len(), HOOK_LOG_CAP, "环不会涨过容量");
    assert!(
        log.recent(Some("old"), None, MAX_RECENT).is_empty(),
        "最早的 100 条已被挤出去"
    );
    assert_eq!(
        log.recent(Some("new"), None, MAX_RECENT).len(),
        MAX_RECENT,
        "最近的一批还在（一次最多给 200 条）"
    );
    // 最新那条的 id 是最后分配的：越新越大。
    let newest = &log.recent(None, None, 1)[0];
    assert_eq!(newest.plugin, "new");
}

// ---------------------------------------------------------------------------
// 4. recent 的过滤与倒序
// ---------------------------------------------------------------------------

#[test]
fn recent_filters_orders_and_clears() {
    let log = HookLog::new();
    for (plugin, point) in [
        ("a", HookPoint::ToolBefore),
        ("b", HookPoint::ToolAfter),
        ("a", HookPoint::TurnBefore),
        ("b", HookPoint::ToolBefore),
    ] {
        log.record(HookCall::new(plugin, point, VERDICT_ALLOW));
    }

    let all = log.recent(None, None, 10);
    assert_eq!(
        all.iter()
            .map(|call| call.plugin.as_str())
            .collect::<Vec<_>>(),
        vec!["b", "a", "b", "a"],
        "最新在前"
    );

    let only_a = log.recent(Some("a"), None, 10);
    assert_eq!(only_a.len(), 2);
    assert_eq!(only_a[0].point, HookPoint::TurnBefore, "a 的最新一条");

    let only_before = log.recent(None, Some(HookPoint::ToolBefore), 10);
    assert_eq!(only_before.len(), 2);
    assert!(only_before
        .iter()
        .all(|call| call.point == HookPoint::ToolBefore));

    assert_eq!(log.recent(None, None, 0).len(), 1, "limit 下界是 1");
    assert_eq!(log.recent(None, None, 9_999).len(), 4, "不会凭空多给");

    assert_eq!(log.clear(Some("a")), 2);
    assert_eq!(log.clear(Some("a")), 0, "幂等：0 也正常返回");
    assert_eq!(log.clear(None), 2);
    assert!(log.is_empty());
}
