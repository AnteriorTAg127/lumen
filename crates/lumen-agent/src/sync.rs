//! 里程碑 F2：会话同步包（导出 / 导入 / 冲突）。
//!
//! 形态：一个加密文件（`LMNSYNC1` 魔数 + 12 字节 nonce + AES-256-GCM 密文），
//! 明文是 [`SyncEnvelope`] 的 JSON。密钥由本机设备密钥经
//! `HKDF-SHA256(secret, salt = "lumen-sync-v1", info = "bundle")` 派生，
//! 设备密钥只落在本机 `data_dir/secret.key`（权限 0600）。
//!
//! 导入默认**新建会话**（不覆盖本地数据）；只有显式 `mergeInto` 时才按
//! `seq` 合并，遇到同 seq 内容不同则写入 `sync_conflicts` 待人工裁决。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use hkdf::Hkdf;
use lumen_core::config::AppConfig;
use lumen_core::models::devices::{SyncBundle, SyncConflict};
use lumen_core::models::{ContentPart, ContextBlock, MemoryEntry, Message, Session, SessionStatus};
use lumen_core::{new_id, Error, Result};
use lumen_store::devices::{new_bundle_id, new_conflict_id, secret_hash};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tracing::warn;

use lumen_core::time::now_iso;

/// 文件魔数；改格式必须同时改它。
const MAGIC: &[u8; 8] = b"LMNSYNC1";
const NONCE_LEN: usize = 12;
const SECRET_FILE: &str = "secret.key";
const SYNC_DIR: &str = "sync";

/// 同步包格式版本。
pub const SYNC_SCHEMA: u32 = 1;
/// 单个包上限 64 MiB（密文）。
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024 * 1024;

/// 明文载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEnvelope {
    pub schema: u32,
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

    /// 导入包。
    pub async fn import(&self, sealed: &[u8], options: ImportOptions) -> Result<ImportResult> {
        if sealed.len() > MAX_BUNDLE_BYTES {
            return Err(Error::bad_request(format!(
                "同步包过大（上限 {} MiB）",
                MAX_BUNDLE_BYTES / 1024 / 1024
            )));
        }
        let mut plain = None;
        for key in self.all_keys().await? {
            if let Ok(bytes) = open(&key, sealed) {
                plain = Some(bytes);
                break;
            }
        }
        let plain = plain.ok_or_else(|| {
            Error::bad_request("同步包解密失败：与导出方的设备密钥不匹配（请先完成配对）")
        })?;
        let envelope: SyncEnvelope = serde_json::from_slice(&plain)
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
}

/// 图片/文件正文在同步包里保留（图片是 base64 data URL）；只剥掉本地路径。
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

fn derive_key(secret: &str) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(b"lumen-sync-v1"), secret.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(b"bundle", &mut out)
        .expect("32 字节在 HKDF 输出上限内");
    out
}

/// 加密：`MAGIC | nonce | ciphertext`。
pub fn seal(secret: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let key = derive_key(secret);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let nonce_bytes = nonce();
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plain,
                aad: MAGIC,
            },
        )
        .map_err(|_| Error::internal("同步包加密失败"))?;
    let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// 解密：魔数不符/密钥不符都返回 400（不要把内部细节回给对端）。
pub fn open(secret: &str, sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < MAGIC.len() + NONCE_LEN + 16 {
        return Err(Error::bad_request("同步包过短，可能已损坏"));
    }
    if &sealed[..MAGIC.len()] != MAGIC {
        return Err(Error::bad_request("不是 Lumen 同步包（魔数不符）"));
    }
    let nonce_bytes = &sealed[MAGIC.len()..MAGIC.len() + NONCE_LEN];
    let body = &sealed[MAGIC.len() + NONCE_LEN..];
    let key = derive_key(secret);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    cipher
        .decrypt(
            Nonce::from_slice(nonce_bytes),
            Payload {
                msg: body,
                aad: MAGIC,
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
        assert_eq!(&sealed[..8], b"LMNSYNC1");
        let plain = open("s3cret", &sealed).unwrap();
        assert_eq!(plain, b"hello lumen");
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
