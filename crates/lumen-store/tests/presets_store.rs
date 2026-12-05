//! 会话预设存储层测试：唯一名、局部更新、删除与 JSON 列往返。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_core::models::{AgentPreset, ApprovalMode, MemoryScope};
use lumen_core::Error;
use lumen_store::{PresetPatch, Store};
use rusqlite::Connection;

static NEXT_DB: AtomicU64 = AtomicU64::new(0);

/// 独立临时目录（迁移用例要在 `Store::open` 之前自己把库搭成 v13）。
fn temp_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let serial = NEXT_DB.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lumen-presets-test-{}-{}-{}",
        std::process::id(),
        nanos,
        serial
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn temp_db() -> (PathBuf, Store) {
    let dir = temp_path();
    let db = dir.join("lumen.db");
    let store = Store::open(&db).expect("open store");
    (dir, store)
}

#[tokio::test]
async fn create_get_list_roundtrip() {
    let (_dir, store) = temp_db();
    // 故意乱序插入，且混入首尾空白：名字要 trim 后保存。
    for name in [" 乙 ", "amber", "甲", "Zulu"] {
        store.create_preset(AgentPreset::new(name)).await.unwrap();
    }

    let listed = store.list_presets().await.unwrap();
    assert_eq!(listed.len(), 4);
    // 四条都新建、都没套用过，顺序由 `updated_at DESC` 与 name 兜底决定——这里只对账集合，
    // 具体顺序由 `usage_fields_read_back_but_order_stays_by_name` 覆盖。
    let mut names: Vec<String> = listed.iter().map(|p| p.name.clone()).collect();
    names.sort();
    assert_eq!(
        names,
        vec!["Zulu", "amber", "乙", "甲"],
        "列表应包含 trim 后的四个名字"
    );
    for preset in &listed {
        assert_eq!(preset.use_count, 0, "新预设计数为 0");
        assert!(preset.last_used_at.is_none(), "新预设从未套用");
    }

    let first = &listed[0];
    assert!(
        first.id.starts_with("pres_"),
        "id 应为 pres_ 前缀：{}",
        first.id
    );
    assert_eq!(first.id.len(), "pres_".len() + 16, "id 应为 8 字节 hex");

    let fetched = store.get_preset(&first.id).await.unwrap();
    assert_eq!(fetched.name, first.name);
    assert_eq!(fetched.temperature, 0.7);
    assert_eq!(fetched.max_tokens, 4096);
    assert_eq!(fetched.approval, ApprovalMode::Ask);
    assert_eq!(fetched.memory_scope, MemoryScope::Session);
    assert!(fetched.time_awareness && fetched.auto_compact);
    assert_eq!(fetched.use_count, 0);
    assert!(fetched.last_used_at.is_none());
}

#[tokio::test]
async fn duplicate_names_are_rejected_after_trim() {
    let (_dir, store) = temp_db();
    store
        .create_preset(AgentPreset::new("深度研究"))
        .await
        .unwrap();

    let err = store
        .create_preset(AgentPreset::new("  深度研究  "))
        .await
        .expect_err("trim 后同名应被拒");
    assert!(
        matches!(err, Error::Conflict(_)),
        "撞名应是 Conflict，实际：{err:?}"
    );

    // 名称检查：撞名 true、排除自己后 false、没占用的 false。
    assert!(store.preset_name_taken(" 深度研究 ", None).await.unwrap());
    assert!(store
        .preset_name_taken("深度研究", Some("pres_other"))
        .await
        .unwrap());
    let own = store.list_presets().await.unwrap()[0].id.clone();
    assert!(!store
        .preset_name_taken("深度研究", Some(&own))
        .await
        .unwrap());
    assert!(!store.preset_name_taken("另一个", None).await.unwrap());
}

#[tokio::test]
async fn empty_name_is_bad_request() {
    let (_dir, store) = temp_db();
    let err = store
        .create_preset(AgentPreset::new("   "))
        .await
        .expect_err("空白名应被拒");
    assert!(
        matches!(err, Error::BadRequest(_)),
        "空白名应是 BadRequest，实际：{err:?}"
    );
    assert!(store.list_presets().await.unwrap().is_empty());
}

#[tokio::test]
async fn patch_touches_only_given_fields() {
    let (_dir, store) = temp_db();
    let mut original = AgentPreset::new("草稿");
    original.system_prompt = "你是草稿助手。".into();
    original.provider_id = Some("prov_mock".into());
    original.model_id = Some("mock-1".into());
    original.allowed_tools = vec!["read_file".into()];
    original.description = Some("原始描述".into());
    let created = store.create_preset(original).await.unwrap();

    let patch = PresetPatch {
        temperature: Some(0.2),
        ..PresetPatch::default()
    };
    let updated = store.update_preset(&created.id, patch).await.unwrap();
    assert_eq!(updated.temperature, 0.2);
    assert_eq!(updated.name, "草稿");
    assert_eq!(updated.system_prompt, "你是草稿助手。");
    assert_eq!(updated.model_id.as_deref(), Some("mock-1"));
    assert_eq!(updated.allowed_tools, vec!["read_file".to_string()]);
    assert_eq!(updated.description.as_deref(), Some("原始描述"));
    assert_eq!(updated.created_at, created.created_at, "created_at 不该变");
    assert!(
        updated.updated_at >= created.updated_at,
        "updated_at 应刷新：{} -> {}",
        created.updated_at,
        updated.updated_at
    );

    // 显式清空：Some(None) 才是“删掉这个值”，默认的 None 是“别动”。
    let cleared = store
        .update_preset(
            &created.id,
            PresetPatch {
                description: Some(None),
                model_id: Some(None),
                ..PresetPatch::default()
            },
        )
        .await
        .unwrap();
    assert!(cleared.description.is_none());
    assert!(cleared.model_id.is_none());
    assert_eq!(cleared.provider_id.as_deref(), Some("prov_mock"));

    let missing = store
        .update_preset("pres_missing", PresetPatch::default())
        .await
        .expect_err("不存在的预设应 404");
    assert!(matches!(missing, Error::NotFound(_)));
}

#[tokio::test]
async fn rename_cannot_collide() {
    let (_dir, store) = temp_db();
    let a = store
        .create_preset(AgentPreset::new("甲方案"))
        .await
        .unwrap();
    let b = store
        .create_preset(AgentPreset::new("乙方案"))
        .await
        .unwrap();

    let err = store
        .update_preset(
            &b.id,
            PresetPatch {
                name: Some(" 甲方案 ".into()),
                ..PresetPatch::default()
            },
        )
        .await
        .expect_err("改名撞已有应被拒");
    assert!(
        matches!(err, Error::Conflict(_)),
        "改名撞名应是 Conflict，实际：{err:?}"
    );
    // 失败不落库：乙方案还叫乙方案。
    assert_eq!(store.get_preset(&b.id).await.unwrap().name, "乙方案");

    let renamed = store
        .update_preset(
            &b.id,
            PresetPatch {
                name: Some("丙方案".into()),
                ..PresetPatch::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "丙方案");
    assert_eq!(store.get_preset(&a.id).await.unwrap().name, "甲方案");
}

#[tokio::test]
async fn delete_makes_it_not_found() {
    let (_dir, store) = temp_db();
    let preset = store
        .create_preset(AgentPreset::new("一次性"))
        .await
        .unwrap();
    store.delete_preset(&preset.id).await.unwrap();
    assert!(store.list_presets().await.unwrap().is_empty());

    let err = store
        .get_preset(&preset.id)
        .await
        .expect_err("删除后应 404");
    assert!(matches!(err, Error::NotFound(_)));
    let err = store
        .delete_preset(&preset.id)
        .await
        .expect_err("再删应 404");
    assert!(matches!(err, Error::NotFound(_)));
}

#[tokio::test]
async fn json_and_enum_columns_roundtrip() {
    let (_dir, store) = temp_db();
    let mut preset = AgentPreset::new("全字段");
    preset.description = Some("带描述".into());
    preset.provider_id = Some("prov_mock".into());
    preset.model_id = Some("mock-large".into());
    preset.temperature = 1.4;
    preset.top_p = 0.85;
    preset.max_tokens = 32_000;
    preset.approval = ApprovalMode::ReadOnly;
    // 未知工具名照存：白名单只描述“允许哪些”，不校验注册表里有没有。
    preset.allowed_tools = vec![
        "read_file".into(),
        "totally_unknown_tool".into(),
        "write_file".into(),
    ];
    preset.memory_scope = MemoryScope::Global;
    preset.time_awareness = false;
    preset.auto_compact = false;
    preset.prompt_template = Some("research-v3".into());
    preset.workspace_dir = Some("/tmp/lumen-preset-ws".into());

    let created = store.create_preset(preset).await.unwrap();
    let loaded = store.get_preset(&created.id).await.unwrap();
    assert_eq!(loaded.description.as_deref(), Some("带描述"));
    assert_eq!(loaded.temperature, 1.4);
    assert_eq!(loaded.top_p, 0.85);
    assert_eq!(loaded.max_tokens, 32_000);
    assert_eq!(loaded.approval, ApprovalMode::ReadOnly);
    assert_eq!(
        loaded.allowed_tools,
        vec![
            "read_file".to_string(),
            "totally_unknown_tool".to_string(),
            "write_file".to_string()
        ]
    );
    assert_eq!(loaded.memory_scope, MemoryScope::Global);
    assert!(!loaded.time_awareness);
    assert!(!loaded.auto_compact);
    assert_eq!(loaded.prompt_template.as_deref(), Some("research-v3"));
    assert_eq!(
        loaded.workspace_dir.as_deref(),
        Some("/tmp/lumen-preset-ws")
    );

    // 空列表 = 不限制工具，存成 `[]` 并能原样读回。
    let bare = store
        .create_preset(AgentPreset::new("空列表"))
        .await
        .unwrap();
    let loaded = store.get_preset(&bare.id).await.unwrap();
    assert!(loaded.allowed_tools.is_empty());
    assert!(loaded.prompt_template.is_none());
    assert!(loaded.workspace_dir.is_none());
    assert!(loaded.description.is_none());
}

#[tokio::test]
async fn skills_roundtrip_as_json_column() {
    let (_dir, store) = temp_db();
    let mut preset = AgentPreset::new("技能白名单");
    preset.skills = vec!["alpha-one".into(), "beta-two".into()];
    let created = store.create_preset(preset).await.unwrap();
    assert_eq!(created.skills, vec!["alpha-one", "beta-two"]);

    let fetched = store.get_preset(&created.id).await.unwrap();
    assert_eq!(fetched.skills, vec!["alpha-one", "beta-two"]);

    let updated = store
        .update_preset(
            &created.id,
            PresetPatch {
                skills: Some(vec!["alpha-one".into()]),
                ..PresetPatch::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.skills, vec!["alpha-one"]);
    assert_eq!(
        store.get_preset(&created.id).await.unwrap().skills,
        vec!["alpha-one"]
    );
}

// ---------------------------------------------------------------------------
// 使用计数（迁移 v14）：计数只随真正落库的套用增长
// ---------------------------------------------------------------------------

/// 从迁移源码里抠出 `r#"..."#` 的 SQL 正文（与 `knowledge_store.rs` 同一套辅助）。
fn sql_body(source: &str) -> &str {
    source
        .split_once("r#\"")
        .unwrap()
        .1
        .split_once("\"#;")
        .unwrap()
        .0
}

/// 用源码里的迁移片段搭一个 **v13** 的库：schema v1 + v2..v13，不经过 `Store::open`。
fn v13_db(path: &std::path::Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(sql_body(include_str!("../src/schema.rs")))
        .unwrap();
    for migration in [
        include_str!("../src/migrate_v2.rs"),
        include_str!("../src/migrate_v3.rs"),
        include_str!("../src/migrate_v4.rs"),
        include_str!("../src/migrate_v5.rs"),
        include_str!("../src/migrate_v6.rs"),
        include_str!("../src/migrate_v7.rs"),
        include_str!("../src/migrate_v8.rs"),
        include_str!("../src/migrate_v9.rs"),
        include_str!("../src/migrate_v10.rs"),
        include_str!("../src/migrate_v11.rs"),
        include_str!("../src/migrate_v12.rs"),
        include_str!("../src/migrate_v13.rs"),
    ] {
        conn.execute_batch(sql_body(migration)).unwrap();
    }
    conn.pragma_update(None, "user_version", 13i64).unwrap();
    conn
}

#[tokio::test]
async fn migration_v14_gives_old_rows_zero_and_null() {
    let dir = temp_path();
    let db = dir.join("lumen.db");
    {
        let conn = v13_db(&db);
        // v13 的表里还没有计数两列，这条老行就是「升级前用户已经存好的预设」。
        conn.execute(
            "INSERT INTO agent_presets(id, name, system_prompt, temperature, top_p, max_tokens,
                approval, allowed_tools, skills, memory_scope, time_awareness, auto_compact,
                created_at, updated_at)
             VALUES ('pres_0123456789abcdef', '老方案', '', 0.7, 1.0, 4096,
                'ask', '[]', '[]', 'session', 1, 1,
                '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 13, "夹具必须是 v13 库");
    }

    let store = Store::open(&db).expect("打开 v13 库应自动迁移到 v14");
    let version: i64 = {
        let conn = Connection::open(&db).unwrap();
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    };
    assert_eq!(version, lumen_store::schema::SCHEMA_VERSION);
    assert_eq!(
        version, 25,
        "迁移目标是当前 head（v25 新建 session_schedule_prompts 存被替换掉的提示词；上一版 v24 给 session_schedules 加了 recovered_at、给运行历史加了 verdict / baseline_runs / baseline_ok）"
    );

    let preset = store.get_preset("pres_0123456789abcdef").await.unwrap();
    assert_eq!(preset.name, "老方案");
    assert_eq!(preset.use_count, 0, "老行不做回填：计数从 0 开始");
    assert!(
        preset.last_used_at.is_none(),
        "老行从未被套用过，last_used_at 必须是 NULL"
    );
}

#[tokio::test]
async fn mark_preset_used_counts_and_stamps() {
    let (_dir, store) = temp_db();
    let created = store
        .create_preset(AgentPreset::new("常用方案"))
        .await
        .unwrap();
    assert_eq!(created.use_count, 0);
    assert!(created.last_used_at.is_none());

    let first = store
        .mark_preset_used(&created.id)
        .await
        .unwrap()
        .expect("预设存在时应返回更新后的行");
    assert_eq!(first.use_count, 1);
    let stamp = first.last_used_at.clone().expect("首次套用应回填时间");
    assert!(stamp.ends_with('Z'), "last_used_at 应是 RFC3339：{stamp}");
    assert_eq!(
        first.updated_at, created.updated_at,
        "套用没改配方内容，updated_at 不该动"
    );
    assert_eq!(first.name, created.name);

    let second = store.mark_preset_used(&created.id).await.unwrap().unwrap();
    assert_eq!(second.use_count, 2);
    assert!(second.last_used_at.unwrap() >= stamp, "时间只前进不后退");

    // 不存在：不写库、不报错，回 `None` 交给调用方决定。
    assert!(store
        .mark_preset_used("pres_missing")
        .await
        .unwrap()
        .is_none());

    // 复制/导入都走 `create_preset`：新行一律从 0 / NULL 起算，不继承来源的计数。
    let mut copy = created.clone();
    copy.id = AgentPreset::new_id();
    copy.name = "常用方案副本".into();
    copy.use_count = 9;
    copy.last_used_at = Some("2026-01-01T00:00:00.000Z".into());
    let saved = store.create_preset(copy).await.unwrap();
    assert_eq!(saved.use_count, 0, "新行计数从 0 开始");
    assert!(saved.last_used_at.is_none(), "新行没有「最近使用」");
    let reread = store.get_preset(&saved.id).await.unwrap();
    assert_eq!(reread.use_count, 0);
    assert!(reread.last_used_at.is_none());
}

#[tokio::test]
async fn usage_fields_read_back_but_order_stays_by_name() {
    let (_dir, store) = temp_db();
    let old = store
        .create_preset(AgentPreset::new("甲：用过两次但更早"))
        .await
        .unwrap();
    let recent = store
        .create_preset(AgentPreset::new("乙：只用过一次但最近"))
        .await
        .unwrap();
    let never = store
        .create_preset(AgentPreset::new("丙：从没套用过"))
        .await
        .unwrap();

    // 甲用两次，但最后一次比乙早：`last_used_at DESC` 要压住 `use_count DESC`。
    store.mark_preset_used(&old.id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    store.mark_preset_used(&old.id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    store.mark_preset_used(&recent.id).await.unwrap();

    let listed = store.list_presets().await.unwrap();
    let names: Vec<&str> = listed.iter().map(|preset| preset.name.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        names, sorted,
        "列表顺序只按名字，不随用量重排（管理表要稳）"
    );
    let by_name = |name: &str| listed.iter().find(|preset| preset.name == name).unwrap();
    assert_eq!(by_name(&old.name).use_count, 2);
    assert_eq!(by_name(&recent.name).use_count, 1);
    assert_eq!(by_name(&never.name).use_count, 0);
    assert!(by_name(&old.name).last_used_at.is_some());
    assert!(by_name(&recent.name).last_used_at.is_some());
    assert!(
        by_name(&never.name).last_used_at.is_none(),
        "没用过的没有时间"
    );
}
