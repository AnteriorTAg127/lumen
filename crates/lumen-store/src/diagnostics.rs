//! 运行诊断：一次查询拿到各表规模与"卡住的东西"。
//!
//! 目的是让运维（和 CI 里的 smoke）用**一个**端点判断实例是否健康：
//! 有没有处理不完的任务、悬挂的尝试、跑不完的 trace、没被消费的审批。

use serde::Serialize;

use lumen_core::Result;

use crate::Store;

/// 各表规模与未收尾计数。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsCounters {
    pub sessions: i64,
    pub messages: i64,
    pub context_blocks: i64,
    pub memories: i64,
    pub documents: i64,
    pub chunks: i64,
    pub embeddings: i64,
    pub plugins: i64,
    pub traces: i64,
    /// `status = 'running'` 的 trace（正常情况下应为 0）。
    pub traces_running: i64,
    /// 未结算（`settled_at IS NULL`）的 LLM 尝试。
    pub attempts_open: i64,
    /// 待处理的知识库任务。
    pub jobs_pending: i64,
    /// 处于 open 的提供商熔断。
    pub health_open: i64,
    /// 已归档但仍有活跃回合的会话数（诊断用，正常为 0）。
    pub sessions_archived_active: i64,
    /// 存储在 `messages` 里的最大 seq（用来判断是否有空会话）。
    pub max_message_seq: i64,
    pub schema_version: i64,
}

impl Store {
    /// 采集一次计数器快照。
    pub async fn diagnostics_counters(&self) -> Result<DiagnosticsCounters> {
        self.call(|conn| {
            let one = |sql: &str| -> rusqlite::Result<i64> {
                conn.query_row(sql, [], |row| row.get::<_, i64>(0))
            };
            let schema_version: i64 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .map_err(crate::db::db_err)?;
            let mut counts = DiagnosticsCounters {
                sessions: one("SELECT COUNT(*) FROM sessions").map_err(crate::db::db_err)?,
                messages: one("SELECT COUNT(*) FROM messages").map_err(crate::db::db_err)?,
                context_blocks: one("SELECT COUNT(*) FROM context_blocks")
                    .map_err(crate::db::db_err)?,
                memories: one("SELECT COUNT(*) FROM memory_entries").map_err(crate::db::db_err)?,
                documents: one("SELECT COUNT(*) FROM documents").map_err(crate::db::db_err)?,
                chunks: one("SELECT COUNT(*) FROM document_chunks").map_err(crate::db::db_err)?,
                embeddings: one("SELECT COUNT(*) FROM embeddings").map_err(crate::db::db_err)?,
                plugins: one("SELECT COUNT(*) FROM plugins").map_err(crate::db::db_err)?,
                traces: one("SELECT COUNT(*) FROM traces").map_err(crate::db::db_err)?,
                traces_running: one("SELECT COUNT(*) FROM traces WHERE status = 'running'")
                    .map_err(crate::db::db_err)?,
                attempts_open: one(
                    "SELECT COUNT(*) FROM llm_attempts WHERE phase_state != 'settled'",
                )
                .map_err(crate::db::db_err)?,
                jobs_pending: one(
                    "SELECT COUNT(*) FROM knowledge_jobs WHERE status IN ('pending', 'running')",
                )
                .map_err(crate::db::db_err)?,
                health_open: one("SELECT COUNT(*) FROM provider_health WHERE state = 'open'")
                    .map_err(crate::db::db_err)?,
                sessions_archived_active: one(
                    "SELECT COUNT(*) FROM sessions WHERE status = 'archived'",
                )
                .map_err(crate::db::db_err)?,
                max_message_seq: one("SELECT COALESCE(MAX(seq), 0) FROM messages")
                    .map_err(crate::db::db_err)?,
                schema_version,
            };
            let _ = &mut counts;
            Ok(counts)
        })
        .await
    }
}
