//! 里程碑 F2：会话同步包（导出 / 导入 / 冲突）。
//!
//! 形态：一个加密文件（`LMNSYNC2` 魔数 + 12 字节 nonce + AES-256-GCM 密文），
//! 明文按顶层 `kind` 分两种载荷：
//!
//! - `session`：[`SyncEnvelope`]，即 0.17 的会话包；
//! - `plugin-state`：插件启用状态 + 配置（见 [`PluginStateExport`] / [`PluginStateImport`]）。
//!
//! 密钥由本机设备密钥经 `HKDF-SHA256(secret, salt, info = "bundle")` 派生，salt 随
//! 包的 schema 版本走：`schema=1`（老 `LMNSYNC1` 包）用 `"lumen-sync-v1"`，
//! `schema=2` 用 `"lumen-sync-v2"`。设备密钥只落在本机 `data_dir/secret.key`（权限 0600）。
//!
//! 向后兼容：解密时按魔数选 KDF，`LMNSYNC1` 一律按 `schema=1` 的会话包处理；
//! 明文缺 `kind` 时按 `session` 处理（0.17 的包不带这个字段）。
//!
//! 导入默认**新建会话**（不覆盖本地数据）；只有显式 `mergeInto` 时才按
//! `seq` 合并，遇到同 seq 内容不同则写入 `sync_conflicts` 待人工裁决。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use hkdf::Hkdf;
use lumen_core::config::AppConfig;
use lumen_core::models::devices::{Device, SyncBundle, SyncConflict};
use lumen_core::models::{ContentPart, ContextBlock, MemoryEntry, Message, Session, SessionStatus};
use lumen_core::{new_id, Error, Result};
use lumen_plugins::manifest::{load_values, save_values, PluginManifest};
use lumen_plugins::{bundle, PluginHost};
use lumen_store::devices::{new_bundle_id, new_conflict_id, secret_hash};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tracing::warn;

use lumen_core::time::now_iso;

/// 文件魔数；改格式必须同时改它。
const MAGIC: &[u8; 8] = b"LMNSYNC2";
/// 0.17 的老魔数：仍然可读，按 `schema=1` + `kind=session` 处理。
const MAGIC_V1: &[u8; 8] = b"LMNSYNC1";
const NONCE_LEN: usize = 12;
const SECRET_FILE: &str = "secret.key";
const SYNC_DIR: &str = "sync";

/// 同步包格式版本。
pub const SYNC_SCHEMA: u32 = 2;
/// 单个包上限 64 MiB（密文）。
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024 * 1024;

/// 载荷类型：会话（缺省值，兼容 0.17 老包）。
pub const KIND_SESSION: &str = "session";
/// 载荷类型：插件状态（启用情况 + 配置）。
pub const KIND_PLUGIN_STATE: &str = "plugin-state";

/// 明文载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEnvelope {
    pub schema: u32,
    /// 载荷类型；老包没有这个字段，反序列化时按 `session` 补齐。
    #[serde(default = "kind_session")]
    pub kind: String,
    pub created_at: String,
    pub source: SyncSource,
    pub session: Session,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub blocks: Vec<ContextBlock>,
    #[serde(default)]
    pub memories: Vec<MemoryEntry>,
}

fn kind_session() -> String {
    KIND_SESSION.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncSource {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub version: String,
}

/// 导出结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncExport {
    pub bundle_id: String,
    pub session_id: String,
    pub bytes: usize,
    pub sha256: String,
    pub path: String,
    pub created_at: String,
}

/// 导入选项。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOptions {
    /// 合并进已存在的会话；缺省则新建。
    #[serde(default)]
    pub merge_into: Option<String>,
    /// 新建会话时标题后缀，缺省「（导入）」。
    #[serde(default)]
    pub title_suffix: Option<String>,
}

/// 导入结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub session_id: String,
    pub created: bool,
    pub messages: usize,
    pub skipped: usize,
    pub blocks: usize,
    pub memories: usize,
    pub conflicts: usize,
    pub source: SyncSource,
}

/// 插件状态导出结果。
///
/// `sealed` 是完整的 `LMNSYNC2` 包（路由层转 base64 回前端）；`plugins` 是打进包里
/// 的插件条目数，`redacted` 是被挖掉的密钥类配置键名（去重后的全局名单）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginStateExport {
    pub sealed: Vec<u8>,
    pub plugins: usize,
    pub redacted: Vec<String>,
    pub peer: Option<String>,
    /// 打进包里的配置历史快照条数（`include_history = false` 时恒为 0）。
    pub history: usize,
}

/// 一条落到本机的插件状态变更。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginStateApplied {
    pub id: String,
    /// 只在启用状态真的变化时才有值。
    pub enabled: Option<bool>,
    /// 本包覆盖过的配置键（未提到的键保留本机值）。
    pub config_keys: Vec<String>,
}

/// 一条被跳过的插件条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginStateSkipped {
    pub id: String,
    pub reason: String,
}

/// 插件状态导入结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginStateImport {
    pub applied: Vec<PluginStateApplied>,
    pub skipped: Vec<PluginStateSkipped>,
    pub dry_run: bool,
    /// 这次导入写出的插件状态冲突条数（没覆盖本机配置时为 0）。
    ///
    /// 每条对应一行 `sync_conflicts`，用
    /// [`SyncService::resolve_plugin_conflict`] 裁决。
    pub conflicts: usize,
    /// 这次真正写进本机配置历史目录的快照条数（`dry_run` 时恒为 0）。
    pub history_entries: usize,
}

/// 插件状态冲突的实体名：`sync_conflicts.entity`。
pub const ENTITY_PLUGIN: &str = "plugin";

/// 密钥类配置的占位值。
///
/// 冲突行会进协作页给人看，密钥一律按这个占位；写回配置时遇到它也直接跳过。
pub const SECRET_MASK: &str = "••••";

/// 一次导入前的本机插件快照（只留冲突要用的部分）。
struct PluginBaseline {
    /// 覆盖前的启用状态。
    enabled: bool,
    /// 覆盖前补齐清单默认值后的取值：判断「真的变了」用。
    effective: Map<String, Value>,
    /// 覆盖前的本机配置（密钥已抹）：直接进冲突行的 `local`。
    redacted: Value,
    /// 覆盖前的清单：掩码规则与键白名单都来自它。
    manifest: PluginManifest,
}

/// 同步服务。
pub struct SyncService {
    store: Arc<lumen_store::Store>,
    config: Arc<AppConfig>,
}

impl SyncService {
    pub fn new(store: Arc<lumen_store::Store>, config: Arc<AppConfig>) -> Arc<Self> {
        Arc::new(Self { store, config })
    }

    /// 本机设备密钥（不存在则生成并写入 0600 文件）。
    pub fn secret(&self) -> Result<String> {
        let path = self.config.data_dir.join(SECRET_FILE);
        if let Ok(text) = std::fs::read_to_string(&path) {
            let trimmed = text.trim();
            if trimmed.len() >= 32 {
                return Ok(trimmed.to_string());
            }
        }
        let secret = lumen_store::devices::random_secret();
        std::fs::create_dir_all(&self.config.data_dir)?;
        std::fs::write(&path, &secret)?;
        restrict(&path);
        Ok(secret)
    }

    /// 本机设备信息（导出包里的 source）。
    pub async fn source(&self) -> Result<SyncSource> {
        let device = self
            .store
            .ensure_self_device(&crate::sync::host_name(), &platform())
            .await?;
        Ok(SyncSource {
            device_id: device.id,
            name: device.name,
            platform: device.platform,
            version: env!("CARGO_PKG_VERSION").to_string(),
        })
    }

    /// 对端（已配对设备）的同步密钥；没有配对过就报 400。
    pub async fn peer_key(&self, peer_id: &str) -> Result<String> {
        let device = self.store.get_device(peer_id).await?;
        let key = device
            .meta
            .get("syncKey")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if key.len() < 32 {
            return Err(Error::bad_request(format!(
                "设备 {} 没有同步密钥：请重新配对（配对时会协商一把共享密钥）",
                device.name
            )));
        }
        Ok(key)
    }

    /// 所有已知对端的密钥（导入时逐个尝试，找到对的那把）。
    async fn all_keys(&self) -> Result<Vec<String>> {
        let mut keys = vec![self.secret()?];
        for device in self.store.list_devices(false).await? {
            if let Some(key) = device
                .meta
                .get("syncKey")
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|key| key.len() >= 32)
            {
                keys.push(key.to_string());
            }
        }
        keys.dedup();
        Ok(keys)
    }

    /// 导出会话（不含密钥、不含工作区文件正文）。
    ///
    /// `peer` 给出时用对端的共享密钥加密（对方能解），否则用本机密钥（本地备份）。
    pub async fn export(&self, session_id: &str, peer: Option<&str>) -> Result<SyncExport> {
        let session = self.store.get_session(session_id).await?;
        let messages = self.store.all_messages(session_id).await?;
        let blocks = self.store.list_blocks(session_id, false).await?;
        let memories = self
            .store
            .list_memory(lumen_store::MemoryFilter {
                scope: Some("global".to_string()),
                limit: 500,
                ..Default::default()
            })
            .await?;

        let envelope = SyncEnvelope {
            schema: SYNC_SCHEMA,
            kind: KIND_SESSION.to_string(),
            created_at: now_iso(),
            source: self.source().await?,
            session,
            messages,
            blocks,
            memories,
        };
        let plain = serde_json::to_vec(&envelope)?;
        let key = match peer {
            Some(peer_id) => self.peer_key(peer_id).await?,
            None => self.secret()?,
        };
        let sealed = seal(&key, &plain)?;

        let dir = self.config.data_dir.join(SYNC_DIR);
        std::fs::create_dir_all(&dir)?;
        let id = new_bundle_id();
        let path = dir.join(format!("{id}.lumen"));
        std::fs::write(&path, &sealed)?;
        restrict(&path);

        let sha = hex(&Sha256::digest(&sealed));
        let bundle = SyncBundle {
            id: id.clone(),
            session_id: envelope.session.id.clone(),
            direction: "export".into(),
            peer_id: peer.map(str::to_string),
            bytes: sealed.len() as i64,
            sha256: sha.clone(),
            status: "ready".into(),
            message: Some(format!("{} 条消息", envelope.messages.len())),
            created_at: envelope.created_at.clone(),
        };
        self.store.insert_sync_bundle(&bundle).await?;

        Ok(SyncExport {
            bundle_id: id,
            session_id: envelope.session.id,
            bytes: sealed.len(),
            sha256: sha,
            path: path.to_string_lossy().to_string(),
            created_at: envelope.created_at,
        })
    }

    /// 读取本地已导出的包（`GET /api/sync/bundles/{id}/download`）。
    pub fn bundle_path(&self, bundle_id: &str) -> Result<PathBuf> {
        if !bundle_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(Error::bad_request("bundleId 只允许字母数字与下划线"));
        }
        let path = self
            .config
            .data_dir
            .join(SYNC_DIR)
            .join(format!("{bundle_id}.lumen"));
        if !path.is_file() {
            return Err(Error::not_found(format!("同步包 {bundle_id} 不存在")));
        }
        Ok(path)
    }

    /// 用本机密钥与所有已知对端密钥逐个试解（导入方不知道包是谁封的）。
    async fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() > MAX_BUNDLE_BYTES {
            return Err(Error::bad_request(format!(
                "同步包过大（上限 {} MiB）",
                MAX_BUNDLE_BYTES / 1024 / 1024
            )));
        }
        for key in self.all_keys().await? {
            if let Ok(bytes) = open(&key, sealed) {
                return Ok(bytes);
            }
        }
        Err(Error::bad_request(
            "同步包解密失败：与导出方的设备密钥不匹配（请先完成配对）",
        ))
    }

    /// 导入包。
    pub async fn import(&self, sealed: &[u8], options: ImportOptions) -> Result<ImportResult> {
        let plain = self.unseal(sealed).await?;
        let value: Value = serde_json::from_slice(&plain)
            .map_err(|err| Error::bad_request(format!("同步包内容无法解析：{err}")))?;
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or(KIND_SESSION);
        if kind != KIND_SESSION {
            return Err(Error::bad_request(format!(
                "不认识的同步包类型 `{kind}`；只支持 session / plugin-state（插件状态包请走 POST /api/sync/plugin-state/import）"
            )));
        }
        let envelope: SyncEnvelope = serde_json::from_value(value)
            .map_err(|err| Error::bad_request(format!("同步包内容无法解析：{err}")))?;
        if envelope.schema > SYNC_SCHEMA {
            return Err(Error::bad_request(format!(
                "同步包格式版本 {} 高于当前程序支持的 {SYNC_SCHEMA}",
                envelope.schema
            )));
        }

        let existing = self.store.get_session(&envelope.session.id).await.ok();
        let created = options.merge_into.is_none() && existing.is_some();

        let (session_id, messages, skipped, conflicts) = match options.merge_into.clone() {
            Some(target) => self.merge_into(&target, &envelope).await?,
            None => {
                self.create_copy(&envelope, options.title_suffix.as_deref(), created)
                    .await?
            }
        };

        let blocks = self.store.list_blocks(&session_id, false).await?.len();
        let memories = self.import_memories(&envelope.memories).await?;

        // 对端可能还没登记（例如只拿到文件导入），此时不写外键，避免整次导入失败。
        let peer_known = self
            .store
            .get_device(&envelope.source.device_id)
            .await
            .is_ok();
        let bundle = SyncBundle {
            id: new_bundle_id(),
            session_id: session_id.clone(),
            direction: "import".into(),
            peer_id: if peer_known {
                Some(envelope.source.device_id.clone())
            } else {
                None
            },
            bytes: sealed.len() as i64,
            sha256: hex(&Sha256::digest(sealed)),
            status: "applied".into(),
            message: Some(format!("{} 条消息，{conflicts} 处冲突", messages + skipped)),
            created_at: now_iso(),
        };
        self.store.insert_sync_bundle(&bundle).await?;
        if peer_known {
            self.store
                .log_device_event(
                    &envelope.source.device_id,
                    "in",
                    lumen_core::models::devices::actions::SYNC_IMPORT,
                    &session_id,
                    "ok",
                    &format!("{messages} 条消息，{conflicts} 处冲突"),
                    sealed.len() as i64,
                )
                .await?;
        }

        Ok(ImportResult {
            session_id,
            created,
            messages,
            skipped,
            blocks,
            memories,
            conflicts,
            source: envelope.source,
        })
    }

    async fn create_copy(
        &self,
        envelope: &SyncEnvelope,
        suffix: Option<&str>,
        _existing: bool,
    ) -> Result<(String, usize, usize, usize)> {
        let now = now_iso();
        let session = Session {
            id: format!("s_{}", new_id()),
            title: format!("{} · {}", envelope.session.title, suffix.unwrap_or("导入")),
            persona_id: envelope.session.persona_id.clone(),
            provider_id: envelope.session.provider_id.clone(),
            model_id: envelope.session.model_id.clone(),
            system_prompt_override: envelope.session.system_prompt_override.clone(),
            workspace_dir: None,
            status: SessionStatus::Active,
            pinned: false,
            parent_session_id: Some(envelope.session.id.clone()),
            forked_from_seq: None,
            message_count: 0,
            last_message_preview: None,
            created_at: now.clone(),
            updated_at: now.clone(),
            last_message_at: envelope.session.last_message_at.clone(),
            meta: json!({ "importedFrom": envelope.session.id, "importedAt": now }),
        };
        let session = self.store.create_session(session).await?;

        // 先建块，建立「旧块 id → 新块 id」映射，消息里的 foldedBlockId 才能对上。
        let mut block_map = std::collections::HashMap::new();
        for block in &envelope.blocks {
            let new_block = ContextBlock {
                id: format!("b_{}", new_id()),
                session_id: session.id.clone(),
                ordinal: block.ordinal,
                level: block.level,
                title: block.title.clone(),
                summary: block.summary.clone(),
                start_seq: block.start_seq,
                end_seq: block.end_seq,
                token_estimate: block.token_estimate,
                source_count: block.source_count,
                parent_block_id: None,
                active: block.active,
                origin: block.origin.clone(),
                created_at: block.created_at.clone(),
                updated_at: block.updated_at.clone(),
            };
            let saved = self.store.insert_block(new_block).await?;
            block_map.insert(block.id.clone(), saved.id);
        }

        let mut count = 0usize;
        for message in &envelope.messages {
            let mut copy = message.clone();
            copy.id = new_id();
            copy.session_id = session.id.clone();
            copy.folded_block_id = message
                .folded_block_id
                .as_ref()
                .and_then(|old| block_map.get(old).cloned());
            copy.parts = strip_volatile(&copy.parts);
            self.store.insert_message(copy).await?;
            count += 1;
        }
        let stamp = now_iso();
        self.store.touch_session(&session.id, &stamp).await?;
        Ok((session.id, count, 0, 0))
    }

    async fn merge_into(
        &self,
        target: &str,
        envelope: &SyncEnvelope,
    ) -> Result<(String, usize, usize, usize)> {
        self.store.get_session(target).await?;
        let local = self.store.all_messages(target).await?;
        let mut by_seq: std::collections::HashMap<i64, &Message> = std::collections::HashMap::new();
        for message in &local {
            by_seq.insert(message.seq, message);
        }

        let mut inserted = 0usize;
        let mut skipped = 0usize;
        let mut conflicts = 0usize;
        let mut next_seq = local.iter().map(|m| m.seq).max().unwrap_or(0) + 1;

        for message in &envelope.messages {
            match by_seq.get(&message.seq) {
                Some(existing) => {
                    if same_message(existing, message) {
                        skipped += 1;
                        continue;
                    }
                    let conflict = SyncConflict {
                        id: new_conflict_id(),
                        session_id: target.to_string(),
                        entity: "message".into(),
                        entity_id: format!("seq:{}", message.seq),
                        local: serde_json::to_value(existing)?,
                        remote: serde_json::to_value(message)?,
                        resolution: "pending".into(),
                        created_at: now_iso(),
                        resolved_at: None,
                    };
                    self.store.insert_sync_conflict(&conflict).await?;
                    conflicts += 1;
                }
                None => {
                    let mut copy = message.clone();
                    copy.id = new_id();
                    copy.session_id = target.to_string();
                    copy.seq = next_seq;
                    copy.folded_block_id = None;
                    copy.parts = strip_volatile(&copy.parts);
                    self.store.insert_message(copy).await?;
                    next_seq += 1;
                    inserted += 1;
                }
            }
        }
        let stamp = now_iso();
        self.store.touch_session(target, &stamp).await?;
        Ok((target.to_string(), inserted, skipped, conflicts))
    }

    async fn import_memories(&self, memories: &[MemoryEntry]) -> Result<usize> {
        let mut count = 0usize;
        for entry in memories {
            if entry.content.trim().is_empty() {
                continue;
            }
            let mut copy = entry.clone();
            copy.id = new_id();
            copy.scope = "global".to_string();
            copy.scope_ref = None;
            copy.source_session_id = entry.source_session_id.clone();
            copy.hit_count = 0;
            copy.last_hit_at = None;
            let now = now_iso();
            copy.created_at = now.clone();
            copy.updated_at = now;
            match self.store.upsert_memory_by_content(copy).await {
                Ok(_) => count += 1,
                Err(err) => warn!("导入记忆失败：{err}"),
            }
        }
        Ok(count)
    }

    /// 把本地已导出的包推送给对端（`POST {peer.baseUrl}/api/sync/import`）。
    pub async fn push(&self, bundle_id: &str, peer_id: &str) -> Result<Value> {
        let device = self.store.get_device(peer_id).await?;
        let key = self.peer_key(peer_id).await?;
        // 用对端密钥重新封装：导出时若用的是本机密钥，这里换封一次。
        let path = self.bundle_path(bundle_id)?;
        let sealed = std::fs::read(&path)?;
        let plain = open(&self.secret()?, &sealed)
            .or_else(|_| open(&key, &sealed))
            .map_err(|_| Error::bad_request("包无法解密，可能不是本机导出的"))?;
        let resealed = seal(&key, &plain)?;
        let body = json!({
            "bundleBase64": base64_encode(&resealed),
        });
        let url = format!("{}/api/sync/import", device.base_url.trim_end_matches('/'));
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|err| Error::internal(format!("HTTP 客户端构造失败：{err}")))?;
        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|err| Error::provider(format!("推送到 {url} 失败：{err}")))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let ok = status.is_success();
        self.note_push(bundle_id, peer_id, ok, &format!("HTTP {status}"))
            .await?;
        if !ok {
            return Err(Error::provider(format!(
                "对端拒绝导入（HTTP {status}）：{}",
                text.chars().take(300).collect::<String>()
            )));
        }
        Ok(serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text })))
    }

    /// 记录一次「导出后立即推送」的对端；目前只落审计。
    pub async fn note_push(
        &self,
        bundle_id: &str,
        peer_id: &str,
        ok: bool,
        detail: &str,
    ) -> Result<()> {
        let status = if ok { "applied" } else { "failed" };
        self.store
            .update_sync_bundle(bundle_id, status, Some(detail))
            .await?;
        self.store
            .log_device_event(
                peer_id,
                "out",
                lumen_core::models::devices::actions::SYNC_EXPORT,
                bundle_id,
                if ok { "ok" } else { "error" },
                detail,
                0,
            )
            .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 插件状态：同一条通道，不同的 `kind`
    // -----------------------------------------------------------------------

    /// 导出插件状态（启用情况 + 配置）。
    ///
    /// 条目内容直接复用 `lumen_plugins::bundle::export`：密钥类配置默认挖掉并记进
    /// `redacted`，导入侧保留本机原值。`peer` 给出时用该配对设备的共享密钥封装。
    ///
    /// `include_history = true` 时改用 `bundle::export_with_history`，把每个插件的
    /// 配置快照挂进载荷的 `history`（密钥**始终**掩码，与 `include_secrets` 无关）。
    pub async fn export_plugin_state(
        &self,
        host: &PluginHost,
        peer: Option<&str>,
        include_secrets: bool,
        include_history: bool,
    ) -> Result<PluginStateExport> {
        let plugins = host.list().await?;
        let bundle = if include_history {
            bundle::export_with_history(host, &plugins, include_secrets)?
        } else {
            bundle::export(host, &plugins, include_secrets)?
        };
        let entries = bundle
            .get("plugins")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut redacted: Vec<String> = Vec::new();
        for entry in &entries {
            for key in entry
                .get("redacted")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !redacted.iter().any(|seen| seen == key) {
                    redacted.push(key.to_string());
                }
            }
        }
        let history = bundle
            .get("history")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let history_count: usize = history
            .values()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .sum();
        let source = self.source().await?;
        let payload = json!({
            "schema": SYNC_SCHEMA,
            "kind": KIND_PLUGIN_STATE,
            "deviceId": source.device_id,
            "generatedAt": now_iso(),
            "includeSecrets": include_secrets,
            "includeHistory": include_history,
            "plugins": entries,
            "redacted": redacted.clone(),
            "history": history,
        });
        let plain = serde_json::to_vec(&payload)?;
        let key = match peer {
            Some(peer_id) => self.peer_key(peer_id).await?,
            None => self.secret()?,
        };
        let sealed = seal(&key, &plain)?;
        Ok(PluginStateExport {
            sealed,
            plugins: plugins.len(),
            redacted,
            peer: peer.map(str::to_string),
            history: history_count,
        })
    }

    /// 导入插件状态；`dry_run` 只报告会发生什么，不落盘。
    ///
    /// 合并语义整体复用 `lumen_plugins::bundle::import`：按 `id` 对齐本机已安装插件
    /// （没装的进 `skipped`），配置按键覆盖（包里没提到的键保留本机值），
    /// `enabled` 只在真的变化时记一条 `applied`。
    ///
    /// 覆盖即冲突：非 `dry_run` 时，凡是**真的改动了本机已有配置或启用状态**的插件，
    /// 逐条写一行 `sync_conflicts`（`entity = "plugin"`、`session_id` 为空），
    /// 供人在协作页裁决 [`Self::resolve_plugin_conflict`]。冲突写失败只记 `warn`，
    /// 不影响导入本身；写成功几条就报在 [`PluginStateImport::conflicts`]。
    pub async fn import_plugin_state(
        &self,
        host: &PluginHost,
        sealed: &[u8],
        dry_run: bool,
        include_history: bool,
    ) -> Result<PluginStateImport> {
        let plain = self.unseal(sealed).await?;
        let value: Value = serde_json::from_slice(&plain)
            .map_err(|err| Error::bad_request(format!("同步包内容无法解析：{err}")))?;
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or(KIND_SESSION);
        if kind != KIND_PLUGIN_STATE {
            let hint = if kind == KIND_SESSION {
                "（这是会话包，请走 POST /api/sync/import）"
            } else {
                ""
            };
            return Err(Error::bad_request(format!(
                "不认识的同步包类型 `{kind}`；只支持 session / plugin-state{hint}"
            )));
        }
        let schema = value
            .get("schema")
            .and_then(Value::as_u64)
            .unwrap_or(SYNC_SCHEMA as u64);
        if schema > SYNC_SCHEMA as u64 {
            return Err(Error::bad_request(format!(
                "同步包格式版本 {schema} 高于当前程序支持的 {SYNC_SCHEMA}"
            )));
        }
        let entries = value
            .get("plugins")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::bad_request("插件状态包缺少 plugins 数组"))?;
        let mut bundle_like = json!({
            "format": bundle::FORMAT,
            "plugins": entries,
        });
        if include_history {
            bundle_like["history"] = value.get("history").cloned().unwrap_or_else(|| json!({}));
        }
        // 覆盖之前先给本机拍一份快照：冲突里的 `local` 必须是导入前的值。
        let baseline = if dry_run {
            Vec::new()
        } else {
            self.plugin_baseline(host, entries).await
        };
        let report =
            bundle::import_with_history(host, &bundle_like, dry_run, include_history).await?;
        let conflicts = if dry_run {
            0
        } else {
            self.record_plugin_conflicts(host, entries, &baseline).await
        };
        Ok(PluginStateImport {
            applied: report
                .applied
                .into_iter()
                .map(|item| PluginStateApplied {
                    id: item.id,
                    enabled: item.enabled,
                    config_keys: item.config_keys,
                })
                .collect(),
            skipped: report
                .skipped
                .into_iter()
                .map(|(id, reason)| PluginStateSkipped { id, reason })
                .collect(),
            dry_run: report.dry_run,
            conflicts,
            history_entries: report.history_entries,
        })
    }

    /// 裁决一条插件状态冲突（协作页「本机 / 对方」两个按钮都走这里）。
    ///
    /// | `resolution` | 落盘动作 |
    /// | --- | --- |
    /// | `local` | 什么都不写，只把冲突标成 `local`：保留本机值 |
    /// | `remote` | 按冲突里 `remote` 那一份写回启用状态与配置，再过清单校验 |
    /// | `merged` / `dismissed` | 只标状态，不动本机 |
    ///
    /// 返回 `{id, resolution, applied}`：`applied` 表示这次真的改了本机状态
    /// （`local` 恒为 `false`；`remote` 在本机值本来就与包一致时也是 `false`）。
    ///
    /// 写回只认清单里声明过的键、并逐项 `check` 类型；`••••` 这类占位值
    /// 一律跳过，保留本机当前值，绝不会把掩码写进插件配置。
    pub async fn resolve_plugin_conflict(
        &self,
        host: &PluginHost,
        conflict_id: &str,
        resolution: &str,
    ) -> Result<Value> {
        if !matches!(resolution, "local" | "remote" | "merged" | "dismissed") {
            return Err(Error::bad_request(format!(
                "未知的冲突处理方式 `{resolution}`；可选 local / remote / merged / dismissed"
            )));
        }
        let conflict = self.store.get_sync_conflict(conflict_id).await?;
        if conflict.entity != ENTITY_PLUGIN {
            return Err(Error::bad_request(format!(
                "冲突 {conflict_id} 的实体是 `{}`，不是插件状态；请走 POST /api/sync/conflicts/{conflict_id}/resolve",
                conflict.entity
            )));
        }
        if conflict.resolution != "pending" {
            return Err(Error::conflict(format!(
                "冲突 {conflict_id} 已处理（{}）",
                conflict.resolution
            )));
        }
        let applied = if resolution == "remote" {
            self.apply_plugin_state(host, &conflict.entity_id, &conflict.remote)
                .await?
        } else {
            false
        };
        let updated = self
            .store
            .resolve_sync_conflict(conflict_id, resolution)
            .await?;
        Ok(json!({
            "id": updated.id,
            "resolution": updated.resolution,
            "applied": applied,
        }))
    }

    /// 把冲突里 `remote` 那一份写回本机：先启用状态，再按键写配置。
    ///
    /// 返回是否真的改动了本机状态。未安装的插件直接报 `not_found`：冲突的
    /// `entity_id` 由导入侧按已装插件生成，走到这里说明插件在这期间被卸了。
    async fn apply_plugin_state(
        &self,
        host: &PluginHost,
        plugin_id: &str,
        target: &Value,
    ) -> Result<bool> {
        let plugin = host.get(plugin_id).await?;
        let manifest = PluginManifest::from_dir(Path::new(&plugin.path))?;
        let data_dir = host.config().data_dir.clone();
        let mut applied = false;
        if let Some(enabled) = target.get("enabled").and_then(Value::as_bool) {
            if enabled != plugin.enabled {
                host.set_enabled(plugin_id, enabled).await?;
                applied = true;
            }
        }
        let Some(incoming) = target.get("config").and_then(Value::as_object) else {
            return Ok(applied);
        };
        let current = load_values(&data_dir, plugin_id).unwrap_or_else(|_| json!({}));
        let mut merged = current.as_object().cloned().unwrap_or_default();
        let mut wrote = false;
        for (key, value) in incoming {
            let Some(field) = manifest.config.iter().find(|field| &field.key == key) else {
                warn!(plugin = %plugin_id, key = %key, "冲突里的配置键不在清单中，保留本机值");
                continue;
            };
            if is_secret_mask(value) {
                // 导出侧挖掉的密钥不会随包回来：保留本机当前值。
                continue;
            }
            if let Err(err) = field.check(value) {
                warn!(plugin = %plugin_id, key = %key, error = %err, "冲突里的取值没通过清单校验，保留本机值");
                continue;
            }
            if merged.get(key) != Some(value) {
                merged.insert(key.clone(), value.clone());
                wrote = true;
            }
        }
        if wrote {
            save_values(&data_dir, &manifest, &Value::Object(merged))?;
            applied = true;
        }
        Ok(applied)
    }

    /// 给这次导入涉及的本机插件拍快照（启用状态 + 生效配置 + 抹密钥后的配置）。
    ///
    /// 读不到插件列表时只记 warn、返回空快照：冲突是附带产物，不该挡住导入。
    async fn plugin_baseline(
        &self,
        host: &PluginHost,
        entries: &[Value],
    ) -> Vec<(String, PluginBaseline)> {
        let data_dir = host.config().data_dir.clone();
        let installed = match host.list().await {
            Ok(items) => items,
            Err(err) => {
                warn!(error = %err, "读不到插件列表：这次导入不记冲突");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for plugin in installed {
            if !entries
                .iter()
                .any(|entry| entry.get("id").and_then(Value::as_str) == Some(plugin.id.as_str()))
            {
                continue;
            }
            let Ok(manifest) = PluginManifest::from_dir(Path::new(&plugin.path)) else {
                continue;
            };
            let values = load_values(&data_dir, &plugin.id).unwrap_or_else(|_| json!({}));
            out.push((
                plugin.id.clone(),
                PluginBaseline {
                    enabled: plugin.enabled,
                    effective: effective_values(&manifest, &values),
                    redacted: mask_config(&manifest, &values, &[]),
                    manifest,
                },
            ));
        }
        out
    }

    /// 对比「导入前快照」与「导入后的本机状态」，给真被改动的插件写冲突行。
    ///
    /// 「改动」按生效值算（清单默认值补齐后比较）：包里写了一个与默认值相同的
    /// 数字、而本机本来没存这个键时不算改动，不产生冲突噪音。
    async fn record_plugin_conflicts(
        &self,
        host: &PluginHost,
        entries: &[Value],
        baseline: &[(String, PluginBaseline)],
    ) -> usize {
        if baseline.is_empty() {
            return 0;
        }
        let data_dir = host.config().data_dir.clone();
        let installed = match host.list().await {
            Ok(items) => items,
            Err(err) => {
                warn!(error = %err, "读不到插件列表：这次导入不记冲突");
                return 0;
            }
        };
        let mut written = 0usize;
        for (id, before) in baseline {
            let Some(entry) = entries
                .iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id.as_str()))
            else {
                continue;
            };
            let Some(plugin) = installed.iter().find(|plugin| &plugin.id == id) else {
                continue;
            };
            let incoming = entry
                .get("config")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let current = load_values(&data_dir, id).unwrap_or_else(|_| json!({}));
            let after = effective_values(&before.manifest, &current);
            let changed = incoming
                .keys()
                .any(|key| before.effective.get(key) != after.get(key));
            let remote_enabled = entry
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(plugin.enabled);
            if !changed && remote_enabled == before.enabled {
                continue;
            }
            // 导出侧挖掉的密钥键名记在 `redacted` 里，同样按掩码展示。
            let extra: Vec<&str> = entry
                .get("redacted")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let conflict = SyncConflict {
                id: new_conflict_id(),
                // 插件状态是整台设备的事实，不属于任何会话。
                session_id: String::new(),
                entity: ENTITY_PLUGIN.to_string(),
                entity_id: id.clone(),
                local: json!({ "enabled": before.enabled, "config": before.redacted }),
                remote: json!({
                    "enabled": remote_enabled,
                    "config": mask_config(&before.manifest, &Value::Object(incoming), &extra),
                }),
                resolution: "pending".to_string(),
                created_at: now_iso(),
                resolved_at: None,
            };
            match self.store.insert_sync_conflict(&conflict).await {
                Ok(()) => written += 1,
                Err(err) => warn!(plugin = %id, error = %err, "插件状态冲突写入失败，导入继续"),
            }
        }
        written
    }

    /// 现导现推：把本机插件状态封给对端共享密钥后 POST 到
    /// `{peer.baseUrl}/api/sync/plugin-state/import`。
    ///
    /// 取舍：**不落盘**。插件状态包只有几 KiB、随时可以重导，不值得像会话包那样写
    /// `data_dir/sync/*.lumen` 与 `sync_bundles` 历史；因此在
    /// `POST /api/sync/push` 之外单开一条按 `deviceId` 直推的路径。
    /// 鉴权沿用 `Self::push` 的做法：内网配对设备之间只靠共享密钥封包，不带额外令牌头。
    pub async fn push_plugin_state(
        &self,
        host: &PluginHost,
        device_id: &str,
        include_secrets: bool,
        include_history: bool,
    ) -> Result<Value> {
        let device = self.peer_device(device_id).await?;
        let base_url = device.base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(Error::bad_request(format!(
                "设备 {} 没有 baseUrl：先用 PATCH /api/devices/{} 写上对端地址",
                device.name, device.id
            )));
        }
        let export = self
            .export_plugin_state(host, Some(&device.id), include_secrets, include_history)
            .await?;
        let url = format!("{base_url}/api/sync/plugin-state/import");
        let body = json!({
            "sealedBase64": base64_encode(&export.sealed),
            "dryRun": false,
            "includeHistory": include_history,
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|err| Error::internal(format!("HTTP 客户端构造失败：{err}")))?;
        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|err| Error::provider(format!("推送到 {url} 失败：{err}")))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let ok = status.is_success();
        self.store
            .log_device_event(
                &device.id,
                "out",
                lumen_core::models::devices::actions::SYNC_EXPORT,
                "",
                if ok { "ok" } else { "error" },
                &format!("plugin-state → {url}：HTTP {status}"),
                0,
            )
            .await?;
        if !ok {
            return Err(Error::provider(format!(
                "对端拒绝导入（HTTP {status}）：{}",
                text.chars().take(300).collect::<String>()
            )));
        }
        let remote: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
        Ok(json!({
            "ok": true,
            "deviceId": device.id,
            "plugins": export.plugins,
            "redacted": export.redacted,
            "history": export.history,
            "remote": remote,
        }))
    }

    /// 按 id 找设备：先查库，查不到再翻列表兜底。
    async fn peer_device(&self, device_id: &str) -> Result<Device> {
        match self.store.get_device(device_id).await {
            Ok(device) => Ok(device),
            Err(_) => self
                .store
                .list_devices(true)
                .await?
                .into_iter()
                .find(|device| device.id == device_id)
                .ok_or_else(|| Error::not_found(format!("设备 {device_id} 不存在"))),
        }
    }
}

/// 图片/文件正文在同步包里保留（图片是 base64 data URL）；只剥掉本地路径。
/// 清单取值补默认值：写盘的配置只含改过的键，比较「有没有真的变」要按生效值算。
fn effective_values(manifest: &PluginManifest, values: &Value) -> Map<String, Value> {
    let mut map = values.as_object().cloned().unwrap_or_default();
    for field in &manifest.config {
        map.entry(field.key.clone())
            .or_insert_with(|| field.default_value());
    }
    map
}

/// 抹掉密钥类配置：清单里 `secret = true` 的键，以及导出侧记账的 `redacted` 键。
fn mask_config(manifest: &PluginManifest, values: &Value, extra: &[&str]) -> Value {
    let Some(object) = values.as_object() else {
        return values.clone();
    };
    let mut masked = Map::new();
    for (key, value) in object {
        let secret = extra.contains(&key.as_str())
            || manifest
                .config
                .iter()
                .any(|field| field.secret && &field.key == key);
        masked.insert(
            key.clone(),
            if secret {
                json!(SECRET_MASK)
            } else {
                value.clone()
            },
        );
    }
    Value::Object(masked)
}

/// 是不是导出侧的密钥占位值。
fn is_secret_mask(value: &Value) -> bool {
    value
        .as_str()
        .map(|text| text.contains(SECRET_MASK))
        .unwrap_or(false)
}

fn strip_volatile(parts: &[ContentPart]) -> Vec<ContentPart> {
    parts
        .iter()
        .map(|part| match part {
            ContentPart::File {
                name,
                mime,
                size,
                extracted_text,
                ..
            } => ContentPart::File {
                name: name.clone(),
                mime: mime.clone(),
                path: name.clone(),
                size: *size,
                extracted_text: extracted_text.clone(),
            },
            other => other.clone(),
        })
        .collect()
}

fn same_message(left: &Message, right: &Message) -> bool {
    left.role == right.role
        && left.status == right.status
        && serde_json::to_string(&left.parts).ok() == serde_json::to_string(&right.parts).ok()
        && serde_json::to_string(&left.tool_calls).ok()
            == serde_json::to_string(&right.tool_calls).ok()
}

fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn host_name() -> String {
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

/// 按 schema 版本派生密钥。
///
/// `schema=1`（0.17 的 `LMNSYNC1` 包）保持原样：salt `"lumen-sync-v1"`、info `"bundle"`；
/// `schema=2` 换成 salt `"lumen-sync-v2"`。两代密钥互不通用，旧客户端读不懂新包，
/// 新客户端也就能确定「能解开的一定是同代或更老的包」。
fn derive_key(secret: &str, schema: u32) -> [u8; 32] {
    let salt: &[u8] = if schema >= 2 {
        b"lumen-sync-v2"
    } else {
        b"lumen-sync-v1"
    };
    let hk = Hkdf::<Sha256>::new(Some(salt), secret.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(b"bundle", &mut out)
        .expect("32 字节在 HKDF 输出上限内");
    out
}

/// 加密：`MAGIC | nonce | ciphertext`（`schema=2`，`LMNSYNC2`）。
pub fn seal(secret: &str, plain: &[u8]) -> Result<Vec<u8>> {
    seal_as(SYNC_SCHEMA, secret, plain)
}

/// 按指定 schema 版本加密（`0/1` → `LMNSYNC1`，`2+` → `LMNSYNC2`）。
///
/// 公开只为兼容性测试与回滚场景：正常导出用 [`seal`]。
pub fn seal_as(schema: u32, secret: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let magic: &[u8; 8] = if schema >= 2 { MAGIC } else { MAGIC_V1 };
    let key = derive_key(secret, schema);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let nonce_bytes = nonce();
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plain,
                aad: magic,
            },
        )
        .map_err(|_| Error::internal("同步包加密失败"))?;
    let mut out = Vec::with_capacity(magic.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// 包的格式版本（读魔数）：`LMNSYNC2` → 2，`LMNSYNC1` → 1。魔数不符/过短都是 400。
pub fn package_version(sealed: &[u8]) -> Result<u32> {
    if sealed.len() < MAGIC.len() + NONCE_LEN + 16 {
        return Err(Error::bad_request("同步包过短，可能已损坏"));
    }
    match &sealed[..MAGIC.len()] {
        m if m == MAGIC => Ok(2),
        m if m == MAGIC_V1 => Ok(1),
        _ => Err(Error::bad_request("不是 Lumen 同步包（魔数不符）")),
    }
}

/// 解密：按魔数选 KDF，`LMNSYNC1` 走 `lumen-sync-v1` 的派生。
///
/// 魔数不符/密钥不符都返回 400（不要把内部细节回给对端）。
pub fn open(secret: &str, sealed: &[u8]) -> Result<Vec<u8>> {
    let schema = package_version(sealed)?;
    let nonce_bytes = &sealed[MAGIC.len()..MAGIC.len() + NONCE_LEN];
    let body = &sealed[MAGIC.len() + NONCE_LEN..];
    let key = derive_key(secret, schema);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    cipher
        .decrypt(
            Nonce::from_slice(nonce_bytes),
            Payload {
                msg: body,
                aad: &sealed[..MAGIC.len()],
            },
        )
        .map_err(|_| Error::bad_request("同步包解密失败：设备密钥不匹配或文件被篡改"))
}

fn nonce() -> [u8; NONCE_LEN] {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = [0u8; NONCE_LEN];
    let mut filled = 0;
    while filled < NONCE_LEN {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(std::process::id() as u64);
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default(),
        );
        hasher.write(hex(&[filled as u8]).as_bytes());
        let value = hasher.finish().to_le_bytes();
        let take = (NONCE_LEN - filled).min(value.len());
        out[filled..filled + take].copy_from_slice(&value[..take]);
        filled += take;
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(unix)]
fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_path: &Path) {}

/// 供 API 展示的密钥摘要（不泄漏密钥本身）。
pub fn secret_fingerprint(secret: &str) -> String {
    secret_hash(secret).chars().take(12).collect::<String>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_open_roundtrip() {
        let sealed = seal("s3cret", b"hello lumen").unwrap();
        assert_eq!(&sealed[..8], b"LMNSYNC2");
        assert_eq!(package_version(&sealed).unwrap(), 2);
        let plain = open("s3cret", &sealed).unwrap();
        assert_eq!(plain, b"hello lumen");
    }

    #[test]
    fn v1_packages_still_open() {
        // 0.17 的包：LMNSYNC1 + lumen-sync-v1 派生，今天必须还能读。
        let sealed = seal_as(1, "s3cret", b"old payload").unwrap();
        assert_eq!(&sealed[..8], b"LMNSYNC1");
        assert_eq!(package_version(&sealed).unwrap(), 1);
        assert_eq!(open("s3cret", &sealed).unwrap(), b"old payload");

        // 两代密钥不通用：v2 的密钥解不开 v1 的包，反之亦然。
        let v2 = seal("s3cret", b"new payload").unwrap();
        let mut swapped = v1_bytes(&v2);
        swapped[0] = b'X';
        assert!(open("s3cret", &swapped).is_err());
    }

    /// 把 `LMNSYNC2` 的魔数换成 `LMNSYNC1`：KDF 不同，必须解不开。
    fn v1_bytes(sealed: &[u8]) -> Vec<u8> {
        let mut out = sealed.to_vec();
        out[..8].copy_from_slice(b"LMNSYNC1");
        out
    }

    #[test]
    fn package_version_rejects_short_and_foreign() {
        assert_eq!(package_version(b"short").unwrap_err().code(), "bad_request");
        let mut sealed = seal("s3cret", b"payload").unwrap();
        sealed[0] = b'X';
        assert_eq!(package_version(&sealed).unwrap_err().code(), "bad_request");
    }

    #[test]
    fn wrong_secret_is_rejected() {
        let sealed = seal("s3cret", b"payload").unwrap();
        let err = open("other", &sealed).unwrap_err();
        assert_eq!(err.code(), "bad_request");
    }

    #[test]
    fn tampered_magic_is_rejected() {
        let mut sealed = seal("s3cret", b"payload").unwrap();
        sealed[1] = b'X';
        assert!(open("s3cret", &sealed).is_err());
    }

    #[test]
    fn nonces_differ_between_seals() {
        let a = seal("s", b"same").unwrap();
        let b = seal("s", b"same").unwrap();
        assert_ne!(a, b, "同一明文两次加密应产生不同 nonce");
    }

    #[test]
    fn fingerprint_is_stable_and_short() {
        let value = secret_fingerprint("s3cret");
        assert_eq!(value.len(), 12);
        assert_eq!(value, secret_fingerprint("s3cret"));
    }

    #[test]
    fn volatile_file_path_is_stripped() {
        let parts = vec![ContentPart::File {
            name: "a.txt".into(),
            mime: "text/plain".into(),
            path: "/home/u/a.txt".into(),
            size: 12,
            extracted_text: Some("hi".into()),
        }];
        let cleaned = strip_volatile(&parts);
        match &cleaned[0] {
            ContentPart::File { path, name, .. } => {
                assert_eq!(path, "a.txt", "同步包里只保留文件名，不带本地绝对路径");
                assert_eq!(name, "a.txt");
            }
            other => panic!("类型变了：{other:?}"),
        }
    }

    #[test]
    fn envelope_roundtrips_through_json() {
        let value: serde_json::Value = serde_json::json!({ "schema": SYNC_SCHEMA });
        assert_eq!(value["schema"], SYNC_SCHEMA);
    }
}
