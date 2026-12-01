//! 工具审批的 TTL：注册即记到期时间、到期后 `pending()` 拿不到、`resolve_outcome` 报过期。
//!
//! 全部用真 TTL（毫秒级）配真 sleep，不做时间旅行——`ApprovalHub` 用的是
//! `tokio::time::Instant`，在没开 `start_paused` 的运行时里就是墙钟。

use std::time::Duration;

use chrono::{DateTime, Utc};
use lumen_agent::approvals::{ApprovalHub, ResolveOutcome};
use lumen_core::ids;
use lumen_core::models::{ApprovalDecision, ApprovalRequest};
use serde_json::json;

fn request(tool: &str) -> ApprovalRequest {
    ApprovalRequest {
        id: ids::new_id(),
        session_id: "sess-ttl-fixture".into(),
        call_id: "call-ttl-fixture".into(),
        tool: tool.into(),
        arguments: json!({ "path": "notes.md" }),
        reason: Some("写入工作区文件".into()),
        preview: None,
        created_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }
}

/// TTL 内：`pending()` 能拿到，且 `expires_at` 是可解析的未来时间。
#[tokio::test]
async fn pending_within_ttl_exposes_expires_at() {
    let hub = ApprovalHub::new_with_ttl(Duration::from_secs(600));
    let req = request("write_file");
    let id = req.id.clone();
    let _rx = hub.register(req);

    let pending = hub.pending();
    assert_eq!(pending.len(), 1, "TTL 内应当能看到这条审批");
    assert_eq!(pending[0].request.id, id);

    let stamp = pending[0]
        .expires_at
        .as_deref()
        .expect("expires_at 必须有值");
    let at = DateTime::parse_from_rfc3339(stamp)
        .unwrap_or_else(|err| panic!("expires_at 必须是 RFC3339：{stamp}（{err}）"))
        .with_timezone(&Utc);
    assert!(
        at > Utc::now(),
        "expires_at 必须晚于当前时间：{stamp} 已经过去了"
    );
    assert!(
        at - Utc::now() <= chrono::Duration::seconds(600),
        "expires_at 不该超过配置的 600 秒：{stamp}"
    );
    assert!(!hub.expired(&id), "TTL 内不该被判过期");
}

/// 过期后：`pending()` 拿不到（但底层留着墓碑），`resolve` 报 Expired 而不是 Unknown。
#[tokio::test]
async fn expired_approval_reports_expired_not_unknown() {
    let hub = ApprovalHub::new_with_ttl(Duration::from_millis(50));
    let req = request("write_file");
    let id = req.id.clone();
    let rx = hub.register(req);

    tokio::time::sleep(Duration::from_millis(80)).await;

    assert!(hub.pending().is_empty(), "过期后 pending 不该再返回它");
    assert!(hub.expired(&id), "过期后 expired(id) 应当为真");
    assert_eq!(
        hub.resolve_outcome(&id, ApprovalDecision::Approve),
        ResolveOutcome::Expired,
        "过期必须报 Expired，好让 HTTP 层回 410 而不是 404"
    );
    // 旧 bool 语义：过期即 false。
    assert!(!hub.resolve(&id, ApprovalDecision::Approve));

    // 通道被 drop 之后等待方按既有约定拿到 Deny。
    let decision = ApprovalHub::wait(rx, Duration::from_millis(50)).await;
    assert_eq!(decision, ApprovalDecision::Deny);

    // 完全不认识的 id 仍然报 Unknown。
    assert_eq!(
        hub.resolve_outcome("nope-unknown-id", ApprovalDecision::Approve),
        ResolveOutcome::Unknown
    );
}

/// TTL 内正常裁决：Resolved、等待方收到决定、`always` 记进会话白名单、重复裁决是 Unknown。
#[tokio::test]
async fn resolve_within_ttl_returns_resolved_and_wakes_waiter() {
    let hub = ApprovalHub::new_with_ttl(Duration::from_secs(30));
    let req = request("write_file");
    let id = req.id.clone();
    let session = req.session_id.clone();
    let rx = hub.register(req);

    assert_eq!(
        hub.resolve_outcome(&id, ApprovalDecision::AlwaysAllow),
        ResolveOutcome::Resolved
    );
    assert_eq!(
        ApprovalHub::wait(rx, Duration::from_millis(50)).await,
        ApprovalDecision::AlwaysAllow
    );
    assert!(hub.is_always_allowed(&session, "write_file"));
    assert!(hub.pending().is_empty());
    assert_eq!(
        hub.resolve_outcome(&id, ApprovalDecision::Approve),
        ResolveOutcome::Unknown,
        "同一条审批只能裁决一次"
    );
}

/// `cancel_session` 收回的是「主动停止」不是「过期」：不留墓碑，后续 resolve 报 Unknown。
#[tokio::test]
async fn cancel_session_does_not_look_like_expiry() {
    let hub = ApprovalHub::new_with_ttl(Duration::from_secs(30));
    let req = request("shell");
    let id = req.id.clone();
    let session = req.session_id.clone();
    let rx = hub.register(req);

    hub.cancel_session(&session);
    assert!(hub.pending().is_empty());
    assert!(
        !hub.expired(&id),
        "cancel_session 之后不该被判成过期（否则 HTTP 会回 410）"
    );
    assert_eq!(
        hub.resolve_outcome(&id, ApprovalDecision::Approve),
        ResolveOutcome::Unknown
    );
    assert_eq!(
        ApprovalHub::wait(rx, Duration::from_millis(50)).await,
        ApprovalDecision::Deny
    );
}

/// `sweep_expired` 清完表仍然是「过期」而不是「不存在」。
#[tokio::test]
async fn sweep_keeps_expiry_visible() {
    let hub = ApprovalHub::new_with_ttl(Duration::from_millis(20));
    let _rx = hub.register(request("write_file"));

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hub.sweep_expired(), 1, "应当清掉一条过期审批");
    assert_eq!(hub.sweep_expired(), 0, "第二次没有可清的");
    assert_eq!(hub.pending().len(), 0);
}
