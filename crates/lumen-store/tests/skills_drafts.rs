//! 候选技能（`skill-drafts/<name>.md`）的集成测试。
//!
//! 候选与技能平级、不进技能库：这里逐条验证「模型只能提、采纳权在人」的存储侧语义。
//! 每个用例用 `std::env::temp_dir()` 下的独立目录，`Drop` 清理。

use std::path::PathBuf;

use lumen_store::{
    DraftBucket, DraftOrigin, SkillStore, MAX_DRAFTS, SLEEPING_AFTER_DAYS, STALE_AFTER_DAYS,
};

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

// ---------------------------------------------------------------------------
// 沉睡分档与批量清理：`age_days` 一律按 `updated_at` 算，不看 `proposed_at`。
// 改时间的办法是直接改文件里的 `updated-at:` 行（frontmatter 是扁平文本），
// 这样测试不依赖额外的时间注入接口。
// ---------------------------------------------------------------------------

/// 把候选 frontmatter 里的某一行时间改成 `days` 天前。
fn backdate(tmp: &TempDir, name: &str, field: &str, days: i64) {
    let path = tmp.drafts().join(format!("{name}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    let stamp = chrono::Utc::now() - chrono::TimeDelta::try_days(days).unwrap();
    let line = format!(
        "{field}: {}",
        stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let mut replaced = false;
    let mut out = String::new();
    for current in text.lines() {
        if current.starts_with(&format!("{field}:")) {
            out.push_str(&line);
            replaced = true;
        } else {
            out.push_str(current);
        }
        out.push('\n');
    }
    assert!(replaced, "候选 {name} 缺少 {field} 行");
    std::fs::write(&path, out).unwrap();
}

fn touch(tmp: &TempDir, name: &str, days: i64) {
    backdate(tmp, name, "updated-at", days);
}

fn find(store: &SkillStore, name: &str) -> lumen_store::DraftSummary {
    store
        .list_drafts()
        .unwrap()
        .into_iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("候选 {name} 不在列表里"))
}

#[test]
fn bucket_boundaries_sit_on_7_and_30_days() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for (name, days) in [
        ("fresh-six", 6),
        ("stale-seven", 7),
        ("stale-29", 29),
        ("sleeping-30", 30),
    ] {
        store.save_draft(name, "d", "b", &origin()).unwrap();
        touch(&tmp, name, days);
    }

    for (name, days, bucket) in [
        ("fresh-six", 6, DraftBucket::Fresh),
        ("stale-seven", 7, DraftBucket::Stale),
        ("stale-29", 29, DraftBucket::Stale),
        ("sleeping-30", 30, DraftBucket::Sleeping),
    ] {
        let summary = find(&store, name);
        assert_eq!(summary.age_days, days, "{name} 的年龄不对");
        assert_eq!(summary.bucket, bucket, "{name} 的分档不对");
        assert_eq!(summary.bucket.as_str(), bucket.as_str());
    }

    // 阈值常量就是分档边界本身，别再各处写字面量。
    assert_eq!(DraftBucket::of(STALE_AFTER_DAYS - 1), DraftBucket::Fresh);
    assert_eq!(DraftBucket::of(STALE_AFTER_DAYS), DraftBucket::Stale);
    assert_eq!(DraftBucket::of(SLEEPING_AFTER_DAYS - 1), DraftBucket::Stale);
    assert_eq!(DraftBucket::of(SLEEPING_AFTER_DAYS), DraftBucket::Sleeping);
    // 未来时间（时钟回拨）按 0 天算，不该算成负数或极老。
    assert_eq!(DraftBucket::of(-5), DraftBucket::Fresh);
    assert_eq!(DraftBucket::of(0), DraftBucket::Fresh);
}

#[test]
fn bucket_parses_case_insensitively_and_rejects_others() {
    for (text, bucket) in [
        ("fresh", DraftBucket::Fresh),
        ("Stale", DraftBucket::Stale),
        ("SLEEPING", DraftBucket::Sleeping),
        (" sleeping ", DraftBucket::Sleeping),
    ] {
        assert_eq!(DraftBucket::parse(text), Some(bucket), "{text} 应可解析");
    }
    assert_eq!(DraftBucket::parse("zombie"), None);
    assert_eq!(DraftBucket::parse(""), None);
    assert_eq!(DraftBucket::default(), DraftBucket::Fresh);
    // 序列化是 kebab 之外的小写单词：直接作 query 值用。
    assert_eq!(
        serde_json::to_value(DraftBucket::Sleeping).unwrap(),
        serde_json::json!("sleeping")
    );
}

#[test]
fn updated_at_wins_over_proposed_at() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    // 很久以前提的，但刚刚改过：算新鲜。反过来看就是「按 proposed_at 会误判」。
    store
        .save_draft("recently-touched", "d", "b", &origin())
        .unwrap();
    backdate(&tmp, "recently-touched", "proposed-at", 90);
    touch(&tmp, "recently-touched", 1);

    let summary = find(&store, "recently-touched");
    assert_eq!(summary.age_days, 1);
    assert_eq!(summary.bucket, DraftBucket::Fresh);
    // proposedAt 仍然是原始的 90 天前，排序/展示不受影响。
    let proposed = chrono::DateTime::parse_from_rfc3339(&summary.proposed_at).unwrap();
    let age = (chrono::Utc::now() - proposed.with_timezone(&chrono::Utc)).num_days();
    assert!((89..=90).contains(&age), "proposedAt 应是 90 天前: {age}");
}

#[test]
fn missing_updated_at_falls_back_to_file_mtime() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    store.save_draft("legacy", "d", "b", &origin()).unwrap();
    let path = tmp.drafts().join("legacy.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let stripped: String = text
        .lines()
        .filter(|line| !line.starts_with("updated-at:"))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&path, stripped).unwrap();

    let summary = find(&store, "legacy");
    assert_eq!(summary.age_days, 0, "刚写的文件回退到 mtime 应是今天");
    assert_eq!(summary.bucket, DraftBucket::Fresh);
}

#[test]
fn list_drafts_in_filters_by_bucket() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for (name, days) in [
        ("a-fresh", 1),
        ("b-fresh", 3),
        ("c-stale", 10),
        ("d-sleeping", 45),
        ("e-sleeping", 200),
    ] {
        store.save_draft(name, "d", "b", &origin()).unwrap();
        touch(&tmp, name, days);
    }

    let mut fresh: Vec<String> = store
        .list_drafts_in(Some(DraftBucket::Fresh))
        .unwrap()
        .into_iter()
        .map(|item| item.name)
        .collect();
    // 过滤不改排序（仍按 proposedAt 降序），所以这里只比集合。
    fresh.sort();
    assert_eq!(fresh, vec!["a-fresh", "b-fresh"], "fresh 过滤结果不对");

    assert_eq!(
        store
            .list_drafts_in(Some(DraftBucket::Stale))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list_drafts_in(Some(DraftBucket::Sleeping))
            .unwrap()
            .len(),
        2
    );
    // `None` 等于全部，且与 list_drafts 完全一致。
    assert_eq!(store.list_drafts_in(None).unwrap().len(), 5);
    assert_eq!(
        store.list_drafts_in(None).unwrap().len(),
        store.list_drafts().unwrap().len()
    );
}

#[test]
fn purge_dry_run_reports_without_deleting() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for (name, days) in [("keep-fresh", 2), ("sweep-a", 40), ("sweep-b", 90)] {
        store.save_draft(name, "d", "b", &origin()).unwrap();
        touch(&tmp, name, days);
    }

    let report = store.purge_drafts(30, true).unwrap();
    assert_eq!(report.matched, 2);
    assert_eq!(report.deleted, 0, "dry run 不能删东西");
    assert_eq!(report.names, vec!["sweep-b", "sweep-a"], "最久没动的在前");
    assert_eq!(store.list_drafts().unwrap().len(), 3, "dry run 后文件仍在");

    let report = store.purge_drafts(30, false).unwrap();
    assert_eq!(report.matched, 2);
    assert_eq!(report.deleted, 2);
    let left: Vec<String> = store
        .list_drafts()
        .unwrap()
        .into_iter()
        .map(|item| item.name)
        .collect();
    assert_eq!(left, vec!["keep-fresh"]);
    assert!(!tmp.drafts().join("sweep-a.md").exists());
    // 再清一次是空操作。
    let again = store.purge_drafts(30, false).unwrap();
    assert_eq!((again.matched, again.deleted), (0, 0));
}

#[test]
fn purge_uses_closed_interval_and_clamps_days() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for (name, days) in [("edge-29", 29), ("edge-30", 30), ("edge-31", 31)] {
        store.save_draft(name, "d", "b", &origin()).unwrap();
        touch(&tmp, name, days);
    }

    // 闭区间：`30` 命中 30 天和更老的，不含 29 天。
    let report = store.purge_drafts(30, true).unwrap();
    assert_eq!(report.names, vec!["edge-31", "edge-30"]);
    // 同样的边界往上挪一天就不再命中 30 天。
    assert_eq!(store.purge_drafts(31, true).unwrap().names, vec!["edge-31"]);

    // 越界值夹到 1..=3650：0 → 1（不删今天的），负数和超大值都不 panic。
    store.save_draft("today", "d", "b", &origin()).unwrap();
    assert_eq!(store.purge_drafts(0, true).unwrap().matched, 3);
    assert_eq!(store.purge_drafts(-7, true).unwrap().matched, 3);
    assert_eq!(store.purge_drafts(i64::MAX, true).unwrap().matched, 0);
    assert!(store.purge_drafts(0, false).unwrap().deleted >= 1);
    assert_eq!(store.list_drafts().unwrap().len(), 1, "只剩今天那份");
}

#[test]
fn purge_skips_files_that_already_vanished() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    for name in ["gone-a", "gone-b"] {
        store.save_draft(name, "d", "b", &origin()).unwrap();
        touch(&tmp, name, 60);
    }

    // 模拟清理前文件已被别的进程/人删掉的竞态：列表里就不再出现它，
    // 因此不计入 matched，也不该让整批失败。
    std::fs::remove_file(tmp.drafts().join("gone-a.md")).unwrap();
    let report = store.purge_drafts(30, false).unwrap();
    assert_eq!(report.matched, 1, "只剩一个还在列表里");
    assert_eq!(report.deleted, 1);
    assert_eq!(report.names, vec!["gone-b"]);
    assert!(!tmp.drafts().join("gone-b.md").exists());
}

#[test]
fn purge_report_serializes_camel_case() {
    let report = lumen_store::PurgeReport {
        matched: 3,
        deleted: 2,
        names: vec!["old".to_string()],
    };
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(value["matched"], 3);
    assert_eq!(value["deleted"], 2);
    assert_eq!(value["names"][0], "old");
    assert!(value.get("matched").is_some() && value.get("dry_run").is_none());
}
