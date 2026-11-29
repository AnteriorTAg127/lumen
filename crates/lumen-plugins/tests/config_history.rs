//! 配置历史：每次落盘留一份、值没变不记、按上限裁剪、回滚写回旧值。

use std::path::PathBuf;

use lumen_plugins::config_history::{
    history_dir, list_versions, read_version, rollback, MAX_VERSIONS,
};
use lumen_plugins::manifest::{load_values, save_values, PluginManifest};
use serde_json::{json, Value};

const MANIFEST: &str = r#"
id = "demo"
name = "配置演示"
version = "0.1.0"
wasm = "demo.wasm"

[[config]]
key = "api_key"
kind = "string"
secret = true

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("lumen-plugin-history-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

fn manifest() -> PluginManifest {
    PluginManifest::parse(MANIFEST).expect("清单应可解析")
}

#[test]
fn saves_twice_and_lists_newest_first() {
    let dir = temp_dir("twice");
    let manifest = manifest();

    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-1", "mode": "fast" }),
    )
    .unwrap();
    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-1", "mode": "thorough" }),
    )
    .unwrap();

    let versions = list_versions(&dir, "demo").unwrap();
    assert_eq!(versions.len(), 2, "两次不同的保存应留两条快照");
    assert!(
        versions[0].saved_at >= versions[1].saved_at,
        "列表应新 → 旧：{} vs {}",
        versions[0].saved_at,
        versions[1].saved_at
    );
    assert!(versions[0].file.ends_with(".json"));
    assert_ne!(versions[0].file, versions[1].file);
    let snapshot = read_version(&dir, "demo", &versions[0].file).unwrap();
    assert_eq!(snapshot["values"]["mode"], "thorough");
    assert_eq!(snapshot["savedAt"], json!(versions[0].saved_at));

    let files: Vec<String> = std::fs::read_dir(history_dir(&dir, "demo"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files.len(), 2, "目录里只应有这两份快照：{files:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unchanged_values_do_not_add_snapshot() {
    let dir = temp_dir("unchanged");
    let manifest = manifest();

    save_values(&dir, &manifest, &json!({ "mode": "fast" })).unwrap();
    save_values(&dir, &manifest, &json!({ "mode": "fast" })).unwrap();
    // 只补默认值（api_key 缺省为空串）也不算改动
    save_values(&dir, &manifest, &json!({ "api_key": "", "mode": "fast" })).unwrap();

    assert_eq!(list_versions(&dir, "demo").unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn changed_reflects_previous_version() {
    let dir = temp_dir("changed");
    let manifest = manifest();

    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-1", "mode": "fast" }),
    )
    .unwrap();
    assert_eq!(
        list_versions(&dir, "demo").unwrap()[0].changed,
        vec!["api_key".to_string(), "mode".to_string()],
        "首版的 changed 是全部键"
    );

    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-2", "mode": "fast" }),
    )
    .unwrap();
    let versions = list_versions(&dir, "demo").unwrap();
    assert_eq!(versions[0].changed, vec!["api_key".to_string()]);
    assert_eq!(
        versions[0].keys,
        vec!["api_key".to_string(), "mode".to_string()]
    );

    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-2", "mode": "thorough" }),
    )
    .unwrap();
    assert_eq!(
        list_versions(&dir, "demo").unwrap()[0].changed,
        vec!["mode".to_string()]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trims_to_max_versions() {
    let dir = temp_dir("trim");
    let manifest = manifest();

    let mut files = Vec::new();
    for index in 0..(MAX_VERSIONS + 5) {
        let values = json!({ "api_key": format!("sk-{index}"), "mode": "fast" });
        save_values(&dir, &manifest, &values).unwrap();
        files.push(list_versions(&dir, "demo").unwrap()[0].file.clone());
    }

    let versions = list_versions(&dir, "demo").unwrap();
    assert_eq!(versions.len(), MAX_VERSIONS, "写 25 次只应留 20 份");
    let expected: Vec<String> = files[files.len() - MAX_VERSIONS..]
        .iter()
        .rev()
        .cloned()
        .collect();
    let actual: Vec<String> = versions
        .iter()
        .map(|version| version.file.clone())
        .collect();
    assert_eq!(actual, expected, "裁掉的应是最旧的那 5 份");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rollback_writes_old_values_back_and_records_snapshot() {
    let dir = temp_dir("rollback");
    let manifest = manifest();

    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-old", "mode": "fast" }),
    )
    .unwrap();
    let target = list_versions(&dir, "demo").unwrap()[0].file.clone();
    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-new", "mode": "thorough" }),
    )
    .unwrap();

    let (values, saved_at) = rollback(&dir, &manifest, "demo", &target).unwrap();
    assert_eq!(values["api_key"], "sk-old");
    assert_eq!(values["mode"], "fast");
    let saved = load_values(&dir, "demo").unwrap();
    assert_eq!(saved["api_key"], "sk-old", "回滚要真的写回旧值");
    assert_eq!(saved["mode"], "fast");

    let versions = list_versions(&dir, "demo").unwrap();
    assert_eq!(versions.len(), 3, "回滚本身也要留一条快照");
    assert_eq!(versions[0].saved_at, saved_at);
    assert_eq!(
        versions[0].changed,
        vec!["api_key".to_string(), "mode".to_string()],
        "回滚到旧版：两个键都变了"
    );
    assert_eq!(versions[2].file, target, "旧版本仍在历史里，可以再往回滚");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_path_traversal() {
    let dir = temp_dir("traversal");
    let manifest = manifest();
    save_values(&dir, &manifest, &json!({ "mode": "fast" })).unwrap();

    for bad in ["../x.json", "sub/x.json", "/etc/passwd.json", "..", ""] {
        let err = read_version(&dir, "demo", bad).unwrap_err();
        assert_eq!(err.code(), "bad_request", "`{bad}` 应被拒：{err}");
        assert!(err.to_string().contains("非法的历史版本"), "{err}");
        let rollback_err = rollback(&dir, &manifest, "demo", bad).unwrap_err();
        assert_eq!(rollback_err.code(), "bad_request");
    }

    let missing = read_version(&dir, "demo", "20200101T000000000Z-000000.json").unwrap_err();
    assert!(missing.to_string().contains("没有历史版本"), "{missing}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn snapshot_file_is_private() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("mode");
    let manifest = manifest();
    save_values(&dir, &manifest, &json!({ "mode": "thorough" })).unwrap();

    let version = &list_versions(&dir, "demo").unwrap()[0];
    let mode = std::fs::metadata(history_dir(&dir, "demo").join(&version.file))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "快照里有密钥原文，必须是 600");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rollback_still_checks_current_manifest() {
    let dir = temp_dir("check");
    let manifest = manifest();
    save_values(&dir, &manifest, &json!({ "mode": "fast" })).unwrap();
    let target = list_versions(&dir, "demo").unwrap()[0].file.clone();

    // 手工把快照改成当前清单不接受的枚举值：回滚必须按现在的规则再校验一次
    let path = history_dir(&dir, "demo").join(&target);
    let mut snapshot: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    snapshot["values"]["mode"] = json!("slow");
    std::fs::write(&path, serde_json::to_vec_pretty(&snapshot).unwrap()).unwrap();

    let err = rollback(&dir, &manifest, "demo", &target).unwrap_err();
    assert_eq!(err.code(), "bad_request");
    assert!(err.to_string().contains("select"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
