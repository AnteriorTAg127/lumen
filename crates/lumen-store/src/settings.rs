use lumen_core::models::AppSettings;
use lumen_core::{time, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::db::{from_json, json, Store};

impl Store {
    pub async fn app_settings(&self) -> Result<AppSettings> {
        self.call(load_settings).await
    }

    pub async fn save_app_settings(&self, settings: AppSettings) -> Result<AppSettings> {
        self.call(move |conn| save_settings(conn, &settings)).await
    }

    pub async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let key = key.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(crate::db::db_err)
        })
        .await
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let key = key.to_string();
        let value = value.to_string();
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, value, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }
}

pub(crate) fn load_settings(conn: &Connection) -> Result<AppSettings> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = 'app'", [], |r| {
            r.get(0)
        })
        .optional()
        .map_err(crate::db::db_err)?;
    Ok(raw
        .map(|s| from_json::<AppSettings>(&s))
        .unwrap_or_default())
}

pub(crate) fn save_settings(conn: &Connection, settings: &AppSettings) -> Result<AppSettings> {
    conn.execute(
        "INSERT INTO settings(key, value, updated_at) VALUES ('app', ?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![json(settings), time::now_iso()],
    )
    .map_err(crate::db::db_err)?;
    Ok(settings.clone())
}
