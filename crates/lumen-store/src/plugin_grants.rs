//! 插件能力授权（`plugin_grants` / `plugin_grant_events`）。
//!
//! 语义见 `docs/features/plugin-capability-grants.md`：授权表是加载期闸门的唯一事实来源，
//! 事件表只追加，用来回答「谁在什么时候给它开了网络」。
//!
//! 两个约定值得记住：
//!
//! - `grant` / `revoke` 返回「这次调用有没有真的改变状态」，重复授予返回 `false`，
//!   调用方据此决定要不要写事件——审计里不该出现同一件事的两条记录；
//! - 时间统一 `time::now_iso()`（ISO-8601 UTC，带 `Z`），和插件表一致，
//!   前端按字符串排序就能用。

use lumen_core::models::PluginGrantEvent;
use lumen_core::{time, Result};
use rusqlite::{params, OptionalExtension};

use crate::db::Store;

impl Store {
    /// 某个插件当前的授权集合，按字典序（顺序稳定，便于比较与展示）。
    pub async fn list_grants(&self, plugin_id: &str) -> Result<Vec<String>> {
        let plugin_id = plugin_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT capability FROM plugin_grants WHERE plugin_id = ?1 ORDER BY capability ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![plugin_id], |row| row.get::<_, String>(0))
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 授予一项能力。本来就已授权时返回 `false`（幂等，不刷新 `granted_at`）。
    pub async fn grant(&self, plugin_id: &str, capability: &str) -> Result<bool> {
        let plugin_id = plugin_id.to_string();
        let capability = capability.to_string();
        self.call(move |conn| {
            let now = time::now_iso();
            let changed = conn
                .execute(
                    "INSERT OR IGNORE INTO plugin_grants (plugin_id, capability, granted_at)
                     VALUES (?1, ?2, ?3)",
                    params![plugin_id, capability, now],
                )
                .map_err(crate::db::db_err)?;
            Ok(changed > 0)
        })
        .await
    }

    /// 撤销一项能力。本来就没有授权时返回 `false`。
    pub async fn revoke(&self, plugin_id: &str, capability: &str) -> Result<bool> {
        let plugin_id = plugin_id.to_string();
        let capability = capability.to_string();
        self.call(move |conn| {
            let changed = conn
                .execute(
                    "DELETE FROM plugin_grants WHERE plugin_id = ?1 AND capability = ?2",
                    params![plugin_id, capability],
                )
                .map_err(crate::db::db_err)?;
            Ok(changed > 0)
        })
        .await
    }

    /// 落一条授权事件。`action` 只接受 `grant` / `revoke` / `auto`（表上有 CHECK 兜底）。
    pub async fn record_event(
        &self,
        plugin_id: &str,
        capability: &str,
        action: &str,
        note: Option<String>,
    ) -> Result<()> {
        let plugin_id = plugin_id.to_string();
        let capability = capability.to_string();
        let action = action.to_string();
        self.call(move |conn| {
            let at = time::now_iso();
            conn.execute(
                "INSERT INTO plugin_grant_events (plugin_id, capability, action, at, note)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![plugin_id, capability, action, at, note],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 某个插件最近的授权事件，按发生顺序倒序。
    pub async fn recent_events(
        &self,
        plugin_id: &str,
        limit: i64,
    ) -> Result<Vec<PluginGrantEvent>> {
        let plugin_id = plugin_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, plugin_id, capability, action, at, note
                     FROM plugin_grant_events WHERE plugin_id = ?1
                     ORDER BY id DESC LIMIT ?2",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![plugin_id, limit], |row| {
                    Ok(PluginGrantEvent {
                        id: row.get("id")?,
                        plugin_id: row.get("plugin_id")?,
                        capability: row.get("capability")?,
                        action: row.get("action")?,
                        at: row.get("at")?,
                        note: row.get("note")?,
                    })
                })
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 该插件有没有过 `revoke` 历史（用于判断常规能力要不要自动补授权）。
    pub async fn has_revoke_event(&self, plugin_id: &str, capability: &str) -> Result<bool> {
        let plugin_id = plugin_id.to_string();
        let capability = capability.to_string();
        self.call(move |conn| {
            let hit: Option<i64> = conn
                .query_row(
                    "SELECT id FROM plugin_grant_events
                     WHERE plugin_id = ?1 AND capability = ?2 AND action = 'revoke'
                     ORDER BY id DESC LIMIT 1",
                    params![plugin_id, capability],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::db::db_err)?;
            Ok(hit.is_some())
        })
        .await
    }

    /// 卸载插件时清掉它的授权（事件保留，考古价值更高）。
    pub async fn clear_grants(&self, plugin_id: &str) -> Result<()> {
        let plugin_id = plugin_id.to_string();
        self.call(move |conn| {
            conn.execute(
                "DELETE FROM plugin_grants WHERE plugin_id = ?1",
                params![plugin_id],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 所有有授权的插件 → 授权集合（`GET /api/plugins/grants` 用，避免 N 次查询）。
    pub async fn all_grants(&self) -> Result<std::collections::BTreeMap<String, Vec<String>>> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT plugin_id, capability FROM plugin_grants
                     ORDER BY plugin_id ASC, capability ASC",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(crate::db::db_err)?;
            let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
            for r in rows {
                let (id, cap) = r.map_err(crate::db::db_err)?;
                out.entry(id).or_default().push(cap);
            }
            Ok(out)
        })
        .await
    }
}
