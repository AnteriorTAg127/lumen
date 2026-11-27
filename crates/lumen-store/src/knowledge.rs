//! 知识库与语义记忆的存储层。

pub use lumen_core::models::knowledge::{
    Chunk, Document, DocumentCounts, DocumentFormat, DocumentSource, DocumentStatus,
    KnowledgeFilter, KnowledgeJob, KnowledgeJobKind, KnowledgeJobStatus, LinkOrigin, MemoryLink,
    MemoryLinkKind, NewChunk, NewDocument, QueryEmbedding, RetrievalFilter, RetrievalMethod,
    RetrievalScope, RetrievedChunk,
};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};

use crate::db::{db_err, Store};
use crate::embeddings::LOCAL_SPACE;

const MAX_CHUNKS: usize = 10_000;
const MAX_ACTIVE_JOBS: i64 = 32;

fn read_enum<T>(row: &Row<'_>, name: &str, parse: fn(&str) -> Option<T>) -> rusqlite::Result<T> {
    let value: String = row.get(name)?;
    parse(&value).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            row.as_ref().column_index(name).unwrap_or_default(),
            value,
            rusqlite::types::Type::Text,
        )
    })
}

fn row_document(row: &Row<'_>) -> rusqlite::Result<Document> {
    Ok(Document {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        name: row.get("name")?,
        format: read_enum(row, "format", DocumentFormat::parse)?,
        source: read_enum(row, "source", DocumentSource::parse)?,
        size_bytes: row.get::<_, i64>("size_bytes")? as u64,
        content_hash: row.get("content_hash")?,
        parser_version: row.get("parser_version")?,
        status: read_enum(row, "status", DocumentStatus::parse)?,
        total_chunks: row.get("total_chunks")?,
        indexed_chunks: row.get("indexed_chunks")?,
        error_code: row.get("error_code")?,
        error_message: row.get("error_message")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_chunk(row: &Row<'_>) -> rusqlite::Result<Chunk> {
    let heading_index = row.as_ref().column_index("heading_path")?;
    let heading_path = row
        .get::<_, Option<String>>(heading_index)?
        .map(|raw| {
            serde_json::from_str(&raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    heading_index,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()?;
    Ok(Chunk {
        id: row.get("id")?,
        document_id: row.get("document_id")?,
        ordinal: row.get("ordinal")?,
        text: row.get("text")?,
        token_estimate: row.get("token_estimate")?,
        page: row.get("page")?,
        heading_path,
        paragraph_start: row.get("paragraph_start")?,
        paragraph_end: row.get("paragraph_end")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_job(row: &Row<'_>) -> rusqlite::Result<KnowledgeJob> {
    Ok(KnowledgeJob {
        id: row.get("id")?,
        document_id: row.get("document_id")?,
        kind: read_enum(row, "kind", KnowledgeJobKind::parse)?,
        status: read_enum(row, "status", KnowledgeJobStatus::parse)?,
        target_space: row.get("target_space")?,
        attempts: row.get("attempts")?,
        available_at: row.get("available_at")?,
        progress_done: row.get("progress_done")?,
        progress_total: row.get("progress_total")?,
        cursor: row.get("cursor")?,
        error_code: row.get("error_code")?,
        error_message: row.get("error_message")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_link(row: &Row<'_>) -> rusqlite::Result<MemoryLink> {
    Ok(MemoryLink {
        id: row.get("id")?,
        from_memory_id: row.get("from_memory_id")?,
        to_memory_id: row.get("to_memory_id")?,
        kind: read_enum(row, "kind", MemoryLinkKind::parse)?,
        origin: read_enum(row, "origin", LinkOrigin::parse)?,
        weight: row.get("weight")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn document_by_id(conn: &Connection, id: &str) -> Result<Document> {
    conn.query_row("SELECT * FROM documents WHERE id = ?1", [id], row_document)
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| Error::not_found(format!("文档 {id}")))
}

fn job_by_id(conn: &Connection, id: &str) -> Result<KnowledgeJob> {
    conn.query_row("SELECT * FROM knowledge_jobs WHERE id = ?1", [id], row_job)
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| Error::not_found(format!("知识任务 {id}")))
}

impl Store {
    /// 按会话、SHA-256、解析版本去重；重复上传不修改名称。
    pub async fn insert_document(&self, document: NewDocument) -> Result<Document> {
        self.insert_document_inner(document, None, false)
            .await
            .map(|(doc, _)| doc)
    }

    /// 原子插入文档及导入任务；返回文档与是否命中去重。
    pub async fn insert_document_and_enqueue(
        &self,
        document: NewDocument,
        file_key: Option<&str>,
    ) -> Result<(Document, bool)> {
        self.insert_document_inner(document, file_key.map(str::to_owned), true)
            .await
    }

    async fn insert_document_inner(
        &self,
        mut input: NewDocument,
        file_key: Option<String>,
        enqueue: bool,
    ) -> Result<(Document, bool)> {
        input.name = input.name.trim().to_owned();
        input.content_hash.make_ascii_lowercase();
        input.parser_version = input.parser_version.trim().to_owned();
        if input.name.is_empty()
            || input.name.chars().count() > 255
            || input.parser_version.is_empty()
            || input.size_bytes == 0
            || input.size_bytes > i64::MAX as u64
            || input.content_hash.len() != 64
            || !input.content_hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::bad_request("文档名、大小、SHA-256 或解析版本无效"));
        }
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let old = tx.query_row(
                "SELECT * FROM documents WHERE session_id IS ?1 AND content_hash = ?2 AND parser_version = ?3 AND status <> 'deleted'",
                params![input.session_id, input.content_hash, input.parser_version], row_document,
            ).optional().map_err(db_err)?;
            if let Some(old) = old {
                tx.commit().map_err(db_err)?;
                return Ok((old, true));
            }
            if let Some(session_id) = &input.session_id {
                let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                    [session_id], |r| r.get(0)).map_err(db_err)?;
                if !exists { return Err(Error::not_found(format!("会话 {session_id}"))); }
            }
            let id = ids::prefixed("doc");
            let now = time::now_iso();
            tx.execute(
                "INSERT INTO documents(id,session_id,name,file_key,format,source,size_bytes,content_hash,parser_version,status,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'pending',?10,?10)",
                params![id,input.session_id,input.name,file_key,input.format.as_str(),input.source.as_str(),
                    input.size_bytes as i64,input.content_hash,input.parser_version,now],
            ).map_err(db_err)?;
            // 旧版本保留元数据，但不保留可检索的分片、向量和活动任务。
            let old_version = "SELECT id FROM documents WHERE session_id IS ?1 AND content_hash = ?2 AND parser_version <> ?3";
            tx.execute(&format!("DELETE FROM document_chunks WHERE document_id IN ({old_version})"),
                params![input.session_id,input.content_hash,input.parser_version]).map_err(db_err)?;
            tx.execute(&format!("UPDATE knowledge_jobs SET status = 'canceled', updated_at = ?4
                WHERE status IN ('queued','running') AND document_id IN ({old_version})"),
                params![input.session_id,input.content_hash,input.parser_version,now]).map_err(db_err)?;
            tx.execute(&format!("UPDATE documents SET status = 'deleted', updated_at = ?4
                WHERE status <> 'deleted' AND id IN ({old_version})"),
                params![input.session_id,input.content_hash,input.parser_version,now]).map_err(db_err)?;
            if enqueue { enqueue_job_in(&tx, Some(&id), KnowledgeJobKind::Ingest, LOCAL_SPACE)?; }
            let document = document_by_id(&tx, &id)?;
            tx.commit().map_err(db_err)?;
            Ok((document, false))
        }).await
    }

    pub async fn get_document(&self, id: &str) -> Result<Document> {
        let id = id.to_owned();
        self.call(move |conn| document_by_id(conn, &id)).await
    }

    pub async fn update_document_status(
        &self,
        id: &str,
        status: DocumentStatus,
        error: Option<&str>,
    ) -> Result<Document> {
        let id = id.to_owned();
        let error = error.map(str::to_owned);
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let old = document_by_id(&tx, &id)?;
            if old.status == DocumentStatus::Deleted && status != DocumentStatus::Deleted {
                return Err(Error::conflict("已删除文档不可恢复索引"));
            }
            let now = time::now_iso();
            tx.execute("UPDATE documents SET status = ?2, error_code = NULL, error_message = ?3, updated_at = ?4 WHERE id = ?1",
                params![id,status.as_str(),error,now]).map_err(db_err)?;
            if status == DocumentStatus::Deleted {
                tx.execute("DELETE FROM document_chunks WHERE document_id = ?1", [&id]).map_err(db_err)?;
                tx.execute("UPDATE knowledge_jobs SET status = 'canceled', updated_at = ?2
                            WHERE document_id = ?1 AND status IN ('queued','running')", params![id,now]).map_err(db_err)?;
            }
            let doc = document_by_id(&tx, &id)?;
            tx.commit().map_err(db_err)?;
            Ok(doc)
        }).await
    }

    pub async fn list_documents(&self, filter: KnowledgeFilter) -> Result<Vec<Document>> {
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT * FROM documents
                 WHERE (session_id = ?1 OR (session_id IS NULL AND ?2))
                   AND (?3 IS NULL OR id = ?3)
                   AND ((?4 IS NULL AND status <> 'deleted') OR status = ?4)
                   AND (?5 IS NULL OR source = ?5)
                 ORDER BY updated_at DESC, id LIMIT ?6 OFFSET ?7",
                )
                .map_err(db_err)?;
            let out = stmt
                .query_map(
                    params![
                        filter.session_id,
                        filter.include_global,
                        filter.document_id,
                        filter.status.map(DocumentStatus::as_str),
                        filter.source.map(DocumentSource::as_str),
                        filter.limit.min(200) as i64,
                        filter.offset.min(i64::MAX as usize) as i64
                    ],
                    row_document,
                )
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            Ok(out)
        })
        .await
    }

    pub async fn delete_document(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call(move |conn| {
            let changed = conn
                .execute("DELETE FROM documents WHERE id = ?1", [&id])
                .map_err(db_err)?;
            if changed == 0 {
                return Err(Error::not_found(format!("文档 {id}")));
            }
            Ok(())
        })
        .await
    }

    /// `None` 统计实例级文档，`Some(id)` 仅统计对应会话文档，不含软删除。
    pub async fn document_counts(&self, scope: Option<&str>) -> Result<DocumentCounts> {
        let scope = scope.map(str::to_owned);
        self.call(move |conn| {
            conn.query_row(
                "SELECT count(*), coalesce(sum(total_chunks),0), coalesce(sum(indexed_chunks),0)
             FROM documents WHERE session_id IS ?1 AND status <> 'deleted'",
                [scope],
                |row| {
                    Ok(DocumentCounts {
                        total: row.get::<_, i64>(0)? as u64,
                        total_chunks: row.get::<_, i64>(1)? as u64,
                        indexed_chunks: row.get::<_, i64>(2)? as u64,
                    })
                },
            )
            .map_err(db_err)
        })
        .await
    }

    pub async fn replace_chunks(
        &self,
        document_id: &str,
        chunks: &[NewChunk],
    ) -> Result<Vec<String>> {
        if chunks.len() > MAX_CHUNKS
            || chunks.iter().any(|c| {
                c.ordinal == 0
                    || c.text.trim().is_empty()
                    || c.token_estimate == 0
                    || c.token_estimate > 384
                    || c.page == Some(0)
                    || c.paragraph_start == 0
                    || c.paragraph_end < c.paragraph_start
            })
        {
            return Err(Error::bad_request("分片数量、内容、页段或 token 估算无效"));
        }
        let mut seen = std::collections::HashSet::new();
        if chunks.iter().any(|c| !seen.insert(c.ordinal)) {
            return Err(Error::bad_request("分片序号重复"));
        }
        let document_id = document_id.to_owned();
        let chunks = chunks.to_vec();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            if document_by_id(&tx, &document_id)?.status == DocumentStatus::Deleted {
                return Err(Error::conflict("已删除文档不可写入分片"));
            }
            tx.execute("DELETE FROM document_chunks WHERE document_id = ?1", [&document_id]).map_err(db_err)?;
            let now = time::now_iso();
            let mut ids = Vec::with_capacity(chunks.len());
            {
                let mut insert = tx.prepare(
                    "INSERT INTO document_chunks(id,document_id,ordinal,text,token_estimate,page,heading_path,paragraph_start,paragraph_end,created_at,updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)",
                ).map_err(db_err)?;
                for c in chunks {
                    let id = ids::prefixed("chunk");
                    let heading = c.heading_path.as_ref().map(serde_json::to_string).transpose()?;
                    insert.execute(params![id,document_id,c.ordinal,c.text,c.token_estimate,c.page,heading,
                        c.paragraph_start,c.paragraph_end,now]).map_err(db_err)?;
                    ids.push(id);
                }
            }
            tx.execute("UPDATE documents SET updated_at = ?2 WHERE id = ?1", params![document_id,now]).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(ids)
        }).await
    }

    pub async fn chunks_of(&self, document_id: &str) -> Result<Vec<Chunk>> {
        let document_id = document_id.to_owned();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM document_chunks WHERE document_id = ?1 ORDER BY ordinal")
                .map_err(db_err)?;
            let out = stmt
                .query_map([document_id], row_chunk)
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            Ok(out)
        })
        .await
    }

    pub async fn chunk_count(&self, document_id: &str) -> Result<u64> {
        let document_id = document_id.to_owned();
        self.call(move |conn| {
            conn.query_row(
                "SELECT count(*) FROM document_chunks WHERE document_id = ?1",
                [document_id],
                |r| r.get::<_, i64>(0).map(|n| n as u64),
            )
            .map_err(db_err)
        })
        .await
    }

    pub async fn enqueue_job(
        &self,
        document_id: &str,
        kind: KnowledgeJobKind,
    ) -> Result<KnowledgeJob> {
        self.enqueue_job_in_space(Some(document_id), kind, LOCAL_SPACE)
            .await
    }

    pub async fn enqueue_job_in_space(
        &self,
        document_id: Option<&str>,
        kind: KnowledgeJobKind,
        target_space: &str,
    ) -> Result<KnowledgeJob> {
        let document_id = document_id.map(str::to_owned);
        let target_space = target_space.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let job = enqueue_job_in(&tx, document_id.as_deref(), kind, &target_space)?;
            tx.commit().map_err(db_err)?;
            Ok(job)
        })
        .await
    }

    pub async fn get_job(&self, id: &str) -> Result<KnowledgeJob> {
        let id = id.to_owned();
        self.call(move |conn| job_by_id(conn, &id)).await
    }

    pub async fn claim_jobs(&self, limit: usize) -> Result<Vec<KnowledgeJob>> {
        let limit = limit.min(MAX_ACTIVE_JOBS as usize) as i64;
        self.call(move |conn| {
            let mut stmt = conn.prepare(
                "UPDATE knowledge_jobs SET status = 'running', attempts = attempts + 1, updated_at = ?1
                 WHERE id IN (SELECT id FROM knowledge_jobs WHERE status = 'queued' AND available_at <= ?1
                              ORDER BY available_at, id LIMIT ?2)
                 RETURNING *",
            ).map_err(db_err)?;
            let mut jobs = stmt.query_map(params![time::now_iso(),limit], row_job).map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?;
            jobs.sort_by(|a,b| a.available_at.cmp(&b.available_at).then_with(|| a.id.cmp(&b.id)));
            Ok(jobs)
        }).await
    }

    pub async fn finish_job(
        &self,
        id: &str,
        status: KnowledgeJobStatus,
        error: Option<&str>,
    ) -> Result<KnowledgeJob> {
        if !matches!(
            status,
            KnowledgeJobStatus::Done | KnowledgeJobStatus::Failed | KnowledgeJobStatus::Canceled
        ) {
            return Err(Error::bad_request("任务结束状态无效"));
        }
        let id = id.to_owned();
        let error = error.map(str::to_owned);
        self.call(move |conn| conn.query_row(
            "UPDATE knowledge_jobs SET status = ?2, error_message = ?3, updated_at = ?4
             WHERE id = ?1 AND (status = 'running' OR (?2 = 'canceled' AND status = 'queued')) RETURNING *",
            params![id,status.as_str(),error,time::now_iso()], row_job,
        ).optional().map_err(db_err)?.ok_or_else(|| Error::conflict("任务不存在或已离开可结束状态"))).await
    }

    pub async fn pending_job_count(&self) -> Result<u64> {
        self.call(|conn| {
            conn.query_row(
                "SELECT count(*) FROM knowledge_jobs WHERE status = 'queued'",
                [],
                |r| r.get::<_, i64>(0).map(|n| n as u64),
            )
            .map_err(db_err)
        })
        .await
    }

    pub async fn link_memories(
        &self,
        from: &str,
        to: &str,
        kind: MemoryLinkKind,
        weight: f64,
    ) -> Result<MemoryLink> {
        if from == to || !(0.0..=1.0).contains(&weight) {
            return Err(Error::bad_request(
                "记忆关系禁止自环，且权重须在 0 到 1 之间",
            ));
        }
        let (from, to) =
            if matches!(kind, MemoryLinkKind::Related | MemoryLinkKind::Duplicate) && from > to {
                (to.to_owned(), from.to_owned())
            } else {
                (from.to_owned(), to.to_owned())
            };
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let now = time::now_iso();
            let a = link_scope(&tx, &from, &now)?;
            let b = link_scope(&tx, &to, &now)?;
            if a != b { return Err(Error::conflict("记忆关系端点的作用域不一致")); }
            if kind == MemoryLinkKind::Supersedes {
                let cycle: bool = tx.query_row(
                    "WITH RECURSIVE reachable(id) AS (
                        SELECT ?2 UNION SELECT l.to_memory_id FROM memory_links l
                        JOIN reachable r ON l.from_memory_id = r.id WHERE l.kind = 'supersedes'
                     ) SELECT EXISTS(SELECT 1 FROM reachable WHERE id = ?1)",
                    params![from,to], |r| r.get(0),
                ).map_err(db_err)?;
                if cycle { return Err(Error::conflict("替代关系会形成环")); }
            }
            tx.execute("INSERT INTO memory_links(id,from_memory_id,to_memory_id,kind,origin,weight,created_at,updated_at)
                        VALUES (?1,?2,?3,?4,'manual',?5,?6,?6)
                        ON CONFLICT(from_memory_id,to_memory_id,kind) DO NOTHING",
                params![ids::prefixed("link"),from,to,kind.as_str(),weight,now]).map_err(db_err)?;
            let link = tx.query_row("SELECT * FROM memory_links WHERE from_memory_id = ?1 AND to_memory_id = ?2 AND kind = ?3",
                params![from,to,kind.as_str()], row_link).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(link)
        }).await
    }

    /// 管理读取：两端必须仍在相同作用域且未过期；API 层须校验起点的会话可见性。
    pub async fn links_of(&self, memory_id: &str) -> Result<Vec<MemoryLink>> {
        let memory_id = memory_id.to_owned();
        self.call(move |conn| {
            let mut stmt = conn.prepare("SELECT l.* FROM memory_links l
                JOIN memory_entries a ON a.id = l.from_memory_id JOIN memory_entries b ON b.id = l.to_memory_id
                WHERE (l.from_memory_id = ?1 OR l.to_memory_id = ?1)
                  AND a.scope = b.scope AND (a.scope = 'global' OR a.scope_ref IS b.scope_ref)
                  AND (a.expires_at IS NULL OR julianday(a.expires_at) > julianday(?2))
                  AND (b.expires_at IS NULL OR julianday(b.expires_at) > julianday(?2))
                ORDER BY l.created_at DESC, l.id").map_err(db_err)?;
            let out = stmt.query_map(params![memory_id,time::now_iso()], row_link).map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?;
            Ok(out)
        }).await
    }

    pub async fn delete_link(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call(move |conn| {
            conn.execute("DELETE FROM memory_links WHERE id = ?1", [id])
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    /// 物理删除显式到期的记忆；坏时间戳不会被自动删除。
    pub async fn delete_expired_memories(&self, limit: usize) -> Result<usize> {
        self.call(move |conn| {
            conn.execute(
                "DELETE FROM memory_entries WHERE id IN (SELECT id FROM memory_entries
             WHERE expires_at IS NOT NULL AND julianday(expires_at) <= julianday(?1)
             ORDER BY expires_at, id LIMIT ?2)",
                params![time::now_iso(), limit.min(500) as i64],
            )
            .map_err(db_err)
        })
        .await
    }
}

fn enqueue_job_in(
    conn: &Connection,
    document_id: Option<&str>,
    kind: KnowledgeJobKind,
    target_space: &str,
) -> Result<KnowledgeJob> {
    if target_space.trim().is_empty() || (kind == KnowledgeJobKind::Ingest && document_id.is_none())
    {
        return Err(Error::bad_request("目标空间无效或导入任务缺少文档"));
    }
    if let Some(id) = document_id {
        if document_by_id(conn, id)?.status == DocumentStatus::Deleted {
            return Err(Error::conflict("已删除文档不可索引"));
        }
    }
    let job_key = serde_json::to_string(&(document_id, kind, target_space))?;
    if let Some(job) = conn
        .query_row(
            "SELECT * FROM knowledge_jobs WHERE job_key = ?1 AND status IN ('queued','running')",
            [&job_key],
            row_job,
        )
        .optional()
        .map_err(db_err)?
    {
        return Ok(job);
    }
    let active: i64 = conn
        .query_row(
            "SELECT count(*) FROM knowledge_jobs WHERE status IN ('queued','running')",
            [],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if active >= MAX_ACTIVE_JOBS {
        return Err(Error::conflict("知识任务队列已满"));
    }
    let id = ids::prefixed("kjob");
    conn.query_row(
        "INSERT INTO knowledge_jobs(id,job_key,document_id,kind,target_space,status,available_at,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,'queued',?6,?6,?6) RETURNING *",
        params![id,job_key,document_id,kind.as_str(),target_space,time::now_iso()], row_job,
    ).map_err(db_err)
}

fn link_scope(conn: &Connection, id: &str, now: &str) -> Result<(String, Option<String>)> {
    let (scope, scope_ref): (String, Option<String>) = conn
        .query_row(
            "SELECT scope, scope_ref FROM memory_entries WHERE id = ?1
         AND (expires_at IS NULL OR julianday(expires_at) > julianday(?2))",
            params![id, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| Error::not_found(format!("未过期记忆 {id}")))?;
    match scope.as_str() {
        "global" => Ok((scope, None)),
        "session" | "project" if scope_ref.as_deref().is_some_and(|value| !value.is_empty()) => {
            Ok((scope, scope_ref))
        }
        _ => Err(Error::bad_request("记忆的作用域无效")),
    }
}

use std::collections::{
    BinaryHeap as RetrievalHeap, HashMap as RetrievalMap, HashSet as RetrievalSet,
};
use std::sync::Arc as RetrievalArc;

const RETRIEVAL_BRANCH_MAX: usize = 60;
const RETRIEVAL_SHARDS: u8 = 16;
const RETRIEVAL_SHARD_MAX: usize = 256;
const RETRIEVAL_RESULT_MAX: usize = 50;
static RETRIEVAL_SEARCH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Clone, Copy)]
enum RetrievalSource {
    Knowledge,
    Memory,
}

impl RetrievalSource {
    fn from(self) -> &'static str {
        match self {
            Self::Knowledge => "document_chunks s JOIN documents d ON d.id=s.document_id",
            Self::Memory => "memory_entries s",
        }
    }

    fn embedding_key(self) -> &'static str {
        match self {
            Self::Knowledge => "chunk_id",
            Self::Memory => "memory_id",
        }
    }

    fn lexical_metadata(self) -> &'static str {
        match self {
            Self::Knowledge => "s.heading_path",
            Self::Memory => "s.tags",
        }
    }
}

#[derive(Clone, Default)]
struct RetrievalWhere {
    sql: String,
    args: Vec<rusqlite::types::Value>,
}

impl RetrievalWhere {
    fn bind(&mut self, value: impl Into<rusqlite::types::Value>) -> String {
        self.args.push(value.into());
        format!("?{}", self.args.len())
    }

    fn ids(&mut self, column: &str, ids: &[String]) -> String {
        let ids = self.bind(crate::db::json(&ids));
        format!("{column} IN (SELECT value FROM json_each({ids}))")
    }

    fn args(&self) -> impl rusqlite::Params + '_ {
        rusqlite::params_from_iter(self.args.iter())
    }
}

fn retrieval_where(
    source: RetrievalSource,
    filter: &RetrievalFilter,
    now: chrono::DateTime<chrono::Utc>,
) -> RetrievalWhere {
    let mut out = RetrievalWhere::default();
    let mut scopes = Vec::new();
    if matches!(filter.scope, None | Some(RetrievalScope::Global)) {
        scopes.push(match source {
            RetrievalSource::Knowledge => "d.session_id IS NULL".to_owned(),
            RetrievalSource::Memory => "s.scope='global'".to_owned(),
        });
    }
    if matches!(filter.scope, None | Some(RetrievalScope::Session))
        && !filter.session_ids.is_empty()
    {
        let ids: Vec<_> = filter
            .session_ids
            .iter()
            .filter(|id| !id.is_empty())
            .cloned()
            .collect();
        match source {
            RetrievalSource::Knowledge => scopes.push(out.ids("d.session_id", &ids)),
            RetrievalSource::Memory => {
                scopes.push(format!(
                    "(s.scope='session' AND {})",
                    out.ids("s.scope_ref", &ids)
                ));
            }
        }
    }
    if matches!(source, RetrievalSource::Memory)
        && matches!(filter.scope, None | Some(RetrievalScope::Project))
    {
        if let Some(project) = filter.project_ref.as_ref().filter(|p| !p.is_empty()) {
            let key = out.bind(project.clone());
            scopes.push(format!("(s.scope='project' AND s.scope_ref={key})"));
        }
    }
    let scope = if scopes.is_empty() {
        "0".to_owned()
    } else {
        scopes.join(" OR ")
    };
    out.sql = match source {
        RetrievalSource::Knowledge => {
            let mut sql = format!("({scope}) AND d.status IN ('embedding','ready','degraded')");
            if let Some(ids) = &filter.document_ids {
                let selected = out.ids("d.id", ids);
                sql.push_str(&format!(" AND {selected}"));
            }
            sql
        }
        RetrievalSource::Memory => {
            let now = out.bind(now.to_rfc3339());
            format!(
                "({scope}) AND (s.expires_at IS NULL OR lumen_retrieval_unexpired(s.expires_at,{now}))"
            )
        }
    };
    out
}

// SQLite lower()/LIKE only fold ASCII. Fold the actual text and each decoded tag/heading
// before LIKE, and parse TTL rather than comparing ISO strings with different offsets.
fn retrieval_sql_functions(conn: &rusqlite::Connection) -> lumen_core::Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("lumen_retrieval_lower", 1, flags, |ctx| {
        Ok(ctx.get::<String>(0)?.to_lowercase())
    })
    .map_err(crate::db::db_err)?;
    conn.create_scalar_function("lumen_retrieval_unexpired", 2, flags, |ctx| {
        let expires: String = ctx.get(0)?;
        let now: String = ctx.get(1)?;
        Ok(lumen_core::time::parse_iso(&expires)
            .zip(lumen_core::time::parse_iso(&now))
            .is_some_and(|(expires, now)| expires > now))
    })
    .map_err(crate::db::db_err)
}

fn retrieval_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3100}'..='\u{312f}' | '\u{31a0}'..='\u{31ff}'
        | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{2e80}'..='\u{2fdf}' | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{323af}'
        | '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{a960}'..='\u{a97f}'
        | '\u{ac00}'..='\u{d7ff}' | '\u{ff66}'..='\u{ff9f}')
}

fn retrieval_terms(phrase: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut chars = phrase.chars().peekable();
    let push = |terms: &mut Vec<String>, term: String| {
        if terms.len() < 12 && !terms.contains(&term) {
            terms.push(term);
        }
    };
    let word =
        |c: char| (c.is_alphanumeric() || matches!(c, '%' | '_' | '\\')) && !retrieval_cjk(c);
    while terms.len() < 12 {
        let Some(first) = chars.next() else {
            break;
        };
        if retrieval_cjk(first) {
            let mut prev = first;
            if !chars.peek().is_some_and(|&c| retrieval_cjk(c)) {
                push(&mut terms, first.to_string());
            }
            while terms.len() < 12 && chars.peek().is_some_and(|&c| retrieval_cjk(c)) {
                let next = chars.next().expect("peeked character");
                push(&mut terms, [prev, next].into_iter().collect());
                prev = next;
            }
        } else if word(first) {
            let mut token = first.to_string();
            while let Some(next) = chars.next_if(|&c| word(c)) {
                token.push(next);
            }
            push(&mut terms, token);
        }
    }
    terms
}

fn retrieval_like(literal: &str) -> String {
    let mut pattern = String::with_capacity(literal.len() + 2);
    pattern.push('%');
    for c in literal.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

#[derive(Clone)]
struct RetrievalLexical {
    phrase: String,
    terms: Vec<String>,
}

impl RetrievalLexical {
    fn sql(&self, source: RetrievalSource, args: &mut RetrievalWhere) -> String {
        let text = match source {
            RetrievalSource::Knowledge => "s.text",
            RetrievalSource::Memory => "s.content",
        };
        let metadata = source.lexical_metadata();
        let mut hit = |token: &str| {
            let pattern = args.bind(retrieval_like(token));
            format!("CASE WHEN lumen_retrieval_lower({text}) LIKE {pattern} ESCAPE char(92)
                OR EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid({metadata}) THEN {metadata} ELSE '[]' END) j
                    WHERE j.type='text' AND lumen_retrieval_lower(j.value) LIKE {pattern} ESCAPE char(92))
                THEN 1 ELSE 0 END")
        };
        let phrase = hit(&self.phrase);
        if self.terms.is_empty() {
            return format!("0.65 * ({phrase})");
        }
        let coverage = self
            .terms
            .iter()
            .map(|term| hit(term))
            .collect::<Vec<_>>()
            .join(" + ");
        format!(
            "0.65 * ({phrase}) + 0.35 * ({coverage}) / {}",
            self.terms.len()
        )
    }
}

#[derive(Clone)]
struct RetrievalStamp {
    id: String,
    updated_at: String,
}

#[derive(Clone, Default)]
struct RetrievalRank {
    // Both rank and timestamp must still refer to this version when materialized.
    rank: usize,
    updated_at: String,
}

type RetrievalRanks = RetrievalMap<String, RetrievalRank>;

fn retrieval_lexical_candidates(
    conn: &rusqlite::Connection,
    source: RetrievalSource,
    mut bind: RetrievalWhere,
    lexical: &RetrievalLexical,
    limit: usize,
) -> lumen_core::Result<RetrievalRanks> {
    retrieval_sql_functions(conn)?;
    let lex = lexical.sql(source, &mut bind);
    let limit = bind.bind(limit as i64);
    let sql = format!(
        "SELECT id,updated_at FROM (
                SELECT s.id,s.updated_at,{lex} AS literal FROM {} WHERE {})
            WHERE literal>0 ORDER BY literal DESC,updated_at DESC,id ASC LIMIT {limit}",
        source.from(),
        bind.sql
    );
    let stamps = retrieval_collect(conn, &sql, &bind, |row| {
        Ok(RetrievalStamp {
            id: row.get(0)?,
            updated_at: row.get(1)?,
        })
    })?;
    Ok(stamps
        .into_iter()
        .enumerate()
        .map(|(i, stamp)| {
            (
                stamp.id,
                RetrievalRank {
                    rank: i + 1,
                    updated_at: stamp.updated_at,
                },
            )
        })
        .collect())
}

fn retrieval_collect<T>(
    conn: &rusqlite::Connection,
    sql: &str,
    bind: &RetrievalWhere,
    decode: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> lumen_core::Result<Vec<T>> {
    let mut stmt = conn.prepare(sql).map_err(crate::db::db_err)?;
    let rows = stmt
        .query_map(bind.args(), decode)
        .map_err(crate::db::db_err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(crate::db::db_err)
}

struct RetrievalVectorQuery {
    space: String,
    vector: Vec<f32>,
    remote: bool,
}

struct RetrievalVectorRow {
    stamp: RetrievalStamp,
    blob: Vec<u8>,
}

struct RetrievalVectorScore {
    stamp: RetrievalStamp,
    cosine: f64,
}

impl Ord for RetrievalVectorScore {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.cosine
            .total_cmp(&other.cosine)
            .then_with(|| self.stamp.updated_at.cmp(&other.stamp.updated_at))
            .then_with(|| other.stamp.id.cmp(&self.stamp.id))
    }
}
impl PartialOrd for RetrievalVectorScore {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for RetrievalVectorScore {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for RetrievalVectorScore {}

#[derive(Default)]
struct RetrievalVectorBranch {
    graded: RetrievalMap<String, String>,
    ranks: RetrievalRanks,
}

async fn retrieval_vector_candidates(
    store: &Store,
    source: RetrievalSource,
    bind: &RetrievalWhere,
    query: RetrievalVectorQuery,
    keyword_ids: &[String],
    limit: usize,
) -> lumen_core::Result<RetrievalVectorBranch> {
    use std::cmp::Reverse;
    let mut out = RetrievalVectorBranch::default();
    let mut heap = RetrievalHeap::<Reverse<RetrievalVectorScore>>::new();
    let dims = query.vector.len() as u16; // normalized() has checked the dimensions.
    let floor = if query.remote { 0.40 } else { 0.24 };
    let vector = RetrievalArc::new(query.vector);
    let mut branch = bind.clone();
    let preferred = branch.ids("s.id", keyword_ids);
    let space = branch.bind(query.space);
    let dim_bind = branch.bind(i64::from(dims));
    let join = format!(
        "{} JOIN embeddings e ON e.{}=s.id",
        source.from(),
        source.embedding_key()
    );
    let predicate = format!(
        "{} AND e.space_key={space} AND e.dims={dim_bind}",
        branch.sql
    );
    for shard in 0..RETRIEVAL_SHARDS {
        let mut bind = branch.clone();
        let shard = bind.bind(i64::from(shard));
        let sql = format!("WITH picked AS MATERIALIZED (
                SELECT e.id AS embedding_id,s.id,s.updated_at FROM {join}
                WHERE {predicate} AND e.shard={shard}
                ORDER BY ({preferred}) DESC,s.updated_at DESC,s.id ASC LIMIT {RETRIEVAL_SHARD_MAX}
            ) SELECT p.id,p.updated_at,e.vector FROM picked p JOIN embeddings e ON e.id=p.embedding_id");
        let rows = store
            .call(move |conn| {
                retrieval_sql_functions(conn)?;
                retrieval_collect(conn, &sql, &bind, |row| {
                    Ok(RetrievalVectorRow {
                        stamp: RetrievalStamp {
                            id: row.get(0)?,
                            updated_at: row.get(1)?,
                        },
                        blob: row.get(2)?,
                    })
                })
            })
            .await?;
        if rows.is_empty() {
            continue;
        }
        let vector = RetrievalArc::clone(&vector);
        let scores = tokio::task::spawn_blocking(move || {
            rows.into_iter()
                .filter_map(|row| {
                    let x = crate::embeddings::decode(&row.blob, dims).ok()?;
                    let cosine = crate::embeddings::cosine(&vector, &x)?;
                    Some(RetrievalVectorScore {
                        stamp: row.stamp,
                        cosine,
                    })
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| lumen_core::Error::internal(format!("向量打分任务失败: {e}")))?;
        for score in scores {
            out.graded
                .insert(score.stamp.id.clone(), score.stamp.updated_at.clone());
            if score.cosine >= floor {
                heap.push(Reverse(score));
                if heap.len() > limit {
                    heap.pop();
                }
            }
        }
    }
    out.ranks = heap
        .into_sorted_vec()
        .into_iter()
        .enumerate()
        .map(|(i, Reverse(hit))| {
            (
                hit.stamp.id,
                RetrievalRank {
                    rank: i + 1,
                    updated_at: hit.stamp.updated_at,
                },
            )
        })
        .collect();
    Ok(out)
}

#[derive(Default)]
struct RetrievalCandidates {
    keyword: RetrievalRanks,
    local: RetrievalVectorBranch,
    remote: RetrievalVectorBranch,
}

impl RetrievalCandidates {
    fn ids(&self) -> Vec<String> {
        let mut unique = RetrievalSet::new();
        unique.extend(self.keyword.keys());
        unique.extend(self.local.ranks.keys());
        unique.extend(self.remote.ranks.keys());
        unique.into_iter().cloned().collect()
    }

    fn score(
        &self,
        id: &str,
        updated: &str,
        importance: f64,
        freshness: f64,
    ) -> Option<(f64, RetrievalMethod)> {
        let rank = |ranks: &RetrievalRanks| {
            ranks
                .get(id)
                .filter(|rank| rank.updated_at == updated)
                .map_or(0.0, |rank| 21.0 / (20.0 + rank.rank as f64))
        };
        let k = rank(&self.keyword);
        let (v, wv, wk) = if self
            .remote
            .graded
            .get(id)
            .is_some_and(|stamp| stamp == updated)
        {
            (rank(&self.remote.ranks), 0.55, 0.30)
        } else if self
            .local
            .graded
            .get(id)
            .is_some_and(|stamp| stamp == updated)
        {
            (rank(&self.local.ranks), 0.35, 0.50)
        } else {
            (0.0, 0.0, 0.85)
        };
        let method = match (k > 0.0, v > 0.0) {
            (true, true) => RetrievalMethod::Hybrid,
            (true, false) => RetrievalMethod::Keyword,
            (false, true) => RetrievalMethod::Vector,
            (false, false) => return None,
        };
        Some((
            wv * v + wk * k + 0.10 * importance + 0.05 * freshness,
            method,
        ))
    }
}

async fn retrieval_candidates(
    store: &Store,
    source: RetrievalSource,
    filter: &RetrievalFilter,
    query: &str,
    lexical: Option<&RetrievalLexical>,
    keyword_limit: usize,
    vector_limit: usize,
) -> lumen_core::Result<RetrievalCandidates> {
    let bind = retrieval_where(source, filter, chrono::Utc::now());
    let mut out = RetrievalCandidates::default();
    if let Some(lexical) = lexical.filter(|_| keyword_limit != 0).cloned() {
        let args = bind.clone();
        out.keyword = store
            .call(move |conn| {
                retrieval_lexical_candidates(
                    conn,
                    source,
                    args,
                    &lexical,
                    keyword_limit.min(RETRIEVAL_BRANCH_MAX),
                )
            })
            .await?;
    }
    let limit = vector_limit.min(RETRIEVAL_BRANCH_MAX);
    if filter.include_vector && limit != 0 {
        use crate::embeddings::{local_embed, normalized, LOCAL_DIMS, LOCAL_SPACE};
        let keyword_ids: Vec<_> = out.keyword.keys().cloned().collect();
        // An invalid optional query vector degrades to the independently computed local space.
        let supplied = filter
            .query_embedding
            .as_ref()
            .filter(|q| !q.space_key.is_empty())
            .and_then(|q| {
                if q.space_key == LOCAL_SPACE && q.vector.len() != LOCAL_DIMS {
                    return None;
                }
                normalized(&q.vector)
                    .ok()
                    .map(|vector| RetrievalVectorQuery {
                        space: q.space_key.clone(),
                        remote: q.space_key != LOCAL_SPACE,
                        vector,
                    })
            });
        let (local, remote) = match supplied {
            Some(q) if q.remote => (None, Some(q)),
            local => (local, None),
        };
        let local = local.or_else(|| {
            normalized(&local_embed(query, LOCAL_DIMS))
                .ok()
                .map(|vector| RetrievalVectorQuery {
                    space: LOCAL_SPACE.to_owned(),
                    remote: false,
                    vector,
                })
        });
        if let Some(query) = local {
            out.local =
                retrieval_vector_candidates(store, source, &bind, query, &keyword_ids, limit)
                    .await?;
        }
        if let Some(query) = remote {
            out.remote =
                retrieval_vector_candidates(store, source, &bind, query, &keyword_ids, limit)
                    .await?;
        }
    }
    Ok(out)
}

fn retrieval_age(now: chrono::DateTime<chrono::Utc>, then: chrono::DateTime<chrono::Utc>) -> f64 {
    now.signed_duration_since(then).num_milliseconds().max(0) as f64 / 86_400_000.0
}

fn retrieval_freshness(now: chrono::DateTime<chrono::Utc>, updated: &str) -> f64 {
    lumen_core::time::parse_iso(updated)
        .map_or(0.0, |then| (-retrieval_age(now, then) / 30.0).exp2())
}

fn retrieval_memory_importance(
    now: chrono::DateTime<chrono::Utc>,
    entry: &lumen_core::models::MemoryEntry,
) -> f64 {
    let activity = [
        Some(entry.updated_at.as_str()),
        entry.last_hit_at.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(lumen_core::time::parse_iso)
    .max();
    activity.map_or(0.0, |then| {
        entry.importance.clamp(0.0, 1.0) * (-retrieval_age(now, then) / 90.0).exp2()
    })
}

struct RetrievalHit<T> {
    item: T,
    score: f64,
    literal: f64,
}

fn retrieval_sort<T>(hits: &mut [RetrievalHit<T>], keys: impl Fn(&T) -> (&str, &str)) {
    hits.sort_by(|a, b| {
        let (a_id, a_updated) = keys(&a.item);
        let (b_id, b_updated) = keys(&b.item);
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.literal.total_cmp(&a.literal))
            .then_with(|| b_updated.cmp(a_updated))
            .then_with(|| a_id.cmp(b_id))
    });
}

fn retrieval_context(
    source: RetrievalSource,
    filter: &RetrievalFilter,
    now: chrono::DateTime<chrono::Utc>,
    lexical: Option<&RetrievalLexical>,
) -> (RetrievalWhere, String) {
    let mut bind = retrieval_where(source, filter, now);
    let literal = lexical.map_or_else(|| "0.0".to_owned(), |lex| lex.sql(source, &mut bind));
    (bind, literal)
}

impl Store {
    /// Search visible, indexed chunks without touching usage counters.
    pub async fn search_knowledge(
        &self,
        filter: RetrievalFilter,
        query: &str,
        keyword_limit: usize,
        vector_limit: usize,
    ) -> lumen_core::Result<Vec<RetrievedChunk>> {
        let query = query.trim();
        if query.is_empty()
            || filter.limit == 0
            || filter.document_ids.as_ref().is_some_and(Vec::is_empty)
        {
            return Ok(Vec::new());
        }
        let lexical = (filter.include_keyword && keyword_limit != 0).then(|| {
            let phrase = query.to_lowercase();
            let terms = retrieval_terms(&phrase);
            RetrievalLexical { phrase, terms }
        });
        let _slot = RETRIEVAL_SEARCH_SLOTS
            .acquire()
            .await
            .map_err(|e| lumen_core::Error::internal(format!("检索调度失败: {e}")))?;
        let src = RetrievalSource::Knowledge;
        let candidates = retrieval_candidates(
            self,
            src,
            &filter,
            query,
            lexical.as_ref(),
            keyword_limit,
            vector_limit,
        )
        .await?;
        let ids = candidates.ids();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.call(move |conn| {
            retrieval_sql_functions(conn)?;
            let now = chrono::Utc::now();
            let (mut bind, lex) = retrieval_context(src, &filter, now, lexical.as_ref());
            let selected = bind.ids("s.id", &ids);
            let sql = format!(
                "SELECT s.*,({lex}) AS retrieval_literal FROM {} WHERE {} AND {selected}",
                src.from(),
                bind.sql
            );
            let rows = retrieval_collect(conn, &sql, &bind, |row| {
                Ok((row_chunk(row)?, row.get::<_, f64>("retrieval_literal")?))
            })?;
            let mut hits = Vec::new();
            for (chunk, literal) in rows {
                if let Some((score, method)) = candidates.score(
                    &chunk.id,
                    &chunk.updated_at,
                    0.5,
                    retrieval_freshness(now, &chunk.updated_at),
                ) {
                    if score >= filter.min_score {
                        hits.push(RetrievalHit {
                            item: RetrievedChunk {
                                chunk,
                                score,
                                method,
                            },
                            score,
                            literal,
                        });
                    }
                }
            }
            retrieval_sort(&mut hits, |hit| (&hit.chunk.id, &hit.chunk.updated_at));
            Ok(hits
                .into_iter()
                .take(filter.limit.min(RETRIEVAL_RESULT_MAX))
                .map(|hit| hit.item)
                .collect())
        })
        .await
    }

    /// Explicit hybrid search with one-hop neighbor supplementation; does not record hits.
    pub async fn search_memory_hybrid(
        &self,
        filter: RetrievalFilter,
        query: &str,
        keyword_limit: usize,
        vector_limit: usize,
    ) -> lumen_core::Result<Vec<lumen_core::models::MemoryHit>> {
        let query = query.trim();
        if query.is_empty() || filter.limit == 0 {
            return Ok(Vec::new());
        }
        let lexical = (filter.include_keyword && keyword_limit != 0).then(|| {
            let phrase = query.to_lowercase();
            let terms = retrieval_terms(&phrase);
            RetrievalLexical { phrase, terms }
        });
        let _slot = RETRIEVAL_SEARCH_SLOTS
            .acquire()
            .await
            .map_err(|e| lumen_core::Error::internal(format!("检索调度失败: {e}")))?;
        let src = RetrievalSource::Memory;
        let candidates = retrieval_candidates(
            self,
            src,
            &filter,
            query,
            lexical.as_ref(),
            keyword_limit,
            vector_limit,
        )
        .await?;
        let ids = candidates.ids();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.call(move |conn| {
            retrieval_sql_functions(conn)?;
            // Direct and neighbor validation share a read snapshot.
            let tx = conn.unchecked_transaction().map_err(crate::db::db_err)?;
            let now = chrono::Utc::now();
            let (bind, lex) = retrieval_context(src, &filter, now, lexical.as_ref());
            let mut direct_bind = bind.clone();
            let selected = direct_bind.ids("s.id", &ids);
            let sql = format!(
                "SELECT s.*,({lex}) AS retrieval_literal FROM {} WHERE {} AND {selected}",
                src.from(),
                bind.sql
            );
            let rows = retrieval_collect(&tx, &sql, &direct_bind, |row| {
                Ok((
                    crate::memory::row_to_memory(row)?,
                    row.get::<_, f64>("retrieval_literal")?,
                ))
            })?;
            let mut hits = Vec::new();
            let mut direct_ids = Vec::new();
            for (entry, literal) in rows {
                let importance = retrieval_memory_importance(now, &entry);
                let freshness = retrieval_freshness(now, &entry.updated_at);
                if let Some((score, _)) =
                    candidates.score(&entry.id, &entry.updated_at, importance, freshness)
                {
                    direct_ids.push(entry.id.clone());
                    if score >= filter.min_score {
                        hits.push(RetrievalHit {
                            item: entry,
                            score,
                            literal,
                        });
                    }
                }
            }
            retrieval_sort(&mut hits, |entry| (&entry.id, &entry.updated_at));
            let neighbors =
                retrieval_neighbors(&tx, bind, &lex, &hits, &direct_ids, filter.min_score)?;
            hits.extend(neighbors);
            tx.commit().map_err(crate::db::db_err)?;
            retrieval_sort(&mut hits, |entry| (&entry.id, &entry.updated_at));
            Ok(hits
                .into_iter()
                .take(filter.limit.min(RETRIEVAL_RESULT_MAX))
                .map(|hit| lumen_core::models::MemoryHit {
                    entry: hit.item,
                    score: hit.score,
                })
                .collect())
        })
        .await
    }
}

fn retrieval_neighbors(
    conn: &rusqlite::Connection,
    mut bind: RetrievalWhere,
    lex: &str,
    hits: &[RetrievalHit<lumen_core::models::MemoryEntry>],
    direct_ids: &[String],
    min_score: f64,
) -> lumen_core::Result<Vec<RetrievalHit<lumen_core::models::MemoryEntry>>> {
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    // §7 only defines visibility and one-hop behavior, not the supplemental score.
    // Ten qualifying direct seeds; max per neighbor of half the seed score times edge weight.
    let seeds: RetrievalMap<_, _> = hits
        .iter()
        .take(10)
        .map(|hit| (&hit.item.id, hit.score))
        .collect();
    let seeds = bind.bind(crate::db::json(&seeds));
    let skip = bind.ids("s.id", direct_ids);
    let min = bind.bind(min_score);
    let sql = format!(
        "WITH seeds AS MATERIALIZED (SELECT key AS id,value AS score FROM json_each({seeds})),
            edges AS (
                SELECT a.id AS seed,l.to_memory_id AS id,0.5*a.score*l.weight AS score
                  FROM seeds a JOIN memory_links l ON a.id=l.from_memory_id
                UNION ALL
                SELECT a.id AS seed,l.from_memory_id AS id,0.5*a.score*l.weight AS score
                  FROM seeds a JOIN memory_links l ON a.id=l.to_memory_id
            ), winners AS (
                SELECT s.id,max(e.score) AS score FROM edges e
                JOIN memory_entries root ON root.id=e.seed JOIN memory_entries s ON s.id=e.id
                WHERE ({}) AND root.scope=s.scope AND (s.scope='global' OR root.scope_ref IS s.scope_ref)
                  AND NOT ({skip}) AND e.score>0 AND e.score>={min}
                GROUP BY s.id
            ) SELECT s.*,w.score AS retrieval_score,({lex}) AS retrieval_literal
                FROM winners w JOIN memory_entries s ON s.id=w.id
                ORDER BY retrieval_score DESC,retrieval_literal DESC,s.updated_at DESC,s.id ASC
                LIMIT {RETRIEVAL_RESULT_MAX}",
        bind.sql
    );
    retrieval_collect(conn, &sql, &bind, |row| {
        Ok(RetrievalHit {
            item: crate::memory::row_to_memory(row)?,
            score: row.get("retrieval_score")?,
            literal: row.get("retrieval_literal")?,
        })
    })
}

/// 按原文顺序传入的段落或表格行。页码和全篇段号均从 1 开始；无物理页时用 `None`。
#[derive(Debug, Clone)]
pub struct ChunkUnit {
    pub text: String,
    pub page: Option<u32>,
    pub heading_path: Option<Vec<String>>,
    pub paragraph: u32,
}

const CHUNKER_BUDGET: u32 = 384;
const CHUNKER_OVERLAP: u32 = 48;
const CHUNKER_HEADING_BUDGET: u32 = 32;

/// 将解析后的单元分片，不跨越页码或标题路径的变化。
/// 空白单元不产生正文，但可标记章节或页边界；段号不重新编号。
/// 重叠预算仅计算正文，块预算包含实际渲染的标题前缀与分隔符。
pub fn split_chunks(units: &[ChunkUnit]) -> Result<Vec<NewChunk>> {
    let mut chunks = Vec::new();
    let mut previous_paragraph = 0;
    let mut output_bytes = 0_usize;
    for group in units.chunk_by(|a, b| a.page == b.page && a.heading_path == b.heading_path) {
        let mut text = String::new();
        let mut sources = Vec::new();
        for unit in group {
            let body = unit.text.trim();
            if body.is_empty() {
                continue;
            }
            if unit.page == Some(0) || unit.paragraph == 0 || unit.paragraph < previous_paragraph {
                return Err(Error::bad_request("分片源的页码或段号无效"));
            }
            previous_paragraph = unit.paragraph;
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            let start = text.len();
            text.push_str(body);
            sources.push((start, text.len(), unit.paragraph));
        }
        if sources.is_empty() {
            continue;
        }
        let page = group[0].page;
        let heading = &group[0].heading_path;
        let prefix = chunker_heading_prefix(heading.as_deref().unwrap_or_default());
        let mut start = 0;
        let mut consumed = 0;
        while consumed < text.len() {
            let limit = start + chunker_fitting_prefix(&text[start..], &prefix, CHUNKER_BUDGET);
            if limit <= consumed {
                // A long gap after the previous body can make the overlap window unusable.
                start = consumed;
                continue;
            }
            let end = chunker_preferred_end(&text, consumed, limit);
            let body = text[start..end].trim_end();
            let body_end = start + body.len();
            let first = sources.partition_point(|&(_, end, _)| end <= start);
            let last = sources.partition_point(|&(start, _, _)| start < body_end) - 1;
            if chunks.len() == MAX_CHUNKS {
                return Err(Error::bad_request("文档分片数量超过上限"));
            }
            let mut rendered = String::with_capacity(prefix.len() + body.len());
            rendered.push_str(&prefix);
            rendered.push_str(body);
            output_bytes +=
                rendered.len() + heading.iter().flatten().map(String::len).sum::<usize>();
            if output_bytes > 16 * 1024 * 1024 {
                return Err(Error::bad_request("分片文本与标题超过 16 MiB"));
            }
            chunks.push(NewChunk {
                ordinal: (chunks.len() + 1) as u32,
                token_estimate: lumen_core::tokens::estimate_tokens(&rendered),
                text: rendered,
                page,
                heading_path: heading.clone(),
                paragraph_start: sources[first].2,
                paragraph_end: sources[last].2,
            });
            consumed = text.len() - text[end..].trim_start().len();
            let overlap = chunker_overlap_start(body);
            start = if overlap == body.len() {
                consumed
            } else {
                start + overlap
            };
        }
    }
    Ok(chunks)
}

fn chunker_heading_prefix(headings: &[String]) -> String {
    let mut prefix = String::new();
    for heading in headings.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !prefix.is_empty() {
            prefix.push_str(" / ");
        }
        // The estimator charges at least one token per four scalars. Collect only
        // the part that can possibly fit, even for an oversized source heading.
        prefix.extend(heading.chars().take((4 * CHUNKER_HEADING_BUDGET) as usize));
        if lumen_core::tokens::estimate_tokens(&prefix) >= CHUNKER_HEADING_BUDGET {
            break;
        }
    }
    let end = chunker_fitting_prefix(&prefix, "\n\n", CHUNKER_HEADING_BUDGET);
    prefix.truncate(end);
    prefix.truncate(
        prefix
            .trim_end_matches(|ch: char| ch.is_whitespace() || ch == '/')
            .len(),
    );
    if !prefix.is_empty() {
        prefix.push_str("\n\n");
    }
    prefix
}

/// Longest scalar-aligned prefix that fits when rendered with the fixed prefix.
fn chunker_fitting_prefix(text: &str, prefix: &str, budget: u32) -> usize {
    let cap = text
        .char_indices()
        .nth((4 * budget) as usize)
        .map_or(text.len(), |(i, _)| i);
    let mut rendered = String::with_capacity(prefix.len() + cap);
    rendered.push_str(prefix);
    rendered.push_str(&text[..cap]);
    if lumen_core::tokens::estimate_tokens(&rendered) <= budget {
        return cap;
    }
    let ends: Vec<_> = text[..cap]
        .char_indices()
        .map(|(i, ch)| i + ch.len_utf8())
        .collect();
    let count = ends.partition_point(|&end| {
        rendered.truncate(prefix.len());
        rendered.push_str(&text[..end]);
        lumen_core::tokens::estimate_tokens(&rendered) <= budget
    });
    count.checked_sub(1).map_or(0, |i| ends[i])
}

fn chunker_preferred_end(text: &str, consumed: usize, limit: usize) -> usize {
    if limit == text.len() {
        return limit;
    }
    // Prefer a sentence or line boundary only in newly consumed text. Otherwise
    // a boundary inside the overlap could keep emitting the same source range.
    for (i, ch) in text[consumed..limit].char_indices().rev() {
        let end = consumed + i + ch.len_utf8();
        let is_sentence = matches!(ch, '。' | '！' | '？' | '!' | '?')
            || (ch == '.' && text[end..].starts_with(char::is_whitespace));
        if ch == '\n' || is_sentence {
            return end;
        }
    }
    limit
}

fn chunker_overlap_start(body: &str) -> usize {
    // Exclude the original start, so even a very short window advances.
    let starts: Vec<_> = body
        .char_indices()
        .rev()
        .take((4 * CHUNKER_OVERLAP) as usize)
        .map(|(i, _)| i)
        .take_while(|&i| i > 0)
        .collect();
    let count = starts
        .partition_point(|&i| lumen_core::tokens::estimate_tokens(&body[i..]) <= CHUNKER_OVERLAP);
    let suffix = count.checked_sub(1).map_or("", |i| &body[starts[i]..]);
    body.len() - suffix.trim_start().len()
}

#[cfg(test)]
mod chunker_tests {
    use super::{split_chunks, ChunkUnit, CHUNKER_BUDGET, CHUNKER_OVERLAP, MAX_CHUNKS};
    use lumen_core::tokens::estimate_tokens;

    fn unit(
        text: impl Into<String>,
        page: Option<u32>,
        heading: Option<&str>,
        paragraph: u32,
    ) -> ChunkUnit {
        ChunkUnit {
            text: text.into(),
            page,
            heading_path: heading.map(|s| vec![s.into()]),
            paragraph,
        }
    }

    #[test]
    fn chunker_keeps_source_coordinates() {
        let mut units = vec![
            unit("表头 | 内容\r\n--- | ---", Some(1), Some("表格"), 1),
            unit("值 | 重复", Some(1), Some("表格"), 2),
            unit("相同正文", Some(1), Some("小节"), 3),
            unit(" \r\n", Some(2), None, 4),
        ];
        units.extend((3..=200).map(|page| unit("相同正文", Some(page), Some("小节"), page + 2)));
        let chunks = split_chunks(&units).unwrap();
        assert_eq!(chunks.len(), 200);
        assert_eq!(
            chunks[0].text,
            "表格\n\n表头 | 内容\r\n--- | ---\n\n值 | 重复"
        );
        assert_eq!(
            (
                chunks[0].page,
                chunks[0].paragraph_start,
                chunks[0].paragraph_end
            ),
            (Some(1), 1, 2)
        );
        assert_eq!(
            (
                chunks[1].page,
                chunks[1].paragraph_start,
                chunks[1].paragraph_end
            ),
            (Some(1), 3, 3)
        );
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.ordinal, (i + 1) as u32);
            assert_eq!(chunk.token_estimate, estimate_tokens(&chunk.text));
            if i >= 2 {
                assert_eq!(chunk.page, Some((i + 1) as u32));
                assert_eq!(chunk.text, chunks[1].text);
                assert_eq!(chunk.paragraph_start, (i + 3) as u32);
                assert_eq!(chunk.paragraph_end, chunk.paragraph_start);
            }
        }
    }

    #[test]
    fn chunker_utf8_windows_advance_and_overlap_within_budget() {
        let heading = "標題".repeat(2000);
        let text: String = (0x4E00..0x4E00 + 1400)
            .map(|cp| char::from_u32(cp).unwrap())
            .collect();
        let chunks = split_chunks(&[unit(&text, Some(7), Some(&heading), 9)]).unwrap();
        let mut consumed = 0;
        let mut previous_start = None;
        for chunk in &chunks {
            let (title, body) = chunk.text.split_once("\n\n").unwrap();
            assert!(heading.starts_with(title));
            assert!(title.len() < heading.len());
            assert_eq!(chunk.heading_path.as_ref().unwrap()[0], heading);
            assert_eq!(
                (chunk.page, chunk.paragraph_start, chunk.paragraph_end),
                (Some(7), 9, 9)
            );
            assert_eq!(chunk.token_estimate, estimate_tokens(&chunk.text));
            assert!(chunk.token_estimate <= CHUNKER_BUDGET);
            let start = text.find(body).unwrap();
            assert!(start <= consumed && start + body.len() > consumed);
            if let Some(previous_start) = previous_start {
                assert!(start > previous_start);
                assert_eq!(estimate_tokens(&text[start..consumed]), CHUNKER_OVERLAP);
            }
            previous_start = Some(start);
            consumed = start + body.len();
        }
        assert_eq!(consumed, text.len());
    }

    #[test]
    fn chunker_prefers_sentence_and_skips_long_whitespace_gap() {
        let sentence = format!("{}。", "甲".repeat(250));
        let text = format!("{sentence}\r\n{}{}", " ".repeat(4000), "乙".repeat(500));
        let chunks = split_chunks(&[unit(text, None, None, 1)]).unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].text, sentence);
        assert!(chunks[1..]
            .iter()
            .all(|c| c.text.chars().all(|ch| ch == '乙')));
    }

    #[test]
    fn chunker_overlap_keeps_earlier_paragraph_coordinate() {
        let units = [
            unit("甲".repeat(340), None, None, 1),
            unit("乙".repeat(650), None, None, 3),
        ];
        let chunks = split_chunks(&units).unwrap();
        assert_eq!((chunks[0].paragraph_start, chunks[0].paragraph_end), (1, 1));
        assert_eq!((chunks[1].paragraph_start, chunks[1].paragraph_end), (1, 3));
        assert_eq!((chunks[2].paragraph_start, chunks[2].paragraph_end), (3, 3));
        assert!(chunks[1].text.starts_with("甲"));
    }

    #[test]
    fn chunker_allows_empty_and_enforces_chunk_limit() {
        assert!(split_chunks(&[unit(" \r\n", Some(4), None, 1)])
            .unwrap()
            .is_empty());
        let units: Vec<_> = (1..=MAX_CHUNKS as u32 + 1)
            .map(|i| unit("x", Some(i), None, i))
            .collect();
        assert_eq!(
            split_chunks(&units[..MAX_CHUNKS]).unwrap().len(),
            MAX_CHUNKS
        );
        assert!(split_chunks(&units).is_err());
        assert!(split_chunks(&[unit("x", Some(0), None, 1)]).is_err());
        assert!(split_chunks(&[unit("x", None, None, 0)]).is_err());
    }
}

/// Extracts text and source coordinates without fetching linked resources.
pub fn parse_document_units(format: DocumentFormat, bytes: &[u8]) -> Result<Vec<ChunkUnit>> {
    document_units_parser::parse(format, bytes)
}

mod document_units_parser {
    use super::{ChunkUnit, DocumentFormat, Error, Result};
    use pulldown_cmark::{Event as Md, Parser, Tag, TagEnd};
    use quick_xml::{
        events::{BytesStart, Event as Xml},
        name::ResolveResult,
        NsReader, XmlVersion,
    };
    use std::{
        collections::HashMap,
        io::{Cursor, Read},
    };

    const INPUT_LIMIT: usize = 64 * 1024 * 1024;
    const TEXT_LIMIT: usize = 16 * 1024 * 1024;
    const UNIT_LIMIT: usize = 10_000;
    const PAGE_LIMIT: usize = 1_000;
    const ZIP_ENTRY_LIMIT: usize = 4_096;
    const XML_LIMIT: usize = 32 * 1024 * 1024;
    const XML_DEPTH_LIMIT: usize = 128;
    const BODY: &str = "word/document.xml";
    const STYLES: &str = "word/styles.xml";

    fn invalid(message: impl Into<String>) -> Error {
        Error::bad_request(message)
    }

    pub(super) fn parse(format: DocumentFormat, bytes: &[u8]) -> Result<Vec<ChunkUnit>> {
        if bytes.len() > INPUT_LIMIT {
            return Err(invalid("文档超过 64 MiB"));
        }
        let mut output = Units::default();
        match format {
            DocumentFormat::Txt => {
                plain_paragraphs(&utf8(bytes)?.replace("\r\n", "\n"), None, &mut output)?
            }
            DocumentFormat::Md => markdown(utf8(bytes)?, &mut output)?,
            DocumentFormat::Pdf => pdf(bytes, &mut output)?,
            DocumentFormat::Docx => docx(bytes, &mut output)?,
        }
        Ok(output.units)
    }

    fn utf8(bytes: &[u8]) -> Result<&str> {
        std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .map_err(|_| invalid("文档不是有效的 UTF-8，请转换为 UTF-8 后重新上传"))
    }

    #[derive(Default)]
    struct Units {
        units: Vec<ChunkUnit>,
        headings: Vec<(u8, String)>,
        bytes: usize,
    }

    impl Units {
        fn push(&mut self, text: &str, page: Option<u32>, level: Option<u8>) -> Result<()> {
            let text = text.trim();
            if text.is_empty() {
                return Ok(());
            }
            if self.units.len() == UNIT_LIMIT {
                return Err(invalid("文档文本单元超过 10000 个"));
            }
            if let Some(level) = level {
                self.headings.retain(|(old, _)| *old < level);
                if self.bytes + text.len() > TEXT_LIMIT {
                    return Err(text_limit());
                }
                self.headings.push((level, text.to_owned()));
            }
            // Include copied heading strings in the output budget as well.
            self.bytes += text.len() + self.headings.iter().map(|(_, h)| h.len()).sum::<usize>();
            if self.bytes > TEXT_LIMIT {
                return Err(text_limit());
            }
            self.units.push(ChunkUnit {
                text: text.to_owned(),
                page,
                heading_path: (!self.headings.is_empty())
                    .then(|| self.headings.iter().map(|(_, name)| name.clone()).collect()),
                paragraph: self.units.len() as u32 + 1,
            });
            Ok(())
        }
    }

    fn text_limit() -> Error {
        invalid("文档提取文本超过 16 MiB")
    }

    fn append(buf: &mut String, value: &str) -> Result<()> {
        if value.len() > TEXT_LIMIT - buf.len() {
            return Err(text_limit());
        }
        buf.push_str(value);
        Ok(())
    }

    fn plain_paragraphs(text: &str, page: Option<u32>, output: &mut Units) -> Result<()> {
        let (mut start, mut offset) = (0, 0);
        for line in text.split_inclusive('\n') {
            if line.trim().is_empty() {
                output.push(&text[start..offset], page, None)?;
                start = offset + line.len();
            }
            offset += line.len();
        }
        output.push(&text[start..], page, None)
    }

    fn markdown(source: &str, output: &mut Units) -> Result<()> {
        let mut text = String::new();
        let mut heading = None;
        let mut code_block = false;
        for (event, _) in Parser::new(source).into_offset_iter() {
            match event {
                Md::Start(Tag::Heading { level, .. }) => {
                    output.push(&text, None, None)?;
                    text.clear();
                    heading = Some(level as u8);
                }
                Md::Start(Tag::CodeBlock(_)) => {
                    output.push(&text, None, None)?;
                    text.clear();
                    code_block = true;
                }
                Md::Start(Tag::Paragraph | Tag::Item | Tag::List(_) | Tag::BlockQuote(_)) => {
                    output.push(&text, None, None)?;
                    text.clear();
                }
                Md::End(TagEnd::Heading(_)) => {
                    output.push(&text, None, heading.take())?;
                    text.clear();
                }
                Md::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::CodeBlock) => {
                    // Code retains its indentation (including the first line).
                    if code_block && !text.trim().is_empty() {
                        output.push_with_code(&text)?;
                    } else {
                        output.push(&text, None, None)?;
                    }
                    text.clear();
                    code_block = false;
                }
                Md::Text(value) | Md::Code(value) => append(&mut text, &value)?,
                Md::SoftBreak | Md::HardBreak => append(&mut text, "\n")?,
                // Omit raw HTML and never traverse link/image destinations.
                _ => {}
            }
        }
        output.push(&text, None, None)
    }

    impl Units {
        fn push_with_code(&mut self, text: &str) -> Result<()> {
            let trimmed = text.trim_end_matches('\n');
            self.push(trimmed, None, None)?;
            let added = trimmed.len() - trimmed.trim().len();
            if self.bytes + added > TEXT_LIMIT {
                return Err(text_limit());
            }
            self.bytes += added;
            if let Some(unit) = self.units.last_mut() {
                unit.text = trimmed.to_owned();
            }
            Ok(())
        }
    }

    fn pdf(bytes: &[u8], output: &mut Units) -> Result<()> {
        if !bytes.starts_with(b"%PDF-") {
            return Err(invalid("无效的 PDF 文件头"));
        }
        let pdf =
            lopdf::Document::load_mem(bytes).map_err(|e| invalid(format!("PDF 解析失败: {e}")))?;
        if pdf.is_encrypted() {
            return Err(invalid("不支持加密 PDF"));
        }
        let pages = pdf.page_iter().take(PAGE_LIMIT + 1).count();
        if pages > PAGE_LIMIT {
            return Err(invalid("PDF 超过 1000 个物理页"));
        }
        let mut skipped = 0;
        for page in 1..=pages as u32 {
            let text = pdf
                .extract_text(&[page])
                .map_err(|e| invalid(format!("PDF 第 {page} 页解析失败: {e}")))?;
            if text.len() > TEXT_LIMIT {
                return Err(text_limit());
            }
            if text.trim().is_empty() {
                skipped += 1;
            } else {
                // Form feeds here are text-layer separators, not physical page boundaries.
                plain_paragraphs(&text, Some(page), output)?;
            }
        }
        if output.units.is_empty() {
            return Err(invalid(
                "no_extractable_text: PDF 无可提取文本，暂不支持 OCR",
            ));
        }
        if skipped > 0 {
            tracing::info!(skipped, pages, "PDF 跳过无文本物理页");
        }
        Ok(())
    }

    // Reject oversize or ambiguous central directories *before* ZipArchive::new
    // allocates per-entry metadata. DOCX within our limits needs no ZIP64/multi-disk.
    fn check_docx_directory(bytes: &[u8]) -> Result<()> {
        let malformed = || invalid("DOCX ZIP 中央目录无效或使用了不支持的 ZIP64/分卷结构");
        let u16at = |p| u16::from_le_bytes([bytes[p], bytes[p + 1]]) as usize;
        let u32at =
            |p| u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]) as usize;
        if bytes.len() < 22 || !bytes.starts_with(b"PK\x03\x04") {
            return Err(malformed());
        }
        let end = (bytes.len().saturating_sub(22 + 65535)..=bytes.len() - 22)
            .rev()
            .find(|&i| {
                bytes[i..].starts_with(b"PK\x05\x06") && i + 22 + u16at(i + 20) == bytes.len()
            })
            .ok_or_else(malformed)?;
        let count = u16at(end + 10);
        if count > ZIP_ENTRY_LIMIT {
            return Err(invalid("DOCX ZIP 超过 4096 项"));
        }
        if u16at(end + 4) != 0 || u16at(end + 6) != 0 || u16at(end + 8) != count {
            return Err(malformed());
        }
        let mut pos = u32at(end + 16);
        if pos.checked_add(u32at(end + 12)) != Some(end) {
            return Err(malformed());
        }
        // Detect duplicate allowed entries before the zip crate folds duplicate names.
        let mut seen_body = false;
        let mut seen_styles = false;
        for _ in 0..count {
            if end - pos < 46 || !bytes[pos..].starts_with(b"PK\x01\x02") {
                return Err(malformed());
            }
            let name_len = u16at(pos + 28);
            let next = pos + 46 + name_len + u16at(pos + 30) + u16at(pos + 32);
            if next > end {
                return Err(malformed());
            }
            let name = &bytes[pos + 46..pos + 46 + name_len];
            let seen = if name == BODY.as_bytes() {
                Some(&mut seen_body)
            } else if name == STYLES.as_bytes() {
                Some(&mut seen_styles)
            } else {
                None
            };
            if let Some(seen) = seen {
                if *seen {
                    return Err(invalid("DOCX ZIP 含重复白名单项"));
                }
                *seen = true;
            }
            pos = next;
        }
        if pos != end || !seen_body {
            return Err(malformed());
        }
        Ok(())
    }

    fn docx(bytes: &[u8], output: &mut Units) -> Result<()> {
        check_docx_directory(bytes)?;
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| invalid(format!("DOCX ZIP 解析失败: {e}")))?;
        if archive.len() > ZIP_ENTRY_LIMIT {
            return Err(invalid("DOCX ZIP 超过 4096 项"));
        }
        let mut left = XML_LIMIT;
        let mut read = |name: &str| -> Result<Option<Vec<u8>>> {
            let Some(index) = archive.index_for_name(name) else {
                return Ok(None);
            };
            // Open raw metadata first; do not instantiate other decompressors.
            let raw = archive
                .by_index_raw(index)
                .map_err(|_| invalid("DOCX ZIP 项损坏"))?;
            if raw.name() != name
                || raw.encrypted()
                || !matches!(
                    raw.compression(),
                    zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                )
            {
                return Err(invalid("DOCX XML 项使用了不支持的 ZIP 压缩或加密"));
            }
            if raw.size() > left as u64 {
                return Err(invalid("DOCX XML 解压超过 32 MiB"));
            }
            drop(raw);
            let file = archive
                .by_index(index)
                .map_err(|_| invalid("DOCX ZIP 项损坏"))?;
            let expected = file.size();
            let mut xml = Vec::new();
            file.take(left as u64 + 1)
                .read_to_end(&mut xml)
                .map_err(|_| invalid("DOCX XML 解压失败"))?;
            if xml.len() > left || xml.len() as u64 != expected {
                return Err(invalid("DOCX XML 解压大小无效或超过 32 MiB"));
            }
            left -= xml.len();
            Ok(Some(xml))
        };
        let mut styles = HashMap::new();
        if let Some(xml) = read(STYLES)? {
            word_xml(&xml, true, &mut styles, output)?;
        }
        let xml = read(BODY)?.ok_or_else(|| invalid("DOCX ZIP 缺少正文 XML"))?;
        word_xml(&xml, false, &mut styles, output)
    }

    fn word_namespace(ns: ResolveResult<'_>) -> bool {
        matches!(ns, ResolveResult::Bound(uri) if matches!(uri.as_ref(),
            b"http://schemas.openxmlformats.org/wordprocessingml/2006/main" | b"http://purl.oclc.org/ooxml/wordprocessingml/main"))
    }

    fn word_attr(
        reader: &NsReader<&[u8]>,
        e: &BytesStart<'_>,
        key: &[u8],
    ) -> Result<Option<String>> {
        for attr in e.attributes() {
            let attr = attr.map_err(|_| invalid("DOCX XML 属性无效"))?;
            let (ns, local) = reader.resolver().resolve_attribute(attr.key);
            if local.as_ref() == key && word_namespace(ns) {
                let value = attr
                    .decoded_and_normalized_value(XmlVersion::Implicit1_0, reader.decoder())
                    .map_err(|_| invalid("DOCX XML 属性编码无效"))?;
                return Ok(Some(value.into_owned()));
            }
        }
        Ok(None)
    }

    fn heading_name(name: &str) -> Option<u8> {
        let head = name.get(..7)?;
        if !head.eq_ignore_ascii_case("heading") {
            return None;
        }
        name[7..]
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=9).contains(n))
    }

    fn outline(value: Option<String>) -> Option<u8> {
        value?.parse::<u8>().ok().filter(|n| *n < 9).map(|n| n + 1)
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Node {
        Document,
        Body,
        Styles,
        Style,
        Properties,
        Paragraph,
        Run,
        Text,
        Other,
    }

    fn word_xml(
        bytes: &[u8],
        style_part: bool,
        styles: &mut HashMap<String, Option<u8>>,
        output: &mut Units,
    ) -> Result<()> {
        let mut reader = NsReader::from_str(utf8(bytes)?);
        reader.config_mut().expand_empty_elements = true;
        let mut stack = Vec::new();
        let mut root_seen = false;
        let mut body_seen = false;
        let mut text = String::new();
        let mut para_style = None;
        let mut para_outline = None;
        let mut style_id: Option<String> = None;
        let mut style_name = None;
        let mut style_outline = None;
        loop {
            match reader
                .read_event()
                .map_err(|_| invalid("DOCX XML 结构无效"))?
            {
                Xml::Start(e) => {
                    use Node::*;
                    if stack.len() == XML_DEPTH_LIMIT {
                        return Err(invalid("DOCX XML 深度超过 128"));
                    }
                    let (ns, local) = reader.resolver().resolve_element(e.name());
                    let name = if word_namespace(ns) {
                        local.as_ref()
                    } else {
                        b""
                    };
                    let parent = stack.last().copied();
                    let node = match (parent, name) {
                        (None, b"styles") if style_part && !root_seen => Styles,
                        (None, b"document") if !style_part && !root_seen => Document,
                        (None, _) => return Err(invalid("DOCX XML 根元素无效")),
                        (Some(Document), b"body") if !body_seen => {
                            body_seen = true;
                            Body
                        }
                        (Some(Styles), b"style") => {
                            style_id = if word_attr(&reader, &e, b"type")?.as_deref()
                                == Some("paragraph")
                            {
                                word_attr(&reader, &e, b"styleId")?
                            } else {
                                None
                            };
                            style_name = None;
                            style_outline = None;
                            Style
                        }
                        (Some(Style), b"name") => {
                            style_name = word_attr(&reader, &e, b"val")?;
                            Other
                        }
                        (Some(Style | Paragraph), b"pPr") => Properties,
                        (Some(Properties), b"outlineLvl") => {
                            let value = word_attr(&reader, &e, b"val")?;
                            if style_part {
                                style_outline = outline(value);
                            } else {
                                para_outline = outline(value);
                            }
                            Other
                        }
                        (Some(Properties), b"pStyle") if !style_part => {
                            para_style = word_attr(&reader, &e, b"val")?;
                            Other
                        }
                        (_, b"p")
                            if body_seen
                                && stack.contains(&Body)
                                && !stack.contains(&Paragraph) =>
                        {
                            text.clear();
                            para_style = None;
                            para_outline = None;
                            Paragraph
                        }
                        (_, b"r") if stack.contains(&Paragraph) && !stack.contains(&Run) => Run,
                        (Some(Run), b"t") => Text,
                        (Some(Run), b"tab") => {
                            append(&mut text, "\t")?;
                            Other
                        }
                        (Some(Run), b"br" | b"cr") => {
                            append(&mut text, "\n")?;
                            Other
                        }
                        _ => Other,
                    };
                    root_seen = true;
                    stack.push(node);
                }
                Xml::End(_) => match stack.pop() {
                    Some(Node::Style) => {
                        if let Some(id) = style_id.take() {
                            if styles.len() >= ZIP_ENTRY_LIMIT || id.len() > 1024 {
                                return Err(invalid("DOCX 样式表过大"));
                            }
                            let level = style_outline
                                .or_else(|| style_name.as_deref().and_then(heading_name))
                                .or_else(|| heading_name(&id));
                            styles.insert(id, level);
                        }
                    }
                    Some(Node::Paragraph) => {
                        let level = para_outline.or_else(|| {
                            para_style.as_deref().and_then(|id| {
                                styles.get(id).copied().unwrap_or_else(|| heading_name(id))
                            })
                        });
                        output.push(&text, None, level)?;
                    }
                    Some(_) => {}
                    None => return Err(invalid("DOCX XML 闭合标签无效")),
                },
                Xml::Text(value) if stack.last() == Some(&Node::Text) => {
                    append(
                        &mut text,
                        &value
                            .xml10_content()
                            .map_err(|_| invalid("DOCX XML 文本编码无效"))?,
                    )?;
                }
                Xml::CData(value) if stack.last() == Some(&Node::Text) => {
                    append(
                        &mut text,
                        &value
                            .xml10_content()
                            .map_err(|_| invalid("DOCX XML 文本编码无效"))?,
                    )?;
                }
                Xml::GeneralRef(value) => {
                    let ch = match value
                        .resolve_char_ref()
                        .map_err(|_| invalid("DOCX XML 字符引用无效"))?
                    {
                        Some(ch) => ch,
                        None => match &*value {
                            b"amp" => '&',
                            b"lt" => '<',
                            b"gt" => '>',
                            b"quot" => '"',
                            b"apos" => '\'',
                            _ => return Err(invalid("DOCX XML 含未知实体")),
                        },
                    };
                    if stack.last() == Some(&Node::Text) {
                        append(&mut text, ch.encode_utf8(&mut [0; 4]))?;
                    }
                }
                Xml::DocType(_) => return Err(invalid("DOCX XML 不允许 DTD")),
                Xml::Text(value)
                    if stack.is_empty() && !value.iter().all(u8::is_ascii_whitespace) =>
                {
                    return Err(invalid("DOCX XML 根元素之外存在内容"));
                }
                Xml::Eof if stack.is_empty() && root_seen && (style_part || body_seen) => {
                    return Ok(());
                }
                Xml::Eof => return Err(invalid("DOCX XML 结构不完整")),
                _ => {}
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn plain_utf8_and_blank_lines() {
            let units = parse(
                DocumentFormat::Txt,
                "\u{feff}第一行\r\n第二行\r\n \r\n第三行".as_bytes(),
            )
            .unwrap();
            assert_eq!(units.len(), 2);
            assert_eq!(units[0].text, "第一行\n第二行");
            assert_eq!(units[1].paragraph, 2);
            assert_eq!(units[1].page, None);
            assert!(parse(DocumentFormat::Txt, b"\xff").is_err());
        }

        #[test]
        fn markdown_coordinates_and_order() {
            let units = parse(DocumentFormat::Md, b"# Parent\n\n### Child\n\n- first\n  - nested\n- last\n\n```text\n  code\n```\n\n[caption](https://example.invalid/)\n\n## Sibling\n").unwrap();
            assert_eq!(
                units
                    .iter()
                    .map(|unit| unit.text.as_str())
                    .collect::<Vec<_>>(),
                ["Parent", "Child", "first", "nested", "last", "  code", "caption", "Sibling"]
            );
            assert_eq!(
                units[2].heading_path.as_ref().unwrap(),
                &["Parent", "Child"]
            );
            assert_eq!(
                units[7].heading_path.as_ref().unwrap(),
                &["Parent", "Sibling"]
            );
        }

        #[test]
        fn word_xml_styles_order_and_limits() {
            let mut units = Units::default();
            let mut styles = HashMap::new();
            let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
            let xml = format!(
                r#"<x:styles xmlns:x="{ns}"><x:style x:type="paragraph" x:styleId="custom"><x:name x:val="Heading 2"/></x:style></x:styles>"#
            );
            word_xml(xml.as_bytes(), true, &mut styles, &mut units).unwrap();
            let xml = format!(
                r#"<x:document xmlns:x="{ns}"><x:body><x:p><x:pPr><x:pStyle x:val="custom"/></x:pPr><x:r><x:t>标题 &amp; &#65;</x:t></x:r></x:p><x:tbl><x:tr><x:tc><x:p><x:r><x:t>单元格</x:t></x:r></x:p></x:tc></x:tr></x:tbl></x:body></x:document>"#
            );
            word_xml(xml.as_bytes(), false, &mut styles, &mut units).unwrap();
            assert_eq!(units.units.len(), 2);
            assert_eq!(units.units[1].heading_path.as_ref().unwrap(), &["标题 & A"]);
            assert_eq!(units.units[1].text, "单元格");
            let deep = format!(
                r#"<x:document xmlns:x="{ns}"><x:body>{}{}{}</x:body></x:document>"#,
                "<z>".repeat(127),
                "<z/>",
                "</z>".repeat(127)
            );
            assert!(word_xml(deep.as_bytes(), false, &mut styles, &mut units).is_err());
            assert!(word_xml(
                b"<!DOCTYPE document SYSTEM 'https://example.invalid/x'>",
                false,
                &mut styles,
                &mut units
            )
            .is_err());
        }
    }
}
