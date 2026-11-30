//! 配置版本差异：新增 / 删除 / 改值 / 密钥掩码 / 非法文件名 / 与当前配置对比。
//!
//! 快照用手写 JSON 落盘（不经过 `save_values`）：`save_values` 会给缺失的键补默认值，
//! 造不出「某一版的键后来没了」这种情形。

use std::path::{Path, PathBuf};

use lumen_plugins::config_history::{
    diff_against_current, diff_versions, diff_versions_with_secrets, history_dir, VersionDiff,
};
use lumen_plugins::manifest::save_values;
use lumen_plugins::{PluginManifest, CURRENT_LABEL};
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

const OLD_FILE: &str = "20260101T000000000Z-aaaaaa.json";
const NEW_FILE: &str = "20260101T000100000Z-bbbbbb.json";

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-plugin-diff-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

/// 把清单落到 `<data>/plugins/demo/plugin.toml`：`diff_versions` 靠它认出密钥键。
fn write_plugin_dir(dir: &Path) {
    let plugin_dir = dir.join("plugins").join("demo");
    std::fs::create_dir_all(&plugin_dir).expect("建插件目录");
    std::fs::write(plugin_dir.join("plugin.toml"), MANIFEST).expect("写清单");
}

fn write_snapshot(dir: &Path, file: &str, saved_at: &str, values: Value) {
    let history = history_dir(dir, "demo");
    std::fs::create_dir_all(&history).expect("建历史目录");
    let body = json!({ "savedAt": saved_at, "values": values }).to_string();
    std::fs::write(history.join(file), body).expect("写快照");
}

fn keys(diff: &VersionDiff) -> Vec<&str> {
    diff.changes
        .iter()
        .map(|change| change.key.as_str())
        .collect()
}

fn change<'a>(diff: &'a VersionDiff, key: &str) -> &'a lumen_plugins::FieldChange {
    diff.changes
        .iter()
        .find(|change| change.key == key)
        .unwrap_or_else(|| panic!("差异里应有 `{key}`：{:?}", keys(diff)))
}

#[test]
fn reports_added_and_removed_keys() {
    let dir = temp_dir("add-remove");
    write_plugin_dir(&dir);
    write_snapshot(
        &dir,
        OLD_FILE,
        "2026-01-01T00:00:00.000Z",
        json!({ "api_key": "sk-1", "mode": "fast", "note": "旧备注" }),
    );
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "api_key": "sk-1", "mode": "fast", "extra": "新键" }),
    );

    let diff = diff_versions(&dir, "demo", OLD_FILE, NEW_FILE).unwrap();
    assert_eq!(diff.file, NEW_FILE, "file 应是较新的那份");
    assert_eq!(diff.other, OLD_FILE, "other 应是较旧的那份");
    assert_eq!(keys(&diff), vec!["extra", "note"], "只列变了的键，按字典序");

    let added = change(&diff, "extra");
    assert_eq!(added.before, None, "新增的键没有旧值");
    assert_eq!(added.after, Some(json!("新键")));

    let removed = change(&diff, "note");
    assert_eq!(removed.before, Some(json!("旧备注")), "删除的键只有旧值");
    assert_eq!(removed.after, None);

    assert_eq!(diff.unchanged, vec!["api_key", "mode"], "没变的键也列出来");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reports_changed_value() {
    let dir = temp_dir("changed");
    write_plugin_dir(&dir);
    write_snapshot(
        &dir,
        OLD_FILE,
        "2026-01-01T00:00:00.000Z",
        json!({ "api_key": "sk-1", "mode": "fast" }),
    );
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "api_key": "sk-1", "mode": "thorough" }),
    );

    let diff = diff_versions(&dir, "demo", OLD_FILE, NEW_FILE).unwrap();
    assert_eq!(keys(&diff), vec!["mode"]);
    let mode = change(&diff, "mode");
    assert_eq!(mode.before, Some(json!("fast")));
    assert_eq!(mode.after, Some(json!("thorough")));
    assert!(!mode.secret, "mode 不是密钥键");
    assert_eq!(diff.unchanged, vec!["api_key"]);

    // 同一份快照和自己比：一条变化都没有。
    let same = diff_versions(&dir, "demo", OLD_FILE, OLD_FILE).unwrap();
    assert!(same.changes.is_empty(), "{:?}", keys(&same));
    assert_eq!(same.unchanged, vec!["api_key", "mode"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn masks_secret_values() {
    let dir = temp_dir("secret");
    write_plugin_dir(&dir);
    write_snapshot(
        &dir,
        OLD_FILE,
        "2026-01-01T00:00:00.000Z",
        json!({ "api_key": "sk-old-plain", "mode": "fast" }),
    );
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "api_key": "sk-new-plain", "mode": "fast" }),
    );

    let diff = diff_versions(&dir, "demo", OLD_FILE, NEW_FILE).unwrap();
    assert_eq!(keys(&diff), vec!["api_key"]);
    let api_key = change(&diff, "api_key");
    assert!(api_key.secret, "api_key 在清单里是 secret = true");
    assert_eq!(api_key.before, Some(json!("••••")));
    assert_eq!(api_key.after, Some(json!("••••")));

    let text = serde_json::to_string(&diff).unwrap();
    assert!(
        !text.contains("sk-old-plain"),
        "旧密钥不能出现在差异里：{text}"
    );
    assert!(
        !text.contains("sk-new-plain"),
        "新密钥不能出现在差异里：{text}"
    );

    // 密钥被删掉也照样掩码。
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "mode": "fast" }),
    );
    let removed = diff_versions(&dir, "demo", OLD_FILE, NEW_FILE).unwrap();
    let api_key = change(&removed, "api_key");
    assert_eq!(api_key.before, Some(json!("••••")));
    assert_eq!(api_key.after, None);
    assert!(api_key.secret);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_secret_keys_win_over_manifest() {
    let dir = temp_dir("explicit");
    // 故意不写插件目录：显式传入的密钥表就是唯一依据。
    write_snapshot(
        &dir,
        OLD_FILE,
        "2026-01-01T00:00:00.000Z",
        json!({ "token": "t-1", "mode": "fast" }),
    );
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "token": "t-2", "mode": "thorough" }),
    );

    let secrets = vec!["token".to_string()];
    let diff = diff_versions_with_secrets(&dir, "demo", OLD_FILE, NEW_FILE, &secrets).unwrap();
    assert_eq!(keys(&diff), vec!["mode", "token"]);
    assert_eq!(change(&diff, "token").before, Some(json!("••••")));
    assert_eq!(change(&diff, "mode").before, Some(json!("fast")));
    assert!(!change(&diff, "mode").secret);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_manifest_masks_every_key() {
    let dir = temp_dir("no-manifest");
    write_snapshot(
        &dir,
        OLD_FILE,
        "2026-01-01T00:00:00.000Z",
        json!({ "mode": "fast" }),
    );
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "mode": "thorough" }),
    );

    let diff = diff_versions(&dir, "demo", OLD_FILE, NEW_FILE).unwrap();
    let mode = change(&diff, "mode");
    assert!(mode.secret, "不知道哪些键是密钥时一律掩码");
    assert_eq!(mode.before, Some(json!("••••")));
    assert_eq!(mode.after, Some(json!("••••")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compares_against_current_config() {
    let dir = temp_dir("current");
    write_plugin_dir(&dir);
    let manifest: PluginManifest = PluginManifest::parse(MANIFEST).expect("清单应可解析");
    // 落一次配置：留一份快照，同时得到「当前配置」。
    save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-1", "mode": "fast" }),
    )
    .unwrap();
    let versions = lumen_plugins::list_versions(&dir, "demo").unwrap();
    let snapshot = versions[0].file.clone();
    let current = lumen_plugins::manifest::load_values(&dir, "demo").unwrap();

    let diff = diff_against_current(&dir, "demo", &snapshot, &current).unwrap();
    assert_eq!(diff.file, snapshot, "file 是那份快照");
    assert_eq!(diff.other, CURRENT_LABEL);
    assert_eq!(diff.other, "current");
    assert!(
        diff.changes.is_empty(),
        "刚提交的值与当前一致：{:?}",
        keys(&diff)
    );

    // 当前配置被改了（比如用户手改 config.json）：差异要能看出来。
    let moved = json!({ "api_key": "sk-1", "mode": "thorough" });
    let diff = diff_against_current(&dir, "demo", &snapshot, &moved).unwrap();
    assert_eq!(keys(&diff), vec!["mode"]);
    assert_eq!(change(&diff, "mode").before, Some(json!("fast")));
    assert_eq!(change(&diff, "mode").after, Some(json!("thorough")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_illegal_file_names() {
    let dir = temp_dir("illegal");
    write_plugin_dir(&dir);
    write_snapshot(
        &dir,
        OLD_FILE,
        "2026-01-01T00:00:00.000Z",
        json!({ "mode": "fast" }),
    );

    for bad in [
        "../escape.json",
        "sub/escape.json",
        "..",
        "a..b.json",
        "",
        " ",
        "x y.json",
    ] {
        let err = diff_versions(&dir, "demo", bad, OLD_FILE).unwrap_err();
        assert_eq!(err.code(), "bad_request", "`{bad}` 应被挡住：{err}");
        assert!(
            err.to_string().contains("非法的历史版本文件名")
                || err.to_string().contains("没有历史版本"),
            "`{bad}` 的错误信息应说明原因：{err}"
        );
    }

    // 名字合规但文件不存在：也是 bad_request，不是 500。
    let err = diff_versions(&dir, "demo", "20991231T235959999Z-ffffff.json", OLD_FILE).unwrap_err();
    assert_eq!(err.code(), "bad_request");
    assert!(err.to_string().contains("没有历史版本"), "{err}");

    // 插件 id 同样不能穿越。
    let err = diff_versions(&dir, "../demo", OLD_FILE, OLD_FILE).unwrap_err();
    assert_eq!(err.code(), "bad_request");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unparsable_snapshot() {
    let dir = temp_dir("broken");
    write_plugin_dir(&dir);
    let history = history_dir(&dir, "demo");
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(history.join(OLD_FILE), "{不是 json").unwrap();
    write_snapshot(
        &dir,
        NEW_FILE,
        "2026-01-01T00:01:00.000Z",
        json!({ "mode": "fast" }),
    );

    let err = diff_versions(&dir, "demo", OLD_FILE, NEW_FILE).unwrap_err();
    assert_eq!(err.code(), "bad_request");
    assert!(err.to_string().contains("不可解析"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
