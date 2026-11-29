//! 插件状态同步（`LMNSYNC2` + `kind: "plugin-state"`）端到端测试。
//!
//! 覆盖：
//! 1. 往返：导出 → 改配置 → 导入，配置回滚到包里的值；
//! 2. 密钥：`includeSecrets=false` 时密文与明文里都没有密钥，`redacted` 记下键名；
//! 3. 未知 `kind`：报「不认识的同步包类型」；
//! 4. 兼容：`LMNSYNC1` + `lumen-sync-v1` 的老会话包仍能 `import()`，且不会被误判成 plugin-state；
//! 5. 未安装插件进 `skipped`，`dryRun` 不落盘；
//! 6. 覆盖即冲突：导入真的改了本机值就写一条 `entity: "plugin"` 的冲突（密钥占位），
//!    裁决 `local` 不动值、`remote` 按包里的值写回，`••••` 永不写回；
//! 7. 配置历史随包：`includeHistory` 打开后另一台机器能看到快照并回滚到旧值，
//!    历史里的密钥一律掩码；不打开时载荷里没有历史。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use lumen_agent::sync::{
    open, package_version, seal, seal_as, ImportOptions, PluginStateExport, PluginStateImport,
    SyncService,
};
use lumen_core::config::AppConfig;
use lumen_core::models::devices::SyncConflict;
use lumen_core::models::Session;
use lumen_plugins::config_history::{history_dir, list_versions, read_version, rollback};
use lumen_plugins::manifest::{load_values, save_values, PluginManifest};
use lumen_plugins::PluginHost;
use lumen_store::Store;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 一个测试一个临时目录，Drop 时清理。
struct TestEnv {
    dir: PathBuf,
    store: Store,
    host: Arc<PluginHost>,
    sync: Arc<SyncService>,
    data_dir: PathBuf,
}

impl TestEnv {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lumen-plugin-state-sync-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let data_dir = config.data_dir.clone();
        let host = PluginHost::new(store.clone(), config.clone()).expect("构造 PluginHost");
        let sync = SyncService::new(Arc::new(store.clone()), Arc::new(config));
        Self {
            dir,
            store,
            host,
            sync,
            data_dir,
        }
    }

    /// 写一个带 `[[config]]` 的插件并扫描进 host。
    async fn seed_plugin(&self, id: &str) -> PathBuf {
        let dir = self.host.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), MIN_WAT).expect("写 wasm");
        std::fs::write(dir.join("plugin.toml"), manifest_text(id)).expect("写 plugin.toml");
        self.host.reload().await.expect("扫描插件");
        dir
    }

    fn manifest(&self, id: &str) -> PluginManifest {
        PluginManifest::from_dir(&self.host.plugins_dir().join(id)).expect("读清单")
    }

    fn seed_config(&self, id: &str, values: Value) {
        save_values(&self.data_dir, &self.manifest(id), &values).expect("播种配置");
    }

    fn config(&self, id: &str) -> Value {
        load_values(&self.data_dir, id).expect("读配置")
    }

    fn secret(&self) -> String {
        self.sync.secret().expect("本机设备密钥")
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn manifest_text(id: &str) -> String {
    format!(
        r#"id = "{id}"
name = "{id} 配置探针"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = []

[[tools]]
name = "{id}_ping"
description = "探针"
read_only = true
dangerous = false
parameters = {{ type = "object", properties = {{}}, required = [] }}

[[config]]
key = "endpoint"
kind = "string"
label = "服务地址"

[[config]]
key = "token"
kind = "string"
label = "访问令牌"
secret = true

[[config]]
key = "retries"
kind = "number"
default = 3
"#
    )
}

/// 最小可用插件：`lumen_invoke` 直接返回 `{"ok":true}`（11 字节，放在 2048）。
const MIN_WAT: &str = r#"
(module
  (memory (export "memory") 2)
  (global $bump (mut i32) (i32.const 4096))
  (data (i32.const 2048) "{\22ok\22:true}")
  (func (export "lumen_alloc") (param $len i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (global.get $bump))
    (global.set $bump (i32.add (global.get $bump) (local.get $len)))
    (local.get $ptr))
  (func (export "lumen_invoke")
    (param i32) (param i32) (param i32) (param i32)
    (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.const 11)))
)
"#;

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn skipped_id(report: &PluginStateImport) -> &str {
    report.skipped.first().map(|s| s.id.as_str()).unwrap_or("")
}

/// 封一个 `kind` 自定义的包（模拟对端/老版本发来的东西）。
fn seal_payload(sync: &SyncService, payload: &Value) -> Vec<u8> {
    let secret = sync.secret().expect("本机设备密钥");
    let plain = serde_json::to_vec(payload).expect("序列化明文");
    seal(&secret, &plain).expect("封包")
}

// ---------------------------------------------------------------------------
// 1. 往返
// ---------------------------------------------------------------------------

#[tokio::test]
async fn plugin_state_roundtrip_rolls_config_back() {
    let env = TestEnv::new("roundtrip");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://a.local", "token": "tk-original", "retries": 5 }),
    );

    let export = env
        .sync
        .export_plugin_state(&env.host, None, true, false)
        .await
        .expect("导出插件状态");
    assert_eq!(export.plugins, 1, "只该有一个插件");
    assert!(export.peer.is_none(), "没指定 peer 时用本机密钥");
    assert!(export.redacted.is_empty(), "includeSecrets=true 不抹任何键");
    assert_eq!(package_version(&export.sealed).unwrap(), 2);

    // 在导出之后把本机配置改乱：端点、重试次数、密钥全换。
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://b.local", "token": "tk-changed", "retries": 9 }),
    );
    assert_eq!(env.config("cfg")["endpoint"], json!("http://b.local"));
    // 顺手把插件停用：导入应当把它连同配置一起恢复。
    env.host.set_enabled("cfg", false).await.expect("停用插件");
    assert!(!env.host.get("cfg").await.expect("读插件").enabled);

    let imported = env
        .sync
        .import_plugin_state(&env.host, &export.sealed, false, false)
        .await
        .expect("导入插件状态");
    assert!(!imported.dry_run);
    assert_eq!(imported.skipped.len(), 0, "插件已安装，不该跳过");
    let applied = &imported.applied[0];
    assert_eq!(applied.id, "cfg");
    assert_eq!(
        applied.enabled,
        Some(true),
        "导出时插件是启用的，导入要恢复"
    );
    assert!(
        env.host.get("cfg").await.expect("读插件").enabled,
        "插件应被重新启用"
    );
    assert!(
        applied.config_keys.contains(&"endpoint".to_string()),
        "改过的键应出现在 configKeys：{:?}",
        applied.config_keys
    );

    let values = env.config("cfg");
    assert_eq!(values["endpoint"], json!("http://a.local"), "端点回滚");
    assert_eq!(values["retries"], json!(5), "数字回滚");
    assert_eq!(
        values["token"],
        json!("tk-original"),
        "包里带了密钥就一起回滚"
    );
}

// ---------------------------------------------------------------------------
// 2. 密钥默认不传
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secrets_stay_home_by_default() {
    let env = TestEnv::new("secrets");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://a.local", "token": "tk-super-secret", "retries": 5 }),
    );

    let export = env
        .sync
        .export_plugin_state(&env.host, None, false, false)
        .await
        .expect("导出插件状态");
    assert_eq!(export.redacted, vec!["token".to_string()], "密钥键名记账");

    // 密文层面：明文密钥一个字节都不该出现在包里。
    assert!(
        !contains(&export.sealed, b"tk-super-secret"),
        "密文里不该出现明文密钥"
    );
    // 解密后也不该有（抹除发生在封包之前）。
    let plain = open(&env.secret(), &export.sealed).expect("解包");
    assert!(!contains(&plain, b"tk-super-secret"), "明文载荷也不含密钥");
    let payload: Value = serde_json::from_slice(&plain).expect("明文是 JSON");
    assert_eq!(payload["kind"], json!("plugin-state"));
    assert_eq!(
        payload["plugins"][0]["config"]["endpoint"],
        json!("http://a.local")
    );
    assert_eq!(payload["redacted"], json!(["token"]));

    // 对端导入后：非密钥键生效，密钥保留本机原值。
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://b.local", "token": "tk-local-only", "retries": 5 }),
    );
    env.sync
        .import_plugin_state(&env.host, &export.sealed, false, false)
        .await
        .expect("导入插件状态");
    let values = env.config("cfg");
    assert_eq!(values["endpoint"], json!("http://a.local"));
    assert_eq!(
        values["token"],
        json!("tk-local-only"),
        "包里的密钥被抹掉，本机值不该被覆盖"
    );
}

// ---------------------------------------------------------------------------
// 3. 未知 kind
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unknown_kind_is_rejected() {
    let env = TestEnv::new("unknown-kind");
    env.seed_plugin("cfg").await;

    let sealed = seal_payload(
        &env.sync,
        &json!({ "schema": 2, "kind": "bogus", "plugins": [] }),
    );
    let err = env
        .sync
        .import_plugin_state(&env.host, &sealed, true, false)
        .await
        .expect_err("未知 kind 应当报错");
    assert_eq!(err.code(), "bad_request");
    assert!(
        err.to_string().contains("不认识的同步包类型"),
        "文案要能指认问题：{err}"
    );
    assert!(
        err.to_string().contains("bogus"),
        "文案要带上实际 kind：{err}"
    );

    // 会话包被喂给 plugin-state 入口时，也要说清楚该走哪条路。
    let session_pkg = seal_payload(
        &env.sync,
        &json!({ "schema": 2, "kind": "session", "session": {}, "messages": [] }),
    );
    let err = env
        .sync
        .import_plugin_state(&env.host, &session_pkg, true, false)
        .await
        .expect_err("会话包不该当插件状态导入");
    assert!(
        err.to_string().contains("只支持 session / plugin-state"),
        "{err}"
    );
}

// ---------------------------------------------------------------------------
// 4. LMNSYNC1 兼容
// ---------------------------------------------------------------------------

#[tokio::test]
async fn v1_session_packages_still_import() {
    let env = TestEnv::new("v1-compat");
    let secret = env.secret();

    // 0.17 的包：schema=1、无 kind、LMNSYNC1、lumen-sync-v1 派生。
    let session = Session::new("老版本会话");
    let envelope = json!({
        "schema": 1,
        "createdAt": "2026-01-02T03:04:05Z",
        "source": {
            "deviceId": "dev-old-phone",
            "name": "旧手机",
            "platform": "ios",
            "version": "0.17.0",
        },
        "session": serde_json::to_value(&session).expect("会话可序列化"),
        "messages": [],
        "blocks": [],
        "memories": [],
    });
    let plain = serde_json::to_vec(&envelope).expect("序列化明文");
    let sealed = seal_as(1, &secret, &plain).expect("按 v1 封包");
    assert_eq!(&sealed[..8], b"LMNSYNC1", "必须是老魔数");
    assert_eq!(package_version(&sealed).unwrap(), 1);

    let result = env
        .sync
        .import(
            &sealed,
            ImportOptions {
                merge_into: None,
                title_suffix: None,
            },
        )
        .await
        .expect("老包必须还能导入");
    assert_eq!(result.messages, 0);
    assert_eq!(result.skipped, 0);
    assert_ne!(result.session_id, session.id, "导入会新建一份副本");

    // 同一个老包走 plugin-state 入口：判成 session，而不是被误当成插件状态。
    let err = env
        .sync
        .import_plugin_state(&env.host, &sealed, true, false)
        .await
        .expect_err("session 不是 plugin-state");
    assert!(err.to_string().contains("`session`"), "{err}");
}

// ---------------------------------------------------------------------------
// 5. 未安装插件与 dryRun
// ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_plugins_are_skipped_and_dry_run_changes_nothing() {
    let env = TestEnv::new("skipped");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://local.only", "token": "tk", "retries": 1 }),
    );

    // 一个本机没装的插件 + 一个本机装了的插件。
    let sealed = seal_payload(
        &env.sync,
        &json!({
            "schema": 2,
            "kind": "plugin-state",
            "plugins": [
                { "id": "ghost", "version": "1.0.0", "config": {}, "redacted": [] },
                {
                    "id": "cfg",
                    "version": "0.1.0",
                    "enabled": true,
                    "config": { "endpoint": "http://from.package", "retries": 7 },
                    "redacted": [],
                },
            ],
        }),
    );

    let report = env
        .sync
        .import_plugin_state(&env.host, &sealed, true, false)
        .await
        .expect("dryRun 导入");
    assert!(report.dry_run);
    assert_eq!(skipped_id(&report), "ghost");
    assert!(
        report.skipped[0].reason.contains("本机没有安装这个插件"),
        "跳过原因：{}",
        report.skipped[0].reason
    );
    assert_eq!(report.applied.len(), 1, "已安装插件仍在预演里出现");
    assert_eq!(
        env.config("cfg")["endpoint"],
        json!("http://local.only"),
        "dryRun 不许落盘"
    );

    let report = env
        .sync
        .import_plugin_state(&env.host, &sealed, false, false)
        .await
        .expect("正式导入");
    assert!(!report.dry_run);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(
        env.config("cfg")["endpoint"],
        json!("http://from.package"),
        "正式导入才写入"
    );
    assert_eq!(env.config("cfg")["retries"], json!(7));
}

// ---------------------------------------------------------------------------
// 6. 覆盖即冲突
// ---------------------------------------------------------------------------

#[tokio::test]
async fn overwrite_writes_plugin_conflict_with_masked_secrets() {
    let env = TestEnv::new("conflict");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://a.local", "token": "tk-local", "retries": 5 }),
    );

    let sealed = seal_payload(
        &env.sync,
        &json!({
            "schema": 2,
            "kind": "plugin-state",
            "plugins": [{
                "id": "cfg",
                "version": "0.1.0",
                "enabled": false,
                "config": { "endpoint": "http://b.local" },
                "redacted": ["token"],
            }],
        }),
    );

    let report = env
        .sync
        .import_plugin_state(&env.host, &sealed, false, false)
        .await
        .expect("导入插件状态");
    assert_eq!(report.conflicts, 1, "覆盖了本机配置就该留一条冲突");

    let pending = env
        .store
        .list_sync_conflicts(None, true)
        .await
        .expect("列冲突");
    assert_eq!(pending.len(), 1);
    let row = &pending[0];
    assert_eq!(row.entity, "plugin");
    assert_eq!(row.entity_id, "cfg");
    assert_eq!(row.session_id, "", "插件冲突不属于任何会话");
    assert_eq!(row.resolution, "pending");
    assert!(row.resolved_at.is_none());

    let local = &row.local;
    assert_eq!(local["enabled"], json!(true), "local 是导入前的启用状态");
    assert_eq!(local["config"]["endpoint"], json!("http://a.local"));
    assert_eq!(local["config"]["retries"], json!(5));
    assert_eq!(
        local["config"]["token"],
        json!("••••"),
        "冲突行进协作页给人看，密钥必须占位"
    );
    let remote = &row.remote;
    assert_eq!(remote["enabled"], json!(false), "remote 是包里要求的停用");
    assert_eq!(remote["config"]["endpoint"], json!("http://b.local"));
    assert!(
        remote["config"].get("token").is_none(),
        "导出侧挖掉的密钥不会随包回来：{:?}",
        remote["config"]
    );

    // 再导一次同样的包：值已经一致，不该再产生冲突。
    let again = env
        .sync
        .import_plugin_state(&env.host, &sealed, false, false)
        .await
        .expect("重复导入");
    assert_eq!(again.conflicts, 0, "值没变就不记冲突");
    assert_eq!(
        env.store
            .list_sync_conflicts(None, true)
            .await
            .expect("列冲突")
            .len(),
        1,
        "冲突行不该重复"
    );
}

#[tokio::test]
async fn resolve_plugin_conflict_rolls_back_only_on_remote() {
    let env = TestEnv::new("resolve-conflict");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://a.local", "token": "tk-local", "retries": 5 }),
    );

    let sealed = seal_payload(
        &env.sync,
        &json!({
            "schema": 2,
            "kind": "plugin-state",
            "plugins": [{
                "id": "cfg",
                "version": "0.1.0",
                "enabled": false,
                "config": { "endpoint": "http://b.local", "retries": 9 },
                "redacted": [],
            }],
        }),
    );
    let report = env
        .sync
        .import_plugin_state(&env.host, &sealed, false, false)
        .await
        .expect("导入插件状态");
    assert_eq!(report.conflicts, 1);
    let conflict = env
        .store
        .list_sync_conflicts(None, true)
        .await
        .expect("列冲突")
        .remove(0);

    // local：只标状态，本机一个字节都不动。
    let out = env
        .sync
        .resolve_plugin_conflict(&env.host, &conflict.id, "local")
        .await
        .expect("裁决 local");
    assert_eq!(out["id"], json!(conflict.id.clone()));
    assert_eq!(out["resolution"], json!("local"));
    assert_eq!(out["applied"], json!(false), "local 不落盘");
    assert_eq!(
        env.config("cfg")["endpoint"],
        json!("http://b.local"),
        "local 保留导入后的值"
    );
    assert!(
        !env.host.get("cfg").await.expect("读插件").enabled,
        "启用状态也不动"
    );
    assert!(
        env.store
            .list_sync_conflicts(None, true)
            .await
            .expect("列冲突")
            .is_empty(),
        "裁决后不再是 pending"
    );

    // 人在这期间又改了本机配置：再导一次会留下第二条冲突。
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://drifted.local", "token": "tk-local", "retries": 1 }),
    );
    env.host.set_enabled("cfg", true).await.expect("重新启用");
    let again = env
        .sync
        .import_plugin_state(&env.host, &sealed, false, false)
        .await
        .expect("再导入");
    assert_eq!(again.conflicts, 1);
    let conflict = env
        .store
        .list_sync_conflicts(None, true)
        .await
        .expect("列冲突")
        .remove(0);
    assert_eq!(
        conflict.local["config"]["endpoint"],
        json!("http://drifted.local")
    );
    assert_eq!(
        env.config("cfg")["endpoint"],
        json!("http://b.local"),
        "这次导入又把值写成包里的那份"
    );

    // 冲突还挂着，人又在本地改了值：此时选「对方」要把包里的值再盖一次。
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://drifted.again", "token": "tk-local", "retries": 2 }),
    );
    env.host.set_enabled("cfg", true).await.expect("重新启用");

    // remote：按包里的值写回。
    let out = env
        .sync
        .resolve_plugin_conflict(&env.host, &conflict.id, "remote")
        .await
        .expect("裁决 remote");
    assert_eq!(out["resolution"], json!("remote"));
    assert_eq!(out["applied"], json!(true), "remote 要真的写回本机");
    let values = env.config("cfg");
    assert_eq!(values["endpoint"], json!("http://b.local"));
    assert_eq!(values["retries"], json!(9));
    assert_eq!(values["token"], json!("tk-local"), "包里没提的键保留本机值");
    assert!(
        !env.host.get("cfg").await.expect("读插件").enabled,
        "启用状态按包里回滚"
    );

    // 占位值绝不写回：remote 里带 `••••` 的键保留本机当前值。
    let manual = SyncConflict {
        id: lumen_store::devices::new_conflict_id(),
        session_id: String::new(),
        entity: "plugin".into(),
        entity_id: "cfg".into(),
        local: json!({ "enabled": false, "config": {} }),
        remote: json!({ "enabled": false, "config": { "token": "••••", "retries": 4 } }),
        resolution: "pending".into(),
        created_at: lumen_core::time::now_iso(),
        resolved_at: None,
    };
    env.store
        .insert_sync_conflict(&manual)
        .await
        .expect("塞冲突");
    let out = env
        .sync
        .resolve_plugin_conflict(&env.host, &manual.id, "remote")
        .await
        .expect("裁决带占位值的冲突");
    assert_eq!(out["applied"], json!(true), "retries 变了要写回");
    let values = env.config("cfg");
    assert_eq!(values["token"], json!("tk-local"), "•••• 绝不能写进配置");
    assert_eq!(values["retries"], json!(4));

    // 非插件冲突不许走这条路：文案要指回 /resolve。
    let message = SyncConflict {
        id: lumen_store::devices::new_conflict_id(),
        session_id: String::new(),
        entity: "message".into(),
        entity_id: "seq:1".into(),
        local: json!({}),
        remote: json!({}),
        resolution: "pending".into(),
        created_at: lumen_core::time::now_iso(),
        resolved_at: None,
    };
    env.store
        .insert_sync_conflict(&message)
        .await
        .expect("塞冲突");
    let err = env
        .sync
        .resolve_plugin_conflict(&env.host, &message.id, "remote")
        .await
        .expect_err("会话冲突不该走插件裁决");
    assert_eq!(err.code(), "bad_request");
    assert!(err.to_string().contains("/resolve"), "{err}");
}

/// 编译期检查：导出结构体的字段名走 camelCase（前端按这些键读）。
#[test]
fn export_shape_is_camel_case() {
    let export = PluginStateExport {
        sealed: vec![1, 2, 3],
        plugins: 2,
        redacted: vec!["token".into()],
        peer: Some("dev-2".into()),
        history: 3,
    };
    let value = serde_json::to_value(&export).expect("可序列化");
    for key in ["sealed", "plugins", "redacted", "peer", "history"] {
        assert!(value.get(key).is_some(), "缺字段 {key}");
    }
    assert_eq!(value["peer"], json!("dev-2"));
    assert_eq!(value["history"], json!(3));
}

// ---------------------------------------------------------------------------
// 7. 配置历史随包往返
// ---------------------------------------------------------------------------

#[tokio::test]
async fn history_travels_and_rolls_back_on_the_other_side() {
    let env = TestEnv::new("history");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://a.local", "token": "tk-1", "retries": 3 }),
    );
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://b.local", "token": "tk-2", "retries": 4 }),
    );

    let export = env
        .sync
        .export_plugin_state(&env.host, None, false, true)
        .await
        .expect("带历史导出");
    assert!(
        export.history >= 2,
        "包里应带两条历史，实际 {}",
        export.history
    );
    assert!(
        !contains(&export.sealed, b"tk-1") && !contains(&export.sealed, b"tk-2"),
        "历史里的明文密钥不能进同步包"
    );

    let plain = open(&env.secret(), &export.sealed).expect("解包");
    let payload: Value = serde_json::from_slice(&plain).expect("明文是 JSON");
    assert_eq!(payload["includeHistory"], json!(true));
    let versions = payload["history"]["cfg"]
        .as_array()
        .expect("history 按插件 id 分组");
    assert_eq!(versions.len(), export.history);
    for version in versions {
        assert!(
            version["values"].get("token").is_none(),
            "历史条目要掩码：{version}"
        );
        assert_eq!(version["redacted"], json!(["token"]));
        assert!(version["file"].is_string() && version["capturedAt"].is_string());
    }

    // 换一台机器：本机配置不同，历史目录为空。
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://local.local", "token": "tk-local", "retries": 4 }),
    );
    let history = history_dir(&env.data_dir, "cfg");
    std::fs::remove_dir_all(&history).expect("模拟新机：清空历史");
    assert!(list_versions(&env.data_dir, "cfg").unwrap().is_empty());

    let imported = env
        .sync
        .import_plugin_state(&env.host, &export.sealed, false, true)
        .await
        .expect("导入插件状态与历史");
    assert!(
        imported.history_entries >= 2,
        "导入的历史条数 {}",
        imported.history_entries
    );
    let listed = list_versions(&env.data_dir, "cfg").unwrap();
    assert!(listed.len() >= 2, "另一台机器上应能看到历史：{listed:?}");
    for version in &listed {
        let snapshot = read_version(&env.data_dir, "cfg", &version.file).expect("读历史");
        assert_eq!(
            snapshot["values"]["token"], "tk-local",
            "包里掩码掉的密钥应保留本机值"
        );
    }

    // 回滚到导入的最旧一版：端点应回到源机器的 a.local。
    let oldest = listed.last().expect("至少一版");
    let (values, _) = rollback(&env.data_dir, &env.manifest("cfg"), "cfg", &oldest.file)
        .expect("回滚到导入的历史");
    assert_eq!(values["endpoint"], json!("http://a.local"));
    assert_eq!(values["retries"], json!(3));
}

#[tokio::test]
async fn history_is_opt_in_on_both_sides() {
    let env = TestEnv::new("history-off");
    env.seed_plugin("cfg").await;
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://a.local", "token": "tk-1", "retries": 3 }),
    );
    env.seed_config(
        "cfg",
        json!({ "endpoint": "http://b.local", "token": "tk-2", "retries": 4 }),
    );

    let export = env
        .sync
        .export_plugin_state(&env.host, None, false, false)
        .await
        .expect("不带历史导出");
    assert_eq!(export.history, 0);
    let plain = open(&env.secret(), &export.sealed).expect("解包");
    let payload: Value = serde_json::from_slice(&plain).expect("明文是 JSON");
    assert_eq!(payload["includeHistory"], json!(false));
    assert_eq!(payload["history"], json!({}), "没打开时载荷不带历史");

    // 即使包里带了历史，导入侧不打开也一条都不写。
    let with_history = env
        .sync
        .export_plugin_state(&env.host, None, false, true)
        .await
        .expect("带历史导出");
    assert!(with_history.history >= 2);
    let history = history_dir(&env.data_dir, "cfg");
    std::fs::remove_dir_all(&history).expect("清空历史");
    let imported = env
        .sync
        .import_plugin_state(&env.host, &with_history.sealed, false, false)
        .await
        .expect("不带历史导入");
    assert_eq!(imported.history_entries, 0);
    assert!(
        list_versions(&env.data_dir, "cfg").unwrap().is_empty(),
        "不打开 includeHistory 不该落任何快照"
    );
}
