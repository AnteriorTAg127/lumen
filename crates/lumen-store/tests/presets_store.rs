//! 会话预设存储层测试：唯一名、局部更新、删除与 JSON 列往返。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_core::models::{AgentPreset, ApprovalMode, MemoryScope};
use lumen_core::Error;
use lumen_store::{PresetPatch, Store};

static NEXT_DB: AtomicU64 = AtomicU64::new(0);

fn temp_db() -> (PathBuf, Store) {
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
    let db = dir.join("lumen.db");
    let store = Store::open(&db).expect("open store");
    (dir, store)
}

#[tokio::test]
async fn create_get_list_sorted_by_name() {
    let (_dir, store) = temp_db();
    // 故意乱序插入，且混入首尾空白：列表要按 trim 后的 name 升序。
    for name in [" 乙 ", "amber", "甲", "Zulu"] {
        store.create_preset(AgentPreset::new(name)).await.unwrap();
    }

    let listed = store.list_presets().await.unwrap();
    assert_eq!(listed.len(), 4);
    // Rust 的字符串序就是 UTF-8 字节序，和 SQLite BINARY 排序一致，可直接对照。
    let mut expected: Vec<String> = listed.iter().map(|p| p.name.clone()).collect();
    expected.sort();
    let names: Vec<String> = listed.iter().map(|p| p.name.clone()).collect();
    assert_eq!(names, expected, "list_presets 应按 name 升序");
    assert!(names.contains(&"乙".to_string()), "名字应被 trim 后保存");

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
