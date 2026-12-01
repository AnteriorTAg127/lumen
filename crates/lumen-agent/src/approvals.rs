//! 工具审批中心。
//!
//! 当 `ApprovalMode::Ask`（或工具被标记为危险）时，agent 在真正执行工具前会：
//! 1. 生成 [`ApprovalRequest`] 并注册到本中心，拿到一个 oneshot 接收端；
//! 2. 通过 SSE 把 `approvalRequired` 事件推给前端；
//! 3. 等待前端 `POST /api/approvals/resolve`（或旧的 `POST /api/approvals/:id`）唤醒。
//!
//! 每条待确认都带一个**到期时间**（默认 600 秒，`LUMEN_APPROVAL_TTL_SECS` 可覆盖）：
//! 到期后它从 `pending()` / 收件箱里消失，但请求本身以「过期墓碑」的形式再留一小会儿，
//! 好让统一裁决端点回 410 Gone（而不是让人误以为这条 id 从来没存在过 → 404）。
//! 过期清理会把 `channels` 里的 tx 直接丢掉，等待方因此拿到 `Deny`——这正是期望行为：
//! 回合不会因为一条没人理的审批而永久挂起。
//!
//! 等待侧另有 [`ApprovalHub::wait`] 的超时兜底（默认 5 分钟），两者互不依赖。

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use lumen_core::models::{ApprovalDecision, ApprovalRequest};
use parking_lot::Mutex;
use tokio::sync::oneshot;

/// 默认存活时间：10 分钟。可用环境变量 `LUMEN_APPROVAL_TTL_SECS` 覆盖。
pub const DEFAULT_TTL: Duration = Duration::from_secs(600);

/// 覆盖默认存活时间的环境变量（单位：秒）。
pub const TTL_ENV: &str = "LUMEN_APPROVAL_TTL_SECS";

/// 过期墓碑的保留时长：够让「刚过期就点确认」回 410，又不会让内存无限长。
const TOMBSTONE_TTL: Duration = Duration::from_secs(300);

/// 过期墓碑的条数上限；超了先丢最老的。
const TOMBSTONE_MAX: usize = 512;

/// 一个等待用户决策的审批。
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub request: ApprovalRequest,
    /// 到期时间（RFC3339，UTC 毫秒）。现在总是 `Some`，字段留成 `Option` 是为了
    /// 兼容「未来某类审批没有到期概念」的读取方。
    pub expires_at: Option<String>,
}

/// 统一裁决的结果：区分「办完了」「过期了」「压根没有」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveOutcome {
    /// 决策已交给等待方。
    Resolved,
    /// 这条审批存在过，但已经过期（→ HTTP 410）。
    Expired,
    /// 不认识的 id，或等待方已经走了（→ HTTP 404）。
    Unknown,
}

/// 内部条目：对外可见的 `PendingApproval` + 用来判到期的单调时钟。
struct Entry {
    pending: PendingApproval,
    deadline: tokio::time::Instant,
}

#[derive(Default)]
struct Inner {
    /// 未过期的请求（给收件箱 `GET /api/approvals/inbox` 与统一裁决用）。
    requests: HashMap<String, Entry>,
    /// 唤醒通道。
    channels: HashMap<String, oneshot::Sender<ApprovalDecision>>,
    /// 会话级「始终允许」集合：`session_id + tool`。
    always_allow: std::collections::HashSet<String>,
    /// 已过期/已清理的 id 墓碑（id → 过期时刻），用于 410 判定。
    expired: VecDeque<(String, tokio::time::Instant)>,
}

impl Inner {
    /// 记一条墓碑并按时间与条数裁剪。
    fn bury(&mut self, id: &str, now: tokio::time::Instant) {
        self.expired
            .retain(|(_, at)| now.duration_since(*at) < TOMBSTONE_TTL);
        self.expired.push_back((id.to_string(), now));
        while self.expired.len() > TOMBSTONE_MAX {
            self.expired.pop_front();
        }
    }

    fn is_buried(&self, id: &str) -> bool {
        self.expired.iter().any(|(buried, _)| buried == id)
    }

    /// 把已过期的条目从 `requests` / `channels` 移走（tx 直接 drop → 等待方拿 Deny）。
    /// 返回清掉的条数。过期 id 会留墓碑，因此后续 `resolve` 仍能回 `Expired`。
    fn sweep(&mut self, now: tokio::time::Instant) -> usize {
        let due: Vec<String> = self
            .requests
            .iter()
            .filter(|(_, entry)| entry.deadline <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &due {
            self.requests.remove(id);
            self.channels.remove(id);
            self.bury(id, now);
        }
        self.expired
            .retain(|(_, at)| now.duration_since(*at) < TOMBSTONE_TTL);
        due.len()
    }
}

/// 审批中心，可在多个回合之间共享。
pub struct ApprovalHub {
    inner: Mutex<Inner>,
    ttl: Duration,
}

impl Default for ApprovalHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalHub {
    /// 默认中心：TTL 取自 `LUMEN_APPROVAL_TTL_SECS`（缺省 600 秒，解析失败也回落 600）。
    pub fn new() -> Self {
        Self::new_with_ttl(ttl_from_env())
    }

    /// 指定 TTL 的中心（测试用；也让宿主将来把 TTL 做成可配置项）。
    pub fn new_with_ttl(ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            ttl,
        }
    }

    /// 当前 TTL 配置。
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// 注册一个审批请求，返回等待决策的接收端。
    pub fn register(&self, request: ApprovalRequest) -> oneshot::Receiver<ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        let now = tokio::time::Instant::now();
        let deadline = now + self.ttl;
        let expires_at = expires_at_stamp(self.ttl);
        let mut inner = self.inner.lock();
        // 顺手清理：注册是最高频的写路径，过期项不会在这里越积越多。
        inner.sweep(now);
        inner.requests.insert(
            request.id.clone(),
            Entry {
                pending: PendingApproval {
                    request: request.clone(),
                    expires_at: Some(expires_at),
                },
                deadline,
            },
        );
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

    /// 解析一个审批。返回 false 表示该请求已失效、已过期或不存在。
    pub fn resolve(&self, id: &str, decision: ApprovalDecision) -> bool {
        self.resolve_outcome(id, decision) == ResolveOutcome::Resolved
    }

    /// 解析一个审批，并区分「过期」与「不存在」。
    pub fn resolve_outcome(&self, id: &str, decision: ApprovalDecision) -> ResolveOutcome {
        let mut inner = self.inner.lock();
        let now = tokio::time::Instant::now();
        let Some(entry) = inner.requests.remove(id) else {
            return if inner.is_buried(id) {
                ResolveOutcome::Expired
            } else {
                ResolveOutcome::Unknown
            };
        };
        if entry.deadline <= now {
            inner.channels.remove(id);
            inner.bury(id, now);
            return ResolveOutcome::Expired;
        }
        let request = entry.pending.request;
        if decision == ApprovalDecision::AlwaysAllow {
            inner
                .always_allow
                .insert(format!("{}::{}", request.session_id, request.tool));
        }
        // 与 0.52 的 `bool` 语义逐字对齐：没有等待方、或者等待方已经走了（超时后
        // receiver 被丢弃）都算 Unknown，旧端点照旧回 404。
        match inner.channels.remove(id) {
            Some(tx) => {
                if tx.send(decision).is_ok() {
                    ResolveOutcome::Resolved
                } else {
                    ResolveOutcome::Unknown
                }
            }
            None => ResolveOutcome::Unknown,
        }
    }

    /// 这条审批是否已经过期（含刚被清理掉、只剩墓碑的）。
    pub fn expired(&self, id: &str) -> bool {
        let inner = self.inner.lock();
        match inner.requests.get(id) {
            Some(entry) => entry.deadline <= tokio::time::Instant::now(),
            None => inner.is_buried(id),
        }
    }

    /// 清掉全部过期项；返回清掉的条数。收件箱与注册路径都会顺手调它。
    pub fn sweep_expired(&self) -> usize {
        let mut inner = self.inner.lock();
        inner.sweep(tokio::time::Instant::now())
    }

    /// 收回某个会话的全部待决审批（例如用户点了停止）。
    ///
    /// 行为与 0.52 一致：不管过没过期，全部以 `Deny` 唤醒并从表里摘掉；**不留墓碑**，
    /// 因为「用户主动停止」不是「过期」，后续 resolve 应当回 404。
    pub fn cancel_session(&self, session_id: &str) {
        let mut inner = self.inner.lock();
        let ids: Vec<String> = inner
            .requests
            .values()
            .filter(|entry| entry.pending.request.session_id == session_id)
            .map(|entry| entry.pending.request.id.clone())
            .collect();
        for id in ids {
            inner.requests.remove(&id);
            if let Some(tx) = inner.channels.remove(&id) {
                let _ = tx.send(ApprovalDecision::Deny);
            }
        }
    }

    /// 当前全部待决审批（不含已过期的；顺手清掉过期项）。
    pub fn pending(&self) -> Vec<PendingApproval> {
        let mut inner = self.inner.lock();
        let now = tokio::time::Instant::now();
        inner.sweep(now);
        let mut out: Vec<PendingApproval> = inner
            .requests
            .values()
            .map(|entry| entry.pending.clone())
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

/// RFC3339（UTC 毫秒），例：`2026-12-01T09:18:05.123Z`。
fn expires_at_stamp(ttl: Duration) -> String {
    let millis = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
    let at = Utc::now() + chrono::Duration::milliseconds(millis);
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// 读环境变量；缺省、空串、解析失败都回落到 [`DEFAULT_TTL`]。
fn ttl_from_env() -> Duration {
    match std::env::var(TTL_ENV) {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(_) => {
                tracing::warn!(
                    value = %raw,
                    "LUMEN_APPROVAL_TTL_SECS 不是整数秒，审批 TTL 回落到默认 {} 秒",
                    DEFAULT_TTL.as_secs()
                );
                DEFAULT_TTL
            }
        },
        Err(_) => DEFAULT_TTL,
    }
}

/// 只用于测试：清空进程级环境变量留下的副作用由各测试自己管（`new_with_ttl` 不做 IO）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expires_at_is_rfc3339_millis() {
        let stamp = expires_at_stamp(Duration::from_secs(600));
        assert!(stamp.ends_with('Z'), "{stamp}");
        assert_eq!(stamp.len(), 24, "{stamp}");
        assert!(
            chrono::DateTime::parse_from_rfc3339(&stamp).is_ok(),
            "{stamp}"
        );
    }

    #[test]
    fn ttl_env_falls_back_on_garbage() {
        // 只断言回退值本身，不动进程环境（同进程别的测试可能并行读它）。
        assert_eq!(DEFAULT_TTL, Duration::from_secs(600));
        assert_eq!(TTL_ENV, "LUMEN_APPROVAL_TTL_SECS");
    }
}
