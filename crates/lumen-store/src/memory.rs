use std::collections::BTreeSet;

use lumen_core::models::{MemoryEntry, MemoryHit};

/// `memory_entries.scope` 的全局取值。
const GLOBAL_SCOPE: &str = "global";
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
                "INSERT INTO memory_entries(id, scope, scope_ref, kind, content, content_key, tags, importance,
                    source_session_id, source_message_id, hit_count, last_hit_at, created_at, updated_at, expires_at)
                 VALUES (?1,?2,?3,?4,?5,?13,?6,?7,?8,?9,0,NULL,?10,?11,?12)",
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
                    entry.expires_at,
                    memory_key(&entry.content),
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
                    importance = ?7, updated_at = ?8, expires_at = ?9, content_key = ?10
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
                    entry.expires_at,
                    memory_key(&entry.content),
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
    /// 记忆去重合并：内容键完全相同，或分词重合度（Dice）≥ 0.85，都视为同一条，合并后更新。
    ///
    /// 与旧实现的区别：跨 scope 查重（手动 `memory_save` 写会话级、自动抽取写全局也不会重复），
    /// 近似改写（`部署 MiniMax H3` vs `部署 Mini Max H3`）能被合并。
    pub async fn upsert_memory_by_content(&self, entry: MemoryEntry) -> Result<MemoryEntry> {
        let key = memory_key(&entry.content);
        let tokens = memory_tokens(&entry.content);
        let mut matched = self.get_memory_by_key(&key).await?;
        if matched.is_none() {
            for candidate in self.recent_memories(MERGE_CANDIDATES).await? {
                if dice(&tokens, &memory_tokens(&candidate.content)) >= MERGE_SIMILARITY {
                    matched = Some(candidate);
                    break;
                }
            }
        }

        let Some(old) = matched else {
            return self.insert_memory(entry).await;
        };

        let mut updated = old;
        updated.kind = entry.kind.clone();
        updated.tags = union_tags(&updated.tags, &entry.tags);
        updated.importance = updated.importance.max(entry.importance);
        updated.scope = wider_scope(&updated.scope, &entry.scope);
        if updated.scope == GLOBAL_SCOPE {
            updated.scope_ref = None;
        }
        // 只在新描述明显更完整时替换正文，避免「合并」把详细版本改写成短语。
        if entry.content.chars().count() > updated.content.chars().count() + 8 {
            updated.content = entry.content;
        }
        if updated.expires_at.is_none() {
            updated.expires_at = entry.expires_at;
        }
        updated.source_session_id = updated.source_session_id.or(entry.source_session_id);
        self.update_memory(updated).await
    }

    /// 按内容键精确取一条（跨 scope）。
    pub async fn get_memory_by_key(&self, key: &str) -> Result<Option<MemoryEntry>> {
        if key.is_empty() {
            return Ok(None);
        }
        let key = key.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM memory_entries WHERE content_key = ?1 ORDER BY updated_at DESC LIMIT 1",
                params![key],
                row_to_memory,
            )
            .optional()
            .map_err(crate::db::db_err)
        })
        .await
    }

    /// 最近更新的若干条记忆，用于近似去重与合并。
    pub async fn recent_memories(&self, limit: i64) -> Result<Vec<MemoryEntry>> {
        let limit = limit.clamp(1, 1000);
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM memory_entries ORDER BY updated_at DESC LIMIT ?1")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![limit], row_to_memory)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }
}

/// 参与合并比较的候选条数。
pub(crate) const MERGE_CANDIDATES: i64 = 300;
/// 分词重合度（Dice）达到该值即认为同一条记忆。
///
/// 用 Dice 而不是 Jaccard：Jaccard 对长度差异惩罚过重，同一句话多两个字
/// （`部署 MiniMax H3` vs `计划…部署 Mini Max H3`）就会掉到 0.6 以下，
/// 而 Dice 仍能保持 0.9 左右，正好匹配「换了个说法」的判定目标。
pub(crate) const MERGE_SIMILARITY: f64 = 0.85;

/// 记忆内容键：去掉空白与标点、统一大小写后的字符串，用于精确去重。
pub fn memory_key(content: &str) -> String {
    normalize(content)
}

/// 记忆分词：在规范化文本上取「单字 + 相邻双字」，用于近似比较。
///
/// 只做字符级切片（不按词切）：中文没有空格，按拉丁词切会把
/// `MiniMax` 与 `Mini Max` 当成两个不同的词，反而漏判同一件事。
pub fn memory_tokens(content: &str) -> BTreeSet<String> {
    let normalized = normalize(content);
    let chars: Vec<char> = normalized.chars().collect();
    let mut out = BTreeSet::new();
    for ch in &chars {
        out.insert(ch.to_string());
    }
    for pair in chars.windows(2) {
        out.insert(pair.iter().collect::<String>());
    }
    out
}

fn dice(left: &BTreeSet<String>, right: &BTreeSet<String>) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let inter = left.intersection(right).count() as f64;
    let total = (left.len() + right.len()) as f64;
    if total == 0.0 {
        0.0
    } else {
        (2.0 * inter) / total
    }
}

fn union_tags(left: &[String], right: &[String]) -> Vec<String> {
    let mut out: Vec<String> = left.to_vec();
    for tag in right {
        if !out.iter().any(|existing| existing == tag) {
            out.push(tag.clone());
        }
    }
    out.truncate(8);
    out
}

fn wider_scope(left: &str, right: &str) -> String {
    if left == GLOBAL_SCOPE || right == GLOBAL_SCOPE {
        GLOBAL_SCOPE.to_string()
    } else {
        left.to_string()
    }
}

/// 给历史行补 `content_key`（迁移 v6 新增列后的一次性回填，幂等）。
pub(crate) fn backfill_content_keys(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn
        .prepare("SELECT id, content FROM memory_entries WHERE content_key = ''")
        .map_err(crate::db::db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(crate::db::db_err)?;
    let mut pending = Vec::new();
    for row in rows {
        pending.push(row.map_err(crate::db::db_err)?);
    }
    drop(stmt);
    for (id, content) in pending {
        conn.execute(
            "UPDATE memory_entries SET content_key = ?2 WHERE id = ?1",
            params![id, memory_key(&content)],
        )
        .map_err(crate::db::db_err)?;
    }
    Ok(())
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_whitespace() && !matches!(c, '。' | '，' | ',' | '.' | '！' | '!' | '？' | '?')
        })
        .collect::<String>()
        .to_lowercase()
}
