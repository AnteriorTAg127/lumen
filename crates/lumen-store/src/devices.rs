//! 协作与远程的存储层：设备、配对码、同步包、冲突与审计。
//!
//! 对应迁移 v5（`crate::migrate_v5`）与 v7（`crate::migrate_v7`：冲突表放开
//! `entity = 'plugin'`、`session_id` 允许为空），设计见 `docs/features/collaboration.md`。
//! 所有时间戳都是 ISO-8601 UTC 字符串，与仓库其它表一致。

use chrono::{Duration, SecondsFormat, Utc};
use lumen_core::models::devices::{
    Device, DeviceEvent, DeviceRole, DeviceScope, PairingCode, SyncBundle, SyncConflict,
};
use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{db_err, json};
use crate::Store;

/// 把 rusqlite 错误并进统一错误类型，省掉每处 `map_err(db_err)`。
fn q<T>(r: rusqlite::Result<T>) -> Result<T> {
    r.map_err(db_err)
}

/// `prune_sync_conflicts` 的时间阈值（UTC RFC3339 毫秒 + `Z`）。
///
/// `older_than_days <= 0` 统一按「最近 1 小时」处理，避免 `0` 被当成清空；
/// 正数超过 [`Duration`] 可表示范围时退到 1000 年前，只保守地清掉全部已裁决行。
fn prune_cutoff(older_than_days: i64) -> String {
    let now = Utc::now();
    let cutoff = if older_than_days <= 0 {
        now - Duration::hours(1)
    } else {
        now - Duration::try_days(older_than_days).unwrap_or_else(|| Duration::days(365_000))
    };
    cutoff.to_rfc3339_opts(SecondsFormat::Millis, true)
}

const DEVICE_COLUMNS: &str = "id, name, platform, role, secret_hash, scopes_json, base_url, \
     last_seen_at, revoked_at, meta, created_at, updated_at";

fn row_to_device(row: &Row<'_>) -> rusqlite::Result<Device> {
    let role_raw: String = row.get("role")?;
    let scopes_raw: String = row.get("scopes_json")?;
    let meta_raw: String = row.get("meta")?;
    let scopes: Vec<DeviceScope> = serde_json::from_str(&scopes_raw).unwrap_or_default();
    Ok(Device {
        id: row.get("id")?,
        name: row.get("name")?,
        platform: row.get("platform")?,
        role: DeviceRole::parse(&role_raw).unwrap_or(DeviceRole::Peer),
        secret_hash: row.get("secret_hash")?,
        scopes,
        base_url: row.get("base_url")?,
        last_seen_at: row.get("last_seen_at")?,
        revoked_at: row.get("revoked_at")?,
        meta: serde_json::from_str(&meta_raw)
            .unwrap_or_else(|_| serde_json::Value::Object(Default::default())),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_pairing(row: &Row<'_>) -> rusqlite::Result<PairingCode> {
    Ok(PairingCode {
        code: row.get("code")?,
        created_at: row.get("created_at")?,
        expires_at: row.get("expires_at")?,
        attempts: row.get("attempts")?,
        consumed_at: row.get("consumed_at")?,
        device_id: row.get("device_id")?,
    })
}

fn row_to_bundle(row: &Row<'_>) -> rusqlite::Result<SyncBundle> {
    Ok(SyncBundle {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        direction: row.get("direction")?,
        peer_id: row.get("peer_id")?,
        bytes: row.get("bytes")?,
        sha256: row.get("sha256")?,
        status: row.get("status")?,
        message: row.get("message")?,
        created_at: row.get("created_at")?,
    })
}

fn row_to_conflict(row: &Row<'_>) -> rusqlite::Result<SyncConflict> {
    let local_raw: String = row.get("local_json")?;
    let remote_raw: String = row.get("remote_json")?;
    Ok(SyncConflict {
        id: row.get("id")?,
        // v7 起插件冲突不属于会话，库里是 NULL；对外仍用空串表示「无会话」。
        session_id: row
            .get::<_, Option<String>>("session_id")?
            .unwrap_or_default(),
        entity: row.get("entity")?,
        entity_id: row.get("entity_id")?,
        local: serde_json::from_str(&local_raw).unwrap_or(serde_json::Value::Null),
        remote: serde_json::from_str(&remote_raw).unwrap_or(serde_json::Value::Null),
        resolution: row.get("resolution")?,
        created_at: row.get("created_at")?,
        resolved_at: row.get("resolved_at")?,
    })
}

fn row_to_event(row: &Row<'_>) -> rusqlite::Result<DeviceEvent> {
    Ok(DeviceEvent {
        id: row.get("id")?,
        device_id: row.get("device_id")?,
        direction: row.get("direction")?,
        action: row.get("action")?,
        target: row.get("target")?,
        status: row.get("status")?,
        detail: row.get("detail")?,
        duration_ms: row.get("duration_ms")?,
        created_at: row.get("created_at")?,
    })
}

/// 新的设备 id：`dev_<uuid>`。
pub fn new_device_id() -> String {
    lumen_core::ids::prefixed("dev")
}

/// 新的同步包 id：`sync_<uuid>`。
pub fn new_bundle_id() -> String {
    lumen_core::ids::prefixed("sync")
}

/// 新的冲突 id：`cf_<uuid>`。
pub fn new_conflict_id() -> String {
    lumen_core::ids::prefixed("cf")
}

/// 新的审计 id：`ev_<uuid>`。
pub fn new_event_id() -> String {
    lumen_core::ids::prefixed("ev")
}

/// 32 字节设备密钥（64 位十六进制）。只留在本机，对端仅存哈希。
pub fn random_secret() -> String {
    format!("{}{}", lumen_core::new_id(), lumen_core::new_id())
}

/// `sha256(secret)` 十六进制，用于对端登记时的比对。
pub fn secret_hash(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(secret.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 6 位配对码，字符集 `23456789`（避开 0/1 与字母混淆）。
pub fn random_pairing_code() -> String {
    const ALPHABET: &[u8] = b"23456789";
    let raw = lumen_core::new_id();
    let mut code = String::with_capacity(6);
    for byte in raw.bytes() {
        if code.len() == 6 {
            break;
        }
        if let Some(value) = (byte as char).to_digit(16) {
            code.push(ALPHABET[(value as usize) % ALPHABET.len()] as char);
        }
    }
    while code.len() < 6 {
        code.push('2');
    }
    code
}

fn collect_devices(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<Device>> {
    let rows = q(stmt.query_map(params, row_to_device))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(q(row)?);
    }
    Ok(out)
}

impl Store {
    // ---------------------------------------------------------------- 设备

    /// 读取本机身份行（没有则创建）。
    pub async fn ensure_self_device(&self, name: &str, platform: &str) -> Result<Device> {
        if let Some(existing) = self.self_device().await? {
            return Ok(existing);
        }
        let now = time::now_iso();
        let id = new_device_id();
        let scopes = vec![
            DeviceScope::Sync,
            DeviceScope::RemoteTools,
            DeviceScope::Admin,
        ];
        let (name_owned, platform_owned, now_owned) =
            (name.to_string(), platform.to_string(), now.clone());
        let scopes_json = json(&scopes);
        let id_owned = id.clone();
        self.call(move |conn| {
            q(conn.execute(
                "INSERT OR IGNORE INTO devices (id, name, platform, role, secret_hash, scopes_json,
                    base_url, last_seen_at, revoked_at, meta, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'self', '', ?4, '', ?5, NULL, '{}', ?5, ?5)",
                params![id_owned, name_owned, platform_owned, scopes_json, now_owned],
            ))?;
            Ok(())
        })
        .await?;
        self.self_device()
            .await?
            .ok_or_else(|| Error::internal("本机设备行写入失败"))
    }

    pub async fn self_device(&self) -> Result<Option<Device>> {
        self.call(|conn| {
            let mut stmt = q(conn.prepare(&format!(
                "SELECT {DEVICE_COLUMNS} FROM devices WHERE role = 'self'"
            )))?;
            q(stmt.query_row([], row_to_device).optional())
        })
        .await
    }

    pub async fn get_device(&self, id: &str) -> Result<Device> {
        let id_owned = id.to_string();
        let found = self
            .call(move |conn| {
                let mut stmt = q(conn.prepare(&format!(
                    "SELECT {DEVICE_COLUMNS} FROM devices WHERE id = ?1"
                )))?;
                q(stmt.query_row([&id_owned], row_to_device).optional())
            })
            .await?;
        found.ok_or_else(|| Error::not_found(format!("设备 {id} 不存在")))
    }

    pub async fn list_devices(&self, include_revoked: bool) -> Result<Vec<Device>> {
        self.call(move |conn| {
            let sql = if include_revoked {
                format!("SELECT {DEVICE_COLUMNS} FROM devices ORDER BY role, lower(name)")
            } else {
                format!(
                    "SELECT {DEVICE_COLUMNS} FROM devices WHERE revoked_at IS NULL \
                     ORDER BY role, lower(name)"
                )
            };
            let mut stmt = q(conn.prepare(&sql))?;
            collect_devices(&mut stmt, [])
        })
        .await
    }

    /// 插入一台对端设备（配对成功时调用）。
    pub async fn insert_device(&self, device: &Device) -> Result<Device> {
        let device = device.clone();
        let id = device.id.clone();
        let id_for_err = id.clone();
        self.call(move |conn| {
            let result = conn.execute(
                "INSERT INTO devices (id, name, platform, role, secret_hash, scopes_json, base_url,
                    last_seen_at, revoked_at, meta, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    device.id,
                    device.name,
                    device.platform,
                    device.role.as_str(),
                    device.secret_hash,
                    json(&device.scopes),
                    device.base_url,
                    device.last_seen_at,
                    device.revoked_at,
                    json(&device.meta),
                    device.created_at,
                    device.updated_at,
                ],
            );
            match result {
                Ok(_) => Ok(()),
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    Err(Error::conflict(format!("设备 {id_for_err} 已存在")))
                }
                Err(other) => Err(db_err(other)),
            }
        })
        .await?;
        self.get_device(&id).await
    }

    /// 局部更新；`None` 表示不改。
    pub async fn update_device(
        &self,
        id: &str,
        name: Option<&str>,
        scopes: Option<&[DeviceScope]>,
        base_url: Option<&str>,
        meta: Option<&serde_json::Value>,
        secret_hash: Option<&str>,
    ) -> Result<Device> {
        let id_owned = id.to_string();
        let name = name.map(str::to_string);
        let scopes = scopes.map(|items| json(&items.to_vec()));
        let base_url = base_url.map(str::to_string);
        let meta = meta.map(json);
        let secret_hash = secret_hash.map(str::to_string);
        let now = time::now_iso();
        let id_for_err = id.to_string();
        self.call(move |conn| {
            let changed = q(conn.execute(
                "UPDATE devices SET
                    name = COALESCE(?2, name),
                    scopes_json = COALESCE(?3, scopes_json),
                    base_url = COALESCE(?4, base_url),
                    meta = COALESCE(?5, meta),
                    secret_hash = COALESCE(?6, secret_hash),
                    updated_at = ?7
                 WHERE id = ?1",
                params![id_owned, name, scopes, base_url, meta, secret_hash, now],
            ))?;
            if changed == 0 {
                return Err(Error::not_found(format!("设备 {id_for_err} 不存在")));
            }
            Ok(())
        })
        .await?;
        self.get_device(id).await
    }

    pub async fn revoke_device(&self, id: &str) -> Result<Device> {
        let id_owned = id.to_string();
        let id_for_err = id.to_string();
        let now = time::now_iso();
        self.call(move |conn| {
            let changed = q(conn.execute(
                "UPDATE devices SET revoked_at = COALESCE(revoked_at, ?2), updated_at = ?2,
                    scopes_json = '[]'
                 WHERE id = ?1 AND role = 'peer'",
                params![id_owned, now],
            ))?;
            if changed == 0 {
                return Err(Error::not_found(format!(
                    "设备 {id_for_err} 不存在或不是对端设备"
                )));
            }
            Ok(())
        })
        .await?;
        self.get_device(id).await
    }

    pub async fn delete_device(&self, id: &str) -> Result<()> {
        let id_owned = id.to_string();
        self.call(move |conn| {
            q(conn.execute("DELETE FROM devices WHERE id = ?1", params![id_owned]))?;
            Ok(())
        })
        .await
    }

    pub async fn touch_device(&self, id: &str) -> Result<()> {
        let id_owned = id.to_string();
        let now = time::now_iso();
        self.call(move |conn| {
            q(conn.execute(
                "UPDATE devices SET last_seen_at = ?2 WHERE id = ?1",
                params![id_owned, now],
            ))?;
            Ok(())
        })
        .await
    }

    // -------------------------------------------------------------- 配对码

    pub async fn create_pairing_code(&self, ttl_secs: i64) -> Result<PairingCode> {
        let ttl = ttl_secs.clamp(60, 3600);
        let created = time::now_iso();
        let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(ttl))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        // 冲突极少，重试几次即可。
        for _ in 0..5 {
            let code = random_pairing_code();
            let (code_owned, created_owned, expires_owned) =
                (code.clone(), created.clone(), expires_at.clone());
            let inserted = self
                .call(move |conn| {
                    q(conn.execute(
                        "INSERT OR IGNORE INTO pairing_codes (code, created_at, expires_at, attempts)
                         VALUES (?1, ?2, ?3, 0)",
                        params![code_owned, created_owned, expires_owned],
                    ))
                })
                .await?;
            if inserted == 1 {
                return self
                    .pairing_code(&code)
                    .await?
                    .ok_or_else(|| Error::internal("配对码写入后读不到"));
            }
        }
        Err(Error::internal("生成配对码失败（连续冲突）"))
    }

    pub async fn pairing_code(&self, code: &str) -> Result<Option<PairingCode>> {
        let code = code.to_string();
        self.call(move |conn| {
            let mut stmt = q(conn.prepare(
                "SELECT code, created_at, expires_at, attempts, consumed_at, device_id
                 FROM pairing_codes WHERE code = ?1",
            ))?;
            q(stmt.query_row([&code], row_to_pairing).optional())
        })
        .await
    }

    /// 失败尝试 +1，返回累计次数（调用方据此判断是否作废）。
    pub async fn bump_pairing_attempt(&self, code: &str) -> Result<i64> {
        let code_owned = code.to_string();
        self.call(move |conn| {
            q(conn.execute(
                "UPDATE pairing_codes SET attempts = attempts + 1 WHERE code = ?1",
                params![code_owned],
            ))?;
            let attempts: Option<i64> = q(conn
                .query_row(
                    "SELECT attempts FROM pairing_codes WHERE code = ?1",
                    params![code_owned],
                    |row| row.get(0),
                )
                .optional())?;
            Ok(attempts.unwrap_or(0))
        })
        .await
    }

    pub async fn consume_pairing_code(&self, code: &str, device_id: &str) -> Result<()> {
        let code_owned = code.to_string();
        let device_owned = device_id.to_string();
        let now = time::now_iso();
        self.call(move |conn| {
            let changed = q(conn.execute(
                "UPDATE pairing_codes SET consumed_at = ?2, device_id = ?3
                 WHERE code = ?1 AND consumed_at IS NULL",
                params![code_owned, now, device_owned],
            ))?;
            if changed == 0 {
                return Err(Error::conflict("配对码已被使用"));
            }
            Ok(())
        })
        .await
    }

    /// 清理过期且未使用的配对码，返回删除条数。
    pub async fn purge_pairing_codes(&self) -> Result<usize> {
        let now = time::now_iso();
        self.call(move |conn| {
            q(conn.execute(
                "DELETE FROM pairing_codes WHERE expires_at < ?1 AND consumed_at IS NULL",
                params![now],
            ))
        })
        .await
    }

    // ---------------------------------------------------------------- 审计

    #[allow(clippy::too_many_arguments)]
    pub async fn log_device_event(
        &self,
        device_id: &str,
        direction: &str,
        action: &str,
        target: &str,
        status: &str,
        detail: &str,
        duration_ms: i64,
    ) -> Result<()> {
        let event = DeviceEvent {
            id: new_event_id(),
            device_id: device_id.to_string(),
            direction: direction.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            status: status.to_string(),
            detail: detail.to_string(),
            duration_ms,
            created_at: time::now_iso(),
        };
        self.call(move |conn| {
            q(conn.execute(
                "INSERT INTO device_events (id, device_id, direction, action, target, status,
                    detail, duration_ms, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    event.id,
                    event.device_id,
                    event.direction,
                    event.action,
                    event.target,
                    event.status,
                    event.detail,
                    event.duration_ms,
                    event.created_at,
                ],
            ))?;
            Ok(())
        })
        .await
    }

    pub async fn list_device_events(
        &self,
        device_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<DeviceEvent>> {
        let limit = limit.clamp(1, 500);
        let device_id = device_id.map(str::to_string);
        self.call(move |conn| {
            let sql =
                "SELECT id, device_id, direction, action, target, status, detail, duration_ms,
                    created_at FROM device_events
                 WHERE (?1 IS NULL OR device_id = ?1)
                 ORDER BY created_at DESC, id DESC LIMIT ?2";
            let mut stmt = q(conn.prepare(sql))?;
            let rows = q(stmt.query_map(params![device_id, limit], row_to_event))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(q(row)?);
            }
            Ok(out)
        })
        .await
    }

    // ------------------------------------------------------------ 同步包

    pub async fn insert_sync_bundle(&self, bundle: &SyncBundle) -> Result<()> {
        let bundle = bundle.clone();
        self.call(move |conn| {
            q(conn.execute(
                "INSERT INTO sync_bundles (id, session_id, direction, peer_id, bytes, sha256,
                    status, message, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    bundle.id,
                    bundle.session_id,
                    bundle.direction,
                    bundle.peer_id,
                    bundle.bytes,
                    bundle.sha256,
                    bundle.status,
                    bundle.message,
                    bundle.created_at,
                ],
            ))?;
            Ok(())
        })
        .await
    }

    pub async fn update_sync_bundle(
        &self,
        id: &str,
        status: &str,
        message: Option<&str>,
    ) -> Result<()> {
        let id = id.to_string();
        let status = status.to_string();
        let message = message.map(str::to_string);
        self.call(move |conn| {
            q(conn.execute(
                "UPDATE sync_bundles SET status = ?2, message = COALESCE(?3, message) WHERE id = ?1",
                params![id, status, message],
            ))?;
            Ok(())
        })
        .await
    }

    pub async fn list_sync_bundles(
        &self,
        session_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SyncBundle>> {
        let session_id = session_id.map(str::to_string);
        let limit = limit.clamp(1, 200);
        self.call(move |conn| {
            let mut stmt = q(conn.prepare(
                "SELECT id, session_id, direction, peer_id, bytes, sha256, status, message,
                    created_at FROM sync_bundles
                 WHERE (?1 IS NULL OR session_id = ?1)
                 ORDER BY created_at DESC, id DESC LIMIT ?2",
            ))?;
            let rows = q(stmt.query_map(params![session_id, limit], row_to_bundle))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(q(row)?);
            }
            Ok(out)
        })
        .await
    }

    // -------------------------------------------------------------- 冲突

    pub async fn insert_sync_conflict(&self, conflict: &SyncConflict) -> Result<()> {
        let conflict = conflict.clone();
        // 插件状态冲突不属于某个会话：空串落库为 NULL（v7 起 `session_id` 可空）。
        let session_id = if conflict.session_id.is_empty() {
            None
        } else {
            Some(conflict.session_id.clone())
        };
        self.call(move |conn| {
            q(conn.execute(
                "INSERT INTO sync_conflicts (id, session_id, entity, entity_id, local_json,
                    remote_json, resolution, created_at, resolved_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    conflict.id,
                    session_id,
                    conflict.entity,
                    conflict.entity_id,
                    json(&conflict.local),
                    json(&conflict.remote),
                    conflict.resolution,
                    conflict.created_at,
                    conflict.resolved_at,
                ],
            ))?;
            Ok(())
        })
        .await
    }

    pub async fn list_sync_conflicts(
        &self,
        session_id: Option<&str>,
        pending_only: bool,
    ) -> Result<Vec<SyncConflict>> {
        let session_id = session_id.map(str::to_string);
        self.call(move |conn| {
            let sql = if pending_only {
                "SELECT id, session_id, entity, entity_id, local_json, remote_json, resolution,
                    created_at, resolved_at FROM sync_conflicts
                 WHERE (?1 IS NULL OR session_id = ?1) AND resolution = 'pending'
                 ORDER BY created_at DESC, id DESC"
            } else {
                "SELECT id, session_id, entity, entity_id, local_json, remote_json, resolution,
                    created_at, resolved_at FROM sync_conflicts
                 WHERE (?1 IS NULL OR session_id = ?1)
                 ORDER BY created_at DESC, id DESC"
            };
            let mut stmt = q(conn.prepare(sql))?;
            let rows = q(stmt.query_map(params![session_id], row_to_conflict))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(q(row)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn resolve_sync_conflict(&self, id: &str, resolution: &str) -> Result<SyncConflict> {
        if !matches!(resolution, "local" | "remote" | "merged" | "dismissed") {
            return Err(Error::bad_request(format!(
                "未知的冲突处理方式：{resolution}（可选 local / remote / merged / dismissed）"
            )));
        }
        let id_owned = id.to_string();
        let resolution_owned = resolution.to_string();
        let now = time::now_iso();
        self.call(move |conn| {
            let changed = q(conn.execute(
                "UPDATE sync_conflicts SET resolution = ?2, resolved_at = ?3
                 WHERE id = ?1 AND resolution = 'pending'",
                params![id_owned, resolution_owned, now],
            ))?;
            if changed == 0 {
                return Err(Error::conflict(format!("冲突 {id_owned} 不存在或已处理")));
            }
            Ok(())
        })
        .await?;
        self.get_sync_conflict(id).await
    }

    pub async fn get_sync_conflict(&self, id: &str) -> Result<SyncConflict> {
        let id_owned = id.to_string();
        let found = self
            .call(move |conn| {
                let mut stmt = q(conn.prepare(
                    "SELECT id, session_id, entity, entity_id, local_json, remote_json, resolution,
                        created_at, resolved_at FROM sync_conflicts WHERE id = ?1",
                ))?;
                q(stmt
                    .query_row(params![id_owned], row_to_conflict)
                    .optional())
            })
            .await?;
        found.ok_or_else(|| Error::not_found(format!("冲突 {id} 不存在")))
    }

    pub async fn count_sync_conflicts(&self, session_id: &str) -> Result<i64> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            q(conn.query_row(
                "SELECT count(*) FROM sync_conflicts
                 WHERE session_id = ?1 AND resolution = 'pending'",
                params![session_id],
                |row| row.get(0),
            ))
        })
        .await
    }

    /// 冲突计数：`(待裁决, 已裁决)`，一次查询扫完。
    ///
    /// 已裁决含 `local` / `remote` / `merged` / `dismissed` 四种终态；
    /// 不做时间过滤，历史清理效果直接看 `prune_sync_conflicts` 的返回值。
    pub async fn sync_conflict_stats(&self) -> Result<(i64, i64)> {
        self.call(|conn| {
            let counts: (i64, i64) = q(conn.query_row(
                "SELECT
                     COALESCE(SUM(CASE WHEN resolution = 'pending' THEN 1 ELSE 0 END), 0),
                     COALESCE(SUM(CASE WHEN resolution != 'pending' THEN 1 ELSE 0 END), 0)
                 FROM sync_conflicts",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ))?;
            Ok(counts)
        })
        .await
    }

    /// 清理历史冲突：删掉 `created_at` 早于阈值的**已裁决**行，返回删除行数。
    ///
    /// 语义与边界：
    /// - `pending` **永远保留**。删除条件固定为 `resolution != 'pending'`，
    ///   `keep_pending` 只是把这条契约显式写进调用点：目前传 `true` 或 `false`
    ///   都不会让 pending 进入删除集合。将来真要强制清 pending，应当新开方法，
    ///   而不是把这里的开关解释成「可以删 pending」。
    /// - `older_than_days > 0`：删除 `now - older_than_days` 之前创建的已裁决行。
    /// - `older_than_days <= 0`：按「只保留最近 1 小时」处理，避免 `0` 被理解成
    ///   「全部清空」而误删刚裁决的记录。
    /// - 时间比较走 SQLite 的 `julianday()`，兼容带毫秒/不带毫秒以及带时区偏移的
    ///   历史时间串；阈值按 UTC 计算。
    pub async fn prune_sync_conflicts(
        &self,
        older_than_days: i64,
        keep_pending: bool,
    ) -> Result<usize> {
        // 见方法文档：pending 不在删除条件里，这个开关当前不改变 SQL。
        let _ = keep_pending;
        let cutoff = prune_cutoff(older_than_days);
        self.call(move |conn| {
            let removed = q(conn.execute(
                "DELETE FROM sync_conflicts
                 WHERE resolution != 'pending' AND julianday(created_at) < julianday(?1)",
                params![cutoff],
            ))?;
            Ok(removed)
        })
        .await
    }

    /// 预演 [`Store::prune_sync_conflicts`]：只数会删多少行，不动数据。
    ///
    /// 阈值语义与 prune 完全一致（同样跳过 pending、`<= 0` 按 1 小时算）。
    pub async fn count_prunable_sync_conflicts(&self, older_than_days: i64) -> Result<usize> {
        let cutoff = prune_cutoff(older_than_days);
        self.call(move |conn| {
            let count: i64 = q(conn.query_row(
                "SELECT count(*) FROM sync_conflicts
                 WHERE resolution != 'pending' AND julianday(created_at) < julianday(?1)",
                params![cutoff],
                |row| row.get(0),
            ))?;
            Ok(count as usize)
        })
        .await
    }
}
