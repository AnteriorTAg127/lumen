use lumen_core::models::{ModelSpec, Provider, ProviderKind};
use lumen_core::{time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::db::{bool_to_i64, from_json, i64_to_bool, json, Store};

fn row_to_provider(row: &Row<'_>) -> rusqlite::Result<Provider> {
    let kind: String = row.get("kind")?;
    let models_json: String = row.get("models")?;
    let headers_json: String = row.get("headers")?;
    Ok(Provider {
        id: row.get("id")?,
        name: row.get("name")?,
        kind: ProviderKind::parse(&kind),
        base_url: row.get("base_url")?,
        api_key: row.get("api_key")?,
        headers: from_json(&headers_json),
        enabled: i64_to_bool(row.get("enabled")?),
        models: from_json::<Vec<ModelSpec>>(&models_json),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn insert_provider(conn: &Connection, p: &Provider) -> Result<()> {
    conn.execute(
        "INSERT INTO providers(id, name, kind, base_url, api_key, headers, enabled, models, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            p.id,
            p.name,
            p.kind.as_str(),
            p.base_url,
            p.api_key,
            json(&p.headers),
            bool_to_i64(p.enabled),
            json(&p.models),
            p.created_at,
            p.updated_at
        ],
    )
    .map_err(crate::db::db_err)?;
    Ok(())
}

impl Store {
    pub async fn list_providers(&self) -> Result<Vec<Provider>> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM providers ORDER BY created_at ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map([], row_to_provider)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_provider(&self, id: &str) -> Result<Provider> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM providers WHERE id = ?1",
                params![id],
                row_to_provider,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("提供商 {id}")))
        })
        .await
    }

    pub async fn upsert_provider(&self, provider: Provider) -> Result<Provider> {
        let mut provider = provider;
        provider.updated_at = time::now_iso();
        if provider.created_at.is_empty() {
            provider.created_at = provider.updated_at.clone();
        }
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO providers(id, name, kind, base_url, api_key, headers, enabled, models, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    kind = excluded.kind,
                    base_url = excluded.base_url,
                    api_key = COALESCE(excluded.api_key, providers.api_key),
                    headers = excluded.headers,
                    enabled = excluded.enabled,
                    models = excluded.models,
                    updated_at = excluded.updated_at",
                params![
                    provider.id,
                    provider.name,
                    provider.kind.as_str(),
                    provider.base_url,
                    provider.api_key,
                    json(&provider.headers),
                    bool_to_i64(provider.enabled),
                    json(&provider.models),
                    provider.created_at,
                    provider.updated_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(provider)
        })
        .await
    }

    pub async fn delete_provider(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute("DELETE FROM providers WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn set_provider_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE providers SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, bool_to_i64(enabled), time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }
}
