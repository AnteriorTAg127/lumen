//! 协作与远程（里程碑 F1）：设备列表、配对、审计。
//!
//! 设计见 `docs/features/collaboration.md`。`/pair/claim` 是**免令牌**端点
//! （对端还没有凭据），只认一次性配对码 + 尝试次数上限。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use lumen_core::models::devices::{
    actions, Device, DeviceEvent, DeviceRole, DeviceScope, PairingClaim, PairingGrant,
    PairingTicket, DEFAULT_REMOTE_TOOLS,
};
use lumen_core::time;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 配对码最多允许试错次数；超过即作废（防爆破）。
const MAX_PAIRING_ATTEMPTS: i64 = 5;
/// 默认有效期：10 分钟。
const DEFAULT_PAIRING_TTL: i64 = 600;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/devices", get(list_devices).post(create_peer))
        .route("/devices/self", get(get_self))
        .route("/devices/{id}", patch(update_device).delete(remove_device))
        .route("/devices/{id}/revoke", post(revoke_device))
        .route("/device-events", get(list_events))
        .route("/pair/codes", post(create_code))
}

pub fn public_router() -> Router<Arc<AppState>> {
    Router::new().route("/pair/claim", post(claim))
}

// ---------------------------------------------------------------- 本机身份

/// `linux-x86_64` / `windows-x86_64` 这种平台串。
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// 本机展示名：优先 `LUMEN_DEVICE_NAME`，其次 `HOSTNAME`，最后「本机」。
pub fn device_name() -> String {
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

/// 读取（必要时创建）本机设备行。
pub async fn self_device(state: &AppState) -> ApiResult<Device> {
    Ok(state
        .store
        .ensure_self_device(&device_name(), &platform())
        .await?)
}

fn self_summary(device: &Device) -> lumen_core::models::devices::DeviceSummary {
    lumen_core::models::devices::DeviceSummary {
        id: device.id.clone(),
        name: device.name.clone(),
        platform: device.platform.clone(),
        scopes: device.scopes.clone(),
        base_url: device.base_url.clone(),
    }
}

// ------------------------------------------------------------------ 设备

async fn list_devices(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DeviceListQuery>,
) -> ApiResult<Json<Value>> {
    let include_revoked = query.include_revoked.unwrap_or(false);
    // 保证本机行存在，前端首屏就能显示自己是谁。
    let _ = self_device(&state).await?;
    let devices = state.store.list_devices(include_revoked).await?;
    let pending_conflicts = let_pending_conflicts(&state).await;
    Ok(Json(json!({
        "devices": devices,
        "platform": platform(),
        "pendingConflicts": pending_conflicts,
    })))
}

async fn let_pending_conflicts(state: &AppState) -> i64 {
    state
        .store
        .list_sync_conflicts(None, true)
        .await
        .map(|items| items.len() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceListQuery {
    include_revoked: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatePeerBody {
    /// 对端真实 id（配对发起方从 grant 里拿到后原样带回，保证两边 id 一致）。
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    sync_key: String,
    #[serde(default)]
    scopes: Vec<DeviceScope>,
}

/// 手动登记对端：配对完成后由发起方回登（保证双方都有同一把共享密钥）。
async fn create_peer(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreatePeerBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("设备名不能为空"));
    }
    let sync_key = body.sync_key.trim().to_string();
    if !sync_key.is_empty() && sync_key.len() < 32 {
        return Err(ApiError::bad_request("syncKey 至少 32 个字符"));
    }
    let mut scopes = body.scopes.clone();
    scopes.retain(|scope| *scope != DeviceScope::Admin);
    if scopes.is_empty() {
        scopes = vec![DeviceScope::Sync, DeviceScope::RemoteTools];
    }
    let id = match body.id.as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => {
            if !value.starts_with("dev_") || value.len() > 64 {
                return Err(ApiError::bad_request("deviceId 应以 dev_ 开头"));
            }
            value.to_string()
        }
        _ => lumen_store::devices::new_device_id(),
    };
    let device = Device {
        id,
        name,
        platform: body.platform.trim().to_string(),
        role: DeviceRole::Peer,
        secret_hash: String::new(),
        scopes,
        base_url: body.base_url.trim().to_string(),
        last_seen_at: Some(time::now_iso()),
        revoked_at: None,
        meta: if sync_key.is_empty() {
            json!({ "remoteTools": DEFAULT_REMOTE_TOOLS })
        } else {
            json!({ "remoteTools": DEFAULT_REMOTE_TOOLS, "syncKey": sync_key })
        },
        created_at: time::now_iso(),
        updated_at: time::now_iso(),
    };
    let saved = state.store.insert_device(&device).await?;
    Ok(Json(json!({ "device": saved })))
}

async fn get_self(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let device = self_device(&state).await?;
    Ok(Json(json!({
        "device": device,
        "platform": platform(),
        "serverUrl": state.config.base_url(),
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateDeviceBody {
    name: Option<String>,
    scopes: Option<Vec<DeviceScope>>,
    base_url: Option<String>,
    meta: Option<Value>,
}

async fn update_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateDeviceBody>,
) -> ApiResult<Json<Value>> {
    let existing = state.store.get_device(&id).await?;
    if existing.role == DeviceRole::SelfDevice {
        // 本机只允许改名与改 scopes，不允许改地址/元信息（避免自我代理）。
        let updated = state
            .store
            .update_device(
                &id,
                body.name.as_deref(),
                body.scopes.as_deref(),
                None,
                None,
                None,
            )
            .await?;
        return Ok(Json(json!({ "device": updated })));
    }
    let updated = state
        .store
        .update_device(
            &id,
            body.name.as_deref(),
            body.scopes.as_deref(),
            body.base_url.as_deref(),
            body.meta.as_ref(),
            None,
        )
        .await?;
    Ok(Json(json!({ "device": updated })))
}

async fn revoke_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let device = state.store.revoke_device(&id).await?;
    state
        .store
        .log_device_event(
            &device.id,
            "out",
            actions::REVOKE,
            &device.name,
            "ok",
            "本地撤销，能力已清空",
            0,
        )
        .await?;
    Ok(Json(json!({ "device": device })))
}

async fn remove_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let device = state.store.get_device(&id).await?;
    if device.role == DeviceRole::SelfDevice {
        return Err(ApiError::bad_request("本机身份不能删除"));
    }
    state.store.delete_device(&id).await?;
    Ok(Json(json!({ "ok": true, "id": id })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventQuery {
    device_id: Option<String>,
    limit: Option<i64>,
}

async fn list_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<EventQuery>,
) -> ApiResult<Json<Vec<DeviceEvent>>> {
    let events = state
        .store
        .list_device_events(query.device_id.as_deref(), query.limit.unwrap_or(100))
        .await?;
    Ok(Json(events))
}

// ------------------------------------------------------------------ 配对

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodeBody {
    ttl_secs: Option<i64>,
}

async fn create_code(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CodeBody>,
) -> ApiResult<Json<PairingTicket>> {
    // 顺手清理过期码，避免表里堆积。
    let _ = state.store.purge_pairing_codes().await;
    let ttl = body.ttl_secs.unwrap_or(DEFAULT_PAIRING_TTL);
    let code = state.store.create_pairing_code(ttl).await?;
    Ok(Json(PairingTicket {
        code: code.code,
        expires_at: code.expires_at,
        ttl_secs: ttl.clamp(60, 3600),
    }))
}

/// 免令牌：对端用配对码把自己登记进来。
async fn claim(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PairingClaim>,
) -> ApiResult<Json<PairingGrant>> {
    let code_raw = body.code.trim().to_string();
    if code_raw.len() != 6 || !code_raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(ApiError::bad_request("配对码应为 6 位数字"));
    }
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::bad_request("设备名不能为空，且不超过 64 字"));
    }
    let secret_hash = body.secret_hash.trim().to_ascii_lowercase();
    if secret_hash.len() != 64 || !secret_hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::bad_request(
            "secretHash 应为 sha256 的 64 位十六进制",
        ));
    }
    let base_url = body.base_url.trim().to_string();
    let sync_key = body.sync_key.trim().to_string();
    if !sync_key.is_empty() && sync_key.len() < 32 {
        return Err(ApiError::bad_request("syncKey 至少 32 个字符"));
    }
    if !base_url.is_empty() && !base_url.starts_with("http://") && !base_url.starts_with("https://")
    {
        return Err(ApiError::bad_request(
            "baseUrl 必须以 http:// 或 https:// 开头",
        ));
    }

    let record = state
        .store
        .pairing_code(&code_raw)
        .await?
        .ok_or_else(|| ApiError::not_found("配对码不存在或已过期"))?;
    if record.is_consumed() {
        return Err(ApiError::conflict("配对码已被使用"));
    }
    let now = time::now_iso();
    if record.expires_at < now {
        let _ = state.store.purge_pairing_codes().await;
        return Err(ApiError::not_found("配对码已过期"));
    }

    let attempts = state.store.bump_pairing_attempt(&code_raw).await?;
    if attempts > MAX_PAIRING_ATTEMPTS {
        // 作废：写成已消费，避免继续被试探。
        let _ = state
            .store
            .consume_pairing_code(&code_raw, &record.device_id.clone().unwrap_or_default())
            .await;
        state
            .store
            .log_device_event(
                "",
                "in",
                actions::PAIR,
                &name,
                "denied",
                "配对码尝试次数过多",
                0,
            )
            .await?;
        return Err(ApiError::bad_request("配对码尝试次数过多，请重新生成"));
    }

    // 授予能力：只给 sync + remote_tools，admin 必须在本机再手动开。
    let mut scopes: Vec<DeviceScope> = body
        .scopes
        .iter()
        .copied()
        .filter(|scope| *scope != DeviceScope::Admin)
        .collect();
    if scopes.is_empty() {
        scopes = vec![DeviceScope::Sync, DeviceScope::RemoteTools];
    }
    scopes.dedup();

    let device = Device {
        id: lumen_store::devices::new_device_id(),
        name: name.clone(),
        platform: body.platform.trim().to_string(),
        role: DeviceRole::Peer,
        secret_hash,
        scopes: scopes.clone(),
        base_url,
        last_seen_at: Some(now.clone()),
        revoked_at: None,
        meta: if sync_key.is_empty() {
            json!({ "remoteTools": DEFAULT_REMOTE_TOOLS })
        } else {
            json!({ "remoteTools": DEFAULT_REMOTE_TOOLS, "syncKey": sync_key })
        },
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    let saved = state.store.insert_device(&device).await?;
    // 先登记设备再标记码已用：配对码的 device_id 有外键。
    state
        .store
        .consume_pairing_code(&code_raw, &saved.id)
        .await?;

    let me = self_device(&state).await?;
    let mut summary = self_summary(&me);
    if summary.base_url.trim().is_empty() {
        summary.base_url = state.config.base_url();
    }
    state
        .store
        .log_device_event(
            &saved.id,
            "in",
            actions::PAIR,
            &saved.name,
            "ok",
            &format!("授予 {} 项能力", scopes.len()),
            0,
        )
        .await?;

    Ok(Json(PairingGrant {
        device_id: saved.id,
        scopes,
        peer: summary,
        paired_at: now,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_string_has_dash() {
        let value = platform();
        assert!(value.contains('-'), "平台串应形如 linux-x86_64：{value}");
    }

    #[test]
    fn device_name_prefers_env() {
        // 只验证非空，具体值取决于环境。
        assert!(!device_name().trim().is_empty());
    }
}
