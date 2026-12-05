//! 数据库结构与迁移。

use lumen_core::models::{
    AppSettings, ApprovalMode, MemoryScope, ModelSpec, Persona, Provider, ProviderKind,
};
use lumen_core::{time, Error, Result};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::db::json;

/// 当前 schema 版本。每次新增迁移 +1，并在 `MIGRATIONS` 里追加一条。
pub const SCHEMA_VERSION: i64 = 26;

/// 顺序迁移表：`(目标版本, SQL)`，只会在 `user_version` 小于目标时执行一次。
///
/// 已发布的迁移**不许改号或改写**——只允许在其后追加新条目。
const MIGRATIONS: &[(i64, &str)] = &[
    (1, SCHEMA_V1),
    (2, crate::migrate_v2::SQL),
    (3, crate::migrate_v3::SQL),
    (4, crate::migrate_v4::SQL),
    (5, crate::migrate_v5::SQL),
    (6, crate::migrate_v6::SQL),
    (7, crate::migrate_v7::SQL),
    (8, crate::migrate_v8::SQL),
    (9, crate::migrate_v9::SQL),
    (10, crate::migrate_v10::SQL),
    (11, crate::migrate_v11::SQL),
    (12, crate::migrate_v12::SQL),
    (13, crate::migrate_v13::SQL),
    (14, crate::migrate_v14::SQL),
    (15, crate::migrate_v15::SQL),
    (16, crate::migrate_v16::SQL),
    (17, crate::migrate_v17::SQL),
    (18, crate::migrate_v18::SQL),
    (19, crate::migrate_v19::SQL),
    (20, crate::migrate_v20::SQL),
    (21, crate::migrate_v21::SQL),
    (22, crate::migrate_v22::SQL),
    (23, crate::migrate_v23::SQL),
    (24, crate::migrate_v24::SQL),
    (25, crate::migrate_v25::SQL),
    (26, crate::migrate_v26::SQL),
];

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS settings (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS providers (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL,
    base_url    TEXT NOT NULL,
    api_key     TEXT,
    headers     TEXT NOT NULL DEFAULT '{}',
    enabled     INTEGER NOT NULL DEFAULT 1,
    models      TEXT NOT NULL DEFAULT '[]',
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS personas (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    description     TEXT,
    system_prompt   TEXT NOT NULL,
    avatar          TEXT,
    color           TEXT,
    provider_id     TEXT,
    model_id        TEXT,
    temperature     REAL NOT NULL DEFAULT 0.7,
    top_p           REAL NOT NULL DEFAULT 1.0,
    max_tokens      INTEGER NOT NULL DEFAULT 4096,
    approval        TEXT NOT NULL DEFAULT 'ask',
    allowed_tools   TEXT NOT NULL DEFAULT '[]',
    memory_scope    TEXT NOT NULL DEFAULT 'off',
    time_awareness  INTEGER NOT NULL DEFAULT 1,
    auto_compact    INTEGER NOT NULL DEFAULT 1,
    is_default      INTEGER NOT NULL DEFAULT 0,
    is_builtin      INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id                      TEXT PRIMARY KEY,
    title                   TEXT NOT NULL,
    persona_id              TEXT,
    provider_id             TEXT,
    model_id                TEXT,
    system_prompt_override  TEXT,
    workspace_dir           TEXT,
    status                  TEXT NOT NULL DEFAULT 'active',
    pinned                  INTEGER NOT NULL DEFAULT 0,
    parent_session_id       TEXT,
    forked_from_seq         INTEGER,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL,
    last_message_at         TEXT,
    meta                    TEXT NOT NULL DEFAULT 'null'
);
CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_status ON sessions(status);

CREATE TABLE IF NOT EXISTS messages (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq             INTEGER NOT NULL,
    role            TEXT NOT NULL,
    parts           TEXT NOT NULL DEFAULT '[]',
    tool_calls      TEXT NOT NULL DEFAULT '[]',
    tool_call_id    TEXT,
    name            TEXT,
    status          TEXT NOT NULL DEFAULT 'complete',
    model           TEXT,
    usage           TEXT,
    error           TEXT,
    folded_block_id TEXT,
    token_estimate  INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    meta            TEXT NOT NULL DEFAULT 'null',
    UNIQUE(session_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_messages_session_seq ON messages(session_id, seq);
CREATE INDEX IF NOT EXISTS idx_messages_folded ON messages(session_id, folded_block_id);

CREATE TABLE IF NOT EXISTS context_blocks (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ordinal         INTEGER NOT NULL,
    level           INTEGER NOT NULL DEFAULT 1,
    title           TEXT NOT NULL,
    summary         TEXT NOT NULL,
    start_seq       INTEGER NOT NULL,
    end_seq         INTEGER NOT NULL,
    token_estimate  INTEGER NOT NULL DEFAULT 0,
    source_count    INTEGER NOT NULL DEFAULT 0,
    parent_block_id TEXT,
    active          INTEGER NOT NULL DEFAULT 1,
    origin          TEXT NOT NULL DEFAULT 'auto',
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE(session_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_blocks_session ON context_blocks(session_id, ordinal);

CREATE TABLE IF NOT EXISTS memory_entries (
    id                  TEXT PRIMARY KEY,
    scope               TEXT NOT NULL,
    scope_ref           TEXT,
    kind                TEXT NOT NULL,
    content             TEXT NOT NULL,
    tags                TEXT NOT NULL DEFAULT '[]',
    importance          REAL NOT NULL DEFAULT 0.5,
    source_session_id   TEXT,
    source_message_id   TEXT,
    hit_count           INTEGER NOT NULL DEFAULT 0,
    last_hit_at         TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    expires_at          TEXT
);
CREATE INDEX IF NOT EXISTS idx_memory_scope ON memory_entries(scope, scope_ref);
CREATE INDEX IF NOT EXISTS idx_memory_updated ON memory_entries(updated_at DESC);

CREATE TABLE IF NOT EXISTS todos (
    id          TEXT PRIMARY KEY,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    content     TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'pending',
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_todos_session ON todos(session_id, position);

CREATE TABLE IF NOT EXISTS usage_events (
    id                  TEXT PRIMARY KEY,
    session_id          TEXT NOT NULL,
    message_id          TEXT,
    provider_id         TEXT NOT NULL,
    model_id            TEXT NOT NULL,
    prompt_tokens       INTEGER NOT NULL DEFAULT 0,
    cached_tokens       INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens  INTEGER NOT NULL DEFAULT 0,
    completion_tokens   INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens    INTEGER NOT NULL DEFAULT 0,
    cost_usd            REAL NOT NULL DEFAULT 0,
    ttft_ms             INTEGER,
    duration_ms         INTEGER,
    tokens_per_sec      REAL,
    created_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_usage_session ON usage_events(session_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_usage_created ON usage_events(created_at DESC);

CREATE TABLE IF NOT EXISTS tool_call_log (
    id          TEXT PRIMARY KEY,
    session_id  TEXT NOT NULL,
    message_id  TEXT,
    call_id     TEXT NOT NULL,
    name        TEXT NOT NULL,
    args        TEXT NOT NULL DEFAULT '{}',
    result      TEXT,
    is_error    INTEGER NOT NULL DEFAULT 0,
    status      TEXT NOT NULL DEFAULT 'running',
    started_at  TEXT NOT NULL,
    finished_at TEXT,
    duration_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_tool_log_session ON tool_call_log(session_id, started_at DESC);

CREATE TABLE IF NOT EXISTS plugins (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    version         TEXT NOT NULL,
    description     TEXT,
    path            TEXT NOT NULL,
    enabled         INTEGER NOT NULL DEFAULT 1,
    kind            TEXT NOT NULL DEFAULT 'wasm',
    manifest        TEXT NOT NULL DEFAULT '{}',
    status          TEXT NOT NULL DEFAULT 'loaded',
    last_error      TEXT,
    installed_at    TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS plugin_kv (
    plugin_id   TEXT NOT NULL,
    key         TEXT NOT NULL,
    value       TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (plugin_id, key)
);
"#;

pub fn migrate(conn: &Connection) -> Result<()> {
    let mut version = read_version(conn)?;
    for (target, sql) in MIGRATIONS {
        if version >= *target {
            continue;
        }
        // 拿到写锁再读版本：另一个连接可能已经迁移。
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .map_err(|e| Error::internal(format!("开启迁移事务 v{target} 失败: {e}")))?;
        version = read_version(&tx)?;
        if version < *target {
            tx.execute_batch(sql)
                .map_err(|e| Error::internal(format!("执行 schema 迁移 v{target} 失败: {e}")))?;
            tx.pragma_update(None, "user_version", *target)
                .map_err(|e| Error::internal(format!("写入 schema 版本 v{target} 失败: {e}")))?;
            version = *target;
            tracing::info!(version = target, "schema 迁移完成");
        }
        tx.commit()
            .map_err(|e| Error::internal(format!("提交迁移 v{target} 失败: {e}")))?;
    }
    Ok(())
}

fn read_version(conn: &Connection) -> Result<i64> {
    let version = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| Error::internal(format!("读取 schema 版本失败: {e}")))?;
    if version > SCHEMA_VERSION {
        return Err(Error::config(format!(
            "数据库 schema 版本 {version} 高于当前程序支持的 {SCHEMA_VERSION}；请升级 Lumen，或用升级前的备份恢复数据库"
        )));
    }
    Ok(version)
}

/// 首次启动填充：Mock 提供商 + 默认人设 + 默认设置。
pub fn seed_defaults(conn: &mut Connection) -> Result<()> {
    let now = time::now_iso();

    let provider_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM providers", [], |r| r.get(0))
        .map_err(|e| Error::internal(e.to_string()))?;
    if provider_count == 0 {
        let provider = Provider {
            id: "prov_mock".into(),
            name: "Lumen Mock".into(),
            kind: ProviderKind::Mock,
            base_url: "mock://local".into(),
            api_key: None,
            headers: Default::default(),
            enabled: true,
            models: vec![ModelSpec {
                id: "lumen-mock".into(),
                display_name: "Lumen Mock 1.0".into(),
                context_window: 32_768,
                max_output: 4096,
                supports_tools: true,
                supports_vision: true,
                supports_cache: true,
                reasoning: true,
                stream_usage: true,
                modality: lumen_core::models::ModelModality::Chat,
                ..Default::default()
            }],
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        crate::providers::insert_provider(conn, &provider)?;
    }

    let persona_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM personas", [], |r| r.get(0))
        .map_err(|e| Error::internal(e.to_string()))?;
    if persona_count == 0 {
        let mut persona = Persona::builtin_default();
        persona.created_at = now.clone();
        persona.updated_at = now.clone();
        crate::personas::insert_persona(conn, &persona)?;
    }

    let settings_exists: i64 = conn
        .query_row("SELECT COUNT(*) FROM settings WHERE key = 'app'", [], |r| {
            r.get(0)
        })
        .map_err(|e| Error::internal(e.to_string()))?;
    if settings_exists == 0 {
        let settings = AppSettings {
            default_provider_id: Some("prov_mock".into()),
            default_model_id: Some("lumen-mock".into()),
            default_persona_id: Some("persona_default".into()),
            ..Default::default()
        };
        conn.execute(
            "INSERT INTO settings(key, value, updated_at) VALUES ('app', ?1, ?2)",
            params![json(&settings), now],
        )
        .map_err(|e| Error::internal(e.to_string()))?;
        // 人设的默认审批模式保持 ask，首次使用即可体验审批流程。
        let _ = ApprovalMode::Ask;
        let _ = MemoryScope::Global;
    }
    Ok(())
}
