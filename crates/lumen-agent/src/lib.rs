//! Lumen Agent：一个会话回合的编排层。
//!
//! 职责边界：
//! - **store** 负责持久化，**llm** 负责提供商协议，**tools** 负责执行工具；
//! - 本 crate 负责把三者串成「读上下文 → 调模型 → 执行工具 → 落库 → 发事件」的回合循环，
//!   并实现上下文折叠（billion-context 风格）、记忆提取、自动标题与工具审批。
//!
//! 对外契约见 [`AgentService`]。API 层只依赖这些方法，内部模块可自由重构。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use lumen_core::config::AppConfig;
use lumen_core::events::ChatEvent;
use lumen_core::models::{
    AppSettings, ApprovalDecision, ApprovalMode, ApprovalRequest, ContentPart, Persona, Session,
    Usage,
};
use lumen_core::{tokens, Result};
use lumen_store::Store;
use lumen_tools::{ContextOps, ToolRegistry};
use serde_json::Value;
use tokio::sync::mpsc;

pub mod approvals;
pub mod context;
pub mod governance;
pub mod hooks;
pub mod knowledge;
pub mod memory;
pub mod prompt;
pub mod remote;
pub mod scheduler;
pub mod sync;
pub mod teams;
pub mod turn;

pub use approvals::{ApprovalHub, PendingApproval};
pub use context::ContextManager;

/// 回合请求。
#[derive(Debug, Clone, Default)]
pub struct TurnRequest {
    pub session_id: String,
    /// 用户输入的纯文本（可能为空，例如只发图片）。
    pub text: String,
    /// 额外附件（图片/文件），已由 API 层落盘并转成 data URL 或文件引用。
    pub parts: Vec<ContentPart>,
    /// 覆盖会话默认的提供商/模型/人设。
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub persona_id: Option<String>,
    pub routing_mode: Option<lumen_core::models::RoutingMode>,
    pub task_tags: Vec<String>,
    pub approval_mode: ApprovalMode,
    /// 重新生成：删除该消息及其之后的所有消息，再从该位置重新跑。
    pub regenerate_message_id: Option<String>,
    /// 用户中途停止。
    pub cancel: Option<Arc<AtomicBool>>,
}

impl TurnRequest {
    pub fn new(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    pub fn is_canceled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(false)
    }
}

/// 回合结束后的结果。
#[derive(Debug, Clone, Default)]
pub struct TurnOutcome {
    pub message_id: String,
    pub usage: Usage,
    pub steps: usize,
    pub canceled: bool,
    /// 本轮新增的上下文块（自动折叠产生）。
    pub created_blocks: Vec<String>,
}

/// 启动时恢复的尝试、探针和 Trace 数目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GovernanceRecovery {
    pub attempts: usize,
    pub provider_health: usize,
    pub traces: usize,
}

/// Agent 服务：保存共享服务句柄及进程内 Retry-After 水位。
#[derive(Clone)]
pub struct AgentService {
    pub store: Store,
    pub config: AppConfig,
    pub registry: ToolRegistry,
    pub approvals: Arc<ApprovalHub>,
    governance_cooldowns: Arc<governance::Cooldowns>,
    /// 回合结束后的知识库钩子（可选；未挂载时不做记忆关联）。
    pub knowledge: Arc<std::sync::OnceLock<Arc<crate::knowledge::KnowledgeService>>>,
}

impl AgentService {
    pub fn new(store: Store, config: AppConfig, registry: ToolRegistry) -> Self {
        Self {
            store,
            config,
            registry,
            approvals: Arc::new(ApprovalHub::new()),
            governance_cooldowns: Arc::default(),
            knowledge: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// 挂载知识库服务：回合成功后自动做记忆抽取与关联。
    pub fn attach_knowledge(&self, knowledge: Arc<crate::knowledge::KnowledgeService>) {
        let _ = self.knowledge.set(knowledge);
    }

    /// 本 crate 的上下文管理器（复用同一个 store / config）。
    pub fn context_manager(&self) -> Arc<ContextManager> {
        ContextManager::new(self.store.clone(), self.config.clone())
    }

    // ------------------------------------------------------------------
    // 回合
    // ------------------------------------------------------------------

    /// 运行一个完整回合，事件通过 `tx` 流给 API 层。
    ///
    /// 事件顺序约定：
    /// 1. `TurnStarted`
    /// 2. `MessageCreated`（用户消息）
    /// 3. `MessageCreated`（助手消息，status=streaming）+ `TextDelta`/`ReasoningDelta` 多次
    /// 4. 如有工具：`ToolCallDelta*` → `ToolStarted` → 可能 `ApprovalRequired`/`ApprovalResolved` → `ToolFinished`
    /// 5. `Usage`（每步一次）+ `MessageUpdated`（助手消息定稿）
    /// 6. `ContextUpdated`（如自动折叠/记忆变化）
    /// 7. `TurnFinished` 或 `Error`
    pub async fn run_turn(
        &self,
        req: TurnRequest,
        tx: mpsc::Sender<ChatEvent>,
    ) -> Result<TurnOutcome> {
        turn::run_turn(self, req, tx).await
    }

    /// 在服务开始接收请求前恢复上次遗留的治理状态。
    pub async fn recover_governance(&self) -> Result<GovernanceRecovery> {
        let now = chrono::Utc::now();
        Ok(GovernanceRecovery {
            attempts: self.store.recover_inflight(now).await?,
            provider_health: self
                .store
                .recover_orphaned_provider_probes(now.timestamp_millis())
                .await?,
            traces: self.store.recover_orphaned_traces().await?,
        })
    }

    // ------------------------------------------------------------------
    // 上下文管理
    // ------------------------------------------------------------------

    /// 返回上下文用量概览（等价于 billion-context 的 acp_status）。
    pub async fn context_status(&self, session_id: &str) -> Result<Value> {
        let manager = self.context_manager();
        // system 段大小是可选信息：能算出来就算，算不出来记 0。
        let system_tokens = match self.build_system_prompt(session_id).await {
            Ok(prompt) => Some(tokens::estimate_tokens(&prompt)),
            Err(_) => None,
        };
        manager.status_with_system(session_id, system_tokens).await
    }

    /// 手动折叠：把较早的消息压缩成摘要块，保留最近 `keep_recent` 条可见消息。
    pub async fn compact(
        &self,
        session_id: &str,
        focus: Option<String>,
        keep_recent: Option<usize>,
    ) -> Result<Value> {
        let manager = self.context_manager();
        let block = manager.compact(session_id, focus, keep_recent).await?;
        Ok(serde_json::json!({
            "block": context::block_to_json(&block),
            "context": manager.status(session_id).await?,
        }))
    }

    /// 解压一个块（`b1` / block id），恢复原始消息。
    pub async fn decompress(&self, session_id: &str, block_ref: &str) -> Result<Value> {
        let manager = self.context_manager();
        let restored = manager.decompress(session_id, block_ref).await?;
        Ok(serde_json::json!({
            "blockRef": block_ref.trim(),
            "restored": restored,
            "context": manager.status(session_id).await?,
        }))
    }

    /// 在摘要块与归档消息中搜索。
    pub async fn search_context(&self, session_id: &str, query: &str, limit: i64) -> Result<Value> {
        let manager = self.context_manager();
        let results = manager.search(session_id, query, limit).await?;
        Ok(serde_json::json!({
            "query": query.trim(),
            "count": results.len(),
            "results": results,
        }))
    }

    /// 组装当前会话的 system prompt（供调试面板展示）。
    pub async fn build_system_prompt(&self, session_id: &str) -> Result<String> {
        let session = self.store.get_session(session_id).await?;
        let settings = self.store.app_settings().await?;
        let persona = self.persona_for(&session, &settings).await;
        prompt::build_system_prompt(
            &self.store,
            &self.config,
            &session,
            &persona,
            &settings,
            &self.registry,
        )
        .await
    }

    /// 会话当前生效的人设：会话指定 > 全局默认 > 内置默认。
    async fn persona_for(&self, session: &Session, settings: &AppSettings) -> Persona {
        let candidate = session
            .persona_id
            .clone()
            .or_else(|| settings.default_persona_id.clone());
        if let Some(id) = candidate {
            if let Ok(persona) = self.store.get_persona(&id).await {
                return persona;
            }
        }
        self.store
            .default_persona()
            .await
            .unwrap_or_else(|_| Persona::builtin_default())
    }
}

/// 工具审批决议的解析结果。
#[derive(Debug, Clone)]
pub struct ResolvedApproval {
    pub request: ApprovalRequest,
    pub decision: ApprovalDecision,
}

/// 暴露给 `lumen-tools` 的上下文操作回调：`context_status` / `context_manage` 之类的工具
/// 通过它读写当前会话的折叠状态，而不必依赖本 crate 的类型。
#[derive(Clone)]
pub struct AgentContextOps {
    svc: AgentService,
    session_id: String,
}

impl AgentContextOps {
    pub fn new(svc: AgentService, session_id: impl Into<String>) -> Self {
        Self {
            svc,
            session_id: session_id.into(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

#[async_trait::async_trait]
impl ContextOps for AgentContextOps {
    async fn status(&self) -> Result<Value> {
        self.svc.context_status(&self.session_id).await
    }

    async fn compress(&self, focus: Option<String>, keep_recent: Option<usize>) -> Result<Value> {
        self.svc.compact(&self.session_id, focus, keep_recent).await
    }

    async fn decompress(&self, block_ref: String) -> Result<Value> {
        self.svc.decompress(&self.session_id, &block_ref).await
    }

    async fn search(&self, query: String, limit: usize) -> Result<Value> {
        let limit = limit.clamp(1, 50) as i64;
        self.svc
            .search_context(&self.session_id, &query, limit)
            .await
    }
}
