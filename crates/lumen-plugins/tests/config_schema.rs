//! 插件配置声明（AstrBot `_conf_schema.json` 的对等物）：解析、校验、落盘。

use std::path::PathBuf;

use lumen_plugins::manifest::{load_values, save_values, PluginManifest};
use serde_json::json;

const MANIFEST: &str = r#"
id = "weather"
name = "天气"
version = "0.1.0"
wasm = "weather.wasm"

[[config]]
key = "api_key"
kind = "string"
label = "API Key"
secret = true

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]

[[config]]
key = "timeout"
kind = "number"
default = 15
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("lumen-plugin-config-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_config_fields_with_defaults() {
    let manifest = PluginManifest::parse(MANIFEST).unwrap();
    assert_eq!(manifest.config.len(), 3);
    let mode = manifest.config.iter().find(|f| f.key == "mode").unwrap();
    assert_eq!(mode.default_value(), json!("fast"));
    assert!(!mode.secret);
    assert_eq!(mode.display(), "mode");
    let key = manifest.config.iter().find(|f| f.key == "api_key").unwrap();
    assert!(key.secret);
    assert_eq!(key.display(), "API Key");
    assert_eq!(key.default_value(), json!(""));
}

#[test]
fn rejects_bad_config_declarations() {
    let dup = MANIFEST.replace("key = \"timeout\"", "key = \"mode\"");
    assert!(PluginManifest::parse(&dup).is_err(), "重复 key 应被拒绝");

    let bad_kind = MANIFEST.replace("kind = \"number\"", "kind = \"slider\"");
    let err = PluginManifest::parse(&bad_kind).unwrap_err();
    assert!(
        err.to_string().contains("kind"),
        "错误信息应指出 kind: {err}"
    );

    let no_options = MANIFEST.replace("options = [\"fast\", \"thorough\"]", "");
    let err = PluginManifest::parse(&no_options).unwrap_err();
    assert!(
        err.to_string().contains("options"),
        "select 缺 options: {err}"
    );
}

#[test]
fn saves_and_loads_values_with_type_check() {
    let dir = temp_dir("save");
    let manifest = PluginManifest::parse(MANIFEST).unwrap();

    let saved = save_values(
        &dir,
        &manifest,
        &json!({ "api_key": "sk-test", "mode": "thorough" }),
    )
    .unwrap();
    assert_eq!(saved["api_key"], json!("sk-test"));
    assert_eq!(saved["mode"], json!("thorough"));
    assert_eq!(saved["timeout"], json!(15), "缺省项要补默认值");

    let again = load_values(&dir, "weather").unwrap();
    assert_eq!(again["mode"], json!("thorough"), "落盘后要能读回来");

    let err = save_values(&dir, &manifest, &json!({ "timeout": "soon" })).unwrap_err();
    assert!(
        err.to_string().contains("timeout"),
        "类型错误要报字段名: {err}"
    );

    let err = save_values(&dir, &manifest, &json!({ "nope": 1 })).unwrap_err();
    assert!(err.to_string().contains("nope"), "未知配置项要拒绝: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

const PAGES_MANIFEST: &str = r#"
id = "reporter"
name = "报表"
version = "0.1.0"
wasm = "reporter.wasm"

[[pages]]
name = "overview"
title = "总览"
entry = "pages/overview.html"
"#;

#[test]
fn parses_page_declarations() {
    let dir = temp_dir("pages-ok");
    std::fs::write(dir.join("plugin.toml"), PAGES_MANIFEST).unwrap();
    let manifest = PluginManifest::from_dir(&dir).expect("解析页面声明");
    assert_eq!(manifest.pages.len(), 1);
    let page = &manifest.pages[0];
    assert_eq!(page.name, "overview");
    assert_eq!(page.title, "总览");
    assert_eq!(page.entry, "pages/overview.html");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rejects_page_entries_outside_the_plugin_dir() {
    for (tag, entry) in [
        ("absolute", "/etc/passwd.html"),
        ("parent", "../secret.html"),
        ("nested", "pages/../../secret.html"),
        ("not-html", "pages/overview.js"),
    ] {
        let dir = temp_dir(tag);
        let text = PAGES_MANIFEST.replace("pages/overview.html", entry);
        std::fs::write(dir.join("plugin.toml"), text).unwrap();
        let err = PluginManifest::from_dir(&dir).expect_err("应当拒绝越界页面路径");
        assert_eq!(err.code(), "bad_request", "{tag}: {err}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn rejects_duplicate_page_names() {
    let dir = temp_dir("pages-dup");
    let text = format!(
        "{PAGES_MANIFEST}\n[[pages]]\nname = \"overview\"\ntitle = \"另一个\"\nentry = \"other.html\"\n"
    );
    std::fs::write(dir.join("plugin.toml"), text).unwrap();
    let err = PluginManifest::from_dir(&dir).expect_err("重复页面名应当被拒绝");
    assert!(err.to_string().contains("重复"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn accepts_type_alias_for_kind() {
    // AstrBot 的 `_conf_schema.json` 用 `type`，Lumen 主键是 `kind`：两者都要认。
    let text = r#"
id = "alias"
name = "Alias"
version = "0.1.0"
wasm = "alias.wasm"

[[config]]
key = "mode"
type = "select"
options = ["a", "b"]
default = "a"
"#;
    let manifest = PluginManifest::parse(text).expect("type 也应该能解析");
    assert_eq!(manifest.config.len(), 1);
    assert_eq!(manifest.config[0].kind, "select");
    assert_eq!(manifest.config[0].default, serde_json::json!("a"));
}
