use lumen_core::models::ContextBlock;
use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{bool_to_i64, i64_to_bool, Store};

fn row_to_block(row: &Row<'_>) -> rusqlite::Result<ContextBlock> {
    Ok(ContextBlock {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        ordinal: row.get("ordinal")?,
        level: row.get("level")?,
        title: row.get("title")?,
        summary: row.get("summary")?,
        start_seq: row.get("start_seq")?,
        end_seq: row.get("end_seq")?,
        token_estimate: row.get("token_estimate")?,
        source_count: row.get("source_count")?,
        parent_block_id: row.get("parent_block_id")?,
        active: i64_to_bool(row.get("active")?),
        origin: row.get("origin")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

impl Store {
    pub async fn next_block_ordinal(&self, session_id: &str) -> Result<i64> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let max: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(ordinal), 0) FROM context_blocks WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .map_err(crate::db::db_err)?;
            Ok(max + 1)
        })
        .await
    }

    pub async fn insert_block(&self, block: ContextBlock) -> Result<ContextBlock> {
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO context_blocks(id, session_id, ordinal, level, title, summary, start_seq, end_seq,
                    token_estimate, source_count, parent_block_id, active, origin, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                params![
                    block.id,
                    block.session_id,
                    block.ordinal,
                    block.level,
                    block.title,
                    block.summary,
                    block.start_seq,
                    block.end_seq,
                    block.token_estimate,
                    block.source_count,
                    block.parent_block_id,
                    bool_to_i64(block.active),
                    block.origin,
                    block.created_at,
                    block.updated_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(block)
        })
        .await
    }

    pub async fn update_block(&self, block: ContextBlock) -> Result<ContextBlock> {
        self.call(move |conn| {
            conn.execute(
                "UPDATE context_blocks SET title = ?2, summary = ?3, token_estimate = ?4, source_count = ?5,
                    parent_block_id = ?6, active = ?7, updated_at = ?8
                 WHERE id = ?1",
                params![
                    block.id,
                    block.title,
                    block.summary,
                    block.token_estimate,
                    block.source_count,
                    block.parent_block_id,
                    bool_to_i64(block.active),
                    time::now_iso()
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(block)
        })
        .await
    }

    pub async fn get_block(&self, id: &str) -> Result<ContextBlock> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM context_blocks WHERE id = ?1",
                params![id],
                row_to_block,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("上下文块 {id}")))
        })
        .await
    }

    pub async fn find_block_by_ref(
        &self,
        session_id: &str,
        ordinal_ref: &str,
    ) -> Result<Option<ContextBlock>> {
        let session_id = session_id.to_string();
        let trimmed = ordinal_ref.trim().trim_start_matches('b').to_string();
        let ordinal: i64 = trimmed
            .parse()
            .map_err(|_| Error::bad_request(format!("无效的块引用: {ordinal_ref}")))?;
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM context_blocks WHERE session_id = ?1 AND ordinal = ?2",
                params![session_id, ordinal],
                row_to_block,
            )
            .optional()
            .map_err(crate::db::db_err)
        })
        .await
    }

    pub async fn list_blocks(
        &self,
        session_id: &str,
        active_only: bool,
    ) -> Result<Vec<ContextBlock>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let sql = if active_only {
                "SELECT * FROM context_blocks WHERE session_id = ?1 AND active = 1 ORDER BY ordinal ASC"
            } else {
                "SELECT * FROM context_blocks WHERE session_id = ?1 ORDER BY ordinal ASC"
            };
            let mut stmt = conn.prepare(sql).map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id], row_to_block)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 折叠块覆盖的消息（用于解压与检索）。
    pub async fn block_messages(
        &self,
        block: &ContextBlock,
    ) -> Result<Vec<lumen_core::models::Message>> {
        self.messages_range(&block.session_id, block.start_seq, block.end_seq)
            .await
    }

    /// 删除块并恢复其覆盖消息（真正的解压）。
    pub async fn remove_block_and_unfold(&self, id: &str) -> Result<ContextBlock> {
        let block = self.get_block(id).await?;
        let id_owned = id.to_string();
        let session_id = block.session_id.clone();
        self.call_mut(move |conn| {
            let tx = conn.transaction().map_err(crate::db::db_err)?;
            tx.execute(
                "UPDATE messages SET folded_block_id = NULL WHERE session_id = ?1 AND folded_block_id = ?2",
                params![session_id, id_owned],
            )
            .map_err(crate::db::db_err)?;
            tx.execute("DELETE FROM context_blocks WHERE id = ?1", params![id_owned])
                .map_err(crate::db::db_err)?;
            tx.commit().map_err(crate::db::db_err)?;
            Ok(())
        })
        .await?;
        Ok(block)
    }

    pub async fn blocks_token_total(&self, session_id: &str) -> Result<u64> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let total: i64 = conn
                .query_row(
                    "SELECT COALESCE(SUM(token_estimate), 0) FROM context_blocks
                     WHERE session_id = ?1 AND active = 1",
                    params![session_id],
                    |r| r.get(0),
                )
                .map_err(crate::db::db_err)?;
            Ok(total.max(0) as u64)
        })
        .await
    }

    /// 搜索上下文块摘要与归档消息。
    ///
    /// 返回结果里 `role == "block"` 的条目是摘要块命中（`block_ref` 为 `bN`），
    /// 其余是原始消息命中。块优先后按 seq 排序，便于模型先看到高层摘要。
    pub async fn search_context(
        &self,
        session_id: &str,
        query: &str,
        limit: i64,
    ) -> Result<Vec<lumen_core::models::MessageHit>> {
        let session_id = session_id.to_string();
        let q = query.trim().to_string();
        if q.is_empty() {
            return Ok(vec![]);
        }
        let limit = limit.clamp(1, 100);
        let like = format!("%{q}%");
        self.call(move |conn| {
            let db = crate::db::db_err;
            let session_title: String = conn
                .query_row(
                    "SELECT title FROM sessions WHERE id = ?1",
                    params![&session_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db)?
                .unwrap_or_default();

            let mut out: Vec<lumen_core::models::MessageHit> = Vec::new();

            // 1) 摘要块（折叠后的高层信息）
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, ordinal, title, summary, start_seq, created_at
                         FROM context_blocks
                         WHERE session_id = ?1 AND active = 1 AND (summary LIKE ?2 OR title LIKE ?2)
                         ORDER BY ordinal ASC LIMIT ?3",
                    )
                    .map_err(db)?;
                let rows = stmt
                    .query_map(params![&session_id, &like, limit], |r| {
                        let ordinal: i64 = r.get("ordinal")?;
                        let title: String = r.get("title")?;
                        let summary: String = r.get("summary")?;
                        let snippet = if summary.trim().is_empty() {
                            title.clone()
                        } else {
                            snippet_around(&summary, &q, 200)
                        };
                        Ok(lumen_core::models::MessageHit {
                            message_id: r.get("id")?,
                            session_id: session_id.clone(),
                            session_title: session_title.clone(),
                            seq: r.get("start_seq")?,
                            role: "block".to_string(),
                            snippet,
                            created_at: r.get("created_at")?,
                            block_ref: Some(format!("b{ordinal}")),
                        })
                    })
                    .map_err(db)?;
                for row in rows {
                    out.push(row.map_err(db)?);
                    if out.len() >= limit as usize {
                        break;
                    }
                }
            }

            // 2) 原始消息（含已折叠归档的消息）
            if (out.len() as i64) < limit {
                let remaining = limit - out.len() as i64;
                let mut stmt = conn
                    .prepare(
                        "SELECT id, seq, role, parts, created_at
                         FROM messages
                         WHERE session_id = ?1 AND parts LIKE ?2
                         ORDER BY seq ASC LIMIT ?3",
                    )
                    .map_err(db)?;
                let rows = stmt
                    .query_map(params![&session_id, &like, remaining], |r| {
                        let parts: String = r.get("parts")?;
                        Ok(lumen_core::models::MessageHit {
                            message_id: r.get("id")?,
                            session_id: session_id.clone(),
                            session_title: session_title.clone(),
                            seq: r.get("seq")?,
                            role: r.get("role")?,
                            snippet: snippet_around(&parts_text(&parts), &q, 200),
                            created_at: r.get("created_at")?,
                            block_ref: None,
                        })
                    })
                    .map_err(db)?;
                for row in rows {
                    out.push(row.map_err(db)?);
                }
            }

            Ok(out)
        })
        .await
    }
}

/// 从消息 `parts` JSON 中抽取纯文本（用于搜索片段）。
fn parts_text(raw: &str) -> String {
    match serde_json::from_str::<Vec<lumen_core::models::ContentPart>>(raw) {
        Ok(parts) => parts
            .into_iter()
            .map(|p| match p {
                lumen_core::models::ContentPart::Text { text } => text,
                lumen_core::models::ContentPart::Reasoning { text } => text,
                lumen_core::models::ContentPart::File {
                    extracted_text,
                    name,
                    ..
                } => extracted_text.unwrap_or(name),
                lumen_core::models::ContentPart::Image { name, .. } => {
                    name.unwrap_or_else(|| "[图片]".to_string())
                }
            })
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Err(_) => raw.to_string(),
    }
}

/// 截取命中词周围的片段，保证片段里一定包含查询词。
fn snippet_around(text: &str, needle: &str, width: usize) -> String {
    let flat = text.replace('\n', " ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= width {
        return flat;
    }
    let byte_pos = flat.find(needle).unwrap_or(0);
    let hit_char = flat[..byte_pos].chars().count();
    let start = hit_char.saturating_sub(width / 3);
    let end = (start + width).min(chars.len());
    let mut out: String = chars[start..end].iter().collect();
    if start > 0 {
        out.insert(0, '…');
    }
    if end < chars.len() {
        out.push('…');
    }
    out
}
