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
