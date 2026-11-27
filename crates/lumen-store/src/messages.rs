use lumen_core::models::{ContentPart, Message, MessageHit, MessageStatus, Role, ToolCall, Usage};
use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{from_json, json, Store};

fn row_to_message(row: &Row<'_>) -> rusqlite::Result<Message> {
    let role: String = row.get("role")?;
    let status: String = row.get("status")?;
    let parts: String = row.get("parts")?;
    let tool_calls: String = row.get("tool_calls")?;
    let usage: Option<String> = row.get("usage")?;
    let meta: String = row.get("meta")?;
    Ok(Message {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        seq: row.get("seq")?,
        role: Role::parse(&role),
        parts: from_json::<Vec<ContentPart>>(&parts),
        tool_calls: from_json::<Vec<ToolCall>>(&tool_calls),
        tool_call_id: row.get("tool_call_id")?,
        name: row.get("name")?,
        status: MessageStatus::parse(&status),
        model: row.get("model")?,
        usage: usage.and_then(|u| serde_json::from_str::<Usage>(&u).ok()),
        error: row.get("error")?,
        folded_block_id: row.get("folded_block_id")?,
        token_estimate: row.get("token_estimate")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        meta: from_json(&meta),
    })
}

impl Store {
    /// 会话内下一个消息序号（从 1 开始）。
    pub async fn next_message_seq(&self, session_id: &str) -> Result<i64> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let max: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .map_err(crate::db::db_err)?;
            Ok(max + 1)
        })
        .await
    }

    pub async fn insert_message(&self, message: Message) -> Result<Message> {
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO messages(id, session_id, seq, role, parts, tool_calls, tool_call_id, name, status,
                    model, usage, error, folded_block_id, token_estimate, created_at, updated_at, meta)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
                params![
                    message.id,
                    message.session_id,
                    message.seq,
                    message.role.as_str(),
                    json(&message.parts),
                    json(&message.tool_calls),
                    message.tool_call_id,
                    message.name,
                    message.status.as_str(),
                    message.model,
                    message.usage.as_ref().map(json),
                    message.error,
                    message.folded_block_id,
                    message.token_estimate,
                    message.created_at,
                    message.updated_at,
                    json(&message.meta)
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(message)
        })
        .await
    }

    pub async fn update_message(&self, message: Message) -> Result<Message> {
        self.call(move |conn| {
            conn.execute(
                "UPDATE messages SET parts = ?2, tool_calls = ?3, tool_call_id = ?4, name = ?5, status = ?6,
                    model = ?7, usage = ?8, error = ?9, folded_block_id = ?10, token_estimate = ?11,
                    updated_at = ?12, meta = ?13
                 WHERE id = ?1",
                params![
                    message.id,
                    json(&message.parts),
                    json(&message.tool_calls),
                    message.tool_call_id,
                    message.name,
                    message.status.as_str(),
                    message.model,
                    message.usage.as_ref().map(json),
                    message.error,
                    message.folded_block_id,
                    message.token_estimate,
                    time::now_iso(),
                    json(&message.meta)
                ],
            )
            .map_err(crate::db::db_err)?;
            Ok(message)
        })
        .await
    }

    pub async fn get_message(&self, id: &str) -> Result<Message> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM messages WHERE id = ?1",
                params![id],
                row_to_message,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("消息 {id}")))
        })
        .await
    }

    /// 当前上下文可见消息（未被折叠）。
    pub async fn visible_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT * FROM messages WHERE session_id = ?1 AND folded_block_id IS NULL ORDER BY seq ASC",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id], row_to_message)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 全部消息（含已折叠，用于导出 / 统计）。
    pub async fn all_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM messages WHERE session_id = ?1 ORDER BY seq ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id], row_to_message)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 指定 seq 区间的消息（含端点），用于折叠与解压。
    pub async fn messages_range(
        &self,
        session_id: &str,
        start_seq: i64,
        end_seq: i64,
    ) -> Result<Vec<Message>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM messages WHERE session_id = ?1 AND seq >= ?2 AND seq <= ?3 ORDER BY seq ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id, start_seq, end_seq], row_to_message)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 最近 N 条可见消息（倒序取出后正序返回）。
    pub async fn recent_visible_messages(
        &self,
        session_id: &str,
        limit: i64,
    ) -> Result<Vec<Message>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT * FROM (
                        SELECT * FROM messages WHERE session_id = ?1 AND folded_block_id IS NULL
                        ORDER BY seq DESC LIMIT ?2
                     ) ORDER BY seq ASC",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id, limit.max(1)], row_to_message)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn mark_messages_folded(
        &self,
        session_id: &str,
        start_seq: i64,
        end_seq: i64,
        block_id: &str,
    ) -> Result<()> {
        let session_id = session_id.to_string();
        let block_id = block_id.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE messages SET folded_block_id = ?4
                 WHERE session_id = ?1 AND seq >= ?2 AND seq <= ?3 AND folded_block_id IS NULL",
                params![session_id, start_seq, end_seq, block_id],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn unfold_messages(&self, session_id: &str, block_id: &str) -> Result<()> {
        let session_id = session_id.to_string();
        let block_id = block_id.to_string();
        self.call(move |conn| {
            conn.execute(
                "UPDATE messages SET folded_block_id = NULL WHERE session_id = ?1 AND folded_block_id = ?2",
                params![session_id, block_id],
            )
            .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 删除 seq >= 某值的消息（用于重新生成 / 截断）。
    pub async fn delete_messages_from(&self, session_id: &str, seq: i64) -> Result<usize> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let n = conn
                .execute(
                    "DELETE FROM messages WHERE session_id = ?1 AND seq >= ?2",
                    params![session_id, seq],
                )
                .map_err(crate::db::db_err)?;
            Ok(n)
        })
        .await
    }

    pub async fn delete_message(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.execute("DELETE FROM messages WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            Ok(())
        })
        .await
    }

    /// 汇总可见消息的估算 token。
    pub async fn visible_token_total(&self, session_id: &str) -> Result<u64> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let total: i64 = conn
                .query_row(
                    "SELECT COALESCE(SUM(token_estimate), 0) FROM messages
                     WHERE session_id = ?1 AND folded_block_id IS NULL",
                    params![session_id],
                    |r| r.get(0),
                )
                .map_err(crate::db::db_err)?;
            Ok(total.max(0) as u64)
        })
        .await
    }

    /// 跨会话消息搜索（子串匹配，兼容中文）。
    pub async fn search_messages(&self, query: &str, limit: i64) -> Result<Vec<MessageHit>> {
        let q = query.trim().to_string();
        if q.is_empty() {
            return Ok(vec![]);
        }
        let like = format!("%{q}%");
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT m.id AS message_id, m.session_id AS session_id, s.title AS session_title, m.seq AS seq,
                            m.role AS role, m.parts AS parts, m.created_at AS created_at
                     FROM messages m JOIN sessions s ON s.id = m.session_id
                     WHERE m.parts LIKE ?1
                     ORDER BY m.created_at DESC LIMIT ?2",
                )
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![like, limit.clamp(1, 200)], |r| {
                    let parts: String = r.get("parts")?;
                    let content = extract_plain_text(&parts);
                    Ok(MessageHit {
                        message_id: r.get("message_id")?,
                        session_id: r.get("session_id")?,
                        session_title: r.get("session_title")?,
                        seq: r.get("seq")?,
                        role: r.get("role")?,
                        snippet: make_snippet(&content, &q),
                        created_at: r.get("created_at")?,
                        block_ref: None,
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
}

fn extract_plain_text(parts_json: &str) -> String {
    let parts: Vec<ContentPart> = serde_json::from_str(parts_json).unwrap_or_default();
    parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(text.clone()),
            ContentPart::Reasoning { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn make_snippet(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let pos = lower.find(&needle.to_lowercase());
    match pos {
        Some(byte_pos) => {
            let chars: Vec<char> = text.chars().collect();
            let prefix_chars = text[..byte_pos].chars().count();
            let start = prefix_chars.saturating_sub(40);
            let end = (prefix_chars + needle.chars().count() + 80).min(chars.len());
            let mut s = String::new();
            if start > 0 {
                s.push('…');
            }
            s.extend(&chars[start..end]);
            if end < chars.len() {
                s.push('…');
            }
            s.replace('\n', " ")
        }
        None => {
            let snippet: String = text.chars().take(140).collect();
            snippet.replace('\n', " ")
        }
    }
}
