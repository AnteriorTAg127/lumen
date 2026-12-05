//! 应用设置：读取 / 局部更新。
//!
//! PATCH 采用「深合并」语义：只传要改的字段，其余保持不变。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::{AppSettings, AutoUpgrade};
use lumen_store::CAPACITY_FIELD_MAX_TURN_STEPS;
use serde_json::Value;

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/settings", get(get_settings).patch(patch_settings))
}

async fn get_settings(State(state): State<Arc<AppState>>) -> ApiResult<Json<AppSettings>> {
    let settings = state.store.app_settings().await.api()?;
    Ok(Json(settings))
}

async fn patch_settings(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<Value>,
) -> ApiResult<Json<AppSettings>> {
    let patch = patch
        .as_object()
        .ok_or_else(|| ApiError::bad_request("settings 需要一个 JSON 对象"))?
        .clone();

    let current = state.store.app_settings().await.api()?;
    let mut merged = serde_json::to_value(&current).map_err(ApiError::from)?;
    merge(&mut merged, Value::Object(patch));

    // 自动升级通道只收 `patch` / `minor`：反序列化会静默回落 patch，但保存这一道
    // 要让写错的人当场看见，而不是存进去之后发现「怎么没升次版本」。
    if let Some(channel) = merged
        .get("plugins")
        .and_then(|plugins| plugins.get("autoUpgrade"))
        .and_then(|auto| auto.get("channel"))
    {
        let ok = match channel {
            Value::String(raw) => AutoUpgrade::channel_is_valid(raw),
            // null 等同于「没填」，走默认通道
            Value::Null => true,
            _ => false,
        };
        if !ok {
            return Err(ApiError::bad_request(format!(
                "自动升级通道只支持 patch / minor，收到：{channel}"
            )));
        }
    }

    // 定期检查间隔：`0..=168`，超出就当场 400（而不是存进去之后发现「怎么一直不跑」）。
    // 非数字（`"6"` / `1.5` / `true`）同样拒收：这一栏是小时数，不猜。
    if let Some(raw) = merged.pointer("/plugins/autoUpgrade/checkEveryHours") {
        if !raw.is_null() {
            let ok = raw.as_u64().is_some_and(|hours| {
                hours <= u64::from(lumen_core::models::UPGRADE_CHECK_MAX_HOURS)
            });
            if !ok {
                return Err(ApiError::bad_request(
                    lumen_core::models::check_every_hours_error(raw),
                ));
            }
        }
    }

    let next: AppSettings = serde_json::from_value(merged)
        .map_err(|err| ApiError::bad_request(format!("设置字段不合法：{err}")))?;
    let mut next = next;

    if let Some(root) = next.workspace_root.as_deref() {
        if !root.trim().is_empty() {
            lumen_core::config::resolve_workspace_path(&state.config.workspace_root, root)
                .map_err(|err| ApiError::bad_request(format!("workspaceRoot 不合法：{err}")))?;
        }
    }

    if let Some(raw) = next.network.proxy.as_deref() {
        lumen_llm::net::validate_proxy(raw).map_err(ApiError::bad_request)?;
    }

    // 信任公钥写错会让整个市场装不上东西，这里挡在前头：一行一个 32 字节 ed25519 公钥 hex。
    // 空白行直接丢掉，`0x` 前缀与大小写由归一化处理。
    let keys = next.plugins.normalized_keys();
    for (index, key) in keys.iter().enumerate() {
        if !lumen_plugins::registry::is_valid_public_key(key) {
            return Err(ApiError::bad_request(format!(
                "信任公钥第 {} 个不合法：需要 32 字节 ed25519 公钥的十六进制（64 位 hex），可以用 `lumen plugin keygen` 生成",
                index + 1
            )));
        }
    }
    // 退役密钥只用于放过旧包，形状要求与当前密钥一致；写错同样会挡住保存。
    let retired_keys = next.plugins.normalized_retired_keys();
    for (index, key) in retired_keys.iter().enumerate() {
        if !lumen_plugins::registry::is_valid_public_key(key) {
            return Err(ApiError::bad_request(format!(
                "退役公钥第 {} 个不合法：需要 32 字节 ed25519 公钥的十六进制（64 位 hex），可以用 `lumen plugin keygen` 生成",
                index + 1
            )));
        }
    }
    // 当前密钥优先：同一把钥匙同时出现在两栏时，退役栏里的重复项被剔掉。
    let mut seen = std::collections::BTreeSet::new();
    let active: Vec<String> = keys
        .into_iter()
        .filter(|key| seen.insert(key.clone()))
        .collect();
    let mut seen_retired = std::collections::BTreeSet::new();
    let retired: Vec<String> = retired_keys
        .into_iter()
        .filter(|key| seen_retired.insert(key.clone()) && !active.contains(key))
        .collect();
    next.plugins.trusted_keys = active;
    next.plugins.retired_keys = retired;
    // 收藏仓库同样以规范化后的值回写：非法地址与重复项不进入持久化配置。
    let market_repos = next.plugins.normalized_market_repos();
    next.plugins.market_repos = market_repos;
    // 通道回写归一化值：大小写与空白不进库，读出来永远是 patch / minor。
    next.plugins.auto_upgrade.channel = next.plugins.auto_upgrade.normalized_channel().to_string();

    state.store.save_app_settings(next.clone()).await.api()?;
    // 容量改动记进 `capacity_changes`（0.110.0），让「提高上限之后到底有没有用」
    // 之后能被回答。三条纪律：
    //
    // 1. **写在存盘之后**：先记后存的话，存盘失败会留下一条「从 12 改到 20」而库
    //    里其实还是 12 的记录，之后的判定全错；万一记录失败，最坏也只是少一次
    //    证据，不会多一条假的。
    // 2. **失败只告警**：记录是旁路。让它把设置保存拖失败，用户看到的是「改不了
    //    上限」——一个假故障，比缺一条记录糟得多。
    // 3. **只在真的变了才记**：PATCH 是深合并，界面上每次保存都会带着 `maxTurnSteps`
    //    一起提交，值没变的那种提交不该制造「改动」。
    if next.max_turn_steps != current.max_turn_steps {
        let from = i64::from(current.max_turn_steps);
        let to = i64::from(next.max_turn_steps);
        if let Err(err) = state
            .store
            .record_capacity_change(CAPACITY_FIELD_MAX_TURN_STEPS, Some(from), to)
            .await
        {
            tracing::warn!(
                field = CAPACITY_FIELD_MAX_TURN_STEPS,
                from,
                to,
                %err,
                "容量改动没能记下来（设置已保存，仅缺一条证据）"
            );
        }
    }
    // 代理是全局出网设置，存完立刻生效（不必重启服务）。
    lumen_llm::net::configure(&next.network);
    Ok(Json(next))
}

fn merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                match target.get_mut(&key) {
                    Some(slot) => merge(slot, value),
                    None => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, patch) => *target = patch,
    }
}
