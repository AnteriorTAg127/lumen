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
use lumen_store::{NewSessionSchedule, ScheduleRunOutcome, Store};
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
    assert_eq!(
        user.meta["scheduleName"],
        serde_json::json!("早报"),
        "名字也写进来：任务被改名或删掉之后，这条聊天记录仍能说明来历"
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

/// 把一段文本压成「压平空白 + 截断」的形式，与调度器里的规则一致：
/// 摘要里不许有换行，长度上限 200 字符，截断时末尾补 `…`。
fn flattened(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
async fn successful_run_stores_message_id_and_summary() {
    let (host, session) = host("记录产出").await;
    let id = add_schedule(&host, &session, "记录这一轮").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    let ran = scheduler::run_due(&host).await;
    assert_eq!(ran, 1, "到期任务应当真的跑了一轮");

    let messages = host.store.all_messages(&session.id).await.expect("消息");
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .expect("一轮对话至少要落一条 assistant");

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(
        schedule.last_message_id.as_deref(),
        Some(last_assistant.id.as_str()),
        "last_message_id 要指向会话里最后一条 assistant：{messages:#?}"
    );

    let summary = schedule
        .last_summary
        .as_deref()
        .expect("成功一轮必须留摘要");
    assert!(!summary.trim().is_empty(), "摘要不能是空白");
    assert!(!summary.contains('\n'), "摘要要压成一行，实际: {summary:?}");
    let expected = flattened(&last_assistant.text());
    assert!(
        expected.starts_with(summary.trim_end_matches('…')),
        "摘要应当是最后一条 assistant 文本的前缀：摘要 {summary:?} / 原文 {expected:?}"
    );
    assert_eq!(schedule.runs, 1, "跑完才记，记一次");
    assert_eq!(schedule.last_error, None, "成功要把上一次的错误清掉");
}

#[tokio::test]
async fn failed_run_keeps_previous_summary() {
    let (host, session) = host("失败不清摘要").await;
    let id = add_schedule(&host, &session, "先成功后失败").await;

    // 第一轮：Mock 正常回一段，落一条摘要。
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");
    assert_eq!(scheduler::run_due(&host).await, 1, "第一轮应当成功");
    let after_ok = host.store.get_session_schedule(&id).await.expect("任务");
    let previous_summary = after_ok.last_summary.clone().expect("第一次成功要留摘要");
    let previous_message_id = after_ok
        .last_message_id
        .clone()
        .expect("第一次成功要留消息 id");

    // 第二轮：把会话指到一个必然连不上的提供商。链上只有主候选（非 auto 路由没有
    // fallback），所以这一轮一定失败，不会回落到 Mock。
    host.store
        .upsert_provider(provider(
            "prov_dead",
            "连不上的提供商",
            ProviderKind::OpenAi,
            "http://127.0.0.1:1/v1",
        ))
        .await
        .expect("provider");
    let mut broken = host.store.get_session(&session.id).await.expect("会话");
    broken.provider_id = Some("prov_dead".into());
    host.store.update_session(broken).await.expect("改会话");

    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");
    assert_eq!(scheduler::run_due(&host).await, 0, "第二轮注定失败");

    let after_fail = host.store.get_session_schedule(&id).await.expect("任务");
    assert!(
        after_fail
            .last_error
            .as_deref()
            .is_some_and(|e| !e.is_empty()),
        "失败必须留下原因，实际: {:?}",
        after_fail.last_error
    );
    assert_eq!(
        after_fail.last_summary.as_deref(),
        Some(previous_summary.as_str()),
        "失败不清上一次的摘要（COALESCE 保留旧值）"
    );
    assert_eq!(
        after_fail.last_message_id.as_deref(),
        Some(previous_message_id.as_str()),
        "失败也不动上一次的消息 id"
    );
    assert_eq!(after_fail.runs, 2, "两次都被记了");
}

#[tokio::test]
async fn long_reply_is_truncated_to_200_chars() {
    let (host, session) = host("长回复截断").await;
    let id = add_schedule(&host, &session, "长文任务").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    assert_eq!(scheduler::run_due(&host).await, 1, "应当跑成功一轮");

    let messages = host.store.all_messages(&session.id).await.expect("消息");
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .expect("要有一条 assistant");
    let raw = flattened(&last_assistant.text());
    assert!(
        raw.chars().count() > 200,
        "Mock 的普通回复本来就超过 200 字符，这条用例才有意义（实际 {} 字符）",
        raw.chars().count()
    );

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    let summary = schedule.last_summary.as_deref().expect("要有摘要");
    let chars = summary.chars().count();
    assert!(
        chars <= 201,
        "摘要（含省略号）不超过 201 字符，实际 {chars}"
    );
    assert!(
        summary.ends_with('…'),
        "被截断时要补省略号，实际: {summary:?}"
    );
    assert_eq!(
        summary.chars().count(),
        201,
        "200 个字符 + 一个省略号，不多不少"
    );
    let head: String = summary.chars().take(200).collect();
    assert_eq!(
        head,
        raw.chars().take(200).collect::<String>(),
        "前 200 字符要原样保留"
    );
}

#[tokio::test]
async fn successful_run_records_ok_history() {
    let (host, session) = host("历史：成功一轮").await;
    let id = add_schedule(&host, &session, "留一条 ok").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    assert_eq!(scheduler::run_due(&host).await, 1, "应当跑成功一轮");

    // `list_schedule_runs(id, 10)`：一行一轮，最新在前。
    let runs = host
        .store
        .list_schedule_runs(&id, 10)
        .await
        .expect("运行历史");
    assert_eq!(runs.len(), 1, "跑一轮只该有一条历史：{runs:#?}");
    let run = &runs[0];
    assert_eq!(run.schedule_id, id, "历史要挂在触发它的那条任务上");
    assert_eq!(run.outcome, ScheduleRunOutcome::Ok, "成功一轮的结局是 ok");

    let messages = host.store.all_messages(&session.id).await.expect("消息");
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .expect("成功一轮要落一条 assistant");
    assert_eq!(
        run.message_id.as_deref(),
        Some(last_assistant.id.as_str()),
        "ok 必须带产出消息的 id（页面上要能直链过去）：{messages:#?}"
    );
    assert_eq!(run.error, None, "ok 没有错误");
}

#[tokio::test]
async fn failed_run_records_failed_history_with_error() {
    let (host, session) = host("历史：失败一轮").await;
    // 指向一个必然连不上的本地端口：请求立即失败，重试两次后整轮报错。
    // 非 auto 路由没有 fallback，链上只有主候选，不会回落到 Mock。
    host.store
        .upsert_provider(provider(
            "prov_dead",
            "连不上的提供商",
            ProviderKind::OpenAi,
            "http://127.0.0.1:1/v1",
        ))
        .await
        .expect("provider");
    let mut broken = host.store.get_session(&session.id).await.expect("会话");
    broken.provider_id = Some("prov_dead".into());
    host.store.update_session(broken).await.expect("改会话");

    let id = add_schedule(&host, &session, "留一条 failed").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    assert_eq!(scheduler::run_due(&host).await, 0, "回合失败不算成功执行");

    let runs = host
        .store
        .list_schedule_runs(&id, 10)
        .await
        .expect("运行历史");
    assert_eq!(runs.len(), 1, "失败也要留一条历史：{runs:#?}");
    let run = &runs[0];
    assert_eq!(run.outcome, ScheduleRunOutcome::Failed, "回合失败 → failed");
    assert!(
        run.error.as_deref().is_some_and(|e| !e.is_empty()),
        "failed 必须带错误原因，实际: {:?}",
        run.error
    );
    let chars = run.error.as_deref().unwrap_or_default().chars().count();
    assert!(
        chars <= 500,
        "错误串进库前截到 500 字符（上游错误体可能是整段 HTML），实际 {chars}"
    );
    assert_eq!(run.message_id, None, "失败的一轮没有产出消息");
}

#[tokio::test]
async fn history_does_not_break_the_turn() {
    let (host, session) = host("历史不挡主流程").await;
    let id = add_schedule(&host, &session, "两者都要写成功").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    assert_eq!(scheduler::run_due(&host).await, 1, "历史写入不该挡住这一轮");

    // 「历史写失败只 warn」是刻意的，但那条路径在公开 API 上造不出来：
    // `record_schedule_run` 与聚合写共用同一个 `Store`，要让它单独失败得先把库弄坏，
    // 那时聚合写也会跟着失败，断言的就不再是「历史失败不影响回合」了。所以这里钉的是
    // 正常态——**历史写成功 + 聚合结果也写成功**两者同时成立。只要调度器仍然先历史、
    // 后聚合，且历史失败只 `warn!`（不向上返回错误），任何一轮成功都该是这个形状。
    let runs = host
        .store
        .list_schedule_runs(&id, 10)
        .await
        .expect("运行历史");
    assert_eq!(runs.len(), 1, "历史写成功");
    assert_eq!(runs[0].outcome, ScheduleRunOutcome::Ok);

    let schedule = host.store.get_session_schedule(&id).await.expect("任务");
    assert_eq!(schedule.runs, 1, "聚合结果也写成功");
    assert_eq!(
        schedule.last_message_id.as_deref(),
        runs[0].message_id.as_deref(),
        "聚合的 last_message_id 与历史里的 message_id 指向同一条消息"
    );
    assert_eq!(schedule.last_error, None);
}

/// 0.100.0：历史除了结局，还要记「跑了几步、停在哪」。
///
/// Mock 回合是一问一答：模型回一段文本就收尾，所以 `steps >= 1`（至少一次模型往返）、
/// 停因是 `text`。这与 `failed_run_records_error_stop_reason` 的 `0 / error` 正好成对。
#[tokio::test]
async fn run_history_records_steps_and_stop_reason() {
    let (host, session) = host("历史：记步数与停因").await;
    let id = add_schedule(&host, &session, "记下跑了几步").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    assert_eq!(scheduler::run_due(&host).await, 1, "应当跑成功一轮");

    let runs = host
        .store
        .list_schedule_runs(&id, 10)
        .await
        .expect("运行历史");
    assert_eq!(runs.len(), 1, "跑一轮只该有一条历史：{runs:#?}");
    let run = &runs[0];
    assert_eq!(run.outcome, ScheduleRunOutcome::Ok);
    assert!(
        run.steps >= 1,
        "成功一轮至少走一步（一次模型往返），实际 {} 步",
        run.steps
    );
    assert_eq!(
        run.stop_reason.as_deref(),
        Some("text"),
        "有问有答的一轮，停因是 text"
    );
}

/// 失败的一轮没有「步」可言：`steps == 0`、停因是 `error`，而不是从工具调用数猜出来的值。
#[tokio::test]
async fn failed_run_records_error_stop_reason() {
    let (host, session) = host("历史：失败一轮的停因").await;
    // 必然连不上的本地端口：整轮在第一次往返就失败，一步都没走完。
    host.store
        .upsert_provider(provider(
            "prov_dead",
            "连不上的提供商",
            ProviderKind::OpenAi,
            "http://127.0.0.1:1/v1",
        ))
        .await
        .expect("provider");
    let mut broken = host.store.get_session(&session.id).await.expect("会话");
    broken.provider_id = Some("prov_dead".into());
    host.store.update_session(broken).await.expect("改会话");

    let id = add_schedule(&host, &session, "注定失败的那一轮").await;
    host.store
        .mark_session_schedule_due(&id)
        .await
        .expect("拉到到期");

    assert_eq!(scheduler::run_due(&host).await, 0, "回合失败不算成功执行");

    let runs = host
        .store
        .list_schedule_runs(&id, 10)
        .await
        .expect("运行历史");
    assert_eq!(runs.len(), 1, "失败也要留一条历史：{runs:#?}");
    let run = &runs[0];
    assert_eq!(run.outcome, ScheduleRunOutcome::Failed);
    assert_eq!(
        run.steps, 0,
        "失败的一轮是 0 步，不要拿 tool_calls + 1 去猜"
    );
    assert_eq!(
        run.stop_reason.as_deref(),
        Some("error"),
        "停因与结局同源：回合失败 → error"
    );
}
