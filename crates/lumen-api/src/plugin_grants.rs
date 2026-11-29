//! 持久化能力授权的服务侧实现（`GrantResolver` → `plugin_grants` 表）。
//!
//! 为什么落在这里而不是 `lumen-plugins` 或 `lumen-store`：
//!
//! - `lumen-store` 不能依赖 `lumen-plugins`，否则和「插件表也在 store 里」形成环；
//! - `lumen-plugins` 不该知道「授权存在哪」——它的职责是按给定集合放行；
//! - `lumen-api` 同时依赖两侧，且 `plugins_bridge` 本来就是「把 store 与宿主接起来」
//!   的地方；`lumen-server` 依赖 `lumen-api`，CLI 与 `main` 因此复用同一份判定。
//!
//! 读路径带 **200ms 缓存**：一次用户动作里会重复问同一个插件（`POST /grants` 先算视图、
//! 重载时又算一次，界面刷新还会来一次），200ms 足够把这些合并，又短到不会让撤销看起来
//! 没生效——写操作会**主动失效**该插件的缓存。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lumen_core::Result;
use lumen_plugins::{default_granted, GrantResolver};
use lumen_store::{NewAuditEvent, Store};

/// 读缓存的有效期。
const CACHE_TTL: Duration = Duration::from_millis(200);

struct CacheEntry {
    at: Instant,
    /// 库里该插件的全部授权（未按 `declared` 过滤；过滤在返回时做，见 `granted`）。
    granted: Vec<String>,
}

/// 读 `plugin_grants` 的 [`GrantResolver`]，带 200ms 读缓存与 `auto` 补授权。
pub struct StoreGrants {
    store: Store,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl StoreGrants {
    pub fn new(store: Store) -> Arc<Self> {
        Arc::new(Self {
            store,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// 丢掉某个插件的缓存（写操作后调用）。
    pub fn invalidate(&self, plugin_id: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(plugin_id);
        }
    }

    fn cached(&self, plugin_id: &str) -> Option<Vec<String>> {
        let cache = self.cache.lock().ok()?;
        let entry = cache.get(plugin_id)?;
        if entry.at.elapsed() <= CACHE_TTL {
            Some(entry.granted.clone())
        } else {
            None
        }
    }

    fn store_cache(&self, plugin_id: &str, granted: Vec<String>) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(
                plugin_id.to_string(),
                CacheEntry {
                    at: Instant::now(),
                    granted,
                },
            );
        }
    }

    /// 把一个授权动作镜像进统一审批账本（`approval_events`，`kind='plugin'`）。
    ///
    /// 旧表 `plugin_grant_events` 仍是授权历史的权威来源（`/grants/events` 与 e2e
    /// 都在用），这里只写一条镜像，不搬历史、不重复写。镜像失败只告警：
    /// 授权本身已经落库，账本不该反过来否决用户的操作。
    async fn mirror_audit(&self, plugin_id: &str, capability: &str, action: &str, source: &str) {
        let meta = serde_json::json!({
            "pluginId": plugin_id,
            "capability": capability,
            "source": source,
        })
        .to_string();
        let mut event = NewAuditEvent::new("plugin", format!("{plugin_id}:{capability}"), action)
            .note(audit_note(source))
            .meta(meta);
        if action == "auto" {
            event = event.actor("system");
        }
        if let Err(err) = self.store.record_audit(event).await {
            tracing::warn!(
                %err, plugin = %plugin_id, capability, action,
                "写审批审计镜像失败（授权本身已生效）"
            );
        }
    }

    /// 该插件最近的授权事件（倒序），给 `GET /plugins/{id}/grants/events` 用。
    pub async fn recent_events(
        &self,
        plugin_id: &str,
        limit: i64,
    ) -> Result<Vec<lumen_core::models::PluginGrantEvent>> {
        self.store.recent_events(plugin_id, limit).await
    }
}

#[async_trait]
impl GrantResolver for StoreGrants {
    async fn granted(&self, plugin_id: &str, declared: &[String]) -> Result<Vec<String>> {
        let stored = match self.cached(plugin_id) {
            Some(hit) => hit,
            None => {
                let mut stored = self.store.list_grants(plugin_id).await?;
                // 常规能力首次加载自动授予：老插件不会因为升级闸门一夜之间全挂。
                // 条件里的「没有 revoke 事件」是关键——用户明确撤销过的能力
                // 不能在下次加载时被自动授回来。
                for capability in declared {
                    if !default_granted(capability) {
                        continue;
                    }
                    if stored.iter().any(|c| c == capability) {
                        continue;
                    }
                    if self.store.has_revoke_event(plugin_id, capability).await? {
                        continue;
                    }
                    if self.store.grant(plugin_id, capability).await? {
                        self.store
                            .record_event(
                                plugin_id,
                                capability,
                                "auto",
                                Some("默认授予".to_string()),
                            )
                            .await?;
                        self.mirror_audit(plugin_id, capability, "auto", "auto")
                            .await;
                        stored.push(capability.clone());
                    }
                }
                stored.sort();
                self.store_cache(plugin_id, stored.clone());
                stored
            }
        };
        // 只放行「清单声明过的」：库里残留一条未声明能力的授权行不该变成运行时权限。
        Ok(stored
            .into_iter()
            .filter(|cap| declared.iter().any(|d| d == cap))
            .collect())
    }

    async fn set_grant(
        &self,
        plugin_id: &str,
        capability: &str,
        grant: bool,
        note: &str,
    ) -> Result<bool> {
        let changed = if grant {
            self.store.grant(plugin_id, capability).await?
        } else {
            self.store.revoke(plugin_id, capability).await?
        };
        if changed {
            let action = if grant { "grant" } else { "revoke" };
            self.store
                .record_event(plugin_id, capability, action, Some(note.to_string()))
                .await?;
            self.mirror_audit(plugin_id, capability, action, note).await;
            tracing::info!(plugin = %plugin_id, capability, action, note, "能力授权已写入");
        }
        self.invalidate(plugin_id);
        Ok(changed)
    }
}

/// 旧事件表的 `note` 是调用方给的短标记（`api` / `cli` / `auto`），
/// 审计账本要给人看，转成中文；不认识的来源原样保留。
fn audit_note(source: &str) -> String {
    match source {
        "api" => "页面授权".to_string(),
        "cli" => "CLI 授权".to_string(),
        "auto" => "默认授予".to_string(),
        other => other.to_string(),
    }
}
