//! 向量存取（C 线实现）。设计见 `docs/features/memory-knowledge.md`。

use lumen_core::models::knowledge::{EmbeddingSpaceStats, EmbeddingStatus};
use lumen_core::{time, Error, Result};
use rusqlite::{params, params_from_iter};

use crate::db::{db_err, Store};

pub use lumen_core::models::knowledge::{local_embed, LOCAL_DIMS, LOCAL_SPACE};

const MAX_DIMS: usize = 4096;
const BATCH_SIZE: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct ChunkEmbedding {
    pub chunk_id: String,
    pub space_key: String,
    pub dims: u16,
    pub vector: Vec<f32>,
}

// SQL 行只留在持久化层；公开投影不暴露分片号或原始 BLOB。
struct EmbeddingRow {
    chunk_id: String,
    space_key: String,
    dims: u16,
    vector: Vec<u8>,
}

impl EmbeddingRow {
    fn from_chunk(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            chunk_id: row.get(0)?,
            space_key: row.get(1)?,
            dims: row.get(2)?,
            vector: row.get(3)?,
        })
    }
}

pub(crate) fn normalized(vector: &[f32]) -> Result<Vec<f32>> {
    if !(1..=MAX_DIMS).contains(&vector.len()) {
        return Err(Error::bad_request("向量维度须在 1–4096 之间"));
    }
    let norm = vector
        .iter()
        .map(|&x| f64::from(x).powi(2))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return Err(Error::bad_request("向量须为有限浮点数且范数非零"));
    }
    Ok(vector
        .iter()
        .map(|&x| (f64::from(x) / norm) as f32)
        .collect())
}

pub(crate) fn decode(vector: &[u8], dims: u16) -> Result<Vec<f32>> {
    let dims = usize::from(dims);
    if !(1..=MAX_DIMS).contains(&dims) || vector.len() != dims * 4 {
        return Err(Error::bad_request("向量 BLOB 长度与有效维度不匹配"));
    }
    let decoded: Vec<f32> = vector
        .chunks_exact(4)
        .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .collect();
    if decoded.iter().any(|x| !x.is_finite()) || decoded.iter().all(|&x| x == 0.0) {
        return Err(Error::bad_request("向量须为有限浮点数且范数非零"));
    }
    Ok(decoded)
}

/// 计算同空间、已单位化向量的余弦相似度。空间隔离由调用者保证。
pub fn cosine(left: &[f32], right: &[f32]) -> Option<f64> {
    if left.len() != right.len() || !(1..=MAX_DIMS).contains(&left.len()) {
        return None;
    }
    let (mut dot, mut nonzero_left, mut nonzero_right) = (0.0, false, false);
    for (&a, &b) in left.iter().zip(right) {
        if !a.is_finite() || !b.is_finite() {
            return None;
        }
        dot += f64::from(a) * f64::from(b);
        nonzero_left |= a != 0.0;
        nonzero_right |= b != 0.0;
    }
    (nonzero_left && nonzero_right).then(|| dot.clamp(-1.0, 1.0))
}

fn shard(source_id: &str) -> u8 {
    let hash = source_id
        .bytes()
        .fold(14_695_981_039_346_656_037_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(1_099_511_628_211)
        });
    (hash % 16) as u8
}

fn storage_vector(space_key: &str, dims: u16, bytes: &[u8]) -> Result<Vec<u8>> {
    if space_key.trim().is_empty() {
        return Err(Error::bad_request("向量空间键为空"));
    }
    if space_key == LOCAL_SPACE && usize::from(dims) != LOCAL_DIMS {
        return Err(Error::bad_request("离线向量维度与空间不匹配"));
    }
    Ok(normalized(&decode(bytes, dims)?)?
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect())
}

impl Store {
    pub async fn put_embedding(
        &self,
        chunk_id: &str,
        space_key: &str,
        dims: u16,
        vector_bytes: &[u8],
    ) -> Result<()> {
        let vector = storage_vector(space_key, dims, vector_bytes)?;
        let (chunk_id, space_key) = (chunk_id.to_owned(), space_key.to_owned());
        self.call(move |conn| {
            let changed = conn.execute(
                "INSERT INTO embeddings(chunk_id, space_key, shard, dims, vector, created_at, updated_at)
                 SELECT c.id, ?2, ?3, ?4, ?5, ?6, ?6 FROM document_chunks c
                 JOIN documents d ON d.id = c.document_id
                 WHERE c.id = ?1 AND d.status <> 'deleted'
                 ON CONFLICT(chunk_id, space_key) WHERE chunk_id IS NOT NULL DO UPDATE SET
                    dims = excluded.dims, vector = excluded.vector, updated_at = excluded.updated_at",
                params![chunk_id, space_key, shard(&chunk_id), dims, vector, time::now_iso()],
            ).map_err(db_err)?;
            if changed == 0 {
                return Err(Error::not_found("文档分片"));
            }
            Ok(())
        }).await
    }

    pub async fn put_memory_embedding(
        &self,
        memory_id: &str,
        space_key: &str,
        dims: u16,
        vector_bytes: &[u8],
    ) -> Result<()> {
        let vector = storage_vector(space_key, dims, vector_bytes)?;
        let (memory_id, space_key) = (memory_id.to_owned(), space_key.to_owned());
        self.call(move |conn| {
            conn.execute(
                "INSERT INTO embeddings(memory_id, space_key, shard, dims, vector, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(memory_id, space_key) WHERE memory_id IS NOT NULL DO UPDATE SET
                    dims = excluded.dims, vector = excluded.vector, updated_at = excluded.updated_at",
                params![memory_id, space_key, shard(&memory_id), dims, vector, time::now_iso()],
            ).map_err(db_err)?;
            Ok(())
        }).await
    }

    /// 批量读取调用者已校验可见性的分片。结果按分片 ID、空间键排序。
    pub async fn embeddings_for(&self, chunks: &[String]) -> Result<Vec<ChunkEmbedding>> {
        let mut chunks: Vec<&String> = chunks.iter().collect();
        chunks.sort_unstable();
        chunks.dedup();
        let mut embeddings = Vec::new();
        for batch in chunks.chunks(BATCH_SIZE) {
            let batch: Vec<String> = batch.iter().map(|id| (*id).clone()).collect();
            let rows = self
                .call(move |conn| {
                    let placeholders = vec!["?"; batch.len()].join(",");
                    let sql = format!(
                        "SELECT e.chunk_id, e.space_key, e.dims, e.vector FROM embeddings e
                     JOIN document_chunks c ON c.id = e.chunk_id
                     JOIN documents d ON d.id = c.document_id
                     WHERE e.chunk_id IN ({placeholders}) AND d.status <> 'deleted'"
                    );
                    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
                    let rows = stmt
                        .query_map(params_from_iter(&batch), EmbeddingRow::from_chunk)
                        .map_err(db_err)?;
                    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
                })
                .await?;
            for row in rows {
                let vector = decode(&row.vector, row.dims)
                    .map_err(|err| Error::internal(format!("存储向量损坏: {err}")))?;
                embeddings.push(ChunkEmbedding {
                    chunk_id: row.chunk_id,
                    space_key: row.space_key,
                    dims: row.dims,
                    vector,
                });
            }
        }
        embeddings
            .sort_unstable_by(|a, b| (&a.chunk_id, &a.space_key).cmp(&(&b.chunk_id, &b.space_key)));
        Ok(embeddings)
    }

    /// 返回 `(chunk_id, text)`，只扫描已分块、但尚无离线向量的可索引文档。
    pub async fn missing_embeddings(&self, limit: i64) -> Result<Vec<(String, String)>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT c.id, c.text FROM document_chunks c
                 JOIN documents d ON d.id = c.document_id
                 WHERE d.status IN ('embedding', 'ready', 'degraded')
                   AND NOT EXISTS (SELECT 1 FROM embeddings e
                       WHERE e.chunk_id = c.id AND e.space_key = ?1)
                 ORDER BY c.document_id, c.ordinal, c.id LIMIT ?2",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![LOCAL_SPACE, limit.min(BATCH_SIZE as i64)], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })
        .await
    }

    /// 删除文档各分片在所有空间的向量；离线索引计数由迁移触发器维护。
    pub async fn delete_embeddings_of_document(&self, document_id: &str) -> Result<()> {
        let document_id = document_id.to_owned();
        self.call(move |conn| {
            conn.execute(
                "DELETE FROM embeddings WHERE chunk_id IN
                   (SELECT id FROM document_chunks WHERE document_id = ?1)",
                params![document_id],
            )
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    pub async fn embedding_stats(&self) -> Result<EmbeddingStatus> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT space_key, dims, COUNT(*), SUM(length(vector)) FROM embeddings
                 GROUP BY space_key, dims ORDER BY space_key, dims",
                )
                .map_err(db_err)?;
            let spaces = stmt
                .query_map([], |row| {
                    Ok(EmbeddingSpaceStats {
                        space_key: row.get(0)?,
                        dims: row.get(1)?,
                        // COUNT(*) 和非空 BLOB 长度之和均为非负 SQLite INTEGER。
                        count: row.get::<_, i64>(2)? as u64,
                        bytes: row.get::<_, i64>(3)? as u64,
                    })
                })
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            Ok(EmbeddingStatus {
                total_vectors: spaces.iter().map(|space| space.count).sum(),
                total_bytes: spaces.iter().map(|space| space.bytes).sum(),
                spaces,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_validation_and_normalization() {
        let bytes = [3.0_f32, 4.0].map(f32::to_le_bytes).concat();
        assert_eq!(decode(&bytes, 2).unwrap(), vec![3.0, 4.0]);
        assert_eq!(
            storage_vector("remote", 2, &bytes).unwrap(),
            [0.6_f32, 0.8].map(f32::to_le_bytes).concat()
        );
        assert!(storage_vector(LOCAL_SPACE, 2, &bytes).is_err());
        assert!(storage_vector("  ", 2, &bytes).is_err());
        assert!(decode(&bytes, 1).is_err());
        assert!(decode(&[], 0).is_err());
        assert!(decode(&vec![0; 4097 * 4], 4097).is_err());
        for invalid in [f32::NAN, f32::INFINITY, -0.0] {
            assert!(decode(&invalid.to_le_bytes(), 1).is_err());
            assert!(normalized(&[invalid]).is_err());
        }
        assert_eq!(normalized(&[f32::MAX, 0.0]).unwrap(), vec![1.0, 0.0]);
        assert_eq!(normalized(&[f32::from_bits(1)]).unwrap(), vec![1.0]);
    }

    #[test]
    fn cosine_handles_invalid_inputs_and_rounding() {
        let unit = normalized(&[3.0, 4.0]).unwrap();
        assert_eq!(cosine(&unit, &unit), Some(1.0));
        assert_eq!(cosine(&unit, &[-unit[0], -unit[1]]), Some(-1.0));
        assert_eq!(cosine(&[1.0, 0.0], &[0.0, 1.0]), Some(0.0));
        assert_eq!(cosine(&[1.0], &[1.0, 0.0]), None);
        assert_eq!(cosine(&[f32::NAN], &[1.0]), None);
        assert_eq!(cosine(&[0.0], &[1.0]), None);
        assert_eq!(cosine(&[], &[]), None);
    }

    #[tokio::test]
    async fn chunk_vectors_keep_independent_spaces_and_offline_count() {
        let store = Store::open(":memory:").unwrap();
        store
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO documents(id, name, format, source, size_bytes, content_hash,
                                       parser_version, status, created_at, updated_at)
                 VALUES ('d', '文档', 'txt', 'pasted_text', 3,
                         '0000000000000000000000000000000000000000000000000000000000000000',
                         'v1', 'embedding', 'now', 'now');
                 INSERT INTO document_chunks(id, document_id, ordinal, text, token_estimate,
                                             paragraph_start, paragraph_end, created_at, updated_at)
                 VALUES ('c', 'd', 1, '文档分片', 3, 1, 1, 'now', 'now');",
                )
                .map_err(db_err)
            })
            .await
            .unwrap();
        assert_eq!(store.embedding_stats().await.unwrap().total_vectors, 0);

        let remote = [3.0_f32, 4.0].map(f32::to_le_bytes).concat();
        store
            .put_embedding("c", "remote", 2, &remote)
            .await
            .unwrap();
        assert_eq!(
            store.missing_embeddings(1).await.unwrap(),
            vec![("c".into(), "文档分片".into())]
        );

        let mut local = vec![0_u8; LOCAL_DIMS * 4];
        local[..4].copy_from_slice(&3.0_f32.to_le_bytes());
        for _ in 0..2 {
            store
                .put_embedding("c", LOCAL_SPACE, LOCAL_DIMS as u16, &local)
                .await
                .unwrap();
        }
        assert!(store.missing_embeddings(1).await.unwrap().is_empty());

        let mut ids: Vec<String> = (0..BATCH_SIZE).map(|i| format!("a{i}")).collect();
        ids.extend(["c".into(), "c".into()]);
        let rows = store.embeddings_for(&ids).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].space_key, LOCAL_SPACE);
        assert_eq!(rows[0].vector[0], 1.0);
        assert_eq!(rows[1].space_key, "remote");
        assert_eq!(rows[1].vector, vec![0.6, 0.8]);

        let indexed = || {
            store.call(|conn| {
                conn.query_row(
                    "SELECT indexed_chunks FROM documents WHERE id = 'd'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(db_err)
            })
        };
        assert_eq!(indexed().await.unwrap(), 1);
        let stats = store.embedding_stats().await.unwrap();
        assert_eq!(stats.total_bytes, (LOCAL_DIMS * 4 + remote.len()) as u64);
        assert_eq!(stats.total_vectors, 2);
        assert_eq!(stats.spaces.len(), 2);

        store.delete_embeddings_of_document("d").await.unwrap();
        assert_eq!(indexed().await.unwrap(), 0);
        assert!(store.embeddings_for(&ids).await.unwrap().is_empty());
        assert_eq!(store.missing_embeddings(1).await.unwrap().len(), 1);
        store
            .put_embedding("c", LOCAL_SPACE, LOCAL_DIMS as u16, &local)
            .await
            .unwrap();
        store
            .call(|conn| {
                conn.execute("UPDATE documents SET status = 'deleted' WHERE id = 'd'", [])
                    .map_err(db_err)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(store.embeddings_for(&ids).await.unwrap().is_empty());
        assert!(store.missing_embeddings(1).await.unwrap().is_empty());
        assert!(matches!(
            store.put_embedding("c", "remote", 2, &remote).await,
            Err(Error::NotFound(_))
        ));
        store
            .call(|conn| {
                conn.execute("DELETE FROM document_chunks WHERE id = 'c'", [])
                    .map_err(db_err)?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(indexed().await.unwrap(), 0);
        assert_eq!(store.embedding_stats().await.unwrap().total_vectors, 0);
    }

    #[test]
    fn shard_is_fnv1a_mod_sixteen() {
        assert_eq!(shard("a"), 12);
        assert_eq!(shard("hello"), 11);
    }
}
