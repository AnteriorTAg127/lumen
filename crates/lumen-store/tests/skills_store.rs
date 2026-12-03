//! 技能库（文件系统 `SKILL.md`）的集成测试。
//!
//! 每个用例用 `std::env::temp_dir()` 下的独立目录（dev-dependencies 里没有 tempfile，
//! 也不新增依赖），用 `Drop` 清理。

use std::path::PathBuf;

use lumen_core::Error;
use lumen_store::SkillStore;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "lumen-skills-{}",
            lumen_core::ids::prefixed("temp")
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn skills(&self) -> PathBuf {
        self.0.join("skills")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_bad_request<T: std::fmt::Debug>(result: lumen_core::Result<T>) {
    match result {
        Err(err @ Error::BadRequest(_)) => assert_eq!(err.status_code(), 400),
        Err(err) => panic!("期望 bad_request，实际是 {err:?}"),
        Ok(value) => panic!("期望 bad_request，实际成功：{value:?}"),
    }
}

fn assert_not_found<T: std::fmt::Debug>(result: lumen_core::Result<T>) {
    match result {
        Err(err @ Error::NotFound(_)) => assert_eq!(err.status_code(), 404),
        Err(err) => panic!("期望 not_found，实际是 {err:?}"),
        Ok(value) => panic!("期望 not_found，实际成功：{value:?}"),
    }
}

#[test]
fn ensure_is_idempotent_and_list_missing_root_is_empty() {
    let tmp = TempDir::new();
    let root = tmp.skills();
    let store = SkillStore::new(&root);
    assert_eq!(store.root(), root.as_path());

    // 目录还不存在：list 是空 vec，不是错误。
    assert!(store.list().unwrap().is_empty());
    assert!(!root.exists());

    store.ensure().unwrap();
    store.ensure().unwrap();
    assert!(root.is_dir());
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn save_then_read_round_trips_frontmatter_and_body() {
    let tmp = TempDir::new();
    let root = tmp.skills();
    let store = SkillStore::new(&root);
    let content = "---\nname: release-notes\ndescription: \"按提交历史整理发版说明\"\nenabled: yes\nallowed-tools: fs_read, shell\n---\n# 发版说明\n\n只在准备发布时使用。\n";

    let saved = store.save("release-notes", content).unwrap();
    assert_eq!(saved.summary.name, "release-notes");
    assert_eq!(saved.summary.description, "按提交历史整理发版说明");
    assert!(saved.summary.enabled);
    assert_eq!(
        saved.summary.path,
        root.join("release-notes").join("SKILL.md")
    );
    assert_eq!(saved.summary.bytes, content.len() as u64);
    assert!(lumen_core::time::parse_iso(&saved.summary.updated_at).is_some());
    assert!(
        saved.summary.warnings.is_empty(),
        "{:?}",
        saved.summary.warnings
    );

    assert_eq!(saved.frontmatter["name"], "release-notes");
    assert_eq!(saved.frontmatter["description"], "按提交历史整理发版说明");
    assert_eq!(saved.frontmatter["enabled"], "yes");
    assert_eq!(saved.frontmatter["allowed-tools"], "fs_read, shell");
    assert!(saved.body.starts_with("# 发版说明"));
    assert!(saved.body.contains("只在准备发布时使用。"));
    assert!(!saved.body.contains("---"));

    let read = store.read("release-notes").unwrap();
    assert_eq!(read.summary.name, saved.summary.name);
    assert_eq!(read.body, saved.body);
    assert_eq!(read.frontmatter.len(), 4);
}

#[test]
fn bare_markdown_falls_back_to_dir_name_and_first_line() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    let content = "# 裸技能\n\n正文第一段。\n";
    let skill = store.save("plain-notes", content).unwrap();

    assert_eq!(skill.summary.name, "plain-notes");
    assert_eq!(skill.summary.description, "裸技能");
    assert!(skill.summary.enabled);
    assert!(
        skill.summary.warnings.is_empty(),
        "{:?}",
        skill.summary.warnings
    );
    assert!(skill.frontmatter.is_empty());
    assert_eq!(skill.body, content);
}

#[test]
fn list_sorts_by_name_and_skips_dirs_without_skill_file() {
    let tmp = TempDir::new();
    let root = tmp.skills();
    let store = SkillStore::new(&root);
    for name in ["zeta", "alpha", "beta"] {
        store
            .save(name, &format!("---\ndescription: {name}\n---\n正文\n"))
            .unwrap();
    }
    // 没有 SKILL.md 的目录、以及名字不合规的目录都跳过。
    std::fs::create_dir_all(root.join("empty-dir")).unwrap();
    std::fs::create_dir_all(root.join("Bad Name")).unwrap();

    let names: Vec<String> = store
        .list()
        .unwrap()
        .into_iter()
        .map(|summary| summary.name)
        .collect();
    assert_eq!(names, vec!["alpha", "beta", "zeta"]);
}

#[test]
fn invalid_names_are_rejected_and_missing_delete_is_not_found() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    let long = "a".repeat(65);

    for name in [
        "../x",
        "..",
        "a/b",
        "a\\b",
        "/etc",
        "A B",
        "Upper",
        "a b",
        " control",
        "tab\tname",
        "",
    ] {
        assert!(!SkillStore::is_valid_name(name), "{name:?} 不该通过");
        assert_bad_request(store.save(name, "正文"));
        assert_bad_request(store.read(name));
        assert_bad_request(store.delete(name));
    }
    assert!(!SkillStore::is_valid_name(&long));
    assert_bad_request(store.save(&long, "正文"));

    for name in ["release-notes", "a", "a-b_c9", "0start"] {
        assert!(SkillStore::is_valid_name(name), "{name:?} 应该通过");
    }

    assert_not_found(store.delete("ghost"));
}

#[test]
fn oversized_content_is_rejected_with_actual_size() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    let content = "a".repeat(262_144 + 1);

    match store.save("too-big", &content) {
        Err(Error::BadRequest(message)) => assert!(message.contains("262145"), "{message}"),
        other => panic!("期望 bad_request，实际是 {other:?}"),
    }
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn save_normalizes_name_and_warns_instead_of_failing() {
    let tmp = TempDir::new();
    let store = SkillStore::new(tmp.skills());
    let content =
        "---\nname: Some Display Name\nenabled: on\ndescription: 声明名不一致\n---\n正文\n";
    let skill = store.save("dir-name", content).unwrap();

    assert_eq!(skill.summary.name, "dir-name");
    assert!(skill.summary.enabled);
    assert!(
        skill
            .summary
            .warnings
            .iter()
            .any(|warning| warning.contains("name")),
        "{:?}",
        skill.summary.warnings
    );
    assert!(
        skill
            .summary
            .warnings
            .iter()
            .any(|warning| warning.contains("enabled")),
        "{:?}",
        skill.summary.warnings
    );
}

#[test]
fn save_overwrites_without_leaving_tmp_files() {
    let tmp = TempDir::new();
    let root = tmp.skills();
    let store = SkillStore::new(&root);
    store
        .save("release-notes", "---\ndescription: 旧\n---\n旧正文\n")
        .unwrap();
    let second = store
        .save("release-notes", "---\ndescription: 新\n---\n新正文\n")
        .unwrap();

    assert_eq!(second.summary.description, "新");
    let read = store.read("release-notes").unwrap();
    assert!(read.body.contains("新正文"));
    assert!(!read.body.contains("旧正文"));

    let entries: Vec<String> = std::fs::read_dir(root.join("release-notes"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["SKILL.md".to_string()]);
    assert!(!entries.iter().any(|name| name.ends_with(".tmp")));
}

#[test]
fn missing_skill_file_reports_not_found_not_empty_skill() {
    let tmp = TempDir::new();
    let root = tmp.skills();
    let store = SkillStore::new(&root);
    std::fs::create_dir_all(root.join("half-made")).unwrap();

    assert_not_found(store.read("half-made"));
    assert!(store.list().unwrap().is_empty());
    assert!(root.join("half-made").is_dir());
}

// ---------------------------------------------------------------------------
// 0.83.0：description 太短的单一判据
// ---------------------------------------------------------------------------

#[test]
fn thin_description_counts_chars_not_words_or_width() {
    use lumen_store::{thin_description, THIN_DESCRIPTION_CHARS};

    assert_eq!(THIN_DESCRIPTION_CHARS, 12, "门槛是对外口径，别悄悄改数");

    // 11 个字符 → thin；12 个 → 不 thin。边界两侧各一个，防止 `<` 写成 `<=`。
    assert!(thin_description("一二三四五六七八九十一"));
    assert!(!thin_description("一二三四五六七八九十一二"));

    // 空串 / 全空白必然 thin（先 trim 再数：空白不该把空描述凑成够长）。
    assert!(thin_description(""));
    assert!(thin_description("   \t\n  "));

    // 中英混排按字符数算：`PDF 转图片` 是 3 + 1 + 3 = 7 个字符（空格也算一个）。
    assert!(thin_description("PDF 转图片"));
    assert_eq!("PDF 转图片".chars().count(), 7);
    // 补到 12 个字符就不再 thin——不按字节（UTF-8 下这些字远不止 12 字节），
    // 也不按显示宽度（否则 6 个汉字就该判 thin，用户没法自己数）。
    assert!(!thin_description("PDF 转图片，按页拆分输出 png"));
    assert!("PDF 转图片，按页拆分输出 png".chars().count() >= 12);

    // 首尾空白不算字数：两边各加一堆空格仍然是 11 个字符 → thin。
    assert!(thin_description("  一二三四五六七八九十一  \n"));
}

#[test]
fn summaries_carry_thin_description_from_frontmatter() {
    let tmp = TempDir::new();
    let root = tmp.skills();
    let store = SkillStore::new(&root);
    store.ensure().unwrap();

    store
        .save(
            "short",
            "---\nname: short\ndescription: 起草文档\n---\n\n正文\n",
        )
        .unwrap();
    store
        .save(
            "long",
            "---\nname: long\ndescription: 把会议记录整理成带负责人的待办清单\n---\n\n正文\n",
        )
        .unwrap();

    // list() 与 read() 走同一个 assemble：两边的布尔必须一致，且不需要为它多读一遍正文。
    let listed: Vec<(String, bool)> = store
        .list()
        .unwrap()
        .into_iter()
        .map(|item| (item.name, item.thin_description))
        .collect();
    assert_eq!(
        listed,
        vec![("long".to_string(), false), ("short".to_string(), true),]
    );
    assert!(store.read("short").unwrap().summary.thin_description);
    assert!(!store.read("long").unwrap().summary.thin_description);

    // 没写 description 的技能回落正文首行（`# 起草文档` → `起草文档`，4 字）→ thin。
    store
        .save("bare", "---\nname: bare\n---\n\n# 起草文档\n\n正文\n")
        .unwrap();
    let bare = store.read("bare").unwrap();
    assert_eq!(bare.summary.description, "起草文档");
    assert!(bare.summary.thin_description);
}
