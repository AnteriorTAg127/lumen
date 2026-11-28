//! 离线验证缓存命中率：用内置 Mock 的前缀缓存模拟，连续三轮后命中率必须显著上升。
//!
//! 该模拟不是固定比例——它按「与本会话上一请求的公共前缀」计算，所以一旦
//! system 里混入时间/记忆（旧实现），会话键每轮变化、命中率会立刻掉回 0。

use lumen_agent::{AgentService, TurnRequest};
use lumen_core::events::ChatEvent;
use lumen_core::models::{AppSettings, Persona, Provider, Session};
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use tokio::sync::mpsc;

fn mock_provider() -> Provider {
    Provider {
        id: "prov_mock".into(),
        name: "Lumen Mock".into(),
        kind: lumen_core::models::ProviderKind::Mock,
        base_url: "mock://local".into(),
        api_key: None,
        headers: Default::default(),
        enabled: true,
        models: vec![lumen_core::models::ModelSpec::new(
            "lumen-mock",
            "Lumen Mock 1.0",
        )],
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
    }
}

async fn run_turn(svc: &AgentService, session: &Session, text: &str) -> (u64, u64) {
    let (tx, mut rx) = mpsc::channel(1024);
    let req = TurnRequest::new(&session.id, text);
    let pump = tokio::spawn(async move {
        let mut last = (0u64, 0u64);
        while let Some(event) = rx.recv().await {
            if let ChatEvent::Usage { usage, .. } = event {
                last = (
                    u64::from(usage.prompt_tokens),
                    u64::from(usage.cached_tokens),
                );
            }
        }
        last
    });
    svc.run_turn(req, tx).await.expect("回合成功");
    pump.await.expect("统计")
}

#[tokio::test]
async fn prefix_cache_hit_rate_climbs_across_turns() {
    let store = Store::open(":memory:").expect("store");
    store
        .upsert_provider(mock_provider())
        .await
        .expect("provider");
    let config = lumen_core::config::AppConfig::resolve(None, None).expect("配置");

    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_mock".into()),
            default_model_id: Some("lumen-mock".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            // 关掉记忆抽取，避免额外请求干扰观测（抽取节奏另有专题测试）。
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .expect("设置");

    let svc = AgentService::new(store.clone(), config, ToolRegistry::with_builtins());
    let mut session = Session::new("缓存观测");
    session.provider_id = Some("prov_mock".into());
    session.model_id = Some("lumen-mock".into());
    session.persona_id = Some(Persona::builtin_default().id);
    let session = store.create_session(session).await.expect("会话");

    let first = run_turn(&svc, &session, "第一轮：我在写一个 Rust 服务。").await;
    assert_eq!(first.1, 0, "第一轮没有可复用的前缀");

    let second = run_turn(&svc, &session, "第二轮：它需要缓存命中率高。").await;
    let rate = second.1 as f64 / second.0.max(1) as f64;
    assert!(rate > 0.6, "第二轮命中率应当过半，实际 {rate:.3}");

    let third = run_turn(&svc, &session, "第三轮：继续聊聊设计取舍。").await;
    let rate = third.1 as f64 / third.0.max(1) as f64;
    assert!(rate > 0.75, "第三轮命中率应更高，实际 {rate:.3}");

    // usage 事件必须落库，统计页才能看到真实数字。
    let overview = store.usage_overview(7).await.expect("统计");
    assert!(overview.requests >= 3, "每步都应写入一条用量事件");
    assert!(overview.cached_tokens > 0);
    let lifetime = store.usage_lifetime().await.expect("累计");
    assert_eq!(lifetime.requests, overview.requests);
}
