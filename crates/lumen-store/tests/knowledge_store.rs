use std::path::PathBuf;

use lumen_core::models::{
    knowledge::{
        Document, DocumentFormat, DocumentSource, DocumentStatus, KnowledgeFilter,
        KnowledgeJobKind, KnowledgeJobStatus, MemoryLinkKind, NewChunk, NewDocument,
        QueryEmbedding, RetrievalFilter, RetrievalMethod,
    },
    MemoryEntry,
};
use lumen_store::{
    embeddings::{cosine, local_embed, LOCAL_DIMS},
    Store,
};
use rusqlite::Connection;

struct TempDb(PathBuf);

impl TempDb {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "lumen-knowledge-{}.sqlite",
            lumen_core::ids::prefixed("temp")
        )))
    }

    fn open(&self) -> Store {
        Store::open(&self.0).unwrap()
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = self.0.as_os_str().to_owned();
            name.push(suffix);
            let _ = std::fs::remove_file(name);
        }
    }
}

const SPACE: &str = "test-remote-3";

fn document(version: &str) -> NewDocument {
    NewDocument {
        session_id: None,
        name: "example.txt".into(),
        format: DocumentFormat::Txt,
        source: DocumentSource::PastedText,
        size_bytes: 1024,
        content_hash: "a0".repeat(32),
        parser_version: version.into(),
    }
}

fn chunk(ordinal: u32, text: &str) -> NewChunk {
    NewChunk {
        ordinal,
        text: text.into(),
        token_estimate: 8,
        page: Some(1),
        heading_path: None,
        paragraph_start: ordinal,
        paragraph_end: ordinal,
    }
}

async fn ready(store: &Store, body: &[NewChunk]) -> (Document, Vec<String>) {
    let doc = store.insert_document(document("v1")).await.unwrap();
    let ids = store.replace_chunks(&doc.id, body).await.unwrap();
    let doc = store
        .update_document_status(&doc.id, DocumentStatus::Ready, None)
        .await
        .unwrap();
    (doc, ids)
}

async fn vector(store: &Store, id: &str, vector: [f32; 3]) {
    let bytes: Vec<u8> = vector.into_iter().flat_map(f32::to_le_bytes).collect();
    store.put_embedding(id, SPACE, 3, &bytes).await.unwrap();
}

fn remote_query() -> Option<QueryEmbedding> {
    Some(QueryEmbedding {
        space_key: SPACE.into(),
        vector: vec![10.0, 0.0, 0.0],
    })
}

#[tokio::test]
async fn document_dedup_and_parser_upgrade_invalidate_old_chunks() {
    let db = TempDb::new();
    let store = db.open();
    let (doc, ids) = ready(&store, &[chunk(1, "old content")]).await;
    vector(&store, &ids[0], [2.0, 0.0, 0.0]).await;
    let (same, dedup) = store
        .insert_document_and_enqueue(document("v1"), None)
        .await
        .unwrap();
    assert!(dedup);
    assert_eq!(doc.id, same.id);
    assert_eq!(store.pending_job_count().await.unwrap(), 0);
    store
        .enqueue_job(&doc.id, KnowledgeJobKind::Ingest)
        .await
        .unwrap();

    let (new, dedup) = store
        .insert_document_and_enqueue(document("v2"), None)
        .await
        .unwrap();
    assert!(!dedup);
    assert_ne!(new.id, doc.id);
    assert_eq!(
        store.get_document(&doc.id).await.unwrap().status,
        DocumentStatus::Deleted
    );
    assert_eq!(store.chunk_count(&doc.id).await.unwrap(), 0);
    assert!(store.embeddings_for(&ids).await.unwrap().is_empty());
    assert_eq!(store.pending_job_count().await.unwrap(), 1);
    assert_eq!(
        store
            .list_documents(KnowledgeFilter::default())
            .await
            .unwrap(),
        vec![new]
    );
}

#[tokio::test]
async fn replace_chunks_deletes_vectors_and_rejects_duplicate_ordinals() {
    let db = TempDb::new();
    let store = db.open();
    let (doc, ids) = ready(&store, &[chunk(1, "old content")]).await;
    vector(&store, &ids[0], [1.0, 2.0, 3.0]).await;
    assert!(store
        .replace_chunks(&doc.id, &[chunk(1, "one"), chunk(1, "duplicate")])
        .await
        .is_err());
    assert_eq!(store.chunk_count(&doc.id).await.unwrap(), 1);
    assert_eq!(store.embeddings_for(&ids).await.unwrap().len(), 1);
    let new = store
        .replace_chunks(&doc.id, &[chunk(1, "new text"), chunk(2, "appendix")])
        .await
        .unwrap();
    assert!(!new.contains(&ids[0]));
    assert_eq!(store.chunk_count(&doc.id).await.unwrap(), 2);
    assert_eq!(store.chunks_of(&doc.id).await.unwrap()[1].id, new[1]);
    assert!(store.embeddings_for(&ids).await.unwrap().is_empty());
    assert_eq!(store.document_counts(None).await.unwrap().total_chunks, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_is_atomic_across_store_connections() {
    let db = TempDb::new();
    let first = db.open();
    let second = db.open();
    let doc = first.insert_document(document("v1")).await.unwrap();
    let job = first
        .enqueue_job(&doc.id, KnowledgeJobKind::Ingest)
        .await
        .unwrap();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let claim = |store: Store| {
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            store.claim_jobs(1).await.unwrap()
        })
    };
    let (a, b) = tokio::join!(claim(first.clone()), claim(second));
    let mut claimed = a.unwrap();
    claimed.extend(b.unwrap());
    assert_eq!(claimed.len(), 1);
    assert_eq!(
        (&claimed[0].id, claimed[0].status, claimed[0].attempts),
        (&job.id, KnowledgeJobStatus::Running, 1)
    );
    first
        .finish_job(&job.id, KnowledgeJobStatus::Done, None)
        .await
        .unwrap();
    assert_eq!(first.pending_job_count().await.unwrap(), 0);
}

#[tokio::test]
async fn cosine_ranks_three_normalized_vectors() {
    let db = TempDb::new();
    let store = db.open();
    let (_, ids) = ready(
        &store,
        &[chunk(1, "bronze"), chunk(2, "gold"), chunk(3, "silver")],
    )
    .await;
    vector(&store, &ids[0], [3.0, 4.0, 0.0]).await;
    vector(&store, &ids[1], [9.0, 0.0, 0.0]).await;
    vector(&store, &ids[2], [8.0, 6.0, 0.0]).await;
    let hits = store
        .search_knowledge(
            RetrievalFilter {
                include_keyword: false,
                query_embedding: remote_query(),
                ..Default::default()
            },
            "word-not-in-content",
            16,
            16,
        )
        .await
        .unwrap();
    assert_eq!(
        hits.iter().map(|r| &r.chunk.id).collect::<Vec<_>>(),
        vec![&ids[1], &ids[2], &ids[0]]
    );
    assert!(hits.iter().all(|r| r.method == RetrievalMethod::Vector));
    assert!(hits.windows(2).all(|r| r[0].score > r[1].score));
}

#[tokio::test]
async fn keyword_and_vector_fuse_and_respect_filters() {
    let db = TempDb::new();
    let store = db.open();
    let (_, ids) = ready(
        &store,
        &[
            chunk(1, "rust semantic storage"),
            chunk(2, "rust keyword only"),
            chunk(3, "unrelated content"),
        ],
    )
    .await;
    vector(&store, &ids[0], [2.0, 0.0, 0.0]).await;
    vector(&store, &ids[2], [0.0, 2.0, 0.0]).await;
    let results = store
        .search_knowledge(
            RetrievalFilter {
                query_embedding: remote_query(),
                ..Default::default()
            },
            "rust",
            16,
            16,
        )
        .await
        .unwrap();
    assert!(results
        .iter()
        .any(|r| r.chunk.id == ids[0] && r.method == RetrievalMethod::Hybrid));
    assert!(!results.iter().any(|r| r.chunk.id == ids[2]));
    let hidden = store
        .search_knowledge(
            RetrievalFilter {
                document_ids: Some(vec![]),
                ..Default::default()
            },
            "rust",
            16,
            16,
        )
        .await
        .unwrap();
    assert!(hidden.is_empty());
}

#[test]
fn local_ngrams_compare_overlapping_and_unrelated_text() {
    let original = local_embed("Rust 语义检索和文档索引", LOCAL_DIMS);
    let similar = local_embed("Rust 文档索引与语义搜索", LOCAL_DIMS);
    let unrelated = local_embed("星际飞船维修完成", LOCAL_DIMS);
    assert!(cosine(&original, &similar).unwrap() > 0.0);
    assert!(cosine(&original, &unrelated).unwrap() < 0.1);
}

#[tokio::test]
async fn delete_document_cascades_chunks_vectors_and_jobs() {
    let db = TempDb::new();
    let store = db.open();
    let (doc, ids) = ready(&store, &[chunk(1, "content")]).await;
    vector(&store, &ids[0], [2.0, 0.0, 0.0]).await;
    let job = store
        .enqueue_job(&doc.id, KnowledgeJobKind::Ingest)
        .await
        .unwrap();
    store.delete_document(&doc.id).await.unwrap();
    assert!(store.get_document(&doc.id).await.is_err());
    assert!(store.get_job(&job.id).await.is_err());
    assert_eq!(store.chunk_count(&doc.id).await.unwrap(), 0);
    assert_eq!(store.embedding_stats().await.unwrap().total_vectors, 0);
    assert_eq!(store.pending_job_count().await.unwrap(), 0);
}

async fn fact(store: &Store, id: &str, scope: &str, scope_ref: Option<&str>, text: &str) {
    let now = lumen_core::time::now_iso();
    store
        .insert_memory(MemoryEntry {
            id: id.into(),
            scope: scope.into(),
            scope_ref: scope_ref.map(str::to_owned),
            kind: "fact".into(),
            content: text.into(),
            tags: vec![],
            importance: 0.5,
            source_session_id: None,
            source_message_id: None,
            hit_count: 0,
            last_hit_at: None,
            created_at: now.clone(),
            updated_at: now,
            expires_at: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn links_are_unique_scope_checked_and_supersedes_is_acyclic() {
    let db = TempDb::new();
    let store = db.open();
    fact(&store, "m-1", "global", None, "alpha topic").await;
    fact(&store, "m-2", "global", None, "neighbor detail").await;
    fact(&store, "m-3", "project", Some("other"), "alpha secret").await;
    let first = store
        .link_memories("m-1", "m-2", MemoryLinkKind::Related, 1.0)
        .await
        .unwrap();
    let reversed = store
        .link_memories("m-2", "m-1", MemoryLinkKind::Related, 0.8)
        .await
        .unwrap();
    assert_eq!(first.id, reversed.id);
    assert!(store
        .link_memories("m-1", "m-3", MemoryLinkKind::Related, 1.0)
        .await
        .is_err());
    store
        .link_memories("m-1", "m-2", MemoryLinkKind::Supersedes, 1.0)
        .await
        .unwrap();
    assert!(store
        .link_memories("m-2", "m-1", MemoryLinkKind::Supersedes, 1.0)
        .await
        .is_err());
    let results = store
        .search_memory_hybrid(
            RetrievalFilter {
                include_vector: false,
                ..Default::default()
            },
            "alpha",
            16,
            16,
        )
        .await
        .unwrap();
    assert_eq!(
        results
            .iter()
            .map(|r| r.entry.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m-1", "m-2"]
    );
    store.delete_memory("m-2").await.unwrap();
    assert!(store.links_of("m-1").await.unwrap().is_empty());
}

fn sql_body(source: &str) -> &str {
    source
        .split_once("r#\"")
        .unwrap()
        .1
        .split_once("\"#;")
        .unwrap()
        .0
}

fn migration_from(version: i64) {
    let db = TempDb::new();
    {
        let conn = Connection::open(&db.0).unwrap();
        conn.execute_batch(sql_body(include_str!("../src/schema.rs")))
            .unwrap();
        if version == 2 {
            conn.execute_batch(sql_body(include_str!("../src/migrate_v2.rs")))
                .unwrap();
        }
        conn.pragma_update(None, "user_version", version).unwrap();
    }
    drop(db.open());
    drop(db.open());
    let conn = Connection::open(&db.0).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, lumen_store::schema::SCHEMA_VERSION);
    for table in [
        "memory_links",
        "documents",
        "document_chunks",
        "embeddings",
        "knowledge_jobs",
    ] {
        let found: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert!(found, "missing {table}");
    }
    let v3 = sql_body(include_str!("../src/migrate_v3.rs"));
    conn.execute_batch(v3).unwrap();
    conn.execute_batch(v3).unwrap();
}

#[test]
fn migration_from_v1_is_idempotent() {
    migration_from(1);
}

#[test]
fn migration_from_v2_is_idempotent() {
    migration_from(2);
}
