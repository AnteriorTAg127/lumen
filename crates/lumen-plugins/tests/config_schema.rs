//! 插件配置声明（AstrBot `_conf_schema.json` 的对等物）：解析、校验、落盘。

use std::path::PathBuf;

use lumen_plugins::manifest::{load_values, save_values, save_values_in, PluginManifest};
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

// ---------------------------------------------------------------------------
// 0.36.0：补齐到 AstrBot `_conf_schema.json` 的那几种 kind
// ---------------------------------------------------------------------------

const KINDS_MANIFEST: &str = r#"
id = "kitchen"
name = "全类型"
version = "0.1.0"
wasm = "kitchen.wasm"

[[config]]
key = "prompt"
kind = "text"
max_chars = 20

[[config]]
key = "retries"
kind = "int"
min = 1
max = 5

[[config]]
key = "ratio"
kind = "float"
min = 0.0
max = 10.0

[[config]]
key = "hosts"
kind = "json"
max_bytes = 64

[[config]]
key = "template"
kind = "file"
"#;

fn kinds_manifest() -> PluginManifest {
    PluginManifest::parse(KINDS_MANIFEST).expect("全类型清单应能解析")
}

#[test]
fn new_kinds_declare_limits_and_sane_defaults() {
    let manifest = kinds_manifest();
    let field = |key: &str| manifest.config.iter().find(|f| f.key == key).unwrap();
    assert_eq!(field("prompt").text_limit(), 20);
    assert_eq!(field("hosts").json_limit(), 64);
    assert_eq!(field("prompt").default_value(), json!(""), "text 默认空串");
    assert_eq!(field("retries").default_value(), json!(1), "int 默认取 min");
    assert_eq!(field("ratio").default_value(), json!(0.0), "float 默认 0");
    assert_eq!(field("hosts").default_value(), json!({}), "json 默认空对象");
    assert_eq!(
        field("template").default_value(),
        json!(""),
        "file 默认未选"
    );

    // 不声明上限时的默认值：8000 字符 / 16 KiB。
    let bare = PluginManifest::parse(
        r#"
id = "bare"
name = "Bare"
version = "0.1.0"
wasm = "bare.wasm"

[[config]]
key = "prompt"
kind = "text"

[[config]]
key = "blob"
kind = "json"
"#,
    )
    .unwrap();
    assert_eq!(bare.config[0].text_limit(), 8000);
    assert_eq!(bare.config[1].json_limit(), 16 * 1024);

    // 声明越界：硬上限面前没有宽容，清单阶段就拒。
    let too_long = KINDS_MANIFEST.replace("max_chars = 20", "max_chars = 20001");
    assert!(
        PluginManifest::parse(&too_long).is_err(),
        "max_chars 硬上限"
    );
    let bad_bounds = KINDS_MANIFEST.replace("min = 1\nmax = 5", "min = 9\nmax = 5");
    let err = PluginManifest::parse(&bad_bounds).unwrap_err();
    assert!(err.to_string().contains("比 `max`"), "{err}");
    let float_min = KINDS_MANIFEST.replace("min = 1\nmax = 5", "min = 1.5\nmax = 5");
    let err = PluginManifest::parse(&float_min).unwrap_err();
    assert!(err.to_string().contains("必须是整数"), "{err}");
}

#[test]
fn text_field_caps_characters_and_keeps_newlines() {
    let dir = temp_dir("text");
    let manifest = kinds_manifest();

    let err = save_values(&dir, &manifest, &json!({"prompt": "行".repeat(21)})).unwrap_err();
    assert_eq!(err.code(), "bad_request");
    assert!(
        err.to_string().contains("有 21 个字符，超过上限 20"),
        "{err}"
    );

    // 多行原样保留（这正是 text 存在的理由：string 会把换行压平）。
    let prompt = "第一行\n第二行\n第三行";
    let saved = save_values(&dir, &manifest, &json!({ "prompt": prompt })).unwrap();
    assert_eq!(saved["prompt"], json!(prompt));
    assert_eq!(
        load_values(&dir, "kitchen").unwrap()["prompt"],
        json!(prompt)
    );

    // JSON 里的 `\n` 也算一个字符：20000 个换行正好卡在上限上。
    let default_cap = PluginManifest::parse(
        r#"
id = "cap"
name = "Cap"
version = "0.1.0"
wasm = "cap.wasm"

[[config]]
key = "prompt"
kind = "text"
"#,
    )
    .unwrap();
    let err = save_values(&dir, &default_cap, &json!({"prompt": "x".repeat(8001)})).unwrap_err();
    assert!(err.to_string().contains("超过上限 8000"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn int_field_rejects_fractional_and_checks_bounds() {
    let dir = temp_dir("int");
    let manifest = kinds_manifest();

    for bad in [json!(1.5), json!(1.0), json!("3"), json!(true)] {
        let err = save_values(&dir, &manifest, &json!({ "retries": bad })).unwrap_err();
        assert!(err.to_string().contains("整数"), "{bad} 应被拒绝: {err}");
    }
    let err = save_values(&dir, &manifest, &json!({"retries": 9})).unwrap_err();
    assert!(err.to_string().contains("1 到 5 之间的整数"), "{err}");
    let saved = save_values(&dir, &manifest, &json!({"retries": 3})).unwrap();
    assert_eq!(saved["retries"], json!(3));
    assert!(saved["retries"].is_i64(), "int 存成 i64: {saved}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn float_field_takes_integers_and_stores_f64() {
    let dir = temp_dir("float");
    let manifest = kinds_manifest();

    // 整数输入也收，落盘统一按 f64。
    let saved = save_values(&dir, &manifest, &json!({"ratio": 3})).unwrap();
    assert!(saved["ratio"].is_f64(), "3 要按 f64 存: {saved}");
    assert_eq!(saved["ratio"], json!(3.0));
    let again = load_values(&dir, "kitchen").unwrap();
    assert!(again["ratio"].is_f64(), "回读还是浮点: {again}");

    let err = save_values(&dir, &manifest, &json!({"ratio": 11.5})).unwrap_err();
    assert!(err.to_string().contains("0.0 到 10.0 之间的数字"), "{err}");
    let err = save_values(&dir, &manifest, &json!({"ratio": "high"})).unwrap_err();
    assert!(err.to_string().contains("浮点数"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_field_requires_object_or_array_and_caps_bytes() {
    let dir = temp_dir("json");
    let manifest = kinds_manifest();

    let err = save_values(&dir, &manifest, &json!({"hosts": "a,b"})).unwrap_err();
    assert!(
        err.to_string()
            .contains("配置项 `hosts` 需要 json（对象或数组）"),
        "{err}"
    );
    assert!(err.to_string().contains("收到字符串"), "{err}");
    for bad in [json!(1), json!(null), json!(true)] {
        assert!(save_values(&dir, &manifest, &json!({ "hosts": bad })).is_err());
    }

    let saved = save_values(&dir, &manifest, &json!({"hosts": ["a", "b"]})).unwrap();
    assert_eq!(saved["hosts"], json!(["a", "b"]), "数组要原样存");

    // 序列化后 3 × 40 字节 > max_bytes = 64
    let big = vec!["x".repeat(40), "x".repeat(40), "x".repeat(40)];
    let err = save_values(&dir, &manifest, &json!({ "hosts": big })).unwrap_err();
    assert!(err.to_string().contains("超过上限 64"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_field_must_exist_and_stay_inside_the_plugin_dir() {
    let root = temp_dir("file");
    let data = root.join("data");
    let plugin = root.join("plugins").join("kitchen");
    std::fs::create_dir_all(plugin.join("templates")).unwrap();
    std::fs::write(plugin.join("plugin.toml"), KINDS_MANIFEST).unwrap();
    std::fs::write(plugin.join("templates/hello.tpl"), "hi {{who}}").unwrap();
    let manifest = PluginManifest::from_dir(&plugin).unwrap();

    for (tag, value) in [
        ("parent", "../lumen.db"),
        ("nested", "templates/../../lumen.db"),
        ("absolute", "/etc/passwd"),
        ("missing", "templates/nope.tpl"),
        ("dir", "templates"),
    ] {
        let err =
            save_values_in(&data, &plugin, &manifest, &json!({ "template": value })).unwrap_err();
        assert_eq!(err.code(), "bad_request", "{tag}: {err}");
    }
    let err = save_values_in(
        &data,
        &plugin,
        &manifest,
        &json!({"template": "../lumen.db"}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("不能包含 `..`"), "{err}");
    let err = save_values_in(
        &data,
        &plugin,
        &manifest,
        &json!({"template": "templates/nope.tpl"}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("不存在"), "{err}");

    let saved = save_values_in(
        &data,
        &plugin,
        &manifest,
        &json!({"template": "templates/hello.tpl"}),
    )
    .unwrap();
    assert_eq!(saved["template"], json!("templates/hello.tpl"));

    // 没有插件目录时只查形状（设备同步、回滚走这条路）：存在性留给 API 层。
    let saved = save_values(
        &data,
        &manifest,
        &json!({"template": "templates/missing.tpl"}),
    )
    .unwrap();
    assert_eq!(saved["template"], json!("templates/missing.tpl"));
    assert!(
        save_values(&data, &manifest, &json!({"template": "../lumen.db"})).is_err(),
        "形状校验不带目录也要做"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn legacy_kinds_behave_exactly_as_before() {
    let dir = temp_dir("legacy");
    let manifest = PluginManifest::parse(MANIFEST).unwrap();
    // 老清单一个字都没改：三种老 kind 照样解析、照样补默认值。
    assert_eq!(manifest.config.len(), 3);
    let saved = save_values(
        &dir,
        &manifest,
        &json!({"api_key": "sk-test", "mode": "thorough", "timeout": 30}),
    )
    .unwrap();
    assert_eq!(saved["timeout"], json!(30));
    assert!(
        saved["timeout"].is_u64() || saved["timeout"].is_i64(),
        "number 不收窄成 f64"
    );

    // 老 kind 的行为不变：number 仍然收 1.5，也仍然不认字符串。
    let saved = save_values(&dir, &manifest, &json!({"timeout": 1.5})).unwrap();
    assert_eq!(saved["timeout"], json!(1.5), "number 依旧是任意数字");
    let err = save_values(&dir, &manifest, &json!({"timeout": "soon"})).unwrap_err();
    assert!(err.to_string().contains("配置项 `timeout` 需要"), "{err}");

    // AstrBot 的 `dict` / `list` 现在是 `json` 的受限别名（见下一个用例），
    // 不再是未知 kind：白名单里仍然给得出完整可选清单。
    let unknown = MANIFEST.replace("kind = \"number\"", "kind = \"slider\"");
    let err = PluginManifest::parse(&unknown).unwrap_err();
    assert!(
        err.to_string().contains("json / dict / list / file"),
        "提示里要给出可选 kind: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// AstrBot `_conf_schema.json` 的 `dict` / `list`：`json` 的受限别名
// ---------------------------------------------------------------------------

const ALIAS_MANIFEST: &str = r#"
id = "astrbot"
name = "AstrBot 兼容"
version = "0.1.0"
wasm = "astrbot.wasm"

[[config]]
key = "limits"
kind = "dict"
max_bytes = 64

[[config]]
key = "tags"
kind = "list"

[[config]]
key = "whatever"
kind = "json"
"#;

#[test]
fn dict_and_list_are_restricted_aliases_of_json() {
    let dir = temp_dir("alias");
    let manifest = PluginManifest::parse(ALIAS_MANIFEST).expect("dict / list 是合法 kind");
    let field = |key: &str| manifest.config.iter().find(|f| f.key == key).unwrap();

    // 解析后保留声明名：接口和界面才能说「dict / list（AstrBot 兼容写法）」。
    assert_eq!(field("limits").kind, "dict");
    assert_eq!(field("tags").kind, "list");
    assert_eq!(
        field("limits").default_value(),
        json!({}),
        "dict 默认空对象"
    );
    assert_eq!(field("tags").default_value(), json!([]), "list 默认空数组");
    assert_eq!(field("limits").json_limit(), 64, "max_bytes 对别名同样生效");
    assert_eq!(
        field("tags").json_limit(),
        16 * 1024,
        "list 共用 json 的缺省上限"
    );

    // dict 收对象、拒数组：文案直说「需要 dict（JSON 对象）」。
    let saved = save_values(&dir, &manifest, &json!({"limits": {"min": 1, "max": 5}})).unwrap();
    assert_eq!(saved["limits"], json!({"min": 1, "max": 5}));
    let err = save_values(&dir, &manifest, &json!({"limits": [1, 2]})).unwrap_err();
    assert_eq!(err.code(), "bad_request");
    assert!(
        err.to_string()
            .contains("配置项 `limits` 需要 dict（JSON 对象），收到数组"),
        "{err}"
    );

    // list 收数组、拒对象。
    let saved = save_values(&dir, &manifest, &json!({"tags": ["a", "b"]})).unwrap();
    assert_eq!(saved["tags"], json!(["a", "b"]));
    let err = save_values(&dir, &manifest, &json!({"tags": {"a": 1}})).unwrap_err();
    assert!(
        err.to_string()
            .contains("配置项 `tags` 需要 list（JSON 数组），收到对象"),
        "{err}"
    );

    // json 仍然两种都收——别名比它严，不是把 json 改严。
    for value in [json!({"a": 1}), json!(["a"])] {
        let saved = save_values(&dir, &manifest, &json!({ "whatever": value.clone() })).unwrap();
        assert_eq!(saved["whatever"], value, "json 依旧收对象和数组：{value}");
    }

    // max_bytes 对别名同样生效：超了就是 400，不是静默截断。
    let big = json!({"k": "x".repeat(80)});
    let err = save_values(&dir, &manifest, &json!({ "limits": big })).unwrap_err();
    assert!(err.to_string().contains("超过上限 64"), "{err}");

    // 声明期：`dict` / `list` 的默认值必须符合各自的顶层形态。
    // （`json` 写坏了会降级成 `{}` 只给 lint Warning，别名不降级——这才是它们严的地方。）
    let bad_dict = ALIAS_MANIFEST.replace("kind = \"dict\"", "kind = \"dict\"\ndefault = []");
    let err = PluginManifest::parse(&bad_dict).unwrap_err();
    assert!(
        err.to_string()
            .contains("默认值需要 dict（JSON 对象），收到数组"),
        "{err}"
    );
    let bad_list = ALIAS_MANIFEST.replace("kind = \"list\"", "kind = \"list\"\ndefault = {}");
    let err = PluginManifest::parse(&bad_list).unwrap_err();
    assert!(
        err.to_string()
            .contains("默认值需要 list（JSON 数组），收到对象"),
        "{err}"
    );

    // AstrBot 原样抄过来的清单用 `type` 而不是 `kind`：一样认，声明名一样保留。
    let from_astrbot = ALIAS_MANIFEST
        .replace("kind = \"dict\"", "type = \"dict\"")
        .replace("kind = \"list\"", "type = \"list\"");
    let manifest = PluginManifest::parse(&from_astrbot).expect("type = \"dict\" / \"list\" 也要认");
    assert_eq!(manifest.config[0].kind, "dict");
    assert_eq!(manifest.config[1].kind, "list");
    let _ = std::fs::remove_dir_all(&dir);
}
