//! 工具审批中心。
//!
//! 当 `ApprovalMode::Ask`（或工具被标记为危险）时，agent 在真正执行工具前会：
//! 1. 生成 [`ApprovalRequest`] 并注册到本中心，拿到一个 oneshot 接收端；
//! 2. 通过 SSE 把 `approvalRequired` 事件推给前端；
//! 3. 等待前端 `POST /api/approvals/:id` 唤醒。
//!
//! 等待超时（默认 5 分钟）或连接断开后自动按拒绝处理，保证回合不会永久挂起。

use std::collections::HashMap;
use std::time::Duration;

use lumen_core::models::{ApprovalDecision, ApprovalRequest};
use parking_lot::Mutex;
use tokio::sync::oneshot;

/// 一个等待用户决策的审批。
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub request: ApprovalRequest,
}

#[derive(Default)]
struct Inner {
    /// 请求元数据（给 `GET /api/approvals` 用）。
    requests: HashMap<String, ApprovalRequest>,
    /// 唤醒通道。
    channels: HashMap<String, oneshot::Sender<ApprovalDecision>>,
    /// 会话级「始终允许」集合：`session_id + tool`。
    always_allow: std::collections::HashSet<String>,
}

/// 审批中心，可在多个回合之间共享。
#[derive(Default)]
pub struct ApprovalHub {
    inner: Mutex<Inner>,
}

impl ApprovalHub {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                requests: HashMap::new(),
                channels: HashMap::new(),
                always_allow: Default::default(),
            }),
        }
    }

    /// 注册一个审批请求，返回等待决策的接收端。
    pub fn register(&self, request: ApprovalRequest) -> oneshot::Receiver<ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        let mut inner = self.inner.lock();
        inner.requests.insert(request.id.clone(), request.clone());
        inner.channels.insert(request.id.clone(), tx);
        rx
    }

    /// 该工具在本会话是否已被「始终允许」。
    pub fn is_always_allowed(&self, session_id: &str, tool: &str) -> bool {
        self.inner
            .lock()
            .always_allow
            .contains(&format!("{session_id}::{tool}"))
    }

    /// 解析一个审批。返回 false 表示该请求已失效或不存在。
    pub fn resolve(&self, id: &str, decision: ApprovalDecision) -> bool {
        let mut inner = self.inner.lock();
        let Some(request) = inner.requests.remove(id) else {
            return false;
        };
        if decision == ApprovalDecision::AlwaysAllow {
            inner
                .always_allow
                .insert(format!("{}::{}", request.session_id, request.tool));
        }
        match inner.channels.remove(id) {
            Some(tx) => tx.send(decision).is_ok(),
            None => false,
        }
    }

    /// 收回某个会话的全部待决审批（例如用户点了停止）。
    pub fn cancel_session(&self, session_id: &str) {
        let mut inner = self.inner.lock();
        let ids: Vec<String> = inner
            .requests
            .values()
            .filter(|r| r.session_id == session_id)
            .map(|r| r.id.clone())
            .collect();
        for id in ids {
            inner.requests.remove(&id);
            if let Some(tx) = inner.channels.remove(&id) {
                let _ = tx.send(ApprovalDecision::Deny);
            }
        }
    }

    /// 当前全部待决审批。
    pub fn pending(&self) -> Vec<PendingApproval> {
        let inner = self.inner.lock();
        let mut out: Vec<PendingApproval> = inner
            .requests
            .values()
            .map(|r| PendingApproval { request: r.clone() })
            .collect();
        out.sort_by(|a, b| a.request.created_at.cmp(&b.request.created_at));
        out
    }

    /// 等待决策，超时返回 Deny。
    pub async fn wait(
        rx: oneshot::Receiver<ApprovalDecision>,
        timeout: Duration,
    ) -> ApprovalDecision {
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(decision)) => decision,
            _ => ApprovalDecision::Deny,
        }
    }
}
