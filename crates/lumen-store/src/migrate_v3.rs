//! 迁移 v3：记忆语义化与知识库（文档 / 分片 / 向量 / 关系 / 任务）。
//!
//! 由 `lumen-store::schema::migrate` 顺序执行，SQL 需幂等。设计见
//! `docs/features/memory-knowledge.md`。

/// v3 迁移 SQL（C 线实现）。
pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS memory_links (
    id TEXT PRIMARY KEY NOT NULL,
    from_memory_id TEXT NOT NULL REFERENCES memory_entries(id) ON DELETE CASCADE,
    to_memory_id TEXT NOT NULL REFERENCES memory_entries(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('related','supports','supersedes','duplicate')),
    origin TEXT NOT NULL CHECK (origin IN ('manual','auto')),
    weight REAL NOT NULL CHECK (weight BETWEEN 0 AND 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(from_memory_id, to_memory_id, kind),
    CHECK (from_memory_id <> to_memory_id),
    CHECK (kind NOT IN ('related','duplicate') OR from_memory_id < to_memory_id)
);
CREATE INDEX IF NOT EXISTS idx_memory_links_to ON memory_links(to_memory_id, kind);
CREATE INDEX IF NOT EXISTS idx_memory_retrieval ON memory_entries(scope, scope_ref, kind, updated_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_memory_expiry ON memory_entries(expires_at) WHERE expires_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS documents (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 255),
    file_key TEXT UNIQUE,
    format TEXT NOT NULL CHECK (format IN ('md','txt','pdf','docx')),
    source TEXT NOT NULL CHECK (source IN ('upload','workspace_file','pasted_text','web_page')),
    size_bytes INTEGER NOT NULL CHECK (size_bytes > 0),
    content_hash TEXT NOT NULL CHECK (length(content_hash) = 64 AND content_hash NOT GLOB '*[^0-9a-f]*'),
    parser_version TEXT NOT NULL CHECK (length(trim(parser_version)) > 0),
    status TEXT NOT NULL CHECK (status IN ('pending','parsing','embedding','ready','degraded','failed','deleted')),
    total_chunks INTEGER NOT NULL DEFAULT 0 CHECK (total_chunks >= 0),
    indexed_chunks INTEGER NOT NULL DEFAULT 0 CHECK (indexed_chunks BETWEEN 0 AND total_chunks),
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_documents_session ON documents(session_id, status, updated_at DESC, id);
CREATE UNIQUE INDEX IF NOT EXISTS ux_documents_session_hash ON documents(session_id, content_hash, parser_version)
    WHERE session_id IS NOT NULL AND status <> 'deleted';
CREATE UNIQUE INDEX IF NOT EXISTS ux_documents_global_hash ON documents(content_hash, parser_version)
    WHERE session_id IS NULL AND status <> 'deleted';

CREATE TABLE IF NOT EXISTS document_chunks (
    id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 1),
    text TEXT NOT NULL CHECK (length(text) > 0),
    token_estimate INTEGER NOT NULL CHECK (token_estimate BETWEEN 1 AND 384),
    page INTEGER CHECK (page >= 1),
    heading_path TEXT CHECK (json_valid(heading_path)),
    paragraph_start INTEGER NOT NULL CHECK (paragraph_start >= 1),
    paragraph_end INTEGER NOT NULL CHECK (paragraph_end >= paragraph_start),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_document_chunks_ordinal ON document_chunks(document_id, ordinal);
CREATE INDEX IF NOT EXISTS idx_document_chunks_page ON document_chunks(document_id, page, ordinal);

CREATE TABLE IF NOT EXISTS embeddings (
    id INTEGER PRIMARY KEY,
    memory_id TEXT REFERENCES memory_entries(id) ON DELETE CASCADE,
    chunk_id TEXT REFERENCES document_chunks(id) ON DELETE CASCADE,
    block_id TEXT REFERENCES context_blocks(id) ON DELETE CASCADE,
    message_id TEXT REFERENCES messages(id) ON DELETE CASCADE,
    space_key TEXT NOT NULL,
    shard INTEGER NOT NULL CHECK (shard BETWEEN 0 AND 15),
    dims INTEGER NOT NULL CHECK (dims BETWEEN 1 AND 4096),
    vector BLOB NOT NULL CHECK (typeof(vector) = 'blob' AND length(vector) = dims * 4),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK ((memory_id IS NOT NULL) + (chunk_id IS NOT NULL) +
           (block_id IS NOT NULL) + (message_id IS NOT NULL) = 1)
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_memory ON embeddings(memory_id, space_key) WHERE memory_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_chunk ON embeddings(chunk_id, space_key) WHERE chunk_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_block ON embeddings(block_id, space_key) WHERE block_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_embeddings_message ON embeddings(message_id, space_key) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_embeddings_scan ON embeddings(space_key, shard, id);

CREATE TABLE IF NOT EXISTS knowledge_jobs (
    id TEXT PRIMARY KEY NOT NULL,
    job_key TEXT NOT NULL,
    document_id TEXT REFERENCES documents(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('ingest','reindex')),
    target_space TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('queued','running','done','failed','canceled')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    available_at TEXT NOT NULL,
    progress_done INTEGER NOT NULL DEFAULT 0 CHECK (progress_done >= 0),
    progress_total INTEGER CHECK (progress_total >= progress_done),
    cursor TEXT,
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (kind <> 'ingest' OR document_id IS NOT NULL)
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_knowledge_jobs_active ON knowledge_jobs(job_key) WHERE status IN ('queued','running');
CREATE INDEX IF NOT EXISTS idx_knowledge_jobs_claim ON knowledge_jobs(status, available_at, id);
CREATE INDEX IF NOT EXISTS idx_knowledge_jobs_document ON knowledge_jobs(document_id);

CREATE TRIGGER IF NOT EXISTS trg_chunk_count_insert AFTER INSERT ON document_chunks
BEGIN UPDATE documents SET total_chunks = total_chunks + 1 WHERE id = NEW.document_id; END;
CREATE TRIGGER IF NOT EXISTS trg_chunk_count_delete BEFORE DELETE ON document_chunks
BEGIN
    DELETE FROM embeddings WHERE chunk_id = OLD.id;
    UPDATE documents SET total_chunks = total_chunks - 1 WHERE id = OLD.document_id;
END;
CREATE TRIGGER IF NOT EXISTS trg_chunk_embedding_count_insert AFTER INSERT ON embeddings
WHEN NEW.chunk_id IS NOT NULL AND NEW.space_key = 'local-ngram-768'
BEGIN UPDATE documents SET indexed_chunks = indexed_chunks + 1
      WHERE id = (SELECT document_id FROM document_chunks WHERE id = NEW.chunk_id); END;
CREATE TRIGGER IF NOT EXISTS trg_chunk_embedding_count_delete AFTER DELETE ON embeddings
WHEN OLD.chunk_id IS NOT NULL AND OLD.space_key = 'local-ngram-768'
BEGIN UPDATE documents SET indexed_chunks = indexed_chunks - 1
      WHERE id = (SELECT document_id FROM document_chunks WHERE id = OLD.chunk_id); END;

CREATE TRIGGER IF NOT EXISTS trg_memory_embedding_dirty AFTER UPDATE OF content, scope, scope_ref ON memory_entries
WHEN OLD.content IS NOT NEW.content OR OLD.scope IS NOT NEW.scope OR OLD.scope_ref IS NOT NEW.scope_ref
BEGIN DELETE FROM embeddings WHERE memory_id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_memory_links_scope_dirty AFTER UPDATE OF scope, scope_ref ON memory_entries
WHEN OLD.scope IS NOT NEW.scope OR OLD.scope_ref IS NOT NEW.scope_ref
BEGIN DELETE FROM memory_links WHERE from_memory_id = NEW.id OR to_memory_id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_block_embedding_dirty AFTER UPDATE OF summary, title, active ON context_blocks
WHEN OLD.summary IS NOT NEW.summary OR OLD.title IS NOT NEW.title OR OLD.active IS NOT NEW.active
BEGIN DELETE FROM embeddings WHERE block_id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_message_embedding_dirty AFTER UPDATE OF parts, role, status ON messages
WHEN OLD.parts IS NOT NEW.parts OR OLD.role IS NOT NEW.role OR OLD.status IS NOT NEW.status
BEGIN DELETE FROM embeddings WHERE message_id = NEW.id; END;
"#;
