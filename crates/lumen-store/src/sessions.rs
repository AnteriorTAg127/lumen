use lumen_core::models::{Message, MessageStatus, Session, SessionStatus};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{bool_to_i64, from_json, i64_to_bool, json, Store};

/// 一条会话的「引用视图」：只有 `id` 与 `meta`（见 [`Store::list_session_refs`]）。
#[derive(Debug, Clone)]
pub struct SessionRefs {
    pub id: String,
    pub meta: serde_json::Value,
}

#[derive(Debug, Clone, Default)]
pub struct SessionFilter {
    pub include_archived: bool,
    /// 是否包含队友内部会话（`teammates.session_id`）。默认排除，侧栏只该看到根会话。
    pub include_internal: bool,
    pub query: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

const SELECT_SESSION: &str = r#"
SELECT s.*,
    (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id AND m.folded_block_id IS NULL) AS message_count,
    (SELECT substr(json_extract(m.parts, '$[0].text'), 1, 180)
       FROM messages m
      WHERE m.session_id = s.id AND m.role IN ('user','assistant') AND m.parts <> '[]'
      ORDER BY m.seq DESC LIMIT 1) AS last_message_preview
FROM sessions s
"#;

fn row_to_session(row: &Row<'_>) -> rusqlite::Result<Session> {
    let status: String = row.get("status")?;
    let meta: String = row.get("meta")?;
    let message_count: i64 = row
        .get::<_, Option<i64>>("message_count")
        .ok()
        .flatten()
        .unwrap_or(0);
    let preview: Option<String> = row
        .get::<_, Option<String>>("last_message_preview")
        .ok()
        .flatten();
    Ok(Session {
        id: row.get("id")?,
        title: row.get("title")?,
        persona_id: row.get("persona_id")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        system_prompt_override: row.get("system_prompt_override")?,
        workspace_dir: row.get("workspace_dir")?,
        status: SessionStatus::parse(&status),
        pinned: i64_to_bool(row.get("pinned")?),
        parent_session_id: row.get("parent_session_id")?,
        forked_from_seq: row.get("forked_from_seq")?,
        message_count,
        last_message_preview: preview,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        last_message_at: row.get("last_message_at")?,
        meta: from_json(&meta),
    })
}

impl Store {
    pub async fn create_session(&self, session: Session) -> Result<Session> {
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO sessions(id, title, persona_id, provider_id, model_id, system_prompt_override,
                    workspace_dir, status, pinned, parent_session_id, forked_from_seq, created_at, updated_at,
                    last_message_at, meta)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                params![
                    session.id,
                    session.title,
                    session.persona_id,
                    session.provider_id,
                    session.model_id,
                    session.system_prompt_override,
                    session.workspace_dir,
                    session.status.as_str(),
                    bool_to_i64(session.pinned),
                    session.parent_session_id,
                    session.forked_from_seq,
                    session.created_at,
                    session.updated_at,
                    session.last_message_at,
                    json(&session.meta)
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(session)
        })
        .await
    }

    pub async fn get_session(&self, id: &str) -> Result<Session> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                &format!("{SELECT_SESSION} WHERE s.id = ?1"),
                params![id],
                row_to_session,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("会话 {id}")))
        })
        .await
    }

    pub async fn list_sessions(&self, filter: SessionFilter) -> Result<Vec<Session>> {
        self.call(move |conn| {
            let include_archived = if filter.include_archived { 1 } else { 0 };
            let q = filter.query.unwrap_or_default();
            let like = format!("%{}%", q);
            let limit = if filter.limit <= 0 {
                100
            } else {
                filter.limit.min(500)
            };
            let sql = format!(
                "{SELECT_SESSION}
                 WHERE (?1 = 1 OR s.status <> 'archived')
                   AND (?6 = 1 OR NOT EXISTS (SELECT 1 FROM teammates t WHERE t.session_id = s.id))
                   AND (?2 = '' OR s.title LIKE ?3 OR s.last_message_at IS NOT NULL AND s.id IN (
                        SELECT DISTINCT m.session_id FROM messages m WHERE m.parts LIKE ?3
                   ))
                 ORDER BY s.pinned DESC, COALESCE(s.last_message_at, s.updated_at) DESC
                 LIMIT ?4 OFFSET ?5"
            );
            let mut stmt = conn.prepare(&sql).map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(
                    params![
                        include_archived,
                        q,
                        like,
                        limit,
                        filter.offset,
                        filter.include_internal
                    ],
                    row_to_session,
                )
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 整张 `sessions` 表的「引用视图」：只要 `id` 与 `meta`，不碰消息、不算
    /// `last_message_preview`、不分页。
    ///
    /// 给体检（`lumen doctor` 的会话引用检查）用：那两项要的是「全库有没有人还引用着
    /// 一个已经不在的预设 / 技能」，`list_sessions` 的 500 条上限会把万级会话截断，
    /// 也不能拿来当「列一列」用。这里一条 `SELECT` 读完，**含归档会话与队友内部会话**
    /// ——归档只是侧栏不显示，引用仍然在库里；内部会话同理。
    ///
    /// 顺序按 `id` 升序，保证同一份库每次得到同一个序列（`--watch` 的 diff 靠它）。
    pub async fn list_session_refs(&self) -> Result<Vec<SessionRefs>> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare("SELECT id, meta FROM sessions ORDER BY id ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let meta: String = row.get(1)?;
                    Ok(SessionRefs {
                        id,
                        meta: from_json(&meta),
                    })
                })
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn update_session(&self, session: Session) -> Result<Session> {
        let mut session = session;
        session.updated_at = time::now_iso();
        self.call(move |conn| {
            conn.execute(
                "UPDATE sessions SET title = ?2, persona_id = ?3, provider_id = ?4, model_id = ?5,
                    system_prompt_override = ?6, workspace_dir = ?7, status = ?8, pinned = ?9,
                    meta = ?10, updated_at = ?11
                 WHERE id = ?1",
                params![
                    session.id,
                    session.title,
                    session.persona_id,
                    session.provider_id,
                    session.model_id,
                    session.system_prompt_override,
                    session.workspace_dir,
                    session.status.as_str(),
                    bool_to_i64(session.pinned),
                    json(&session.meta),
                    session.updated_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(session)
        })
        .await
    }

    pub async fn touch_session(&self, id: &str, at: &str) -> Result<()> {
        let id = id.to_string();
        let at = at.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE sessions SET last_message_at = ?2, updated_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let id = id.to_string();
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(Error::bad_request("标题不能为空"));
        }
        let title = title.chars().take(120).collect::<String>();
        self.call(move |conn| {
            conn.execute(
                "UPDATE sessions SET title = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, title, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn set_session_archived(&self, id: &str, archived: bool) -> Result<()> {
        let id = id.to_string();
        let status = if archived { "archived" } else { "active" };
        self.call(move |conn| {
            conn.execute(
                "UPDATE sessions SET status = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, status, time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn set_session_pinned(&self, id: &str, pinned: bool) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE sessions SET pinned = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, bool_to_i64(pinned), time::now_iso()],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 统计会话数量（未归档）。
    pub async fn session_count(&self) -> Result<i64> {
        self.call(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sessions WHERE status = 'active'",
                [],
                |r| r.get(0),
            )
            .map_err(crate::db::db_err)
        })
        .await
    }

    /// 从某个会话派生分支：复制截至 `upto_seq` 的消息与上下文块。
    pub async fn fork_session(&self, source_id: &str, upto_seq: Option<i64>) -> Result<Session> {
        let source_id_owned = source_id.to_string();
        self.call_mut(move |conn| {
            let source = conn
                .query_row(
                    &format!("{SELECT_SESSION} WHERE s.id = ?1"),
                    params![source_id_owned],
                    row_to_session,
                )
                .optional()
                .map_err(crate::db::db_err)?
                .ok_or_else(|| Error::not_found(format!("会话 {source_id_owned}")))?;

            let max_seq: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?1",
                    params![source_id_owned],
                    |r| r.get(0),
                )
                .map_err(crate::db::db_err)?;
            let upto = upto_seq.unwrap_or(max_seq).clamp(0, max_seq);

            let now = time::now_iso();
            let mut forked = source.clone();
            forked.id = ids::prefixed("s");
            forked.title = format!("{} · 分支", source.title);
            forked.parent_session_id = Some(source.id.clone());
            forked.forked_from_seq = Some(upto);
            forked.created_at = now.clone();
            forked.updated_at = now.clone();
            forked.message_count = 0;
            forked.last_message_preview = None;
            forked.last_message_at = source.last_message_at.clone();

            let tx = conn.transaction().map_err(crate::db::db_err)?;
            tx.execute(
                "INSERT INTO sessions(id, title, persona_id, provider_id, model_id, system_prompt_override,
                    workspace_dir, status, pinned, parent_session_id, forked_from_seq, created_at, updated_at,
                    last_message_at, meta)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                params![
                    forked.id,
                    forked.title,
                    forked.persona_id,
                    forked.provider_id,
                    forked.model_id,
                    forked.system_prompt_override,
                    forked.workspace_dir,
                    forked.status.as_str(),
                    bool_to_i64(forked.pinned),
                    forked.parent_session_id,
                    forked.forked_from_seq,
                    forked.created_at,
                    forked.updated_at,
                    forked.last_message_at,
                    json(&forked.meta)
                ],
            )
            .map_err(crate::db::db_err)?;

            // 复制上下文块并建立新旧 ID 映射。
            let mut block_map: std::collections::HashMap<String, String> = Default::default();
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT * FROM context_blocks WHERE session_id = ?1 AND end_seq <= ?2 ORDER BY ordinal ASC",
                    )
                    .map_err(crate::db::db_err)?;
                let rows = stmt
                    .query_map(params![source_id_owned, upto], |r| {
                        Ok((
                            r.get::<_, String>("id")?,
                            r.get::<_, i64>("ordinal")?,
                            r.get::<_, i64>("level")?,
                            r.get::<_, String>("title")?,
                            r.get::<_, String>("summary")?,
                            r.get::<_, i64>("start_seq")?,
                            r.get::<_, i64>("end_seq")?,
                            r.get::<_, u32>("token_estimate")?,
                            r.get::<_, i64>("source_count")?,
                            r.get::<_, Option<String>>("parent_block_id")?,
                            r.get::<_, i64>("active")?,
                            r.get::<_, String>("origin")?,
                        ))
                    })
                    .map_err(crate::db::db_err)?;
                let mut blocks = Vec::new();
                for row in rows {
                    blocks.push(row.map_err(crate::db::db_err)?);
                }
                for (
                    old_id,
                    ordinal,
                    level,
                    title,
                    summary,
                    start_seq,
                    end_seq,
                    token_estimate,
                    source_count,
                    parent,
                    active,
                    origin,
                ) in blocks
                {
                    let new_id = ids::new_id();
                    block_map.insert(old_id, new_id.clone());
                    let new_parent = parent.and_then(|p| block_map.get(&p).cloned());
                    tx.execute(
                        "INSERT INTO context_blocks(id, session_id, ordinal, level, title, summary, start_seq,
                            end_seq, token_estimate, source_count, parent_block_id, active, origin, created_at, updated_at)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                        params![
                            new_id,
                            forked.id,
                            ordinal,
                            level,
                            title,
                            summary,
                            start_seq,
                            end_seq,
                            token_estimate,
                            source_count,
                            new_parent,
                            active,
                            origin,
                            now,
                            now
                        ],
                    )
                    .map_err(crate::db::db_err)?;
                }
            }

            // 复制消息。
            {
                let mut stmt = tx
                    .prepare("SELECT * FROM messages WHERE session_id = ?1 AND seq <= ?2 ORDER BY seq ASC")
                    .map_err(crate::db::db_err)?;
                let rows = stmt
                    .query_map(params![source_id_owned, upto], |r| {
                        let parts: String = r.get("parts")?;
                        let tool_calls: String = r.get("tool_calls")?;
                        let usage: Option<String> = r.get("usage")?;
                        let meta: String = r.get("meta")?;
                        let status: String = r.get("status")?;
                        let role: String = r.get("role")?;
                        Ok(Message {
                            id: r.get("id")?,
                            session_id: r.get("session_id")?,
                            seq: r.get("seq")?,
                            role: lumen_core::models::Role::parse(&role),
                            parts: from_json(&parts),
                            tool_calls: from_json(&tool_calls),
                            tool_call_id: r.get("tool_call_id")?,
                            name: r.get("name")?,
                            status: MessageStatus::parse(&status),
                            model: r.get("model")?,
                            usage: usage.and_then(|u| serde_json::from_str(&u).ok()),
                            error: r.get("error")?,
                            folded_block_id: r.get("folded_block_id")?,
                            token_estimate: r.get("token_estimate")?,
                            created_at: r.get("created_at")?,
                            updated_at: r.get("updated_at")?,
                            meta: from_json(&meta),
                        })
                    })
                    .map_err(crate::db::db_err)?;
                let mut messages = Vec::new();
                for row in rows {
                    messages.push(row.map_err(crate::db::db_err)?);
                }
                for m in messages {
                    let new_id = ids::new_id();
                    let new_block = m.folded_block_id.and_then(|b| block_map.get(&b).cloned());
                    tx.execute(
                        "INSERT INTO messages(id, session_id, seq, role, parts, tool_calls, tool_call_id, name,
                            status, model, usage, error, folded_block_id, token_estimate, created_at, updated_at, meta)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
                        params![
                            new_id,
                            forked.id,
                            m.seq,
                            m.role.as_str(),
                            json(&m.parts),
                            json(&m.tool_calls),
                            m.tool_call_id,
                            m.name,
                            m.status.as_str(),
                            m.model,
                            m.usage.map(|u| json(&u)),
                            m.error,
                            new_block,
                            m.token_estimate,
                            m.created_at,
                            m.updated_at,
                            json(&m.meta)
                        ],
                    )
                    .map_err(crate::db::db_err)?;
                }
            }
            tx.commit().map_err(crate::db::db_err)?;
            Ok(forked)
        })
        .await
    }
}

/// 给新会话生成默认标题。
pub fn auto_title(first_user_text: &str) -> String {
    let t = first_user_text.trim().replace('\n', " ");
    let t = t.trim();
    if t.is_empty() {
        return "新对话".into();
    }
    let truncated: String = t.chars().take(28).collect();
    if t.chars().count() > 28 {
        format!("{truncated}…")
    } else {
        truncated
    }
}
