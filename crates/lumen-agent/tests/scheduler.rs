//! 调度器的行为测试：到期的真的跑、不到期的真的不动、坏掉的真的记下来。
//!
//! 这些用例只调 `scheduler::run_due` / `run_one`，**不启动 tick 循环**——15 秒的
//! 定时器在测试里既慢又不可靠，而「一轮 tick 该做什么」与「多久一轮」是两件事。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lumen_agent::scheduler::{self, ScheduleHost};
use lumen_agent::AgentService;
use lumen_core::models::{AppSettings, ModelSpec, Persona, Provider, ProviderKind, Role, Session};
use lumen_core::time;
use lumen_store::{NewSessionSchedule, Store};
use lumen_tools::ToolRegistry;

/// 测试用宿主：把 `AppState` 里调度器真正用到的那几件事手搓一遍。
///
/// 生产环境的 `begin_turn` 会占住 `AppState.cancels`，这里用一个集合同样表达
/// 「这个会话有回合在跑」，足以验证「同会话不并发」这条规则。
struct TestHost {
    store: Store,
    agent: AgentService,
    running: Mutex<HashSet<String>>,
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl ScheduleHost for TestHost {
    fn store(&self) -> &Store {
        &self.store
    }

    fn agent(&self) -> &AgentService {
        &self.agent
    }

    fn begin_turn(&self, session_id: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.cancels
            .lock()
            .unwrap()
            .insert(session_id.to_owned(), flag.clone());
        self.running.lock().unwrap().insert(session_id.to_owned());
        flag
    }

    fn finish_turn(&self, session_id: &str) {
        self.running.lock().unwrap().remove(session_id);
        self.cancels.lock().unwrap().remove(session_id);
    }

    fn is_running(&self, session_id: &str) -> bool {
        self.running.lock().unwrap().contains(session_id)
    }
}

fn provider(id: &str, name: &str, kind: ProviderKind, base_url: &str) -> Provider {
    Provider {
        id: id.into(),
        name: name.into(),
        kind,
        base_url: base_url.into(),
        api_key: None,
        headers: Default::default(),
        enabled: true,
        models: vec![ModelSpec::new("lumen-mock", "Lumen Mock 1.0")],
        created_at: time::now_iso(),
        updated_at: time::now_iso(),
    }
}

/// 造一个「默认提供商是 Mock」的宿主，并建一个绑好模型的会话。
async fn host(title: &str) -> (Arc<TestHost>, Session) {
    let store = Store::open(":memory:").expect("store");
    store
        .upsert_provider(provider(
            "prov_mock",
            "Lumen Mock",
            ProviderKind::Mock,
            "mock://local",
        ))
        .await
        .expect("provider");
    let config = lumen_core::config::AppConfig::resolve(None, None).expect("配置");
    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_mock".into()),
            default_model_id: Some("lumen-mock".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            // 关掉记忆抽取：它会在回合末尾再发一次请求，干扰消息条数断言。
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .expect("设置");

    let agent = AgentService::new(store.clone(), config, ToolRegistry::with_builtins());
    let mut session = Session::new(title);
    session.provider_id = Some("prov_mock".into());
    session.model_id = Some("lumen-mock".into());
    session.persona_id = Some(Persona::builtin_default().id);
    let session = store.create_session(session).await.expect("会话");

    let host = TestHost {
        store,
        agent,
        running: Mutex::new(HashSet::new()),
        cancels: Mutex::new(HashMap::new()),
    };
    (Arc::new(host), session)
}

async fn add_schedule(host: &TestHost, session: &Session, name: &str) -> String {
    host.store
        .create_session_schedule(NewSessionSchedule {
            session_id: session.id.clone(),
            name: name.into(),
            prompt: "把今天的进度整理成三条".into(),
            every_secs: 60,
            enabled: true,
        })
        .await
        .expect("定时任务")
        .id
}

fn roles(messages: &[lumen_core::models::Message]) -> Vec<Role> {
    messages.iter().map(|m| m.role).collect()
}

#[tokio::test]
async fn due_schedule_runs_a_turn_and_advances_next() {
    let (host, session) = host("到期的任务").await;
    let id = add_schedule(&host, &session, "早报").await;
    // `/run` 走的就是这条：把 next_run_at 拉到 now，于是「立刻到期」。
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    let now_before = time::now_iso();
    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 1, "到期任务应当真的跑了一轮");

    let messages = host.store.all_messages(&session.id).await.expect("消息");
    assert_eq!(
        roles(&messages),
        vec![Role::User, Role::Assistant],
        "一轮对话应当落一条 user 与一条 assistant，实际: {messages:#?}"
    );
    let user = &messages[0];
    let text = user.text();
    assert!(
        text.starts_with("[定时] 早报"),
        "首行应当是来源标签，实际: {text}"
    );
    assert!(text.contains("把今天的进度整理成三条"), "正文应当跟上");
    assert_eq!(
        user.meta["scheduleId"],
        serde_json::json!(id),
        "meta 要记下是哪条任务触发的"
    );

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(schedule.runs, 1, "跑完才记，记一次");
    assert_eq!(schedule.last_error, None);
    assert!(schedule.last_run_at.is_some());
    assert!(
        schedule.next_run_at.as_str() > now_before.as_str(),
        "next_run_at 应当前移：{} vs {}",
        schedule.next_run_at,
        now_before
    );
    assert!(schedule.enabled, "成功不改变启用状态");
    assert!(!scheduler::is_in_flight(&id), "收尾后占位必须归还");
}

#[tokio::test]
async fn not_due_schedule_is_skipped() {
    let (host, session) = host("没到期的任务").await;
    let id = add_schedule(&host, &session, "晚报").await;

    // 新建任务的 next_run_at = now + 60s，本来就没到期。
    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 0, "没到期不该跑");

    let messages = host.store.all_messages(&session.id).await.expect("消息");
    assert!(messages.is_empty(), "不该有任何消息: {messages:#?}");

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(schedule.runs, 0, "没跑就不该动计数");
    assert_eq!(schedule.last_run_at, None);
}

#[tokio::test]
async fn disabled_schedule_is_skipped() {
    let (host, session) = host("被禁用的任务").await;
    let id = add_schedule(&host, &session, "周报").await;
    // 先拉到到期，再禁用：禁用保留 next_run_at，于是这是一条「到期但关着」的任务。
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");
    host.store
        .update_session_schedule(
            &id,
            lumen_store::SessionSchedulePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("禁用");

    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 0, "禁用的任务不该被领走");
    assert!(host
        .store
        .all_messages(&session.id)
        .await
        .expect("消息")
        .is_empty());

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(schedule.runs, 0);
    assert!(!schedule.enabled, "禁用状态不该被 tick 悄悄改回来");
}

#[tokio::test]
async fn missing_session_marks_error_and_disables() {
    let (host, session) = host("会话会被删掉").await;
    let id = add_schedule(&host, &session, "孤儿任务").await;
    host.store
        .delete_session(&session.id)
        .await
        .expect("删会话");
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 0, "会话没了不算成功");

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(schedule.last_error.as_deref(), Some("会话已删除"));
    assert!(!schedule.enabled, "不可恢复的失败要自动停用");
    assert_eq!(schedule.runs, 1, "失败也要记一次执行");
    assert!(
        schedule.next_run_at.as_str() > time::now_iso().as_str(),
        "仍然要推进下一跳，否则每 tick 都会撞同一堵墙"
    );
}

#[tokio::test]
async fn running_session_defers_the_tick_without_touching_the_row() {
    let (host, session) = host("正在对话的会话").await;
    let id = add_schedule(&host, &session, "撞车的任务").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");
    // 模拟 HTTP 那边刚起了一轮，本会话正在跑。
    host.running.lock().unwrap().insert(session.id.clone());

    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 0, "同会话不并发");
    assert!(host
        .store
        .all_messages(&session.id)
        .await
        .expect("消息")
        .is_empty());

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(schedule.runs, 0);
    assert_eq!(schedule.last_error, None, "不是失败，只是让路");
    assert!(schedule.enabled);
}

#[tokio::test]
async fn provider_failure_records_last_error_but_keeps_enabled() {
    let store = Store::open(":memory:").expect("store");
    // 指向一个必然连不上的本地端口：请求立即失败，重试两次后整轮报错。
    store
        .upsert_provider(provider(
            "prov_dead",
            "连不上的提供商",
            ProviderKind::OpenAi,
            "http://127.0.0.1:1/v1",
        ))
        .await
        .expect("provider");
    let config = lumen_core::config::AppConfig::resolve(None, None).expect("配置");
    store
        .save_app_settings(AppSettings {
            default_provider_id: Some("prov_dead".into()),
            default_model_id: Some("lumen-mock".into()),
            default_persona_id: Some(Persona::builtin_default().id),
            memory_auto_extract: false,
            ..AppSettings::default()
        })
        .await
        .expect("设置");

    let agent = AgentService::new(store.clone(), config, ToolRegistry::with_builtins());
    let mut session = Session::new("提供商挂了");
    session.provider_id = Some("prov_dead".into());
    session.model_id = Some("lumen-mock".into());
    session.persona_id = Some(Persona::builtin_default().id);
    let session = store.create_session(session).await.expect("会话");
    let host = Arc::new(TestHost {
        store,
        agent,
        running: Mutex::new(HashSet::new()),
        cancels: Mutex::new(HashMap::new()),
    });

    let id = add_schedule(&host, &session, "注定失败").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 0, "回合失败不算成功执行");

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert!(
        schedule
            .last_error
            .as_deref()
            .is_some_and(|e| !e.is_empty()),
        "失败必须留下原因，实际: {:?}",
        schedule.last_error
    );
    assert!(schedule.enabled, "网络抖动不该把任务停掉");
    assert_eq!(schedule.runs, 1, "失败也算跑过一次");
    assert!(
        schedule.next_run_at.as_str() > time::now_iso().as_str(),
        "下一跳照常推进，避免每 tick 都撞同一个错误"
    );
}
