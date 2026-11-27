use std::{path::PathBuf, sync::Arc, time::Duration};

use lumen_agent::knowledge::{BytesOrPath, IngestInput, KnowledgeService};
use lumen_core::{
    config::AppConfig,
    ids,
    models::{
        knowledge::{
            DocumentFormat, DocumentSource, DocumentStatus, KnowledgeJobKind, KnowledgeJobStatus,
            LinkOrigin, NewChunk, NewDocument, RetrievalFilter, LOCAL_DIMS,
        },
        MemoryEntry, ProviderKind, Session,
    },
    time,
};
use lumen_store::{MemoryFilter, Store};

struct Fixture {
    dir: PathBuf,
    config: AppConfig,
    store: Store,
    service: Arc<KnowledgeService>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(ids::prefixed("lumen-knowledge-test"));
        let config = AppConfig::resolve(Some(dir.clone()), None).unwrap();
        let store = Store::open(config.db_path()).unwrap();
        assert_eq!(
            store.get_provider("prov_mock").await.unwrap().kind,
            ProviderKind::Mock
        );
        let service = KnowledgeService::new(store.clone(), config.clone());
        Self {
            dir,
            config,
            store,
            service,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text_input(text: &str) -> IngestInput {
    IngestInput {
        session_id: None,
        title: "离线知识手册".into(),
        format: DocumentFormat::Txt,
        bytes_or_path: BytesOrPath::Bytes(text.as_bytes().to_vec()),
        source_url: None,
        keep_content: false,
    }
}

#[tokio::test]
async fn ingest_text_document_chunks_and_searches() {
    let fx = Fixture::new().await;
    let text = "轨道气象站监测台风路径和近海气压。\n\n观测报告每周汇总一次。";
    let document = fx.service.ingest(text_input(text)).await.unwrap();
    assert_eq!(document.status, DocumentStatus::Ready);
    let hits = fx
        .service
        .search(RetrievalFilter::default(), "台风路径", 5)
        .await
        .unwrap();
    assert_eq!(hits[0].chunk.document_id, document.id);
    assert_eq!(hits[0].chunk.ordinal, 1);
    assert!(hits[0].chunk.text.contains("台风路径"));
    let duplicate = fx.service.ingest(text_input(text)).await.unwrap();
    assert_eq!(document.id, duplicate.id);
    assert_eq!(fx.service.stats().unwrap()["documentCount"], 1);
    assert_eq!(
        std::fs::read_dir(fx.dir.join("knowledge-originals"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn embedding_local_fallback_fills_vectors() {
    let fx = Fixture::new().await;
    let doc = fx
        .store
        .insert_document(NewDocument {
            session_id: None,
            name: "待补向量".into(),
            format: DocumentFormat::Txt,
            source: DocumentSource::Upload,
            size_bytes: 10,
            content_hash: "a".repeat(64),
            parser_version: "test".into(),
        })
        .await
        .unwrap();
    let ids = fx
        .store
        .replace_chunks(
            &doc.id,
            &[NewChunk {
                ordinal: 1,
                text: "离线向量回填".into(),
                token_estimate: 7,
                page: None,
                heading_path: None,
                paragraph_start: 1,
                paragraph_end: 1,
            }],
        )
        .await
        .unwrap();
    fx.store
        .update_document_status(&doc.id, DocumentStatus::Embedding, None)
        .await
        .unwrap();
    assert_eq!(fx.service.embed_pending(8).await.unwrap(), 1);
    assert_eq!(fx.service.embed_pending(8).await.unwrap(), 0);
    let stats = fx.store.embedding_stats().await.unwrap();
    assert_eq!(stats.total_vectors, 1);
    assert_eq!(usize::from(stats.spaces[0].dims), LOCAL_DIMS);
    assert_eq!(
        fx.store.embeddings_for(&ids).await.unwrap()[0].vector.len(),
        LOCAL_DIMS
    );
}

#[tokio::test]
async fn memory_after_turn_creates_memory_and_links() {
    let fx = Fixture::new().await;
    let mut session = Session::new("Mock 离线会话");
    session.provider_id = Some("prov_mock".into());
    let session = fx.store.create_session(session).await.unwrap();
    assert!(fx
        .service
        .after_turn(&session.id, "你好！", "你好！")
        .await
        .unwrap()
        .is_empty());
    let first = fx
        .service
        .after_turn(
            &session.id,
            "我偏好使用 Rust 构建本地命令行工具。",
            "了解。",
        )
        .await
        .unwrap();
    let second = fx
        .service
        .after_turn(
            &session.id,
            "我偏好使用 Rust 构建本地命令行工具并编写自动测试。",
            "了解。",
        )
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_ne!(first, second);
    assert_eq!(
        fx.store
            .list_memory(MemoryFilter::default())
            .await
            .unwrap()
            .len(),
        2
    );
    let links = fx.store.links_of(&first[0]).await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].origin, LinkOrigin::Auto);
    let hits = fx
        .service
        .search_memory(RetrievalFilter::default(), "Rust 命令行", 5)
        .await
        .unwrap();
    assert!(!hits.is_empty());
}

#[tokio::test]
async fn document_delete_cascades() {
    let fx = Fixture::new().await;
    let document = fx
        .service
        .ingest(text_input("数据库快照包含文档和分片。"))
        .await
        .unwrap();
    let chunks = fx.store.chunks_of(&document.id).await.unwrap();
    let job = fx
        .store
        .enqueue_job(&document.id, KnowledgeJobKind::Reindex)
        .await
        .unwrap();
    assert!(!chunks.is_empty());
    assert!(fx.store.embedding_stats().await.unwrap().total_vectors > 0);
    fx.store.delete_document(&document.id).await.unwrap();
    assert!(fx.store.get_job(&job.id).await.is_err());
    assert_eq!(fx.store.chunk_count(&document.id).await.unwrap(), 0);
    assert_eq!(fx.store.embedding_stats().await.unwrap().total_vectors, 0);
}

#[tokio::test]
async fn cleanup_job_removes_expired_memories() {
    let fx = Fixture::new().await;
    let now = time::now_iso();
    for (id, expiry) in [
        ("expired", Some("2000-01-01T00:00:00.000Z".to_owned())),
        ("active", None),
    ] {
        fx.store
            .insert_memory(MemoryEntry {
                id: id.into(),
                scope: "global".into(),
                scope_ref: None,
                kind: "fact".into(),
                content: id.into(),
                tags: Vec::new(),
                importance: 0.5,
                source_session_id: None,
                source_message_id: None,
                hit_count: 0,
                last_hit_at: None,
                created_at: now.clone(),
                updated_at: now.clone(),
                expires_at: expiry,
            })
            .await
            .unwrap();
    }
    let mut settings = fx.store.app_settings().await.unwrap();
    settings.knowledge.retention_days = 0;
    fx.store.save_app_settings(settings.clone()).await.unwrap();
    let job = fx.service.enqueue_cleanup().await.unwrap();
    fx.service.start().await;
    wait_job(&fx.store, &job.id).await;
    assert!(fx.store.get_memory("expired").await.is_ok());
    settings.knowledge.retention_days = 30;
    fx.store.save_app_settings(settings).await.unwrap();
    let job = fx.service.enqueue_cleanup().await.unwrap();
    wait_job(&fx.store, &job.id).await;
    assert!(fx.store.get_memory("expired").await.is_err());
    assert!(fx.store.get_memory("active").await.is_ok());
}

#[tokio::test]
async fn worker_recovers_running_document_after_restart() {
    let fx = Fixture::new().await;
    let text = "重启恢复验证：火星探测器采集地质数据。\n\n".repeat(110);
    let doc = fx.service.ingest(text_input(&text)).await.unwrap();
    assert_eq!(doc.status, DocumentStatus::Pending);
    let jobs = fx.store.claim_jobs(1).await.unwrap();
    assert_eq!(jobs[0].status, KnowledgeJobStatus::Running);
    let reopened = Store::open(fx.config.db_path()).unwrap();
    let next = KnowledgeService::new(reopened.clone(), fx.config.clone());
    next.start().await;
    wait_job(&reopened, &jobs[0].id).await;
    let indexed = reopened.get_document(&doc.id).await.unwrap();
    assert_eq!(indexed.status, DocumentStatus::Ready);
    assert!(indexed.indexed_chunks > 1);
    assert_eq!(indexed.total_chunks, indexed.indexed_chunks);
}

async fn wait_job(store: &Store, id: &str) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let job = store.get_job(id).await.unwrap();
            match job.status {
                KnowledgeJobStatus::Done => return,
                KnowledgeJobStatus::Failed | KnowledgeJobStatus::Canceled => {
                    panic!("知识作业未完成：{job:?}")
                }
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("等待知识作业超时");
}

#[test]
fn service_futures_can_run_on_api_executor() {
    fn assert_send<T: Send>(_: T) {}
    fn assert_service(service: &std::sync::Arc<KnowledgeService>) {
        assert_send(service.start());
        assert_send(service.ingest(text_input("测试")));
        assert_send(service.search(RetrievalFilter::default(), "测试", 1));
        assert_send(service.search_memory(RetrievalFilter::default(), "测试", 1));
        assert_send(service.after_turn("会话", "测试", "测试"));
    }
    let _ = assert_service;
}
