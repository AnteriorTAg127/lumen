//! 文档入库、持久任务、离线优先的知识检索与语义记忆。

mod digest;
mod ingest;
mod recall;
mod worker;

use std::{path::PathBuf, sync::Arc};

use lumen_core::{config::AppConfig, Error, Result};
use lumen_store::Store;
use serde_json::{json, Value};
use tokio::sync::{Mutex, Notify};

pub use ingest::{BytesOrPath, IngestInput};

pub struct KnowledgeService {
    store: Store,
    originals: PathBuf,
    started: Mutex<bool>,
    dispatch: Mutex<()>,
    wake: Arc<Notify>,
}

impl KnowledgeService {
    pub fn new(store: Store, config: AppConfig) -> Arc<Self> {
        Arc::new(Self {
            store,
            originals: config.data_dir.join("knowledge-originals"),
            started: Mutex::new(false),
            dispatch: Mutex::new(()),
            wake: Arc::new(Notify::new()),
        })
    }

    /// 同步兼容入口；异步调用方应使用 `stats_async`，避免阻塞执行器线程。
    pub fn stats(&self) -> Result<Value> {
        let store = self.store.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build()?;
            rt.block_on(collect_stats(&store))
        })
        .join()
        .map_err(|_| Error::internal("知识库统计线程异常结束"))?
    }

    pub async fn stats_async(&self) -> Result<Value> {
        collect_stats(&self.store).await
    }
}

async fn collect_stats(store: &Store) -> Result<Value> {
    store
        .call(|conn| {
            let counts = |sql: &str| -> Result<Value> {
                let mut stmt = conn.prepare(sql).map_err(database_error)?;
                let mut rows = stmt.query([]).map_err(database_error)?;
                let mut out = serde_json::Map::new();
                while let Some(row) = rows.next().map_err(database_error)? {
                    let key: String = row.get(0).map_err(database_error)?;
                    let count: i64 = row.get(1).map_err(database_error)?;
                    out.insert(key, json!(count));
                }
                Ok(Value::Object(out))
            };
            let documents = counts("SELECT status,count(*) FROM documents GROUP BY status")?;
            let jobs = counts("SELECT status,count(*) FROM knowledge_jobs GROUP BY status")?;
            let count = |sql: &str| -> Result<i64> {
                conn.query_row(sql, [], |row| row.get(0)).map_err(database_error)
            };
            Ok(json!({
                "documentCount": count("SELECT count(*) FROM documents WHERE status <> 'deleted'")?,
                "chunkCount": count("SELECT count(*) FROM document_chunks")?,
                "embeddingCount": count("SELECT count(*) FROM embeddings")?,
                "embeddingDimensions": counts("SELECT CAST(dims AS TEXT),count(*) FROM embeddings GROUP BY dims")?,
                "queueLength": jobs["queued"].as_u64().unwrap_or(0),
                "documentStatuses": documents,
                "jobStatuses": jobs,
            }))
        })
        .await
}

fn database_error(error: impl std::fmt::Display) -> Error {
    Error::internal(format!("知识库数据库错误：{error}"))
}

fn vector_bytes(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|v| v.to_le_bytes()).collect()
}
