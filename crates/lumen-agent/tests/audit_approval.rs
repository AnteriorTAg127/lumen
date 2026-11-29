//! 工具审批写审计账本：用户**拒绝**一次工具调用后，`kind=tool, action=deny` 能查到。
//!
//! 用内置 Mock 提供商触发一次 `shell` 调用（`执行命令：…`），在另一个任务里轮询
//! `ApprovalHub::pending()` 并回 `Deny`；回合本身应当正常结束（模型看到拒绝原因）。

use std::time::Duration;

use lumen_agent::{AgentService, TurnRequest};
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_core::models::{AppSettings, ApprovalDecision, Persona, Session};
use lumen_store::{AuditFilter, Store};
use lumen_tools::ToolRegistry;
use tokio::sync::mpsc;
use tokio::time::timeout;

async fn fixture() -> (std::path::PathBuf, AgentService, Session) {
    let dir = std::env::temp_dir().join(format!("lumen-audit-approval-{}", ids::new_id()));
    let config = AppConfig::resolve(Some(dir.clone()), None).unwrap();
    let store = Store::open(config.db_path()).unwrap();
    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_mock".into()),
            default_model_id: Some("lumen-mock".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .unwrap();
    let session = store
        .create_session(Session::new("审批账本夹具"))
        .await
        .unwrap();
    (
        dir,
        AgentService::new(store, config, ToolRegistry::with_builtins()),
        session,
    )
}

#[tokio::test]
async fn denied_tool_call_is_recorded_as_deny() {
    let (dir, svc, session) = fixture().await;

    // 拒绝者：等到审批请求出现就回 Deny。最多等 5 秒，超时直接失败（避免测试挂死）。
    let approvals = svc.approvals.clone();
    let denier = tokio::spawn(async move {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(pending) = approvals.pending().first() {
                    let id = pending.request.id.clone();
                    assert!(
                        approvals.resolve(&id, ApprovalDecision::Deny),
                        "审批应该还在等"
                    );
                    return pending.request.tool.clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("审批请求没有出现")
    });

    let (tx, mut rx) = mpsc::channel(1024);
    let pump = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    svc.run_turn(
        TurnRequest::new(&session.id, "执行命令：echo audit-ledger"),
        tx,
    )
    .await
    .expect("拒绝工具调用不应让回合失败");
    pump.await.unwrap();
    let denied_tool = denier.await.unwrap();
    assert_eq!(denied_tool, "shell", "Mock 提供商应当请求 shell");

    let mut filter = AuditFilter::new(20);
    filter.kind = Some("tool".into());
    let rows = svc.store.list_audit(filter).await.unwrap();
    let row = rows.first().expect("拒绝之后应该有一条审计事件");
    assert_eq!(row.kind, "tool");
    assert_eq!(row.action, "deny");
    assert_eq!(row.subject, "shell");
    assert_eq!(row.actor, "user");
    assert_eq!(row.session_id.as_deref(), Some(session.id.as_str()));
    assert!(row.note.as_deref().unwrap_or("").contains("拒绝"));
    let meta = row.meta.as_deref().unwrap_or("");
    assert!(
        meta.contains("\"tool\":\"shell\""),
        "meta 里记工具名：{meta}"
    );
    assert!(meta.contains("\"approvalId\""), "meta 里记审批 id：{meta}");
    assert!(
        !row.at.is_empty() && row.at.ends_with('Z'),
        "at 是 ISO-8601 UTC"
    );

    // 只写一条：一次审批恰好一条，别三处重复。
    assert_eq!(rows.len(), 1, "一次拒绝只写一条审计事件");

    let _ = std::fs::remove_dir_all(dir);
}
