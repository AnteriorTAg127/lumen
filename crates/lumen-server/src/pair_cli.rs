//! 协作 CLI：生成配对码、用配对码加入另一台机器、查看与撤销设备。
//!
//! 设计取舍：这些命令直接操作本机数据库（与服务共用同一个 SQLite 文件，
//! WAL 模式下读写并发安全），因此不需要先启动 HTTP 服务；只有 `pair join`
//! 会向对端发一次 HTTP 请求。

use std::path::PathBuf;
use std::time::Duration;

use lumen_core::config::AppConfig;
use lumen_core::models::devices::{Device, DeviceRole, DeviceScope};
use lumen_core::Result;
use lumen_store::Store;
use serde_json::json;

/// 本机展示名：优先 `LUMEN_DEVICE_NAME`，其次 `HOSTNAME`/`COMPUTERNAME`，最后「本机」。
fn device_name() -> String {
    for key in ["LUMEN_DEVICE_NAME", "HOSTNAME", "COMPUTERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "本机".to_string()
}

/// 交互确认；非交互环境请加 `--yes`。
fn confirm(prompt: &str) -> Result<bool> {
    use std::io::{IsTerminal, Write};
    print!("{prompt} [y/N] ");
    std::io::stdout().flush().ok();
    if !std::io::stdin().is_terminal() {
        return Err(lumen_core::Error::bad_request("非交互环境请加 --yes"));
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok();
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "YES"))
}

/// `lumen pair` 的子动作。
#[derive(Debug, Clone, clap::Subcommand)]
pub enum PairAction {
    /// 在本机生成一次性配对码（默认 10 分钟有效）
    Code {
        /// 有效期（秒）
        #[arg(long, default_value_t = 600)]
        ttl_secs: i64,
    },
    /// 用配对码加入另一台机器（在本机登记对端，双方可互相同步）
    Join {
        /// 对端地址，例如 http://192.168.1.20:7787
        url: String,
        /// 6 位配对码
        #[arg(long)]
        code: String,
        /// 对端显示的名字（默认用对端返回的名字）
        #[arg(long)]
        name: Option<String>,
        /// 本机对外的地址（对端要用它回连同步；默认按 --host/--port 或 LUMEN_PORT 推断）
        #[arg(long, value_name = "URL")]
        base_url: Option<String>,
    },
}

/// `lumen device` 的子动作。
#[derive(Debug, Clone, clap::Subcommand)]
pub enum DeviceAction {
    /// 列出已知设备
    List {
        /// 输出 JSON（便于脚本处理）
        #[arg(long)]
        json: bool,
        /// 包含已撤销的设备
        #[arg(long)]
        all: bool,
    },
    /// 撤销一台设备：立即失去同步与远程调用能力
    Revoke {
        /// 设备 ID（`dev_...`）
        id: String,
        /// 跳过确认
        #[arg(long)]
        yes: bool,
    },
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("无法创建 tokio 运行时")
}

fn open_store(data_dir: Option<PathBuf>) -> Result<(AppConfig, Store)> {
    let config = AppConfig::resolve(data_dir, None)?;
    config.ensure_dirs()?;
    let store = Store::open(config.db_path())?;
    Ok((config, store))
}

#[allow(clippy::needless_pass_by_value)]
pub fn run_pair(action: PairAction, data_dir: Option<PathBuf>) -> i32 {
    let rt = runtime();
    match rt.block_on(run_pair_inner(action, data_dir)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("✗ {err}");
            1
        }
    }
}

async fn run_pair_inner(action: PairAction, data_dir: Option<PathBuf>) -> Result<()> {
    let (config, store) = open_store(data_dir)?;
    match action {
        PairAction::Code { ttl_secs } => {
            let ttl = ttl_secs.clamp(60, 3600);
            let code = store.create_pairing_code(ttl).await?;
            println!("配对码：{}", code.code);
            println!("有效期至：{}", code.expires_at);
            println!();
            println!("在另一台机器上执行：");
            println!(
                "  lumen pair join {} --code {}",
                config.base_url(),
                code.code
            );
            println!();
            println!(
                "提示：配对码只能使用一次；对端需要能访问本机 {}",
                config.base_url()
            );
            Ok(())
        }
        PairAction::Join {
            url,
            code,
            name,
            base_url,
        } => {
            let url = url.trim_end_matches('/').to_string();
            let self_device = store
                .ensure_self_device(&device_name(), std::env::consts::OS)
                .await?;
            // 48 位十六进制共享密钥，只在本机明文保存，对端存哈希
            let sync_key = lumen_store::devices::random_secret();
            let body = json!({
                "code": code.trim(),
                "name": device_name(),
                "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                "secretHash": lumen_store::devices::secret_hash(&sync_key),
                "baseUrl": base_url.clone().unwrap_or_else(|| config.base_url()),
                "syncKey": sync_key,
            });
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|err| {
                    lumen_core::Error::internal(format!("HTTP 客户端创建失败：{err}"))
                })?;
            let response = client
                .post(format!("{url}/api/pair/claim"))
                .json(&body)
                .send()
                .await
                .map_err(|err| lumen_core::Error::bad_request(format!("连接 {url} 失败：{err}")))?;
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if !status.is_success() {
                let message = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|value| value["error"].as_str().map(ToString::to_string))
                    .unwrap_or(text);
                return Err(lumen_core::Error::bad_request(format!(
                    "配对失败（HTTP {status}）：{message}"
                )));
            }
            let grant: serde_json::Value = serde_json::from_str(&text)
                .map_err(|err| lumen_core::Error::internal(format!("对端返回无法解析：{err}")))?;
            let peer_id = grant["deviceId"].as_str().unwrap_or_default().to_string();
            if peer_id.is_empty() {
                return Err(lumen_core::Error::internal("对端未返回设备 ID"));
            }
            let peer_name = name
                .unwrap_or_else(|| grant["peer"]["name"].as_str().unwrap_or("对端").to_string());
            let now = lumen_core::time::now_iso();
            let device = Device {
                id: peer_id.clone(),
                name: peer_name.clone(),
                platform: grant["peer"]["platform"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_string(),
                role: DeviceRole::Peer,
                secret_hash: lumen_store::devices::secret_hash(&sync_key),
                scopes: vec![DeviceScope::Sync, DeviceScope::RemoteTools],
                base_url: url.clone(),
                last_seen_at: Some(now.clone()),
                revoked_at: None,
                meta: json!({ "syncKey": sync_key, "pairedBy": "cli", "selfDeviceId": self_device.id }),
                created_at: now.clone(),
                updated_at: now,
            };
            store.insert_device(&device).await?;
            store
                .log_device_event(
                    &peer_id,
                    "out",
                    lumen_core::models::devices::actions::PAIR,
                    &peer_name,
                    "ok",
                    "命令行配对成功",
                    0,
                )
                .await?;
            println!("✓ 已与 {peer_name} 配对");
            println!("  设备 ID：{peer_id}");
            println!("  地址：{url}");
            println!("  能力：同步、远程工具（远程调用仍需逐次审批）");
            println!();
            println!(
                "提示：对端记录的本机地址是 {}；若对端回连不到，请用 --base-url 重配。",
                base_url.unwrap_or_else(|| config.base_url())
            );
            Ok(())
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
pub fn run_device(action: DeviceAction, data_dir: Option<PathBuf>) -> i32 {
    let rt = runtime();
    match rt.block_on(run_device_inner(action, data_dir)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("✗ {err}");
            1
        }
    }
}

async fn run_device_inner(action: DeviceAction, data_dir: Option<PathBuf>) -> Result<()> {
    let (_config, store) = open_store(data_dir)?;
    match action {
        DeviceAction::List { json, all } => {
            // 保证「本机」这一行始终存在，用户才知道自己是谁。
            store
                .ensure_self_device(&device_name(), std::env::consts::OS)
                .await?;
            let devices = store.list_devices(all).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&devices).unwrap_or_else(|_| "[]".into())
                );
                return Ok(());
            }
            if devices.is_empty() {
                println!("还没有配对设备。用 `lumen pair code` 生成配对码。");
                return Ok(());
            }
            println!(
                "{:<28} {:<14} {:<8} {:<18} 能力",
                "ID", "名字", "角色", "地址"
            );
            for device in devices {
                let scopes = device
                    .scopes
                    .iter()
                    .map(|scope| match scope {
                        DeviceScope::Sync => "同步",
                        DeviceScope::RemoteTools => "远程工具",
                        DeviceScope::Admin => "管理",
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let revoked = if device.revoked_at.is_some() {
                    "（已撤销）"
                } else {
                    ""
                };
                println!(
                    "{:<28} {:<14} {:<8} {:<18} {}{}",
                    device.id,
                    device.name,
                    match device.role {
                        DeviceRole::SelfDevice => "本机",
                        DeviceRole::Peer => "对端",
                    },
                    if device.base_url.is_empty() {
                        "—".to_string()
                    } else {
                        device.base_url.clone()
                    },
                    scopes,
                    revoked
                );
            }
            Ok(())
        }
        DeviceAction::Revoke { id, yes } => {
            let device = store.get_device(&id).await?;
            if device.role == DeviceRole::SelfDevice {
                return Err(lumen_core::Error::bad_request("不能撤销本机身份"));
            }
            if !yes && !confirm(&format!("撤销设备「{}」（{}）？", device.name, device.id))?
            {
                println!("已取消。");
                return Ok(());
            }
            let device = store.revoke_device(&id).await?;
            println!("✓ 已撤销 {}", device.name);
            println!("  对端立即失去同步与远程调用能力；重新配对即可恢复。");
            Ok(())
        }
    }
}
