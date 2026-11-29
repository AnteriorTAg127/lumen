//! 配置历史随同步包走：导出掩码、导入去重、超限截断、坏形状拒绝。

use std::path::{Path, PathBuf};

use lumen_core::Error;
use lumen_plugins::config_history::{
    export_versions, import_versions, list_versions, read_version,
};
use lumen_plugins::manifest::{save_values, PluginManifest, MAX_NAME_LEN};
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
    let dir = std::env::temp_dir().join(format!("lumen-history-sync-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

fn manifest() -> PluginManifest {
    PluginManifest::parse(MANIFEST).expect("清单应可解析")
}

/// 让 `export_versions` 能从 `<data>/plugins/demo/plugin.toml` 读到清单。
fn seed_plugin(data_dir: &Path) {
    let dir = data_dir.join("plugins").join("demo");
    std::fs::create_dir_all(&dir).expect("建插件目录");
    std::fs::write(dir.join("plugin.toml"), MANIFEST).expect("写清单");
}

fn save(data_dir: &Path, values: Value) {
    save_values(data_dir, &manifest(), &values).expect("保存配置");
}

fn snapshot_files(data_dir: &Path) -> Vec<String> {
    list_versions(data_dir, "demo")
        .expect("列历史")
        .into_iter()
        .map(|version| version.file)
        .collect()
}

fn synthetic(index: usize) -> Value {
    json!({
        "file": format!("20260101T000000{index:03}Z-{index:06x}.json"),
        "capturedAt": format!("2026-01-01T00:00:{index:02}.000Z"),
        "values": {"mode": "fast"},
        "redacted": [],
    })
}

#[test]
fn export_masks_secrets_and_lists_oldest_first() {
    let dir = temp_dir("export");
    seed_plugin(&dir);
    save(&dir, json!({ "api_key": "sk-1", "mode": "fast" }));
    save(&dir, json!({ "api_key": "sk-2", "mode": "thorough" }));

    let versions = export_versions(&dir, "demo", 100).expect("导出历史");
    assert_eq!(versions.len(), 2, "两次保存应导出两条：{versions:?}");
    for version in &versions {
        assert!(
            version["values"].get("api_key").is_none(),
            "密钥必须被挖掉：{version}"
        );
        assert_eq!(version["redacted"], json!(["api_key"]));
        assert!(version["file"].as_str().unwrap().ends_with(".json"));
        assert!(version["capturedAt"].as_str().unwrap().contains('T'));
    }
    assert_eq!(versions[0]["values"]["mode"], "fast", "应按时间旧 → 新");
    assert_eq!(versions[1]["values"]["mode"], "thorough");
    assert!(
        versions[0]["capturedAt"].as_str() <= versions[1]["capturedAt"].as_str(),
        "capturedAt 应升序"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_skips_existing_and_duplicate_files() {
    let source = temp_dir("dedupe-src");
    seed_plugin(&source);
    save(&source, json!({ "api_key": "sk-1", "mode": "fast" }));
    save(&source, json!({ "api_key": "sk-2", "mode": "thorough" }));
    let versions = export_versions(&source, "demo", 100).unwrap();

    let dest = temp_dir("dedupe-dst");
    seed_plugin(&dest);
    // 先手工放一份同名快照进去：它必须被跳过，而不是被覆盖。
    let existing = versions[0]["file"].as_str().unwrap();
    let dest_history = lumen_plugins::config_history::history_dir(&dest, "demo");
    std::fs::create_dir_all(&dest_history).unwrap();
    std::fs::write(
        dest_history.join(existing),
        br#"{"savedAt":"2026-01-01T00:00:00.000Z","values":{"mode":"local"}}"#,
    )
    .unwrap();

    let written = import_versions(&dest, "demo", &versions).unwrap();
    assert_eq!(written, 1, "已存在的 file 应跳过，只写另一条");
    assert_eq!(snapshot_files(&dest).len(), 2);

    // 同一批里重复的 file 只算一次；整批重放不再写。
    let written = import_versions(&dest, "demo", &versions).unwrap();
    assert_eq!(written, 0, "整批重放应全部跳过");
    let duplicated = vec![versions[1].clone(), versions[1].clone()];
    let written = import_versions(&dest, "demo", &duplicated).unwrap();
    assert_eq!(written, 0);
    assert_eq!(snapshot_files(&dest).len(), 2);
    let _ = std::fs::remove_dir_all(&source);
    let _ = std::fs::remove_dir_all(&dest);
}

#[test]
fn import_keeps_newest_entries_when_over_limit() {
    let dir = temp_dir("trim");
    seed_plugin(&dir);
    let entries: Vec<Value> = (0..25).map(synthetic).collect();

    let written = import_versions(&dir, "demo", &entries).unwrap();
    let max = lumen_plugins::MAX_VERSIONS;
    assert_eq!(written, max, "超限时应只写入最新的 {max} 条");
    let files = snapshot_files(&dir);
    assert_eq!(files.len(), max, "落盘条数也应被压到上限");

    let expected: Vec<String> = entries
        .iter()
        .skip(entries.len() - max)
        .map(|entry| entry["file"].as_str().unwrap().to_string())
        .collect();
    for file in &expected {
        assert!(
            files.contains(file),
            "最新的 `{file}` 应保留；实际 {files:?}"
        );
    }
    for entry in entries.iter().take(5) {
        let file = entry["file"].as_str().unwrap();
        assert!(
            !files.contains(&file.to_string()),
            "最旧的 `{file}` 应被裁掉"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_restores_redacted_secret_from_local_values() {
    let source = temp_dir("secret-src");
    seed_plugin(&source);
    save(
        &source,
        json!({ "api_key": "sk-origin", "mode": "thorough" }),
    );
    let versions = export_versions(&source, "demo", 100).unwrap();

    let dest = temp_dir("secret-dst");
    seed_plugin(&dest);
    save(&dest, json!({ "api_key": "sk-local", "mode": "fast" }));
    let written = import_versions(&dest, "demo", &versions).unwrap();
    assert_eq!(written, 1);

    let file = versions[0]["file"].as_str().unwrap();
    let snapshot = read_version(&dest, "demo", file).unwrap();
    assert_eq!(
        snapshot["values"]["api_key"], "sk-local",
        "包里掩码掉的密钥应保留本机值"
    );
    assert_eq!(snapshot["values"]["mode"], "thorough");
    let _ = std::fs::remove_dir_all(&source);
    let _ = std::fs::remove_dir_all(&dest);
}

#[test]
fn import_rejects_bad_shapes() {
    let dir = temp_dir("bad");
    seed_plugin(&dir);
    let good = synthetic(0);

    let mut cases: Vec<(&str, Value)> = Vec::new();
    cases.push((
        "穿越文件名",
        json!({"file":"../x.json","capturedAt":"2026-01-01T00:00:00Z","values":{}}),
    ));
    cases.push((
        "非时间 capturedAt",
        json!({"file":good["file"],"capturedAt":"yesterday","values":{}}),
    ));
    cases.push((
        "values 不是对象",
        json!({"file":good["file"],"capturedAt":"2026-01-01T00:00:00Z","values":[]}),
    ));
    cases.push(("redacted 不是数组", json!({"file":good["file"],"capturedAt":"2026-01-01T00:00:00Z","values":{},"redacted":"api_key"})));
    cases.push((
        "redacted 里有非字符串",
        json!({"file":good["file"],"capturedAt":"2026-01-01T00:00:00Z","values":{},"redacted":[1]}),
    ));
    cases.push(("条目不是对象", json!("nope")));

    for (label, entry) in cases {
        let err = import_versions(&dir, "demo", &[entry]).expect_err(label);
        assert!(
            matches!(err, Error::BadRequest(_)),
            "{label} 应是 BadRequest，实际 {err:?}"
        );
    }

    let err = import_versions(&dir, "../demo", &[good]).expect_err("非法插件 id");
    assert!(matches!(err, Error::BadRequest(_)), "{err:?}");

    let too_long = "x".repeat(MAX_NAME_LEN + 1);
    let err = import_versions(&dir, &too_long, &[]).expect_err("超长插件 id");
    assert!(matches!(err, Error::BadRequest(_)), "{err:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
