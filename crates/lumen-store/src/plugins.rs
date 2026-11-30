use std::collections::HashMap;

use lumen_core::models::{PluginInfo, ToolSpec};
use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};
use serde_json::Value;

use crate::db::{bool_to_i64, from_json, i64_to_bool, json, Store};

fn row_to_plugin(row: &Row<'_>) -> rusqlite::Result<PluginInfo> {
    let manifest_raw: String = row.get("manifest")?;
    let manifest: Value = from_json(&manifest_raw);
    let tools: Vec<ToolSpec> = manifest
        .get("tools")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let permissions = manifest.get("permissions").cloned().unwrap_or(Value::Null);
    Ok(PluginInfo {
        id: row.get("id")?,
        name: row.get("name")?,
        version: row.get("version")?,
        description: row.get("description")?,
        author: manifest
            .get("author")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        path: row.get("path")?,
        enabled: i64_to_bool(row.get("enabled")?),
        kind: row.get("kind")?,
        tools,
        permissions,
        manifest,
        status: row.get("status")?,
        last_error: row.get("last_error")?,
        // 加载告警不落库：它只由清单与目录决定，宿主每次读出来重算（`PluginHost::list`）。
        warnings: Vec::new(),
        // 崩溃记录同样不落库：它是「这个内存实例」的事，重载/重启即清。
        last_crash: None,
        installed_at: row.get("installed_at")?,
        updated_at: row.get("updated_at")?,
    })
}

impl Store {
    pub async fn list_plugins(&self) -> Result<Vec<PluginInfo>> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM plugins ORDER BY installed_at ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map([], row_to_plugin)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_plugin(&self, id: &str) -> Result<PluginInfo> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM plugins WHERE id = ?1",
                params![id],
                row_to_plugin,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("插件 {id}")))
        })
        .await
    }

    pub async fn upsert_plugin(&self, plugin: PluginInfo) -> Result<PluginInfo> {
        self.call(move |conn| {
            let now = time::now_iso();
            let installed = if plugin.installed_at.is_empty() {
                now.clone()
            } else {
                plugin.installed_at.clone()
            };
            conn.execute(
                "INSERT INTO plugins(id, name, version, description, path, enabled, kind, manifest, status,
                    last_error, installed_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    version = excluded.version,
                    description = excluded.description,
                    path = excluded.path,
                    enabled = excluded.enabled,
                    kind = excluded.kind,
                    manifest = excluded.manifest,
                    status = excluded.status,
                    last_error = excluded.last_error,
                    updated_at = excluded.updated_at",
                params![
                    plugin.id,
                    plugin.name,
                    plugin.version,
                    plugin.description,
                    plugin.path,
                    bool_to_i64(plugin.enabled),
                    plugin.kind,
                    json(&plugin.manifest),
                    plugin.status,
                    plugin.last_error,
                    installed,
                    now
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(plugin)
        })
        .await
    }

    pub async fn set_plugin_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE plugins SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, bool_to_i64(enabled), time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn set_plugin_status(
        &self,
        id: &str,
        status: &str,
        last_error: Option<String>,
    ) -> Result<()> {
        let id = id.to_string();
        let status = status.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE plugins SET status = ?2, last_error = ?3, updated_at = ?4 WHERE id = ?1",
                params![id, status, last_error, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn delete_plugin(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute("DELETE FROM plugins WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            conn.execute("DELETE FROM plugin_kv WHERE plugin_id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            // 授权跟着插件走：卸载后同一 id 再装回来必须重新过一次闸门。
            // 事件表不动——「谁在什么时候给过它网络权限」卸载后照样要能查。
            conn.execute(
                "DELETE FROM plugin_grants WHERE plugin_id = ?1",
                params![id],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    // ------------------------------------------------------------------ KV 存储
    pub async fn plugin_kv_get(&self, plugin_id: &str, key: &str) -> Result<Option<String>> {
        let plugin_id = plugin_id.to_string();
        let key = key.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT value FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
                params![plugin_id, key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(crate::db::db_err)
        })
        .await
    }

    pub async fn plugin_kv_set(&self, plugin_id: &str, key: &str, value: &str) -> Result<()> {
        let plugin_id = plugin_id.to_string();
        let key = key.to_string();
        let value = value.to_string();
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO plugin_kv(plugin_id, key, value, updated_at) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(plugin_id, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![plugin_id, key, value, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn plugin_kv_delete(&self, plugin_id: &str, key: &str) -> Result<()> {
        let plugin_id = plugin_id.to_string();
        let key = key.to_string();
        self.call(move |conn| {
            conn.execute(
                "DELETE FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
                params![plugin_id, key],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn plugin_kv_list(&self, plugin_id: &str) -> Result<HashMap<String, String>> {
        let plugin_id = plugin_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT key, value FROM plugin_kv WHERE plugin_id = ?1 ORDER BY key ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![plugin_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(crate::db::db_err)?;
            let mut map = HashMap::new();
            for r in rows {
                let (k, v) = r.map_err(crate::db::db_err)?;
                map.insert(k, v);
            }
            Ok(map)
        })
        .await
    }
}
