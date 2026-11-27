use lumen_core::models::{MemoryEntry, MemoryHit};
use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{from_json, json, Store};

pub(crate) fn row_to_memory(row: &Row<'_>) -> rusqlite::Result<MemoryEntry> {
    let tags: String = row.get("tags")?;
    Ok(MemoryEntry {
        id: row.get("id")?,
        scope: row.get("scope")?,
        scope_ref: row.get("scope_ref")?,
        kind: row.get("kind")?,
        content: row.get("content")?,
        tags: from_json(&tags),
        importance: row.get("importance")?,
        source_session_id: row.get("source_session_id")?,
        source_message_id: row.get("source_message_id")?,
        hit_count: row.get("hit_count")?,
        last_hit_at: row.get("last_hit_at")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        expires_at: row.get("expires_at")?,
    })
}

#[derive(Debug, Clone, Default)]
pub struct MemoryFilter {
    pub scope: Option<String>,
    pub scope_ref: Option<String>,
    pub kind: Option<String>,
    pub query: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

impl Store {
    pub async fn insert_memory(&self, entry: MemoryEntry) -> Result<MemoryEntry> {
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO memory_entries(id, scope, scope_ref, kind, content, tags, importance,
                    source_session_id, source_message_id, hit_count, last_hit_at, created_at, updated_at, expires_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,0,NULL,?10,?11,?12)",
                params![
                    entry.id,
                    entry.scope,
                    entry.scope_ref,
                    entry.kind,
                    entry.content,
                    json(&entry.tags),
                    entry.importance,
                    entry.source_session_id,
                    entry.source_message_id,
                    entry.created_at,
                    entry.updated_at,
                    entry.expires_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(entry)
        })
        .await
    }

    pub async fn update_memory(&self, entry: MemoryEntry) -> Result<MemoryEntry> {
        self.call(move |conn| {
            conn.execute(
                "UPDATE memory_entries SET scope = ?2, scope_ref = ?3, kind = ?4, content = ?5, tags = ?6,
                    importance = ?7, updated_at = ?8, expires_at = ?9
                 WHERE id = ?1",
                params![
                    entry.id,
                    entry.scope,
                    entry.scope_ref,
                    entry.kind,
                    entry.content,
                    json(&entry.tags),
                    entry.importance,
                    time::now_iso(),
                    entry.expires_at
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(entry)
        })
        .await
    }

    pub async fn delete_memory(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute("DELETE FROM memory_entries WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn get_memory(&self, id: &str) -> Result<MemoryEntry> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM memory_entries WHERE id = ?1",
                params![id],
                row_to_memory,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("记忆 {id}")))
        })
        .await
    }

    pub async fn list_memory(&self, filter: MemoryFilter) -> Result<Vec<MemoryEntry>> {
        self.call(move |conn| {
            let scope = filter.scope.unwrap_or_default();
            let scope_ref = filter.scope_ref.unwrap_or_default();
            let kind = filter.kind.unwrap_or_default();
            let query = filter.query.unwrap_or_default();
            let like = format!("%{}%", query);
            let limit = if filter.limit <= 0 {
                200
            } else {
                filter.limit.min(500)
            };
            let mut stmt = conn
                .prepare(
                    "SELECT * FROM memory_entries
                     WHERE (?1 = '' OR scope = ?1)
                       AND (?2 = '' OR scope_ref = ?2)
                       AND (?3 = '' OR kind = ?3)
                       AND (?4 = '' OR content LIKE ?5 OR tags LIKE ?5)
                     ORDER BY importance DESC, updated_at DESC
                     LIMIT ?6 OFFSET ?7",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(
                    params![scope, scope_ref, kind, query, like, limit, filter.offset],
                    row_to_memory,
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

    pub async fn count_memory(&self) -> Result<i64> {
        self.call(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memory_entries", [], |r| r.get(0))
                .map_err(crate::db::db_err)
        })
        .await
    }

    /// 记忆检索：LIKE 候选 + 关键词覆盖 + 重要度 + 新鲜度加权。
    pub async fn search_memory(
        &self,
        query: &str,
        session_id: Option<&str>,
        include_global: bool,
        limit: i64,
    ) -> Result<Vec<MemoryHit>> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Ok(vec![]);
        }
        let session = session_id.unwrap_or("").to_string();
        let like = format!("%{}%", query.trim());
        let candidates: Vec<MemoryEntry> = self
            .call(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT * FROM memory_entries
                         WHERE (content LIKE ?1 OR tags LIKE ?1)
                         ORDER BY importance DESC, updated_at DESC LIMIT 300",
                    )
                    .map_err(crate::db::db_err)?;
                let rows = stmt
                    .query_map(params![like], row_to_memory)
                    .map_err(crate::db::db_err)?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.map_err(crate::db::db_err)?);
                }
                Ok(out)
            })
            .await?;

        let terms: Vec<String> = q
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '。' | ';' | '；'))
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        let now = chrono::Utc::now();
        let mut hits: Vec<MemoryHit> = Vec::new();
        for entry in candidates {
            let visible = match entry.scope.as_str() {
                "global" => include_global,
                "session" => entry.scope_ref.as_deref() == Some(session.as_str()),
                "project" => true,
                _ => false,
            };
            if !visible {
                continue;
            }
            let content_lower = entry.content.to_lowercase();
            let mut score = entry.importance * 0.8;
            if content_lower.contains(&q) {
                score += 1.2;
            }
            let matched = terms
                .iter()
                .filter(|t| {
                    content_lower.contains(t.as_str())
                        || entry.tags.iter().any(|tag| tag.contains(t.as_str()))
                })
                .count();
            if !terms.is_empty() {
                score += 0.6 * matched as f64 / terms.len() as f64;
            }
            if let Some(ts) = lumen_core::time::parse_iso(&entry.created_at) {
                let days = (now - ts).num_hours() as f64 / 24.0;
                score += 0.3 * (-days / 30.0).exp();
            }
            if score > 0.35 {
                hits.push(MemoryHit { entry, score });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit.clamp(1, 50) as usize);

        if !hits.is_empty() {
            let ids: Vec<String> = hits.iter().map(|h| h.entry.id.clone()).collect();
            self.touch_memory(&ids).await?;
        }
        Ok(hits)
    }

    pub async fn touch_memory(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = ids.to_vec();
        let now = time::now_iso();
        self.call(move |conn| {
            let tx = conn.unchecked_transaction().map_err(crate::db::db_err)?;
            for id in &ids {
                tx.execute(
                    "UPDATE memory_entries SET hit_count = hit_count + 1, last_hit_at = ?2 WHERE id = ?1",
                    params![id, now],
                )
                .map_err(crate::db::db_err)?;
            }
            tx.commit().map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 自动记忆去重：同 scope 下内容高度相似则更新而不是新增。
    pub async fn upsert_memory_by_content(&self, entry: MemoryEntry) -> Result<MemoryEntry> {
        let existing = self
            .list_memory(MemoryFilter {
                scope: Some(entry.scope.clone()),
                scope_ref: entry.scope_ref.clone(),
                limit: 500,
                ..Default::default()
            })
            .await?;
        for old in existing {
            if normalize(&old.content) == normalize(&entry.content) {
                let mut updated = old;
                updated.content = entry.content;
                updated.kind = entry.kind;
                updated.tags = entry.tags;
                updated.importance = updated.importance.max(entry.importance);
                updated.updated_at = time::now_iso();
                return self.update_memory(updated).await;
            }
        }
        self.insert_memory(entry).await
    }
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_whitespace() && !matches!(c, '。' | '，' | ',' | '.' | '！' | '!' | '？' | '?')
        })
        .collect::<String>()
        .to_lowercase()
}
