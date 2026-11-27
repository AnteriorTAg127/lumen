use lumen_core::models::{TodoItem, TodoStatus};
use lumen_core::{ids, time, Result};
use rusqlite::{params, Row};

use crate::db::Store;

fn row_to_todo(row: &Row<'_>) -> rusqlite::Result<TodoItem> {
    let status: String = row.get("status")?;
    Ok(TodoItem {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        content: row.get("content")?,
        status: TodoStatus::parse(&status),
        position: row.get("position")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

impl Store {
    pub async fn list_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        let session_id = session_id.to_string();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM todos WHERE session_id = ?1 ORDER BY position ASC, created_at ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map(params![session_id], row_to_todo)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    /// 整体替换某会话的待办清单（工具语义：模型每次给出完整列表）。
    pub async fn replace_todos(
        &self,
        session_id: &str,
        items: &[(String, TodoStatus)],
    ) -> Result<Vec<TodoItem>> {
        let session_id_owned = session_id.to_string();
        let items: Vec<(String, TodoStatus)> = items.to_vec();
        let created = self
            .call_mut(move |conn| {
                let tx = conn.transaction().map_err(crate::db::db_err)?;
                tx.execute("DELETE FROM todos WHERE session_id = ?1", params![session_id_owned])
                    .map_err(crate::db::db_err)?;
                let now = time::now_iso();
                let mut out = Vec::new();
                for (pos, (content, status)) in items.iter().enumerate() {
                    let item = TodoItem {
                        id: ids::new_id(),
                        session_id: session_id_owned.clone(),
                        content: content.clone(),
                        status: *status,
                        position: pos as i64,
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    };
                    tx.execute(
                        "INSERT INTO todos(id, session_id, content, status, position, created_at, updated_at)
                         VALUES (?1,?2,?3,?4,?5,?6,?7)",
                        params![
                            item.id,
                            item.session_id,
                            item.content,
                            item.status.as_str(),
                            item.position,
                            item.created_at,
                            item.updated_at
                        ],
                    )
                    .map_err(crate::db::db_err)?;
                    out.push(item);
                }
                tx.commit().map_err(crate::db::db_err)?;
                Ok(out)
            })
            .await?;
        Ok(created)
    }
}
