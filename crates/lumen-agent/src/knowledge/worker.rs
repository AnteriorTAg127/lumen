use std::{sync::Arc, time::Duration};

use lumen_core::{
    models::{
        knowledge::{
            local_embed, Document, DocumentStatus, KnowledgeJob, KnowledgeJobKind,
            KnowledgeJobStatus, LOCAL_DIMS, LOCAL_SPACE,
        },
        KnowledgeSettings,
    },
    time, Error, Result,
};
use tokio::time::{interval, MissedTickBehavior};

use super::{database_error, ingest::parse_and_chunk, vector_bytes, KnowledgeService};

const CLEANUP: &str = "lumen-maintenance-expired-memory";
const RETRIES: [i64; 3] = [1, 5, 30];

impl KnowledgeService {
    /// 每个实例应由 API 状态持有一份服务，首次启动回收上一进程留下的运行任务。
    pub async fn start(self: &Arc<Self>) {
        let mut started = self.started.lock().await;
        if *started {
            return;
        }
        let _dispatch = self.dispatch.lock().await;
        if let Err(err) = self
            .store
            .call(|conn| {
                conn.execute(
                    "UPDATE knowledge_jobs SET status='queued', available_at=?1, updated_at=?1,
                attempts=max(0, attempts-1) WHERE status='running'",
                    [time::now_iso()],
                )
                .map_err(database_error)?;
                Ok(())
            })
            .await
        {
            tracing::error!(error=%err, "恢复知识任务失败");
            return;
        }
        *started = true;
        let weak = Arc::downgrade(self);
        let wake = self.wake.clone();
        tokio::spawn(async move {
            let mut poll = interval(Duration::from_millis(250));
            let mut cleanup = interval(Duration::from_secs(3600));
            poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
            cleanup.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                let cleanup_due = tokio::select! {
                    _ = poll.tick() => false,
                    _ = wake.notified() => false,
                    _ = cleanup.tick() => true,
                };
                let Some(service) = weak.upgrade() else {
                    break;
                };
                if cleanup_due {
                    if let Err(err) = service.enqueue_cleanup().await {
                        tracing::warn!(error=%err, "安排知识库清理失败");
                    }
                }
                let jobs = {
                    let _dispatch = service.dispatch.lock().await;
                    service.store.claim_jobs(4).await
                };
                match jobs {
                    Ok(jobs) => {
                        for job in jobs {
                            if let Err(err) = service.run_job(job).await {
                                tracing::warn!(error=%err, "保存知识任务执行结果失败");
                            }
                        }
                    }
                    Err(err) => tracing::warn!(error=%err, "领取知识任务失败"),
                }
            }
        });
    }

    pub async fn enqueue_cleanup(&self) -> Result<KnowledgeJob> {
        let document: Option<&'static str> = None;
        let job = self
            .store
            .enqueue_job_in_space(document, KnowledgeJobKind::Reindex, CLEANUP)
            .await?;
        self.wake.notify_one();
        Ok(job)
    }

    pub(super) async fn claim_ingest(&self, document: &str) -> Result<Option<KnowledgeJob>> {
        let document = document.to_owned();
        let id = self.store.call(move |conn| {
            let mut stmt = conn.prepare("UPDATE knowledge_jobs SET status='running',attempts=attempts+1,updated_at=?1
                WHERE id=(SELECT id FROM knowledge_jobs WHERE document_id=?2 AND kind='ingest'
                AND status='queued' AND available_at<=?1 ORDER BY id LIMIT 1) RETURNING id")
                .map_err(database_error)?;
            let now = time::now_iso();
            let mut rows = stmt.query([now, document]).map_err(database_error)?;
            let id: Option<String> = rows.next().map_err(database_error)?
                .map(|row| row.get(0)).transpose().map_err(database_error)?;
            Ok(id)
        }).await?;
        match id {
            Some(id) => Ok(Some(self.store.get_job(&id).await?)),
            None => Ok(None),
        }
    }

    pub(super) async fn run_job(&self, job: KnowledgeJob) -> Result<()> {
        let result = self.process(job.clone()).await;
        match result {
            Ok(()) => {
                self.store
                    .finish_job(&job.id, KnowledgeJobStatus::Done, None)
                    .await?;
            }
            Err(error) => {
                // 删除级联或软删取消后，不再重试，更不会重新创建文档。
                match self.store.get_job(&job.id).await {
                    Ok(current) if current.status == KnowledgeJobStatus::Running => {}
                    Ok(_) | Err(Error::NotFound(_)) => return Ok(()),
                    Err(err) => return Err(err),
                }
                let reason = error.to_string();
                let retry = !matches!(
                    error,
                    Error::BadRequest(_) | Error::NotFound(_) | Error::Conflict(_)
                );
                if let Some(delay) = retry
                    .then(|| RETRIES.get(job.attempts.saturating_sub(1) as usize))
                    .flatten()
                {
                    let id = job.id;
                    let now = time::now_iso();
                    let available = (chrono::Utc::now() + chrono::Duration::seconds(*delay))
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    self.store.call(move |conn| {
                        conn.execute("UPDATE knowledge_jobs SET status='queued',available_at=?1,updated_at=?2,error_message=?3
                            WHERE id=?4 AND status='running'", [available, now, reason, id]).map_err(database_error)?;
                        Ok(())
                    }).await?;
                } else {
                    if let Some(id) = &job.document_id {
                        if let Err(err) = self
                            .store
                            .update_document_status(id, DocumentStatus::Failed, Some(&reason))
                            .await
                        {
                            if matches!(err, Error::NotFound(_) | Error::Conflict(_)) {
                                return Ok(());
                            }
                            return Err(err);
                        }
                        self.discard_staged_source(id).await?;
                    }
                    self.store
                        .finish_job(&job.id, KnowledgeJobStatus::Failed, Some(&reason))
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn process(&self, job: KnowledgeJob) -> Result<()> {
        let settings = self.store.app_settings().await?.knowledge;
        if job.target_space == CLEANUP && job.document_id.is_none() {
            if settings.retention_days != 0 {
                while self.store.delete_expired_memories(500).await? == 500 {
                    tokio::task::yield_now().await;
                }
                self.sweep_originals().await?;
            }
            return Ok(());
        }
        let id = job
            .document_id
            .as_deref()
            .ok_or_else(|| Error::bad_request("知识任务缺少文档"))?;
        let doc = self.store.get_document(id).await?;
        let mut chunks = self.store.chunks_of(id).await?;
        if chunks.is_empty() {
            self.parse_phase(&doc, &settings).await?;
            chunks = self.store.chunks_of(id).await?;
        }
        self.store
            .update_document_status(id, DocumentStatus::Embedding, None)
            .await?;
        self.progress(&job, 0, chunks.len()).await?;
        let pairs: Vec<_> = chunks
            .iter()
            .map(|chunk| (chunk.id.clone(), chunk.text.clone()))
            .collect();
        let (local, remote_ok) = self.embed_chunks(&pairs, &settings).await?;
        self.progress(&job, local, chunks.len()).await?;
        let degraded = if local < chunks.len() {
            Some("部分分片没有可向量化字符，保留关键词检索")
        } else if !remote_ok {
            Some("远程嵌入未完成，已可离线检索")
        } else {
            None
        };
        let status = if degraded.is_some() {
            DocumentStatus::Degraded
        } else {
            DocumentStatus::Ready
        };
        self.store
            .update_document_status(id, status, degraded)
            .await?;
        self.discard_staged_source(id).await?;
        Ok(())
    }

    async fn parse_phase(&self, doc: &Document, settings: &KnowledgeSettings) -> Result<()> {
        self.store
            .update_document_status(&doc.id, DocumentStatus::Parsing, None)
            .await?;
        let key = self
            .original_key(&doc.id)
            .await?
            .ok_or_else(|| Error::bad_request("文档缺少可解析原件"))?;
        if !valid_key(&key) {
            return Err(Error::bad_request("文档原件标识无效"));
        }
        let path = self.originals.join(key);
        let copy = doc.clone();
        let settings = settings.clone();
        let chunks = tokio::task::spawn_blocking(move || parse_and_chunk(&copy, &path, &settings))
            .await
            .map_err(|_| Error::internal("文档解析任务异常结束"))??;
        self.store.replace_chunks(&doc.id, &chunks).await?;
        Ok(())
    }

    async fn original_key(&self, id: &str) -> Result<Option<String>> {
        let id = id.to_owned();
        self.store
            .call(move |conn| {
                let mut stmt = conn
                    .prepare("SELECT file_key FROM documents WHERE id=?1")
                    .map_err(database_error)?;
                let mut rows = stmt.query([id]).map_err(database_error)?;
                match rows.next().map_err(database_error)? {
                    Some(row) => row.get(0).map_err(database_error),
                    None => Ok(None),
                }
            })
            .await
    }

    async fn discard_staged_source(&self, id: &str) -> Result<()> {
        if let Some(key) = self.original_key(id).await? {
            if valid_key(&key) && key.ends_with(".tmp") {
                self.remove_original(self.originals.join(key)).await;
            }
        }
        Ok(())
    }

    async fn sweep_originals(&self) -> Result<()> {
        let live = self.store.call(|conn| {
            let mut stmt = conn.prepare("SELECT file_key FROM documents WHERE file_key IS NOT NULL
                AND status<>'deleted' AND (file_key LIKE '%.keep' OR status IN ('pending','parsing','embedding'))").map_err(database_error)?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(database_error)?;
            rows.collect::<std::result::Result<std::collections::HashSet<_>, _>>().map_err(database_error)
        }).await?;
        let dir = self.originals.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let files = match std::fs::read_dir(dir) {
                Ok(files) => files,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(err) => return Err(err.into()),
            };
            for file in files {
                let file = file?;
                let key = file.file_name();
                let Some(key) = key.to_str() else {
                    continue;
                };
                // 为尚未提交文档元数据的上传保留宽限期。
                if valid_key(key)
                    && !live.contains(key)
                    && file.file_type()?.is_file()
                    && file
                        .metadata()?
                        .modified()?
                        .elapsed()
                        .is_ok_and(|age| age >= Duration::from_secs(3600))
                {
                    match std::fs::remove_file(file.path()) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::internal("文档原件清理任务异常结束"))??;
        Ok(())
    }

    async fn progress(&self, job: &KnowledgeJob, done: usize, total: usize) -> Result<()> {
        let id = job.id.clone();
        self.store.call(move |conn| {
            conn.execute("UPDATE knowledge_jobs SET progress_done=?1,progress_total=?2 WHERE id=?3 AND status='running'", (done as i64, total as i64, id)).map_err(database_error)?;
            Ok(())
        }).await
    }

    pub async fn embed_pending(&self, limit: usize) -> Result<usize> {
        let settings = self.store.app_settings().await?.knowledge;
        let pending = self.store.missing_embeddings(limit.min(256) as i64).await?;
        let (written, _) = self.embed_chunks(&pending, &settings).await?;
        Ok(written)
    }

    async fn embed_chunks(
        &self,
        chunks: &[(String, String)],
        settings: &KnowledgeSettings,
    ) -> Result<(usize, bool)> {
        let mut written = 0;
        for (id, text) in chunks {
            let local = local_embed(text, LOCAL_DIMS);
            if local.iter().any(|&value| value != 0.0) {
                match self
                    .store
                    .put_embedding(id, LOCAL_SPACE, LOCAL_DIMS as u16, &vector_bytes(&local))
                    .await
                {
                    Ok(()) => written += 1,
                    Err(Error::NotFound(_)) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        let Some(remote) = self.remote_target(settings, "documents").await else {
            return Ok((written, true));
        };
        // Store 将每块限制在 384 token；每 20 条必然小于 8000 token。
        for batch in chunks.chunks(20) {
            let texts: Vec<_> = batch.iter().map(|(_, text)| text.clone()).collect();
            let Some(vectors) = remote
                .embed(
                    &texts,
                    lumen_llm::embedding::EmbedPurpose::Passage,
                    Duration::from_secs(10),
                )
                .await
            else {
                return Ok((written, false));
            };
            for ((id, _), vector) in batch.iter().zip(vectors) {
                match self
                    .store
                    .put_embedding(
                        id,
                        &remote.space,
                        remote.dims as u16,
                        &vector_bytes(&vector),
                    )
                    .await
                {
                    Ok(()) | Err(Error::NotFound(_)) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        Ok((written, true))
    }
}

fn valid_key(key: &str) -> bool {
    key.split_once('.').is_some_and(|(id, suffix)| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
            && matches!(suffix, "tmp" | "keep")
    })
}
