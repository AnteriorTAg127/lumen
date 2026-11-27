use std::time::Duration;

use lumen_core::{
    ids,
    models::{
        knowledge::{
            local_embed, QueryEmbedding, RetrievalFilter, RetrievedChunk, LOCAL_DIMS, LOCAL_SPACE,
        },
        KnowledgeSettings, MemoryEntry, MemoryHit, MemoryScope, Persona, Provider, ProviderKind,
    },
    time, Error, Result,
};
use lumen_llm::embedding::{embed_with_options, EmbedPurpose, EmbedTarget};
use lumen_store::embeddings::cosine;

use super::{database_error, digest::sha256, vector_bytes, KnowledgeService};

static REMOTE_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub(super) struct RemoteEmbedding {
    provider: Provider,
    model: String,
    pub(super) space: String,
    pub(super) dims: usize,
}

impl RemoteEmbedding {
    pub(super) async fn embed(
        &self,
        texts: &[String],
        purpose: EmbedPurpose,
        deadline: Duration,
    ) -> Option<Vec<Vec<f32>>> {
        let target = EmbedTarget::Remote {
            provider: self.provider.clone(),
            model: self.model.clone(),
        };
        let slot = REMOTE_SLOTS.try_acquire().ok()?;
        let texts = texts.to_vec();
        let dims = self.dims;
        let runtime = tokio::runtime::Handle::current();
        // Gemini 的批处理 future 借用文本迭代器，隔离后让 API handler 保持 Send。
        let (mut send, receive) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("lumen-remote-embedding".into())
            .spawn(move || {
                let _slot = slot;
                let values = runtime.block_on(async {
                    tokio::select! {
                        result = tokio::time::timeout(deadline, embed_with_options(target, &texts, purpose, Some(dims))) => result.ok().and_then(Result::ok),
                        _ = send.closed() => None,
                    }
                });
                let _ = send.send(values);
            })
            .ok()?;
        receive.await.ok().flatten()
    }
}

impl KnowledgeService {
    pub(super) async fn remote_target(
        &self,
        settings: &KnowledgeSettings,
        source: &str,
    ) -> Option<RemoteEmbedding> {
        if !settings.remote_embed || !(1..=4096).contains(&settings.embed_dims) {
            return None;
        }
        // 设置中的隐私开关涵盖文档；其他来源须由部署者单独授权。
        if let Ok(sources) = std::env::var("LUMEN_EMBEDDING_REMOTE_SOURCES") {
            if !sources.split(',').any(|value| value.trim() == source) {
                return None;
            }
        } else if source != "documents" {
            return None;
        }
        let provider_id = settings
            .embed_provider_id
            .clone()
            .or_else(|| std::env::var("LUMEN_EMBEDDING_PROVIDER_ID").ok())?;
        let model = settings
            .embed_model_id
            .clone()
            .or_else(|| std::env::var("LUMEN_EMBEDDING_MODEL_ID").ok())?;
        let provider = self.store.get_provider(provider_id.trim()).await.ok()?;
        if !provider.enabled
            || !matches!(provider.kind, ProviderKind::OpenAi | ProviderKind::Gemini)
            || model.trim().is_empty()
        {
            return None;
        }
        let model = if provider.kind == ProviderKind::Gemini {
            model
                .trim()
                .strip_prefix("models/")
                .unwrap_or(model.trim())
                .to_owned()
        } else {
            model.trim().to_owned()
        };
        let dims = settings.embed_dims as usize;
        let key = serde_json::json!([
            provider.id,
            provider.kind,
            provider.base_url.trim_end_matches('/'),
            model,
            dims
        ]);
        let space = format!("remote-{}", sha256(key.to_string().as_bytes()));
        Some(RemoteEmbedding {
            provider,
            model,
            space,
            dims,
        })
    }

    async fn query_embedding(&self, query: &str, source: &str) -> Result<Option<QueryEmbedding>> {
        let settings = self.store.app_settings().await?.knowledge;
        let Some(remote) = self.remote_target(&settings, source).await else {
            return Ok(None);
        };
        let texts = [query.chars().take(500).collect::<String>()];
        let Some(mut values) = remote
            .embed(&texts, EmbedPurpose::Query, Duration::from_millis(500))
            .await
        else {
            return Ok(None);
        };
        Ok(values.pop().map(|vector| QueryEmbedding {
            space_key: remote.space,
            vector,
        }))
    }

    pub async fn search(
        &self,
        mut filter: RetrievalFilter,
        query: &str,
        top_k: usize,
    ) -> Result<Vec<RetrievedChunk>> {
        let query = query.trim();
        if top_k == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        filter.limit = top_k.min(50);
        filter.query_embedding = if filter.include_vector {
            self.query_embedding(query, "documents").await?
        } else {
            None
        };
        self.store.search_knowledge(filter, query, 60, 60).await
    }

    pub async fn search_memory(
        &self,
        mut filter: RetrievalFilter,
        query: &str,
        top_k: usize,
    ) -> Result<Vec<MemoryHit>> {
        let query = query.trim();
        if top_k == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        let settings = self.store.app_settings().await?;
        if !settings.memory_enabled {
            return Ok(Vec::new());
        }
        filter.limit = top_k.min(50);
        filter.query_embedding = if filter.include_vector {
            self.query_embedding(query, "memory").await?
        } else {
            None
        };
        self.store.search_memory_hybrid(filter, query, 60, 60).await
    }

    /// 基于用户明确表达的稳定事实进行离线抽取，不把助手独立陈述当成用户资料。
    pub async fn after_turn(
        &self,
        session_id: &str,
        user_text: &str,
        assistant_text: &str,
    ) -> Result<Vec<String>> {
        let settings = self.store.app_settings().await?;
        if !settings.memory_enabled || !settings.memory_auto_extract {
            return Ok(Vec::new());
        }
        let session = self.store.get_session(session_id).await?;
        let persona = match session
            .persona_id
            .as_ref()
            .or(settings.default_persona_id.as_ref())
        {
            Some(id) => self.store.get_persona(id).await?,
            None => Persona::builtin_default(),
        };
        let (scope, scope_ref) = match persona.memory_scope {
            MemoryScope::Off => return Ok(Vec::new()),
            MemoryScope::Session => ("session", Some(session_id.to_owned())),
            MemoryScope::Global => ("global", None),
        };
        let mut ids = Vec::new();
        for (kind, text) in extract_facts(user_text, assistant_text) {
            let now = time::now_iso();
            let entry = self
                .store
                .upsert_memory_by_content(MemoryEntry {
                    id: lumen_core::ids::new_id(),
                    scope: scope.to_owned(),
                    scope_ref: scope_ref.clone(),
                    kind: kind.to_owned(),
                    content: text,
                    tags: vec!["自动抽取".into()],
                    importance: 0.7,
                    source_session_id: Some(session_id.to_owned()),
                    source_message_id: None,
                    hit_count: 0,
                    last_hit_at: None,
                    created_at: now.clone(),
                    updated_at: now,
                    expires_at: None,
                })
                .await?;
            self.index_memory(&entry, &settings.knowledge).await?;
            if settings.knowledge.auto_link_memory {
                self.reconcile_memory_links(&entry.id).await?;
            }
            if !ids.contains(&entry.id) {
                ids.push(entry.id);
            }
        }
        Ok(ids)
    }

    async fn index_memory(&self, entry: &MemoryEntry, settings: &KnowledgeSettings) -> Result<()> {
        let text: String = entry.content.chars().take(1000).collect();
        let vector = local_embed(&text, LOCAL_DIMS);
        if vector.iter().any(|&value| value != 0.0) {
            self.store
                .put_memory_embedding(
                    &entry.id,
                    LOCAL_SPACE,
                    LOCAL_DIMS as u16,
                    &vector_bytes(&vector),
                )
                .await?;
        }
        if let Some(remote) = self.remote_target(settings, "memory").await {
            if let Some(values) = remote
                .embed(&[text], EmbedPurpose::Passage, Duration::from_secs(10))
                .await
            {
                if let Some(vector) = values.first() {
                    self.store
                        .put_memory_embedding(
                            &entry.id,
                            &remote.space,
                            remote.dims as u16,
                            &vector_bytes(vector),
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }

    pub async fn reconcile_memory_links(&self, memory_id: &str) -> Result<()> {
        let settings = self.store.app_settings().await?;
        if !settings.memory_enabled || !settings.knowledge.auto_link_memory {
            return Ok(());
        }
        let memory = self.store.get_memory(memory_id).await?;
        let root = memory.id.clone();
        // 检索同域、同类型且仍有效的近邻；在阻塞线程计算向量，不保留连接锁。
        let candidates = self.store.call(move |conn| {
            let mut stmt = conn.prepare("SELECT b.id, substr(b.content,1,1000) FROM memory_entries a JOIN memory_entries b
                ON a.scope=b.scope AND (a.scope='global' OR a.scope_ref IS b.scope_ref) AND a.kind=b.kind
                WHERE a.id=?1 AND a.id<>b.id AND a.scope IN ('global','session','project')
                AND (a.expires_at IS NULL OR julianday(a.expires_at)>julianday('now'))
                AND (b.expires_at IS NULL OR julianday(b.expires_at)>julianday('now'))
                ORDER BY b.updated_at DESC, b.id LIMIT 256").map_err(database_error)?;
            let rows = stmt.query_map([root], |row| Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?))).map_err(database_error)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(database_error)
        }).await?;
        let id = memory.id;
        let near = tokio::task::spawn_blocking(move || {
            let body: String = memory.content.chars().take(1000).collect();
            let query = local_embed(&body, LOCAL_DIMS);
            let mut ranked: Vec<_> = candidates
                .into_iter()
                .filter_map(|(id, text)| {
                    let score = cosine(&query, &local_embed(&text, LOCAL_DIMS))?;
                    (score >= 0.42 && body != text).then_some((id, score))
                })
                .collect();
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            ranked.truncate(3);
            ranked
        })
        .await
        .map_err(|_| Error::internal("计算记忆近邻失败"))?;
        self.store.call_mut(move |conn| {
            let tx = conn.transaction().map_err(database_error)?;
            let now = time::now_iso();
            for (other, score) in near {
                let (from, to) = if id < other { (&id, &other) } else { (&other, &id) };
                // 两端在写入事务中复核，不覆盖人工关系，也不复活过期记忆。
                tx.execute("INSERT INTO memory_links(id,from_memory_id,to_memory_id,kind,origin,weight,created_at,updated_at)
                    SELECT ?1,a.id,b.id,'related','auto',?2,?3,?3 FROM memory_entries a JOIN memory_entries b
                    ON a.scope=b.scope AND (a.scope='global' OR a.scope_ref IS b.scope_ref) AND a.kind=b.kind
                    WHERE a.id=?4 AND b.id=?5 AND a.scope IN ('global','session','project')
                    AND (a.expires_at IS NULL OR julianday(a.expires_at)>julianday(?3))
                    AND (b.expires_at IS NULL OR julianday(b.expires_at)>julianday(?3))
                    ON CONFLICT(from_memory_id,to_memory_id,kind) DO NOTHING",
                    (ids::prefixed("link"), score, &now, from, to)).map_err(database_error)?;
            }
            tx.commit().map_err(database_error)
        }).await
    }
}

fn extract_facts(user_text: &str, assistant_text: &str) -> Vec<(&'static str, String)> {
    let mut facts = Vec::new();
    for sentence in user_text
        .split(['。', '！', '？', '!', '?', '\n', '；', ';'])
        .take(128)
    {
        let sentence = sentence.trim().trim_start_matches(['-', '*', ' ']);
        let lower = sentence.to_ascii_lowercase();
        let kind = if [
            "我喜欢",
            "我不喜欢",
            "我偏好",
            "我更喜欢",
            "我习惯",
            "我一般",
            "以后请",
            "以后都",
            "今后请",
            "始终",
            "请一直",
            "i prefer",
            "i like",
            "please always",
            "from now on",
        ]
        .iter()
        .any(|marker| lower.starts_with(marker))
        {
            "preference"
        } else if [
            "我的目标",
            "我的长期",
            "我的计划",
            "我长期",
            "我计划",
            "我打算",
            "my goal",
            "i plan to",
        ]
        .iter()
        .any(|marker| lower.starts_with(marker))
        {
            "task"
        } else if [
            "我叫",
            "我的名字",
            "我是",
            "我的职业",
            "我在",
            "my name is",
            "i work as",
        ]
        .iter()
        .any(|marker| lower.starts_with(marker))
            || ["请记住", "记住：", "记住:", "remember that"]
                .iter()
                .any(|marker| lower.starts_with(marker))
        {
            "fact"
        } else {
            continue;
        };
        let text = sentence.chars().take(320).collect::<String>();
        if text.chars().count() >= 5 && !facts.iter().any(|(_, saved)| *saved == text) {
            facts.push((kind, text));
        }
        if facts.len() == 3 {
            break;
        }
    }
    // 只在用户明确确认上文方案时，接受助手的显式方案行；不保存整条回答。
    if facts.is_empty()
        && matches!(
            user_text.trim().trim_end_matches(['。', '！', '!']),
            "按这个长期方案执行" | "确认，记住这个决定"
        )
    {
        if let Some(text) = assistant_text
            .lines()
            .find_map(|line| line.trim().strip_prefix("方案："))
        {
            let text = text.trim().chars().take(320).collect::<String>();
            if !text.is_empty() {
                facts.push(("decision", text));
            }
        }
    }
    facts
}
