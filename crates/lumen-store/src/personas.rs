use lumen_core::models::{ApprovalMode, MemoryScope, Persona};
use lumen_core::{time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::db::{bool_to_i64, from_json, i64_to_bool, json, Store};

fn row_to_persona(row: &Row<'_>) -> rusqlite::Result<Persona> {
    let approval: String = row.get("approval")?;
    let memory_scope: String = row.get("memory_scope")?;
    let allowed: String = row.get("allowed_tools")?;
    Ok(Persona {
        id: row.get("id")?,
        name: row.get("name")?,
        description: row.get("description")?,
        system_prompt: row.get("system_prompt")?,
        avatar: row.get("avatar")?,
        color: row.get("color")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        temperature: row.get("temperature")?,
        top_p: row.get("top_p")?,
        max_tokens: row.get("max_tokens")?,
        approval: ApprovalMode::parse(&approval),
        allowed_tools: from_json(&allowed),
        memory_scope: MemoryScope::parse(&memory_scope),
        time_awareness: i64_to_bool(row.get("time_awareness")?),
        auto_compact: i64_to_bool(row.get("auto_compact")?),
        is_default: i64_to_bool(row.get("is_default")?),
        is_builtin: i64_to_bool(row.get("is_builtin")?),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn insert_persona(conn: &Connection, p: &Persona) -> Result<()> {
    conn.execute(
        "INSERT INTO personas(id, name, description, system_prompt, avatar, color, provider_id, model_id,
            temperature, top_p, max_tokens, approval, allowed_tools, memory_scope, time_awareness,
            auto_compact, is_default, is_builtin, created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
        params![
            p.id,
            p.name,
            p.description,
            p.system_prompt,
            p.avatar,
            p.color,
            p.provider_id,
            p.model_id,
            p.temperature,
            p.top_p,
            p.max_tokens,
            p.approval.as_str(),
            json(&p.allowed_tools),
            p.memory_scope.as_str(),
            bool_to_i64(p.time_awareness),
            bool_to_i64(p.auto_compact),
            bool_to_i64(p.is_default),
            bool_to_i64(p.is_builtin),
            p.created_at,
            p.updated_at
        ],
    )
    .map_err(crate::db::db_err)?;
    Ok(())
}

impl Store {
    pub async fn list_personas(&self) -> Result<Vec<Persona>> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM personas ORDER BY is_default DESC, created_at ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map([], row_to_persona)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_persona(&self, id: &str) -> Result<Persona> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM personas WHERE id = ?1",
                params![id],
                row_to_persona,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("人设 {id}")))
        })
        .await
    }

    pub async fn default_persona(&self) -> Result<Persona> {
        self.call(|conn| {
            let found = conn
                .query_row(
                    "SELECT * FROM personas WHERE is_default = 1 ORDER BY created_at ASC LIMIT 1",
                    [],
                    row_to_persona,
                )
                .optional()
                .map_err(crate::db::db_err)?;
            match found {
                Some(p) => Ok(p),
                None => conn
                    .query_row(
                        "SELECT * FROM personas ORDER BY created_at ASC LIMIT 1",
                        [],
                        row_to_persona,
                    )
                    .optional()
                    .map_err(crate::db::db_err)?
                    .ok_or_else(|| Error::not_found("默认人设")),
            }
        })
        .await
    }

    pub async fn upsert_persona(&self, persona: Persona) -> Result<Persona> {
        let mut persona = persona;
        persona.updated_at = time::now_iso();
        if persona.created_at.is_empty() {
            persona.created_at = persona.updated_at.clone();
        }
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO personas(id, name, description, system_prompt, avatar, color, provider_id, model_id,
                    temperature, top_p, max_tokens, approval, allowed_tools, memory_scope, time_awareness,
                    auto_compact, is_default, is_builtin, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    description = excluded.description,
                    system_prompt = excluded.system_prompt,
                    avatar = excluded.avatar,
                    color = excluded.color,
                    provider_id = excluded.provider_id,
                    model_id = excluded.model_id,
                    temperature = excluded.temperature,
                    top_p = excluded.top_p,
                    max_tokens = excluded.max_tokens,
                    approval = excluded.approval,
                    allowed_tools = excluded.allowed_tools,
                    memory_scope = excluded.memory_scope,
                    time_awareness = excluded.time_awareness,
                    auto_compact = excluded.auto_compact,
                    is_default = excluded.is_default,
                    updated_at = excluded.updated_at",
                params![
                    persona.id,
                    persona.name,
                    persona.description,
                    persona.system_prompt,
                    persona.avatar,
                    persona.color,
                    persona.provider_id,
                    persona.model_id,
                    persona.temperature,
                    persona.top_p,
                    persona.max_tokens,
                    persona.approval.as_str(),
                    json(&persona.allowed_tools),
                    persona.memory_scope.as_str(),
                    bool_to_i64(persona.time_awareness),
                    bool_to_i64(persona.auto_compact),
                    bool_to_i64(persona.is_default),
                    bool_to_i64(persona.is_builtin),
                    persona.created_at,
                    persona.updated_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(persona)
        })
        .await
    }

    /// 设为唯一默认人设。
    pub async fn set_default_persona(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call_mut(move |conn| {
            let tx = conn.transaction().map_err(crate::db::db_err)?;
            tx.execute("UPDATE personas SET is_default = 0", [])
                .map_err(crate::db::db_err)?;
            tx.execute(
                "UPDATE personas SET is_default = 1, updated_at = ?2 WHERE id = ?1",
                params![id, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            tx.commit().map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn delete_persona(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            let builtin: Option<i64> = conn
                .query_row(
                    "SELECT is_builtin FROM personas WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(crate::db::db_err)?;
            if builtin == Some(1) {
                return Err(Error::bad_request("内置人设不可删除"));
            }
            conn.execute("DELETE FROM personas WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }
}
