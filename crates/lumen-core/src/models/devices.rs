//! 协作与远程（里程碑 F）：设备、配对码、同步包、冲突与审计。
//!
//! 设计见 `docs/features/collaboration.md`。这里的类型同时用于 REST 序列化与
//! 存储层读模型——字段命名遵循仓库约定：结构体 snake_case + `rename_all =
//! "camelCase"`。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 设备被授予的能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScope {
    /// 可以互推/互拉会话同步包。
    Sync,
    /// 可以代理工具调用到本机执行。
    RemoteTools,
    /// 可以查看设备列表、撤销设备、改 scopes。
    Admin,
}

impl DeviceScope {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceScope::Sync => "sync",
            DeviceScope::RemoteTools => "remote_tools",
            DeviceScope::Admin => "admin",
        }
    }

    /// 接受 `sync` / `remote_tools` / `remote-tools` / `remoteTools` 等写法。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "sync" => Some(DeviceScope::Sync),
            "remote_tools" | "remotetools" | "remote" => Some(DeviceScope::RemoteTools),
            "admin" => Some(DeviceScope::Admin),
            _ => None,
        }
    }
}

/// `self` 是本机身份行，`peer` 是配对进来的对端。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    #[serde(rename = "self")]
    SelfDevice,
    Peer,
}

impl DeviceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceRole::SelfDevice => "self",
            DeviceRole::Peer => "peer",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "self" => Some(DeviceRole::SelfDevice),
            "peer" => Some(DeviceRole::Peer),
            _ => None,
        }
    }
}

/// 一台设备（含本机）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub role: DeviceRole,
    /// 只在对端设备上有意义：配对端提交的 `sha256(密钥)`。
    #[serde(default)]
    pub secret_hash: String,
    #[serde(default)]
    pub scopes: Vec<DeviceScope>,
    /// 对端的 `http://host:port`；本机行为空。
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
    #[serde(default)]
    pub meta: Value,
    pub created_at: String,
    pub updated_at: String,
}

impl Device {
    pub fn has_scope(&self, scope: DeviceScope) -> bool {
        self.scopes.contains(&scope)
    }

    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }

    /// 远程工具 allowlist（`meta.remoteTools`），缺省给只读集合。
    pub fn remote_tools(&self) -> Vec<String> {
        let raw = self.meta.get("remoteTools");
        match raw.and_then(Value::as_array) {
            Some(items) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            None => DEFAULT_REMOTE_TOOLS.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// 默认允许被远程调用的工具：只读、不产生副作用。
pub const DEFAULT_REMOTE_TOOLS: &[&str] = &["fs_read", "fs_list", "fs_glob", "fs_grep", "time_now"];

/// 设备摘要（配对成功时返回给对端）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSummary {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub scopes: Vec<DeviceScope>,
    /// 对端的服务地址；配对发起方据此回登对端。
    #[serde(default)]
    pub base_url: String,
}

/// 配对码。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    pub code: String,
    pub created_at: String,
    pub expires_at: String,
    pub attempts: i64,
    #[serde(default)]
    pub consumed_at: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
}

impl PairingCode {
    pub fn is_consumed(&self) -> bool {
        self.consumed_at.is_some()
    }
}

/// 配对请求体：配对端把自己介绍过来。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingClaim {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub platform: String,
    /// `sha256(设备密钥)` 的十六进制；密钥本身留在配对端。
    pub secret_hash: String,
    /// 配对端自己的服务地址，供对端日后推送同步包 / 代理工具。
    #[serde(default)]
    pub base_url: String,
    /// 配对时协商的同步密钥（32+ 字符）。双方各存一份，用来加解密同步包。
    /// 明文只在局域网配对请求里出现一次，之后只落各自的本地库。
    #[serde(default)]
    pub sync_key: String,
    #[serde(default)]
    pub scopes: Vec<DeviceScope>,
}

/// 配对结果：被配对端返回自己的身份，以及授予的能力。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingGrant {
    pub device_id: String,
    pub scopes: Vec<DeviceScope>,
    pub peer: DeviceSummary,
    pub paired_at: String,
}

/// 生成配对码的结果（含给用户看的有效期）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingTicket {
    pub code: String,
    pub expires_at: String,
    pub ttl_secs: i64,
}

/// 同步包记录（导出/导入各一条）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncBundle {
    pub id: String,
    pub session_id: String,
    /// `export` / `import`
    pub direction: String,
    #[serde(default)]
    pub peer_id: Option<String>,
    pub bytes: i64,
    #[serde(default)]
    pub sha256: String,
    /// `ready` / `applied` / `failed`
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
    pub created_at: String,
}

/// 同步冲突：同 id 的本地与远端内容不一致，等用户裁决。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConflict {
    pub id: String,
    pub session_id: String,
    /// `message` / `block` / `document` / `session`
    pub entity: String,
    pub entity_id: String,
    pub local: Value,
    pub remote: Value,
    /// `pending` / `local` / `remote` / `merged`
    pub resolution: String,
    pub created_at: String,
    #[serde(default)]
    pub resolved_at: Option<String>,
}

/// 审计流水。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEvent {
    pub id: String,
    pub device_id: String,
    /// `in` / `out`
    pub direction: String,
    /// `pair` / `sync_export` / `sync_import` / `tool_call` / `revoke`
    pub action: String,
    #[serde(default)]
    pub target: String,
    /// `ok` / `denied` / `error`
    pub status: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub duration_ms: i64,
    pub created_at: String,
}

/// 审计动作常量，避免各处手写字符串。
pub mod actions {
    pub const PAIR: &str = "pair";
    pub const SYNC_EXPORT: &str = "sync_export";
    pub const SYNC_IMPORT: &str = "sync_import";
    pub const TOOL_CALL: &str = "tool_call";
    pub const REVOKE: &str = "revoke";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_parse_accepts_common_spellings() {
        assert_eq!(DeviceScope::parse("sync"), Some(DeviceScope::Sync));
        assert_eq!(
            DeviceScope::parse("remote-tools"),
            Some(DeviceScope::RemoteTools)
        );
        assert_eq!(
            DeviceScope::parse("remoteTools"),
            Some(DeviceScope::RemoteTools)
        );
        assert_eq!(DeviceScope::parse("Admin"), Some(DeviceScope::Admin));
        assert_eq!(DeviceScope::parse("unknown"), None);
    }

    #[test]
    fn remote_tools_default_is_read_only_set() {
        let device = Device {
            id: "dev_1".into(),
            name: "台式机".into(),
            platform: "linux-x86_64".into(),
            role: DeviceRole::Peer,
            secret_hash: String::new(),
            scopes: vec![DeviceScope::RemoteTools],
            base_url: "http://127.0.0.1:7787".into(),
            last_seen_at: None,
            revoked_at: None,
            meta: Value::Object(Default::default()),
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
        };
        assert!(device.remote_tools().contains(&"fs_read".to_string()));
        assert!(!device.remote_tools().contains(&"fs_write".to_string()));
        assert!(device.has_scope(DeviceScope::RemoteTools));
        assert!(device.is_active());
    }
}
