//! 能力闸门（加载期授权）的集成测试。
//!
//! 覆盖三件必须成立的事：
//!
//! 1. 声明了 `http` 但没授权 → `status = "blocked"`，且工具**没有**注册；
//! 2. 授权之后 `status = "loaded"`，工具可用；
//! 3. 撤销之后再次 `blocked`，工具又消失。
//!
//! 用内存版 [`GrantResolver`] 代替 `plugin_grants` 表：这里要验的是宿主的判定顺序，
//! 不是 SQL（存储层有 `crates/lumen-store/tests/plugin_grants.rs` 覆盖）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use lumen_core::config::AppConfig;
use lumen_core::Result;
use lumen_plugins::{default_granted, GrantResolver, PluginHost};
use lumen_store::Store;

// ---------------------------------------------------------------------------
// 内存授权表
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MemoryGrants {
    granted: Mutex<BTreeMap<String, BTreeSet<String>>>,
    revoked: Mutex<BTreeSet<(String, String)>>,
}

#[async_trait]
impl GrantResolver for MemoryGrants {
    async fn granted(&self, plugin_id: &str, declared: &[String]) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for cap in declared {
            let explicit = self
                .granted
                .lock()
                .unwrap()
                .get(plugin_id)
                .map(|set| set.contains(cap))
                .unwrap_or(false);
            let auto = default_granted(cap)
                && !explicit
                && !self
                    .revoked
                    .lock()
                    .unwrap()
                    .contains(&(plugin_id.to_string(), cap.clone()));
            if explicit || auto {
                out.push(cap.clone());
            }
        }
        Ok(out)
    }

    async fn set_grant(
        &self,
        plugin_id: &str,
        capability: &str,
        grant: bool,
        _note: &str,
    ) -> Result<bool> {
        let mut sets = self.granted.lock().unwrap();
        let entry = sets.entry(plugin_id.to_string()).or_default();
        let mut revoked = self.revoked.lock().unwrap();
        if grant {
            revoked.remove(&(plugin_id.to_string(), capability.to_string()));
            Ok(entry.insert(capability.to_string()))
        } else {
            revoked.insert((plugin_id.to_string(), capability.to_string()));
            Ok(entry.remove(capability))
        }
    }
}

// ---------------------------------------------------------------------------
// 测试夹具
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
            "lumen-grants-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::with_grants(
            store,
            config.clone(),
            Arc::new(MemoryGrants::default()) as Arc<dyn GrantResolver>,
        )
        .expect("构造 PluginHost");
        Self { dir, host }
    }

    /// 把 WAT 探针插件放进 `<data>/plugins/<id>/`（宿主扫描的就是这个目录）。
    fn seed(&self, id: &str, permissions: &[&str], tools: &[(&str, &str)]) -> PathBuf {
        let dir = self.host.plugins_dir().join(id);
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

/// 最小可用插件：`lumen_invoke` 里 `host_call("log", {})` 一次，成功回 `{"ok":true}`。
const PROBE_WAT: &str = r#"
(module
  (import "lumen" "host_call"
    (func $host_call (param i32 i32 i32 i32 i32 i32) (result i32)))

  (memory (export "memory") 2)
  (global $bump (mut i32) (i32.const 4096))

  (data (i32.const 1024) "log")
  (data (i32.const 1040) "{}")
  (data (i32.const 2048) "{\22ok\22:true}")
  (data (i32.const 2100) "{\22error\22:\"denied\"}")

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

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_without_grant_blocks_and_registers_no_tools() {
    let env = TestEnv::new("blocked");
    env.seed("netdemo", &["http", "kv"], &[("net_ping", "探针")]);

    let plugins = env.host.scan().await.expect("扫描");
    let info = plugins
        .iter()
        .find(|p| p.id == "netdemo")
        .expect("插件仍应被扫描出来");
    assert_eq!(info.status, "blocked");
    // 文案必须点名缺哪一项，并且给出可复制的命令。
    assert_eq!(
        info.last_error.as_deref(),
        Some(
            "需要授权：http（在「插件」页的能力授权里勾选，或用 `lumen plugin grant netdemo http` 授权）"
        )
    );
    // 用户没拒绝，只是缺授权：enabled 保持 true。
    assert!(info.enabled);
    // 工具不注册：模型看不到也调不到。
    assert!(env.host.tools().get("net_ping").is_none());

    let view = env.host.grant_view(info).await;
    assert_eq!(view.declared, vec!["http".to_string(), "kv".to_string()]);
    assert_eq!(view.granted, vec!["kv".to_string()]);
    assert_eq!(view.pending, vec!["http".to_string()]);
    // 常规能力照样按默认授予算进 granted：blocked 只由风险能力引起。
    assert!(view.granted.contains(&"kv".to_string()));
}

#[tokio::test]
async fn granting_http_loads_the_plugin_immediately() {
    let env = TestEnv::new("grant");
    // 探针 wasm 里会调一次 `log`：三个能力都声明，才是一次完整成功的加载。
    env.seed("netdemo", &["http", "kv", "log"], &[("net_ping", "探针")]);
    env.host.scan().await.expect("扫描");

    let (info, view) = env
        .host
        .set_grant("netdemo", "http", true, "test")
        .await
        .expect("授权");
    assert_eq!(info.status, "loaded");
    assert!(info.last_error.is_none());
    assert!(view.pending.is_empty());
    assert_eq!(
        view.granted,
        vec!["http".to_string(), "kv".to_string(), "log".to_string()]
    );
    // 授权 = 生效：不用重启、不用全量重扫，工具已经在表里。
    assert!(env.host.tools().get("net_ping").is_some());
    let out = env
        .host
        .call_tool("netdemo", "net_ping", serde_json::json!({}));
    assert!(out.is_ok(), "工具应该真的能跑：{out:?}");
}

#[tokio::test]
async fn revoking_http_blocks_again() {
    let env = TestEnv::new("revoke");
    env.seed("netdemo", &["http", "kv"], &[("net_ping", "探针")]);
    env.host.scan().await.expect("扫描");
    env.host
        .set_grant("netdemo", "http", true, "test")
        .await
        .expect("授权");
    assert!(env.host.tools().get("net_ping").is_some());

    let (info, view) = env
        .host
        .set_grant("netdemo", "http", false, "test")
        .await
        .expect("撤销");
    assert_eq!(info.status, "blocked");
    assert_eq!(view.pending, vec!["http".to_string()]);
    // 工具跟着消失：撤销不是「标记一下」，而是真的重新过闸门。
    assert!(env.host.tools().get("net_ping").is_none());
}

#[tokio::test]
async fn undeclared_or_unknown_capability_is_rejected() {
    let env = TestEnv::new("reject");
    env.seed("netdemo", &["kv"], &[("net_ping", "探针")]);
    env.host.scan().await.expect("扫描");

    // 声明里没有 http：给没声明的能力授权没有意义。
    let err = env
        .host
        .set_grant("netdemo", "http", true, "test")
        .await
        .expect_err("没声明 http 应该被拒");
    assert!(
        err.to_string().contains("没有声明能力"),
        "错误文案应说明没声明：{err}"
    );

    // 宿主不认识的能力同样拒绝。
    let err = env
        .host
        .set_grant("netdemo", "fs", true, "test")
        .await
        .expect_err("未知能力应该被拒");
    assert!(err.to_string().contains("不在宿主已知能力里"), "{err}");
}

#[tokio::test]
async fn revoked_routine_capability_is_not_auto_granted_again() {
    // 老插件兼容的另一半：常规能力默认授予，但用户撤销过就不能自己回来。
    let env = TestEnv::new("auto");
    env.seed("plain", &["kv", "time"], &[("plain_ping", "探针")]);
    let plugins = env.host.scan().await.expect("扫描");
    let info = plugins.iter().find(|p| p.id == "plain").expect("插件");
    assert_eq!(info.status, "loaded");

    let (info, view) = env
        .host
        .set_grant("plain", "kv", false, "test")
        .await
        .expect("撤销");
    assert_eq!(info.status, "blocked");
    assert_eq!(view.pending, vec!["kv".to_string()]);

    // 再重载一次也不会被「默认授予」补回来。
    let again = env.host.reload_one("plain").await.expect("重载");
    assert_eq!(again.status, "blocked");
    let view = env.host.grant_view(&again).await;
    assert_eq!(view.pending, vec!["kv".to_string()]);
}

#[tokio::test]
async fn plugin_without_permissions_is_untouched() {
    let env = TestEnv::new("noperm");
    env.seed("plain", &[], &[("plain_ping", "探针")]);
    let plugins = env.host.scan().await.expect("扫描");
    let info = plugins.iter().find(|p| p.id == "plain").expect("插件");
    assert_eq!(info.status, "loaded");
    let view = env.host.grant_view(info).await;
    assert!(view.declared.is_empty());
    assert!(view.pending.is_empty());
    assert!(env.host.tools().get("plain_ping").is_some());
}
