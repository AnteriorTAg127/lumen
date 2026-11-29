//! 协作与远程（里程碑 F）的 API 层集成测试：配对、同步、冲突、远程票据。

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use chrono::{Duration, SecondsFormat, Utc};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_plugins::manifest::{load_values, save_values, PluginManifest};
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "sync-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    app: Router,
    store: Store,
    /// 插件冲突的 `remote` 裁决要真的读写插件目录，这里留着句柄与数据目录。
    plugins: Arc<PluginHost>,
    data_dir: PathBuf,
    _dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir(std::env::temp_dir().join(format!("lumen-sync-{}", ids::new_id())));
        let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
        config.token = Some(TOKEN.into());
        let store = Store::open(config.db_path()).unwrap();
        let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
        let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
        let (events, _) = tokio::sync::broadcast::channel(8);
        let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
        let data_dir = config.data_dir.clone();
        let app = lumen_api::router(Arc::new(AppState::new(
            store.clone(),
            config,
            agent,
            plugins.clone(),
            mcp,
        )));
        Self {
            app,
            store,
            plugins,
            data_dir,
            _dir: dir,
        }
    }

    /// 装一个带 `[[config]]` 的插件并扫描进 host（只为插件冲突测试用）。
    async fn seed_plugin(&self, id: &str) {
        let dir = self.plugins.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.wasm"), MIN_WAT).unwrap();
        std::fs::write(dir.join("plugin.toml"), manifest_text(id)).unwrap();
        self.plugins.reload().await.unwrap();
    }

    fn seed_config(&self, id: &str, values: Value) {
        let manifest = PluginManifest::from_dir(&self.plugins.plugins_dir().join(id)).unwrap();
        save_values(&self.data_dir, &manifest, &values).unwrap();
    }

    fn config(&self, id: &str) -> Value {
        load_values(&self.data_dir, id).unwrap()
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        input: Option<Value>,
        status: StatusCode,
    ) -> Value {
        self.send_raw(method, path, input, status, true).await
    }

    async fn send_raw(
        &self,
        method: &str,
        path: &str,
        input: Option<Value>,
        status: StatusCode,
        auth: bool,
    ) -> Value {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("Content-Type", "application/json");
        if auth {
            builder = builder.header("Authorization", format!("Bearer {TOKEN}"));
        }
        let req = builder
            .body(input.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .unwrap();
        let response = self.app.clone().oneshot(req).await.unwrap();
        let actual = response.status();
        let raw = to_bytes(response.into_body(), 4_000_000).await.unwrap();
        assert_eq!(
            actual,
            status,
            "{method} {path}: {}",
            String::from_utf8_lossy(&raw)
        );
        if raw.is_empty() {
            return Value::Null;
        }
        serde_json::from_slice(&raw).unwrap_or(Value::Null)
    }
}

fn hex64(seed: char) -> String {
    std::iter::repeat_n(seed, 64).collect()
}

#[tokio::test]
async fn self_device_and_pairing_flow() {
    let fx = Fixture::new();

    let self_device = fx
        .send("GET", "/api/devices/self", None, StatusCode::OK)
        .await;
    let self_id = self_device["device"]["id"].as_str().unwrap().to_string();
    assert!(self_id.starts_with("dev_"));
    assert_eq!(self_device["device"]["role"], "self");

    // 配对码：6 位数字
    let ticket = fx
        .send("POST", "/api/pair/codes", Some(json!({})), StatusCode::OK)
        .await;
    let code = ticket["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);

    // 免令牌 claim
    let grant = fx
        .send_raw(
            "POST",
            "/api/pair/claim",
            Some(json!({
                "code": code,
                "name": "笔记本",
                "platform": "linux-x86_64",
                "secretHash": hex64('a'),
                "baseUrl": "http://127.0.0.1:9999",
                "syncKey": "0123456789abcdef0123456789abcdef",
            })),
            StatusCode::OK,
            false,
        )
        .await;
    let peer_id = grant["deviceId"].as_str().unwrap().to_string();
    assert!(peer_id.starts_with("dev_"));
    assert_eq!(grant["scopes"], json!(["sync", "remote_tools"]));

    // 同一配对码不能再用
    fx.send_raw(
        "POST",
        "/api/pair/claim",
        Some(json!({
            "code": code,
            "name": "第二台",
            "platform": "linux-x86_64",
            "secretHash": hex64('b'),
            "syncKey": "0123456789abcdef0123456789abcdef",
        })),
        StatusCode::CONFLICT,
        false,
    )
    .await;

    // 设备列表里能看到对端，且带 baseUrl
    let devices = fx.send("GET", "/api/devices", None, StatusCode::OK).await;
    let list = devices["devices"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let peer = list
        .iter()
        .find(|item| item["id"] == peer_id.as_str())
        .expect("列表里应有对端");
    assert_eq!(peer["baseUrl"], "http://127.0.0.1:9999");
    assert_eq!(devices["pendingConflicts"], 0);

    // 撤销后从默认列表消失
    fx.send(
        "POST",
        &format!("/api/devices/{peer_id}/revoke"),
        None,
        StatusCode::OK,
    )
    .await;
    let after = fx.send("GET", "/api/devices", None, StatusCode::OK).await;
    assert_eq!(after["devices"].as_array().unwrap().len(), 1);
    let all = fx
        .send(
            "GET",
            "/api/devices?includeRevoked=true",
            None,
            StatusCode::OK,
        )
        .await;
    assert_eq!(all["devices"].as_array().unwrap().len(), 2);

    // 本机身份不能删
    fx.send(
        "DELETE",
        &format!("/api/devices/{self_id}"),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
}

#[tokio::test]
async fn sync_export_and_import_roundtrip() {
    let fx = Fixture::new();
    let session = fx
        .send(
            "POST",
            "/api/sessions",
            Some(json!({"title": "同步源"})),
            StatusCode::OK,
        )
        .await;
    let sid = session["id"].as_str().unwrap().to_string();
    fx.send(
        "POST",
        &format!("/api/sessions/{sid}/messages"),
        Some(json!({"text": "记住：我偏好 Rust"})),
        StatusCode::OK,
    )
    .await;

    let info = fx.send("GET", "/api/sync/info", None, StatusCode::OK).await;
    assert_eq!(info["schema"], 2);
    assert_eq!(info["secretFingerprint"].as_str().unwrap().len(), 12);

    let export = fx
        .send(
            "POST",
            "/api/sync/export",
            Some(json!({"sessionId": sid})),
            StatusCode::OK,
        )
        .await;
    let bundle_id = export["bundleId"].as_str().unwrap().to_string();
    assert!(export["bytes"].as_i64().unwrap() > 100);

    // 下载原始字节，转 base64 再导入（模拟另一台机器拿到文件）
    let response = fx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/sync/bundles/{bundle_id}/download"))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let raw = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);

    let imported = fx
        .send(
            "POST",
            "/api/sync/import",
            Some(json!({ "bundleBase64": format!("data:application/octet-stream;base64,{encoded}") })),
            StatusCode::OK,
        )
        .await;
    let new_id = imported["sessionId"].as_str().unwrap().to_string();
    assert_ne!(new_id, sid, "导入应新建会话而不是覆盖");
    assert_eq!(imported["created"], true);
    assert_eq!(imported["messages"], 4);
    assert_eq!(imported["conflicts"], 0);
    assert!(imported["memories"].as_u64().unwrap() >= 1);

    let messages = fx
        .send(
            "GET",
            &format!("/api/sessions/{new_id}/messages"),
            None,
            StatusCode::OK,
        )
        .await;
    let roles: Vec<&str> = messages
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);

    // 合并进已存在的会话：全部同内容 → 跳过
    let merged = fx
        .send(
            "POST",
            "/api/sync/import",
            Some(json!({ "bundleBase64": encoded, "mergeInto": new_id })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(merged["messages"], 0);
    assert_eq!(merged["skipped"], 4);
    assert_eq!(merged["conflicts"], 0);
}

#[tokio::test]
async fn tampered_bundle_and_conflict_resolution() {
    let fx = Fixture::new();
    let session = fx
        .send(
            "POST",
            "/api/sessions",
            Some(json!({"title": "坏包"})),
            StatusCode::OK,
        )
        .await;
    let sid = session["id"].as_str().unwrap().to_string();
    let export = fx
        .send(
            "POST",
            "/api/sync/export",
            Some(json!({"sessionId": sid})),
            StatusCode::OK,
        )
        .await;
    let bid = export["bundleId"].as_str().unwrap().to_string();

    use base64::Engine;
    // 篡改：把包内容整体替换成随机字节
    let junk = base64::engine::general_purpose::STANDARD.encode(b"LMNSYNC1garbage");
    let err = fx
        .send(
            "POST",
            "/api/sync/import",
            Some(json!({ "bundleBase64": junk })),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert!(
        err["error"].as_str().unwrap().contains("同步包"),
        "错误文案应指向损坏的包：{err}"
    );

    // 直接塞一条冲突，走裁决接口
    let conflict = lumen_core::models::devices::SyncConflict {
        id: lumen_store::devices::new_conflict_id(),
        session_id: sid.clone(),
        entity: "message".into(),
        entity_id: "seq:2".into(),
        local: json!({"text": "本地"}),
        remote: json!({"text": "远端"}),
        resolution: "pending".into(),
        created_at: lumen_core::time::now_iso(),
        resolved_at: None,
    };
    fx.store.insert_sync_conflict(&conflict).await.unwrap();

    let pending = fx
        .send(
            "GET",
            &format!("/api/sync/conflicts?sessionId={sid}"),
            None,
            StatusCode::OK,
        )
        .await;
    assert_eq!(pending.as_array().unwrap().len(), 1);

    let resolved = fx
        .send(
            "POST",
            &format!("/api/sync/conflicts/{}/resolve", conflict.id),
            Some(json!({ "resolution": "remote" })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(resolved["resolution"], "remote");

    // 非法 resolution → 400
    fx.send(
        "POST",
        &format!("/api/sync/conflicts/{}/resolve", conflict.id),
        Some(json!({ "resolution": "瞎写" })),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // 包不存在 → 404
    fx.send(
        "GET",
        "/api/sync/bundles/sync_nope/download",
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    let _ = bid;
}

#[tokio::test]
async fn remote_call_requires_valid_ticket() {
    let fx = Fixture::new();

    // 没有票据头 → 401
    fx.send_raw(
        "POST",
        "/api/remote/tools/time_now/call",
        Some(json!({"arguments": {}})),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await;

    // 带设备头但没有签名 → 401
    let req = Request::builder()
        .method("POST")
        .uri("/api/remote/tools/time_now/call")
        .header("Content-Type", "application/json")
        .header("x-lumen-device", "dev_nope")
        .header(
            "x-lumen-timestamp",
            lumen_agent::remote::now_secs().to_string(),
        )
        .body(Body::from("{}"))
        .unwrap();
    let response = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // 本机暴露清单能列出来
    let exposed = fx
        .send("GET", "/api/remote/tools", None, StatusCode::OK)
        .await;
    let defaults: Vec<String> = exposed["defaults"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect();
    assert!(defaults.contains(&"fs_read".to_string()));
    assert!(exposed["available"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str() == Some("time_now")));
}

// ---------------------------------------------------------------------------
// 插件状态冲突：`POST /api/sync/conflicts/{id}/apply`
// ---------------------------------------------------------------------------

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

fn manifest_text(id: &str) -> String {
    format!(
        r#"id = "{id}"
name = "{id} 配置探针"
version = "0.1.0"
wasm = "plugin.wasm"
permissions = []

[[config]]
key = "endpoint"
kind = "string"
label = "服务地址"

[[config]]
key = "retries"
kind = "number"
default = 3
"#
    )
}

#[tokio::test]
async fn plugin_conflict_apply_writes_back_remote_values() {
    let fx = Fixture::new();
    fx.seed_plugin("cfg").await;
    fx.seed_config("cfg", json!({ "endpoint": "http://a.local", "retries": 5 }));

    // 导入覆盖后留下的那种冲突：local 是导入前的值，remote 是包里的值。
    let conflict = lumen_core::models::devices::SyncConflict {
        id: lumen_store::devices::new_conflict_id(),
        session_id: String::new(),
        entity: "plugin".into(),
        entity_id: "cfg".into(),
        local: json!({
            "enabled": true,
            "config": { "endpoint": "http://a.local", "retries": 5 },
        }),
        remote: json!({
            "enabled": true,
            "config": { "endpoint": "http://b.local", "retries": 7 },
        }),
        resolution: "pending".into(),
        created_at: lumen_core::time::now_iso(),
        resolved_at: None,
    };
    fx.store.insert_sync_conflict(&conflict).await.unwrap();

    let applied = fx
        .send(
            "POST",
            &format!("/api/sync/conflicts/{}/apply", conflict.id),
            Some(json!({ "resolution": "remote" })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(applied["id"], json!(conflict.id.clone()));
    assert_eq!(applied["resolution"], json!("remote"));
    assert_eq!(applied["applied"], json!(true), "remote 要真的写回本机");

    let values = fx.config("cfg");
    assert_eq!(
        values["endpoint"],
        json!("http://b.local"),
        "配置按包里的值写回"
    );
    assert_eq!(values["retries"], json!(7));

    let row = fx.store.get_sync_conflict(&conflict.id).await.unwrap();
    assert_eq!(row.resolution, "remote");
    assert!(row.resolved_at.is_some(), "裁决时间要落库");

    // 已裁决的冲突不能再 apply（409）；非法 resolution 是 400。
    fx.send(
        "POST",
        &format!("/api/sync/conflicts/{}/apply", conflict.id),
        Some(json!({ "resolution": "local" })),
        StatusCode::CONFLICT,
    )
    .await;
    fx.send(
        "POST",
        &format!("/api/sync/conflicts/{}/apply", conflict.id),
        Some(json!({ "resolution": "瞎写" })),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // 旧的 /resolve 语义不变：只标状态，不动本机配置。
    let again = lumen_core::models::devices::SyncConflict {
        id: lumen_store::devices::new_conflict_id(),
        session_id: String::new(),
        entity: "plugin".into(),
        entity_id: "cfg".into(),
        local: json!({ "enabled": true, "config": {} }),
        remote: json!({ "enabled": false, "config": { "endpoint": "http://c.local" } }),
        resolution: "pending".into(),
        created_at: lumen_core::time::now_iso(),
        resolved_at: None,
    };
    fx.store.insert_sync_conflict(&again).await.unwrap();
    let resolved = fx
        .send(
            "POST",
            &format!("/api/sync/conflicts/{}/resolve", again.id),
            Some(json!({ "resolution": "remote" })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(resolved["resolution"], "remote");
    assert_eq!(
        fx.config("cfg")["endpoint"],
        json!("http://b.local"),
        "/resolve 只改状态，不写插件配置"
    );
}

fn conflict_created_at(
    entity_id: &str,
    created_at: String,
) -> lumen_core::models::devices::SyncConflict {
    lumen_core::models::devices::SyncConflict {
        id: lumen_store::devices::new_conflict_id(),
        session_id: String::new(),
        entity: "message".into(),
        entity_id: entity_id.into(),
        local: json!({ "text": "本地" }),
        remote: json!({ "text": "远端" }),
        resolution: "pending".into(),
        created_at,
        resolved_at: None,
    }
}

fn iso_hours_ago(hours: i64) -> String {
    (Utc::now() - Duration::hours(hours)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[tokio::test]
async fn conflict_stats_and_prune_routes_stay_off_the_id_path() {
    let fx = Fixture::new();

    // 静态路径 `/conflicts/stats` 必须命中统计处理器，而不是被当成 `{id}`。
    let empty = fx
        .send("GET", "/api/sync/conflicts/stats", None, StatusCode::OK)
        .await;
    assert_eq!(empty["pending"], json!(0));
    assert_eq!(empty["resolved"], json!(0));

    let old_resolved = conflict_created_at("old", iso_hours_ago(48));
    let old_pending = conflict_created_at("pending", iso_hours_ago(48));
    fx.store.insert_sync_conflict(&old_resolved).await.unwrap();
    fx.store.insert_sync_conflict(&old_pending).await.unwrap();
    fx.store
        .resolve_sync_conflict(&old_resolved.id, "remote")
        .await
        .unwrap();

    let stats = fx
        .send("GET", "/api/sync/conflicts/stats", None, StatusCode::OK)
        .await;
    assert_eq!(stats["pending"], json!(1));
    assert_eq!(stats["resolved"], json!(1));

    // dryRun 只报数，不改数据。
    let dry = fx
        .send(
            "POST",
            "/api/sync/conflicts/prune",
            Some(json!({ "olderThanDays": 1, "dryRun": true })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(dry["removed"], json!(1));
    assert_eq!(dry["dryRun"], json!(true));
    assert_eq!(dry["olderThanDays"], json!(1));
    assert_eq!(dry["pending"], json!(1), "dryRun 不该动 pending");
    assert_eq!(dry["resolved"], json!(1), "dryRun 不该动已裁决行");

    let pruned = fx
        .send(
            "POST",
            "/api/sync/conflicts/prune",
            Some(json!({ "olderThanDays": 1 })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(pruned["removed"], json!(1));
    assert_eq!(pruned["dryRun"], json!(false));
    assert_eq!(pruned["pending"], json!(1));
    assert_eq!(pruned["resolved"], json!(0));

    let after = fx
        .send("GET", "/api/sync/conflicts/stats", None, StatusCode::OK)
        .await;
    assert_eq!(after["pending"], json!(1));
    assert_eq!(after["resolved"], json!(0));
    let rows = fx.store.list_sync_conflicts(None, false).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, old_pending.id);
}
