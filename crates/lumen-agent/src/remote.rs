//! 里程碑 F3：远程工具代理。
//!
//! 两个方向：
//! - **出站**：本机把某个已配对设备的工具挂成动态工具源，名字是
//!   `remote__{deviceId}__{tool}`，调用时带 HMAC 票据打到对端
//!   `POST /api/remote/tools/{tool}/call`；
//! - **入站**：对端带着票据来调本机工具，由 `routes::remote` 校验签名、
//!   能力（`remoteTools` scope）与 allowlist 后再转给 `ToolRegistry`。
//!
//! 票据：`HMAC-SHA256(peer.syncKey, "{timestamp}\n{body}")`，时间戳 5 分钟内有效。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use lumen_core::config::AppConfig;
use lumen_core::models::devices::DeviceRole;
use lumen_core::models::{ApprovalMode, ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use lumen_store::Store;
use lumen_tools::ToolOutput;
use serde_json::{json, Value};
use sha2::Sha256;
use tracing::debug;

use lumen_core::new_id;

type HmacSha256 = Hmac<Sha256>;

/// 票据有效期（秒）。
pub const TICKET_TTL_SECS: i64 = 300;
/// 远端调用默认超时。
const REMOTE_TIMEOUT_SECS: u64 = 60;

/// 计算票据签名。
pub fn sign(key: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(key.as_bytes()).expect("HMAC 接受任意长度密钥");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b"\n");
    mac.update(body);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 常量时间比较签名。
pub fn verify(key: &str, timestamp: i64, body: &[u8], signature: &str) -> bool {
    let expected = sign(key, timestamp, body);
    if expected.len() != signature.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in expected.bytes().zip(signature.bytes()) {
        diff |= left ^ right;
    }
    diff == 0
}

/// 当前 Unix 秒。
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// 出站工具源。
pub struct RemoteTools {
    store: Arc<Store>,
    /// 保留配置：远程调用的默认超时与将来的 TLS 选项都从这里取。
    config: Arc<AppConfig>,
}

impl RemoteTools {
    pub fn new(store: Arc<Store>, config: Arc<AppConfig>) -> Arc<Self> {
        // 触发一次读取，保证配置字段参与构造（也便于将来在这里做前置校验）。
        let _ = config.base_url();
        Arc::new(Self { store, config })
    }

    /// `remote__dev_xxx__fs_read` → `(dev_xxx, fs_read)`。
    pub fn split_name(name: &str) -> Option<(&str, &str)> {
        let rest = name.strip_prefix("remote__")?;
        let (device, tool) = rest.split_once("__")?;
        if device.is_empty() || tool.is_empty() {
            return None;
        }
        Some((device, tool))
    }

    /// 某设备允许被远程调用的工具清单。
    pub fn tools_of(device: &lumen_core::models::devices::Device) -> Vec<String> {
        device
            .meta
            .get("remoteTools")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| {
                lumen_core::models::devices::DEFAULT_REMOTE_TOOLS
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect()
            })
    }

    async fn invoke(&self, device_id: &str, tool: &str, args: Value) -> Result<ToolOutput> {
        let device = self.store.get_device(device_id).await?;
        if !device.is_active() {
            return Err(Error::bad_request(format!("设备 {} 已撤销", device.name)));
        }
        if !device.has_scope(lumen_core::models::devices::DeviceScope::RemoteTools) {
            return Err(Error::bad_request(format!(
                "设备 {} 未授予远程工具能力",
                device.name
            )));
        }
        let key = device
            .meta
            .get("syncKey")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        if key.len() < 32 {
            return Err(Error::bad_request(format!(
                "设备 {} 没有共享密钥，请重新配对",
                device.name
            )));
        }
        // 票据里带的是「我是谁」，对端拿它查自己的设备表。
        let me = self
            .store
            .list_devices(false)
            .await?
            .into_iter()
            .find(|item| item.role == DeviceRole::SelfDevice)
            .map(|item| item.id)
            .ok_or_else(|| Error::internal("本机设备行缺失，无法签名远程调用"))?;
        let body = serde_json::to_vec(&json!({ "arguments": args, "sessionId": Value::Null }))?;
        let stamp = now_secs();
        let signature = sign(&key, stamp, &body);
        let url = format!(
            "{}/api/remote/tools/{}/call",
            device.base_url.trim_end_matches('/'),
            tool
        );
        let client = reqwest::Client::builder()
            .user_agent(format!("lumen/{}", self.config.base_url()))
            .timeout(std::time::Duration::from_secs(REMOTE_TIMEOUT_SECS))
            .build()
            .map_err(|err| Error::internal(format!("HTTP 客户端构造失败：{err}")))?;
        debug!("远程调用 {url}");
        let response = client
            .post(&url)
            .header("content-type", "application/json")
            .header("x-lumen-device", &me)
            .header("x-lumen-timestamp", stamp.to_string())
            .header("x-lumen-signature", signature)
            .body(body)
            .send()
            .await
            .map_err(|err| Error::provider(format!("调用 {url} 失败：{err}")))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(Error::provider(format!(
                "远端 {} 返回 HTTP {status}：{}",
                device.name,
                text.chars().take(300).collect::<String>()
            )));
        }
        let parsed: Value = serde_json::from_str(&text).unwrap_or(json!({ "content": text }));
        Ok(ToolOutput {
            content: parsed
                .get("content")
                .and_then(|value| value.as_str())
                .unwrap_or(&text)
                .to_string(),
            display: parsed.get("display").cloned(),
            is_error: parsed
                .get("isError")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        })
    }
}

#[async_trait]
impl lumen_tools::DynamicTools for RemoteTools {
    fn dynamic_specs(&self) -> Vec<ToolSpec> {
        // 同步取列表：这里只能拿到内存中的设备表快照，故用阻塞桥接
        // 交给上层定时刷新；调用期仍以 store 为准。
        let store = Arc::clone(&self.store);
        let devices = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(async { store.list_devices(false).await.ok() }))
                .unwrap_or_default()
        })
        .join()
        .unwrap_or_default();
        let mut specs = Vec::new();
        for device in devices {
            if device.role == DeviceRole::SelfDevice || !device.is_active() {
                continue;
            }
            if !device.has_scope(lumen_core::models::devices::DeviceScope::RemoteTools) {
                continue;
            }
            for tool in Self::tools_of(&device) {
                let name = format!("remote__{}__{}", device.id, tool);
                specs.push(ToolSpec {
                    name: name.clone(),
                    description: format!("在「{}」上执行 {}", device.name, tool),
                    parameters: json!({
                        "type": "object",
                        "properties": { "arguments": { "type": "object" } },
                        "additionalProperties": true
                    }),
                    read_only: lumen_core::models::devices::DEFAULT_REMOTE_TOOLS
                        .contains(&tool.as_str()),
                    dangerous: !lumen_core::models::devices::DEFAULT_REMOTE_TOOLS
                        .contains(&tool.as_str()),
                    source: ToolSource::Mcp {
                        server: format!("remote:{}", device.name),
                        tool: tool.clone(),
                    },
                });
            }
        }
        specs
    }

    fn has_dynamic(&self, name: &str) -> bool {
        Self::split_name(name).is_some()
    }

    fn approval_for(&self, name: &str) -> Option<ApprovalMode> {
        // 远程执行一律走审批（用户明确点过才允许动别人的机器）。
        Self::split_name(name).map(|_| ApprovalMode::Ask)
    }

    async fn call_dynamic(
        &self,
        _ctx: &lumen_tools::ToolContext,
        name: &str,
        args: Value,
    ) -> Option<Result<ToolOutput>> {
        let (device_id, tool) = Self::split_name(name)?;
        let inner = args
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| args.clone());
        Some(self.invoke(device_id, tool, inner).await)
    }
}

/// 入站校验结果。
pub struct Inbound {
    pub device_id: String,
    pub tool: String,
}

/// 校验入站票据：设备存在、未撤销、有 remote_tools 能力、工具在 allowlist 内。
pub async fn authorize(
    store: &Store,
    device_id: &str,
    tool: &str,
    timestamp: i64,
    body: &[u8],
    signature: &str,
) -> Result<Inbound> {
    let now = now_secs();
    if (now - timestamp).abs() > TICKET_TTL_SECS {
        return Err(Error::unauthorized("票据已过期，请校准两台设备的时钟"));
    }
    let device = store.get_device(device_id).await?;
    if !device.is_active() {
        return Err(Error::unauthorized("设备已撤销"));
    }
    if !device.has_scope(lumen_core::models::devices::DeviceScope::RemoteTools) {
        return Err(Error::unauthorized("设备没有远程工具能力"));
    }
    let key = device
        .meta
        .get("syncKey")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if key.len() < 32 || !verify(&key, timestamp, body, signature) {
        return Err(Error::unauthorized("签名校验失败"));
    }
    let allowed = RemoteTools::tools_of(&device);
    if !allowed.iter().any(|name| name == tool) {
        store
            .log_device_event(
                device_id,
                "in",
                lumen_core::models::devices::actions::TOOL_CALL,
                tool,
                "denied",
                "工具不在远程 allowlist 内",
                0,
            )
            .await?;
        return Err(Error::unauthorized(format!(
            "工具 {tool} 未在远程允许清单内"
        )));
    }
    Ok(Inbound {
        device_id: device_id.to_string(),
        tool: tool.to_string(),
    })
}

/// 便于前端展示：把内层参数包一层。
pub fn wrap_args(inner: Value) -> Value {
    json!({ "arguments": inner, "sessionId": Value::Null })
}

/// 生成一个用于审计的调用 id。
pub fn call_id() -> String {
    format!("rc_{}", new_id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify_roundtrip() {
        let body = b"{\"a\":1}";
        let stamp = 1_700_000_000;
        let signature = sign("0123456789abcdef0123456789abcdef", stamp, body);
        assert_eq!(signature.len(), 64);
        assert!(verify(
            "0123456789abcdef0123456789abcdef",
            stamp,
            body,
            &signature
        ));
        assert!(!verify(
            "0123456789abcdef0123456789abcdef",
            stamp + 1,
            body,
            &signature
        ));
        assert!(!verify(
            "ffffffffffffffffffffffffffffffff",
            stamp,
            body,
            &signature
        ));
    }

    #[test]
    fn tool_name_splits() {
        assert_eq!(
            RemoteTools::split_name("remote__dev_1__fs_read"),
            Some(("dev_1", "fs_read"))
        );
        assert_eq!(RemoteTools::split_name("fs_read"), None);
        assert_eq!(RemoteTools::split_name("remote__dev_1__"), None);
        assert_eq!(RemoteTools::split_name("remote____fs_read"), None);
    }

    #[test]
    fn allowlist_defaults_to_read_only_tools() {
        let device = lumen_core::models::devices::Device {
            id: "dev_x".into(),
            name: "x".into(),
            platform: "linux".into(),
            role: DeviceRole::Peer,
            secret_hash: String::new(),
            scopes: vec![lumen_core::models::devices::DeviceScope::RemoteTools],
            base_url: "http://127.0.0.1:1".into(),
            last_seen_at: None,
            revoked_at: None,
            meta: json!({}),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let tools = RemoteTools::tools_of(&device);
        assert!(tools.contains(&"fs_read".to_string()));
        assert!(!tools.contains(&"shell".to_string()));
    }
}
