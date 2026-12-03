//! 候选技能（`skill-drafts/<name>.md`）的集成测试。
//!
//! 候选与技能平级、不进技能库：这里逐条验证「模型只能提、采纳权在人」的存储侧语义。
//! 每个用例用 `std::env::temp_dir()` 下的独立目录，`Drop` 清理。

use std::path::PathBuf;

use lumen_store::{DraftOrigin, SkillStore, MAX_DRAFTS};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "lumen-skill-drafts-{}",
            lumen_core::ids::prefixed("temp")
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn skills(&self) -> PathBuf {
        self.0.join("skills")
    }

    fn drafts(&self) -> PathBuf {
        self.0.join("skill-drafts")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn origin() -> DraftOrigin {
    DraftOrigin::new("session:s_test", Some("s_test".to_string()))
}

fn assert_status<T: std::fmt::Debug>(result: lumen_core::Result<T>, status: u16) {
    match result {
        Err(err) => assert_eq!(err.status_code(), status, "错误码不符: {err:?}"),
        Ok(value) => panic!("期望 HTTP {status} 的错误，实际成功：{value:?}"),
    }
}

#[test]
fn drafts_root_is_sibling_of_skills() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    assert_eq!(store.drafts_root(), tmp.drafts());
    // 什么都没写：列候选是空表、目录也不该被创建。
    assert!(store.list_drafts().unwrap().is_empty());
    assert!(!tmp.drafts().exists());
}

#[test]
fn save_read_and_overwrite_same_draft() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());

    let first = store
        .save_draft("draft-one", "第一次提的说明", "正文一\n", &origin())
        .unwrap();
    assert_eq!(first.name, "draft-one");
    assert_eq!(first.description, "第一次提的说明");
    assert_eq!(first.proposed_by, "session:s_test");
    assert_eq!(first.source_session.as_deref(), Some("s_test"));
    assert!(first.proposed_at.ends_with('Z'), "{}", first.proposed_at);
    assert!(first.warnings.is_empty(), "{:?}", first.warnings);

    // 候选就是一个平铺文件，不是目录。
    let path = tmp.drafts().join("draft-one.md");
    assert!(path.is_file());
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.starts_with("---\nname: draft-one\n"), "{raw}");
    assert!(raw.contains("description: \"第一次提的说明\""), "{raw}");
    assert!(raw.contains("proposed-by: \"session:s_test\""), "{raw}");
    assert!(raw.contains("source-session: \"s_test\""), "{raw}");

    let draft = store.read_draft("draft-one").unwrap();
    // 与技能正文一致：frontmatter 之后的第一个换行会留在 body 开头。
    assert_eq!(draft.body.trim(), "正文一");
    assert_eq!(draft.summary.bytes, raw.len() as u64);

    // 同名候选覆盖，不报错，也不产生第二份文件。
    store
        .save_draft("draft-one", "改过的说明", "正文二\n", &origin())
        .unwrap();
    let draft = store.read_draft("draft-one").unwrap();
    assert_eq!(draft.summary.description, "改过的说明");
    assert_eq!(draft.body.trim(), "正文二");
    assert_eq!(store.list_drafts().unwrap().len(), 1);
}

#[test]
fn description_falls_back_to_body_first_line() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    let summary = store
        .save_draft("no-desc", "", "第一行说明\n\n正文", &origin())
        .unwrap();
    assert_eq!(summary.description, "第一行说明");
}

#[test]
fn save_draft_rejects_name_of_existing_skill() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    store.save("real-skill", "真技能").unwrap();

    let err = store
        .save_draft("real-skill", "候选", "正文", &origin())
        .expect_err("同名真技能应冲突");
    assert_eq!(err.status_code(), 409);
    let message = format!("{err:?}");
    assert!(message.contains("skill_write"), "{message}");
    assert!(message.contains("/skills"), "{message}");
    // 冲突时不该顺手建候选文件。
    assert!(!tmp.drafts().join("real-skill.md").exists());
}

#[test]
fn list_is_sorted_by_proposed_at_desc_then_name() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    store.save_draft("alpha", "a", "x", &origin()).unwrap();
    // 时间戳是毫秒精度：同毫秒内写入会并列，靠名字兜底；这里睡够 3ms 保证严格降序。
    std::thread::sleep(std::time::Duration::from_millis(3));
    store.save_draft("beta", "b", "x", &origin()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    store.save_draft("gamma", "g", "x", &origin()).unwrap();

    let names: Vec<String> = store
        .list_drafts()
        .unwrap()
        .into_iter()
        .map(|item| item.name)
        .collect();
    assert_eq!(names, vec!["gamma", "beta", "alpha"]);
}

#[test]
fn corrupt_draft_is_skipped_not_fatal() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    store.save_draft("good", "ok", "x", &origin()).unwrap();
    std::fs::create_dir_all(tmp.drafts()).unwrap();
    // 手写坏文件不该让整批列表失败。
    std::fs::write(tmp.drafts().join("bad name.md"), "没有 frontmatter").unwrap();
    std::fs::write(tmp.drafts().join("notes.txt"), "随便").unwrap();

    let items = store.list_drafts().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "good");
}

#[test]
fn delete_draft_and_missing() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    store.save_draft("gone", "d", "x", &origin()).unwrap();
    store.delete_draft("gone").unwrap();
    assert!(!tmp.drafts().join("gone.md").exists());
    assert!(store.list_drafts().unwrap().is_empty());
    assert_status(store.delete_draft("gone"), 404);
    assert_status(store.read_draft("gone"), 404);
}

#[test]
fn promote_moves_draft_into_skill_library() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    store
        .save_draft(
            "promoted",
            "从候选采纳",
            "## 步骤\n\n1. 做点什么\n",
            &origin(),
        )
        .unwrap();

    let skill = store.promote_draft("promoted", false).unwrap();
    assert_eq!(skill.summary.name, "promoted");
    assert_eq!(skill.summary.description, "从候选采纳");
    assert!(skill.summary.enabled);
    assert_eq!(skill.body.trim(), "## 步骤\n\n1. 做点什么");
    // 溯源字段被写进技能 frontmatter。
    let raw = std::fs::read_to_string(tmp.skills().join("promoted/SKILL.md")).unwrap();
    assert!(raw.contains("proposed-by: \"session:s_test\""), "{raw}");
    assert!(raw.contains("enabled: true"), "{raw}");

    // 采纳后候选消失，技能出现。
    assert!(!tmp.drafts().join("promoted.md").exists());
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn promote_conflicts_unless_overwrite() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    // 先有候选，之后真技能才出现（模型另写了同名技能）：这正是需要 overwrite 的场景。
    store
        .save_draft("taken", "新说明", "新正文", &origin())
        .unwrap();
    store.save("taken", "旧版本").unwrap();

    let err = store.promote_draft("taken", false).expect_err("默认不覆盖");
    assert_eq!(err.status_code(), 409);
    assert!(format!("{err:?}").contains("overwrite"));

    let skill = store.promote_draft("taken", true).unwrap();
    assert_eq!(skill.summary.description, "新说明");
    assert_eq!(skill.body.trim(), "新正文");
    assert_eq!(store.read("taken").unwrap().body.trim(), "新正文");
    assert!(store.list_drafts().unwrap().is_empty());
}

#[test]
fn promote_missing_draft_is_not_found() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    assert_status(store.promote_draft("nothing", true), 404);
}

#[test]
fn invalid_names_are_bad_request() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for name in ["", "Upper", "../escape", "has space", "a/b"] {
        assert_status(store.save_draft(name, "d", "b", &origin()), 400);
        assert_status(store.read_draft(name), 400);
        assert_status(store.delete_draft(name), 400);
        assert_status(store.promote_draft(name, true), 400);
    }
}

#[test]
fn oversized_body_is_bad_request() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    let huge = "x".repeat(256 * 1024 + 1);
    let err = store
        .save_draft("huge", "d", &huge, &origin())
        .expect_err("超过 256 KiB 应拒绝");
    assert_eq!(err.status_code(), 400);
    assert!(!tmp.drafts().join("huge.md").exists());
}

#[test]
fn draft_count_is_capped() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for index in 0..MAX_DRAFTS {
        store
            .save_draft(&format!("draft-{index:03}"), "d", "b", &origin())
            .unwrap_or_else(|err| panic!("第 {index} 个候选写入失败: {err:?}"));
    }
    assert_eq!(store.list_drafts().unwrap().len(), MAX_DRAFTS);

    let err = store
        .save_draft("one-too-many", "d", "b", &origin())
        .expect_err("超过 200 个应拒绝");
    assert_eq!(err.status_code(), 400);
    let message = format!("{err:?}");
    assert!(message.contains("采纳"), "{message}");

    // 覆盖已有候选不受上限影响。
    store
        .save_draft("draft-000", "d2", "b2", &origin())
        .unwrap();
    // 删掉一个就能再写新的。
    store.delete_draft("draft-001").unwrap();
    store
        .save_draft("one-too-many", "d", "b", &origin())
        .unwrap();
}
