use lumen_agent::prompt::{build_system_prompt, build_turn_state};
use lumen_core::config::AppConfig;
use lumen_core::models::cost::{PromptRelease, PromptTemplate, PromptVariable, VarType};
use lumen_core::models::{AppSettings, Persona, Session};
use lumen_core::{ids, time, Error, Result};
use lumen_store::{prompt_bucket, Store};
use lumen_tools::ToolRegistry;
use serde_json::{json, Map, Value};

const NAME: &str = "prompt-test";
const ORIGINAL: &str = "原始人设正文，不应出现在模板结果中。";

struct Fixture {
    store: Store,
    config: AppConfig,
    persona: Persona,
    settings: AppSettings,
    registry: ToolRegistry,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumen-template-{}", ids::new_id()));
        let config = AppConfig::resolve(Some(dir), None).unwrap();
        let store = Store::open(config.db_path()).unwrap();
        let persona = Persona {
            system_prompt: ORIGINAL.into(),
            ..Persona::builtin_default()
        };
        let settings = AppSettings {
            memory_enabled: false,
            time_awareness: false,
            ..AppSettings::default()
        };
        Self {
            config,
            store,
            persona,
            settings,
            registry: ToolRegistry::with_builtins(),
        }
    }

    async fn session(&self, id: &str) -> Session {
        let mut session = Session::new("Prompt 测试");
        session.id = id.into();
        self.store.create_session(session).await.unwrap()
    }

    async fn template(&self, version: i64, content: &str, variables: &[&str]) {
        self.store
            .create_template(PromptTemplate {
                name: NAME.into(),
                version,
                content: content.into(),
                variables: variables
                    .iter()
                    .map(|name| PromptVariable {
                        name: (*name).into(),
                        kind: VarType::String,
                        required: true,
                        default: None,
                    })
                    .collect(),
                enabled: true,
                created_at: String::new(),
                updated_at: String::new(),
            })
            .await
            .unwrap();
    }

    async fn release(&self, canary: Option<i64>, percent: i64, revision: i64) -> PromptRelease {
        self.store
            .set_release(
                NAME,
                PromptRelease {
                    stable_version: 1,
                    canary_version: canary,
                    canary_percent: percent,
                    revision: 0,
                },
                revision,
            )
            .await
            .unwrap()
    }

    async fn bind(&self, session_id: &str, version: Option<i64>, vars: Map<String, Value>) {
        self.store
            .bind(Some(session_id), None, NAME, version, vars)
            .await
            .unwrap();
    }

    async fn prompt(&self, session: &Session) -> Result<String> {
        build_system_prompt(
            &self.store,
            &self.config,
            session,
            &self.persona,
            &self.settings,
            &self.registry,
        )
        .await
    }

    async fn turn_state(&self, session: &Session) -> String {
        build_turn_state(&self.store, &self.config, session, &self.settings).await
    }

    async fn corrupt_text(&self, sql: &'static str, value: &str) {
        // The public writes reject bad inputs. Simulate stale/corrupt persisted data.
        let value = value.to_owned();
        self.store
            .call(move |conn| {
                assert_eq!(conn.execute(sql, [&value, NAME]).unwrap(), 1);
                Ok(())
            })
            .await
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.config.data_dir);
    }
}

#[tokio::test]
async fn published_session_binding_renders_and_preserves_section_boundaries() {
    let mut fixture = Fixture::new();
    fixture.settings.timezone = "Pacific/Honolulu".into();
    let session = fixture.session("sess_render").await;
    fixture
        .template(
            1,
            "#### 自定义人设\n{{salutation}} {{persona_name}} {{session_id}}\n#### 本地日期\n{{today}} {{timezone}}",
            &["salutation", "persona_name", "session_id", "today", "timezone"],
        )
        .await;
    fixture.release(None, 0, 0).await;
    fixture
        .bind(
            &session.id,
            None,
            Map::from_iter([("salutation".into(), json!("你好"))]),
        )
        .await;

    let today = || time::local_date(&fixture.settings.timezone, chrono::Utc::now());
    let before = today();
    let prompt = fixture.prompt(&session).await.unwrap();
    assert!(prompt.starts_with("#### 自定义人设\n你好 Lumen sess_render\n#### 本地日期\n"));
    assert!([before, today()]
        .iter()
        .any(|date| prompt.contains(&format!("\n{date} Pacific/Honolulu\n\n## 工具能力\n\n"))));
    assert!(!prompt.contains(ORIGINAL));
    let capability = prompt.find("\n## 工具能力\n").unwrap();
    let style = prompt.find("\n## 回答风格\n").unwrap();
    // system 保持字节稳定：动态状态不再出现在 system 里。
    assert!(!prompt.contains("\n## 当前状态\n"));
    assert!(capability < style);

    let state = fixture.turn_state(&session).await;
    let dynamic = state.find("## 当前状态").unwrap();
    let workspace = state.find("### 工作区").unwrap();
    assert!(dynamic < workspace);
}

#[tokio::test]
async fn binding_without_release_preserves_prompt_byte_for_byte() {
    let fixture = Fixture::new();
    let session = fixture.session("sess_no_release").await;
    let original = fixture.prompt(&session).await.unwrap();
    fixture.template(1, "未发布模板正文", &[]).await;
    // Following bindings cannot normally outlive their release; seed a legacy
    // binding before its first release while still enforcing session foreign keys.
    let session_id = session.id.clone();
    fixture
        .store
        .call(move |conn| {
            conn.execute(
                "INSERT INTO prompt_bindings (id, session_id, template_name, created_at, updated_at)
                 VALUES ('pbind_stale', ?1, ?2, '', '')",
                [&session_id, NAME],
            )
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        fixture.store.release_of(NAME).await.unwrap().stable_version,
        0
    );
    assert!(original.starts_with(ORIGINAL));
    assert_eq!(fixture.prompt(&session).await.unwrap(), original);
}

#[tokio::test]
async fn user_system_key_conflict_propagates_original_bad_request() {
    let fixture = Fixture::new();
    let session = fixture.session("sess_conflict").await;
    fixture.template(1, "{{session_id}}", &["session_id"]).await;
    fixture.release(None, 0, 0).await;
    fixture.bind(&session.id, None, Map::new()).await;
    fixture
        .corrupt_text(
            "UPDATE prompt_bindings SET vars_json = ?1 WHERE template_name = ?2",
            r#"{"session_id":"spoofed"}"#,
        )
        .await;
    let error = fixture.prompt(&session).await.unwrap_err();
    assert_eq!(error.code(), "bad_request");
    assert_eq!(error.status_code(), 400);
    assert!(matches!(error, Error::BadRequest(message)
        if message == "prompt_invalid: 额外变量或系统变量: session_id"));
}

#[tokio::test]
async fn persisted_syntax_errors_and_unknown_variables_propagate() {
    let fixture = Fixture::new();
    let session = fixture.session("sess_bad_syntax").await;
    fixture.template(1, "有效正文", &[]).await;
    fixture.release(None, 0, 0).await;
    fixture.bind(&session.id, None, Map::new()).await;
    for (body, diagnostic) in [
        ("{{ }}", "占位符必须为 {{identifier}}"),
        ("{{unknown()}}", "占位符必须为 {{identifier}}"),
        ("{{unknown}}", "未声明的变量: unknown"),
    ] {
        fixture
            .corrupt_text(
                "UPDATE prompt_templates SET content = ?1 WHERE name = ?2",
                body,
            )
            .await;
        let error = fixture.prompt(&session).await.unwrap_err();
        assert_eq!(error.status_code(), 400);
        assert!(matches!(error, Error::BadRequest(message)
            if message == format!("prompt_invalid: {diagnostic}")));
    }
}

#[tokio::test]
async fn persona_binding_uses_deterministic_canary_buckets_and_endpoints() {
    let fixture = Fixture::new();
    fixture.template(1, "稳定版正文", &[]).await;
    fixture.template(2, "灰度版正文", &[]).await;
    let mut release = fixture.release(Some(2), 0, 0).await;
    fixture
        .store
        .bind(None, Some(&fixture.persona.id), NAME, None, Map::new())
        .await
        .unwrap();
    let mut sessions = Vec::new();
    for i in 0..16 {
        sessions.push(fixture.session(&format!("sess_bucket_{i}")).await);
    }
    for percent in [0, 50, 100] {
        release = fixture.release(Some(2), percent, release.revision).await;
        let mut canary_count = 0;
        for session in &sessions {
            let bucket = prompt_bucket(NAME, &session.id);
            assert_eq!(bucket, prompt_bucket(NAME, &session.id));
            assert!(bucket < 10_000);
            let is_canary = bucket < percent as u64 * 100;
            let expected = if is_canary {
                "灰度版正文"
            } else {
                "稳定版正文"
            };
            assert!(fixture.prompt(session).await.unwrap().starts_with(expected));
            canary_count += usize::from(is_canary);
        }
        match percent {
            0 => assert_eq!(canary_count, 0),
            100 => assert_eq!(canary_count, sessions.len()),
            _ => assert!(canary_count > 0 && canary_count < sessions.len()),
        }
    }
}

#[tokio::test]
async fn pinned_session_binding_takes_precedence_and_bypasses_gray_release() {
    let fixture = Fixture::new();
    fixture.template(1, "固定版正文", &[]).await;
    fixture.template(2, "灰度版正文", &[]).await;
    let pinned = fixture.session("sess_pinned").await;
    fixture.bind(&pinned.id, Some(1), Map::new()).await;
    assert!(fixture
        .prompt(&pinned)
        .await
        .unwrap()
        .starts_with("固定版正文"));

    fixture.release(Some(2), 100, 0).await;
    fixture
        .store
        .bind(None, Some(&fixture.persona.id), NAME, None, Map::new())
        .await
        .unwrap();
    let inherited = fixture.session("sess_inherited").await;
    assert!(fixture
        .prompt(&pinned)
        .await
        .unwrap()
        .starts_with("固定版正文"));
    assert!(fixture
        .prompt(&inherited)
        .await
        .unwrap()
        .starts_with("灰度版正文"));
}

#[tokio::test]
async fn missing_released_template_preserves_prompt_byte_for_byte() {
    let fixture = Fixture::new();
    let session = fixture.session("sess_missing_version").await;
    let original = fixture.prompt(&session).await.unwrap();
    fixture.template(1, "稳定版正文", &[]).await;
    fixture.template(2, "灰度版正文", &[]).await;
    fixture.release(Some(2), 100, 0).await;
    fixture.bind(&session.id, None, Map::new()).await;
    fixture
        .store
        .call(|conn| {
            // Public deletion protects release targets; simulate a dangling alias.
            assert_eq!(
                conn.execute(
                    "DELETE FROM prompt_templates WHERE name = ?1 AND version = 2",
                    [NAME]
                )
                .unwrap(),
                1
            );
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(fixture.prompt(&session).await.unwrap(), original);
}
