use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use lumen_agent::{AgentService, TurnRequest};
use lumen_core::config::AppConfig;
use lumen_core::events::ChatEvent;
use lumen_core::models::{
    AttemptPhase, Budget, BudgetAction, BudgetScope, ModelRef, ModelSpec, NewRoutingRule, Provider,
    ProviderKind, RoutingMode, RoutingStrategy, Session, TraceStatus,
};
use lumen_core::{ids, time};
use lumen_store::{AttemptFilter, Store};
use lumen_tools::ToolRegistry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;

fn start_trace_id(rx: &mut mpsc::Receiver<ChatEvent>) -> String {
    let ChatEvent::TurnStarted { trace_id, .. } = rx.try_recv().unwrap() else {
        panic!("missing initial turn event");
    };
    trace_id
}

const GOOD: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":2,\"total_tokens\":10}}\n\n",
    "data: [DONE]\n\n",
);

async fn fixture() -> (AgentService, Session) {
    let dir = std::env::temp_dir().join(format!("lumen-governance-{}", ids::new_id()));
    let config = AppConfig::resolve(Some(dir), None).unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let session = store
        .create_session(Session::new("Governance fixture"))
        .await
        .unwrap();
    (
        AgentService::new(store, config, ToolRegistry::with_builtins()),
        session,
    )
}

async fn listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

async fn provider(svc: &AgentService, listener: &TcpListener, id: &str) -> ModelRef {
    let ts = time::now_iso();
    let model = ModelSpec {
        max_output: 256,
        price_in: 1.0,
        price_out: 1.0,
        ..ModelSpec::new(format!("{id}-model"), id)
    };
    let reference = ModelRef {
        provider_id: id.into(),
        model_id: model.id.clone(),
    };
    svc.store
        .upsert_provider(Provider {
            id: id.into(),
            name: id.into(),
            kind: ProviderKind::OpenAi,
            base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
            api_key: Some("fixture-key".into()),
            headers: Default::default(),
            enabled: true,
            models: vec![model],
            created_at: ts.clone(),
            updated_at: ts,
        })
        .await
        .unwrap();
    reference
}

async fn next_client(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut request = Vec::new();
    let mut chunk = [0; 2048];
    timeout(Duration::from_secs(5), async {
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            assert_ne!(n, 0);
            request.extend_from_slice(&chunk[..n]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..end]);
                let bytes = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if request.len() >= end + 4 + bytes {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    stream
}

async fn reply(listener: &TcpListener, status: &str, mime: &str, body: &str) {
    let mut client = next_client(listener).await;
    client.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
}

fn fixed(session: &Session, model: ModelRef, text: &str) -> TurnRequest {
    let mut req = TurnRequest::new(&session.id, text);
    req.provider_id = Some(model.provider_id);
    req.model_id = Some(model.model_id);
    req
}

async fn scope_budget(svc: &AgentService, session: &Session, tokens: i64) {
    let timestamp = time::now_iso();
    svc.store
        .upsert_budget(Budget {
            id: ids::new_id(),
            scope: BudgetScope::Session,
            session_id: Some(session.id.clone()),
            enabled: true,
            limit_microusd: None,
            limit_tokens: Some(tokens),
            warn_percent: 99,
            action: BudgetAction::Block,
            created_at: timestamp.clone(),
            updated_at: timestamp,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn http_500_retries_and_trace_contains_only_metadata() {
    let (svc, session) = fixture().await;
    let upstream = listener().await;
    let model = provider(&svc, &upstream, "retry").await;
    let upstream_task = tokio::spawn(async move {
        reply(
            &upstream,
            "500 Internal Server Error",
            "application/json",
            "{\"error\":{\"message\":\"temporary\"}}",
        )
        .await;
        reply(&upstream, "200 OK", "text/event-stream", GOOD).await;
    });
    let (tx, mut rx) = mpsc::channel(128);
    let secret = "private-prompt-never-in-trace-15e993";
    let _outcome = svc
        .run_turn(fixed(&session, model, secret), tx)
        .await
        .unwrap();
    upstream_task.await.unwrap();
    let trace_id = start_trace_id(&mut rx);
    let mut failure = None;
    while let Some(event) = rx.recv().await {
        if let ChatEvent::AttemptFailed { delay_ms, .. } = event {
            failure = delay_ms;
        }
    }
    assert!(failure.is_some_and(|ms| (125..=250).contains(&ms)));
    let attempts = svc
        .store
        .list_attempts(AttemptFilter {
            turn_id: Some(trace_id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(attempts.len(), 2);
    let first = attempts
        .iter()
        .find(|attempt| attempt.outcome.as_deref() == Some("error"))
        .unwrap();
    let success = attempts
        .iter()
        .find(|attempt| attempt.outcome.as_deref() == Some("ok"))
        .unwrap();
    assert_eq!(success.retry_of.as_deref(), Some(first.id.as_str()));
    let trace = svc.store.get_trace(&trace_id).await.unwrap();
    let spans = svc.store.spans_of(&trace_id).await.unwrap();
    assert_eq!(trace.status, TraceStatus::Complete);
    assert_eq!(trace.summary["attempts"], 2);
    for name in ["route", "admit", "backoff", "dispatch", "settle"] {
        assert!(spans.iter().any(|span| span.name == name), "missing {name}");
    }
    assert!(!serde_json::to_string(&(trace, spans))
        .unwrap()
        .contains(secret));
    let assistant = svc
        .store
        .all_messages(&session.id)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(assistant.meta["traceId"], trace_id);
}

#[tokio::test]
async fn auth_falls_back_to_another_provider() {
    let (svc, session) = fixture().await;
    let high = listener().await;
    let low = listener().await;
    let primary = provider(&svc, &high, "primary").await;
    let fallback = provider(&svc, &low, "fallback").await;
    svc.store
        .create_routing_rule(NewRoutingRule {
            name: "auto".into(),
            enabled: true,
            priority: 1,
            session_id: Some(session.id.clone()),
            persona_id: None,
            task_tags: vec![],
            min_input_tokens: None,
            max_input_tokens: None,
            max_attempt_microusd: None,
            strategy: RoutingStrategy {
                primary,
                fallbacks: vec![fallback],
                tool_loop: None,
                final_answer: None,
            },
        })
        .await
        .unwrap();
    let mock = tokio::spawn(async move {
        tokio::join!(
            reply(
                &high,
                "401 Unauthorized",
                "application/json",
                "{\"error\":{\"message\":\"bad key\"}}"
            ),
            reply(&low, "200 OK", "text/event-stream", GOOD)
        );
    });
    let mut req = TurnRequest::new(&session.id, "test fallback");
    req.routing_mode = Some(RoutingMode::Auto);
    let (tx, mut rx) = mpsc::channel(128);
    svc.run_turn(req, tx).await.unwrap();
    mock.await.unwrap();
    let trace_id = start_trace_id(&mut rx);
    let trace = svc.store.get_trace(&trace_id).await.unwrap();
    assert_eq!(trace.summary["switched"], true);
    assert_eq!(trace.summary["attempts"], 2);
    assert_eq!(
        trace.summary["providers"],
        serde_json::json!(["fallback", "primary"])
    );
}

#[tokio::test]
async fn budget_block_audits_rejection_without_dispatch() {
    let (svc, session) = fixture().await;
    let upstream = listener().await;
    let model = provider(&svc, &upstream, "blocked").await;
    scope_budget(&svc, &session, 1).await;
    let (tx, mut rx) = mpsc::channel(128);
    let error = svc
        .run_turn(fixed(&session, model, "budget block"), tx)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("预算"));
    let mut trace_id = None;
    while let Some(event) = rx.recv().await {
        if let ChatEvent::TurnStarted { trace_id: id, .. } = event {
            trace_id = Some(id);
        }
    }
    let trace_id = trace_id.unwrap();
    let spans = svc.store.spans_of(&trace_id).await.unwrap();
    assert!(spans
        .iter()
        .any(|span| span.name == "admit" && span.attrs["status"] == "blocked"));
    assert!(!spans.iter().any(|span| span.name == "dispatch"));
    let attempts = svc
        .store
        .list_attempts(AttemptFilter {
            turn_id: Some(trace_id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        attempts.is_empty(),
        "rejected reservations must not occupy the ledger"
    );
    assert!(timeout(Duration::from_millis(30), upstream.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn canceled_after_dispatch_settles_attempt_and_trace() {
    let (svc, session) = fixture().await;
    let upstream = listener().await;
    let model = provider(&svc, &upstream, "cancel").await;
    let mut req = fixed(&session, model, "cancel me");
    let flag = Arc::new(AtomicBool::new(false));
    req.cancel = Some(Arc::clone(&flag));
    let (tx, mut rx) = mpsc::channel(128);
    let (outcome, _) = tokio::join!(svc.run_turn(req, tx), async {
        let _client = next_client(&upstream).await;
        flag.store(true, Ordering::Release);
    });
    let outcome = outcome.unwrap();
    assert!(outcome.canceled);
    let trace_id = start_trace_id(&mut rx);
    let attempts = svc
        .store
        .list_attempts(AttemptFilter {
            turn_id: Some(trace_id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].outcome.as_deref(), Some("canceled"));
    assert_eq!(attempts[0].phase_state, AttemptPhase::Settled);
    assert_eq!(
        svc.store.get_trace(&trace_id).await.unwrap().status,
        TraceStatus::Canceled
    );
}

#[tokio::test]
async fn cumulative_usage_exceeding_budget_stops_before_text_and_settles() {
    let (svc, session) = fixture().await;
    let upstream = listener().await;
    let model = provider(&svc, &upstream, "stream-budget").await;
    // 预算要比「准入报价」高、又比「上游自报用量」低，才测得到「生成中途停」。
    // 报价 = 输入估算 × 1.2 + max_output(256)；输入估算里含全部内置工具的 schema，
    // 工具一多就上万（28 个工具时约 10.4k → 报价 12.7k），所以预算取 16k 留余量，
    // 判据交给下面自报的 20k tokens。若哪天准入就直接拒绝，断言里的「实际错误」
    // 会打出 `预算已用尽：session:tokens`，届时按新的报价抬预算即可。
    scope_budget(&svc, &session, 16_000).await;
    let mock = tokio::spawn(async move {
        let mut client = next_client(&upstream).await;
        // Deliberately leave the body open. A correct hard stop does not await [DONE].
        client.write_all(concat!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 10000\r\n\r\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20000,\"completion_tokens\":10,\"total_tokens\":20010}}\n\n").as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    let (tx, mut rx) = mpsc::channel(128);
    let error = timeout(
        Duration::from_secs(5),
        svc.run_turn(fixed(&session, model, "large reported usage"), tx),
    )
    .await
    .unwrap()
    .unwrap_err();
    mock.abort();
    assert!(mock.await.unwrap_err().is_cancelled());
    assert!(
        error.to_string().contains("生成过程中"),
        "实际错误：{error}"
    );
    while let Some(event) = rx.recv().await {
        assert!(!matches!(event, ChatEvent::TextDelta { .. }));
    }
    let attempts = svc
        .store
        .list_attempts(AttemptFilter {
            session_id: Some(session.id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts[0].outcome.as_deref(),
        Some("budget_blocked_during_stream")
    );
    assert_eq!(attempts[0].phase_state, AttemptPhase::Settled);
}
