//! 全局共享状态。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lumen_agent::{
    knowledge::KnowledgeService, sync::SyncService, teams::TeamService, AgentService,
};
use lumen_core::{config::AppConfig, events::GlobalEvent};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use tokio::sync::broadcast;

use crate::VERSION;

/// 所有 handler 共享的服务状态（由 `lumen-server` 组装后包进 `Arc`）。
pub struct AppState {
    pub store: Store,
    pub config: AppConfig,
    pub agent: AgentService,
    pub teams: Arc<TeamService>,
    pub knowledge: Arc<KnowledgeService>,
    pub sync: Arc<SyncService>,
    /// 防止同一运行被两个 HTTP 流同时启动或互相取消。
    pub(crate) team_streams: Mutex<HashSet<String>>,
    pub plugins: Arc<PluginHost>,
    pub mcp: Arc<McpManager>,
    pub global_events: broadcast::Sender<GlobalEvent>,
    pub started_at: Instant,
    /// 每个会话当前正在跑的 turn 的取消标志。
    pub cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    // 排斥新 HTTP 回合登记与维护恢复；已有回合由 cancels 跟踪。
    pub(crate) recovery_gate: tokio::sync::RwLock<()>,
}

impl AppState {
    pub fn new(
        store: Store,
        config: AppConfig,
        agent: AgentService,
        plugins: Arc<PluginHost>,
        mcp: Arc<McpManager>,
    ) -> Self {
        let knowledge = KnowledgeService::new(store.clone(), config.clone());
        agent.attach_knowledge(Arc::clone(&knowledge));
        let sync = SyncService::new(Arc::new(store.clone()), Arc::new(config.clone()));
        let teams = TeamService::new(
            store.clone(),
            config.clone(),
            Arc::new(agent.registry.clone()),
            Arc::clone(&agent.approvals),
        );
        Self {
            store,
            config,
            agent,
            teams,
            knowledge,
            sync,
            team_streams: Mutex::new(HashSet::new()),
            plugins,
            global_events: mcp.event_sender(),
            mcp,
            started_at: Instant::now(),
            cancels: Mutex::new(HashMap::new()),
            recovery_gate: tokio::sync::RwLock::new(()),
        }
    }

    pub fn version(&self) -> &'static str {
        VERSION
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    fn cancels_guard(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        // 没有会在持锁期间 panic 的临界区，中毒了也继续用内部数据。
        self.cancels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn has_active_turns(&self) -> bool {
        !self.cancels_guard().is_empty()
    }

    /// 开始一轮对话：登记（并替换）该会话的取消标志。
    pub fn begin_turn(&self, session_id: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.cancels_guard()
            .insert(session_id.to_string(), flag.clone());
        flag
    }

    /// 请求取消；返回是否确实有正在运行的 turn。
    pub fn request_cancel(&self, session_id: &str) -> bool {
        match self.cancels_guard().get(session_id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// turn 结束（正常/失败/取消）后清理标志。
    pub fn finish_turn(&self, session_id: &str) {
        self.cancels_guard().remove(session_id);
    }

    /// 当前是否有 turn 正在跑。
    pub fn is_running(&self, session_id: &str) -> bool {
        self.cancels_guard().contains_key(session_id)
    }
}
