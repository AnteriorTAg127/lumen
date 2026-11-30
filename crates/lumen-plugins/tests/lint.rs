//! 插件清单体检：全绿 / 缺文件 / 漏声明 / 版本过高 / 打包遗留。
//!
//! 每个用例自己建临时目录手写 `plugin.toml`，不依赖仓库里的示例插件：
//! 体检的输入永远是「一个目录」，那就用真的目录测。

use std::path::{Path, PathBuf};

use lumen_plugins::lint::{lint_dir, LintLevel};
use lumen_plugins::manifest::PluginManifest;

const CLEAN: &str = r#"
id = "hello"
name = "Hello"
version = "0.1.0"
description = "体检用的示例插件"
author = "Lumen"
license = "MIT"
min_lumen = "0.20.0"
wasm = "hello.wasm"

[[tools]]
name = "greet"
description = "打个招呼"

[[tools]]
name = "shout"
description = "大声打招呼"

[[config]]
key = "api_key"
kind = "string"
label = "API Key"
description = "在控制台「API Keys」里创建"
secret = true

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]

[[pages]]
name = "docs"
title = "文档"
entry = "docs.html"
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-plugin-lint-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 写清单 + 两个文件（wasm / 页面），得到一个「全绿」插件目录。
fn clean_plugin(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    std::fs::write(dir.join("plugin.toml"), CLEAN.trim_start()).unwrap();
    std::fs::write(dir.join("hello.wasm"), b"\0asm\x01\0\0\0").unwrap();
    std::fs::write(dir.join("docs.html"), "<!doctype html><title>docs</title>").unwrap();
    dir
}

fn fields(report: &lumen_plugins::lint::LintReport) -> Vec<(&str, LintLevel)> {
    report
        .issues
        .iter()
        .map(|issue| (issue.field.as_str(), issue.level))
        .collect()
}

#[test]
fn clean_plugin_has_no_issues() {
    let dir = clean_plugin("clean");
    let report = lint_dir(&dir).unwrap();
    assert!(report.ok(), "全绿插件不该有 Error：{:?}", report.issues);
    assert!(
        report.issues.is_empty(),
        "全绿插件不该有问题：{:?}",
        report.issues
    );
    assert_eq!(report.id, "hello");
    assert_eq!(report.version, "0.1.0");
    assert_eq!(report.tool_count, 2);
    assert_eq!(report.page_count, 1);
    assert_eq!(report.config_count, 2);
    assert_eq!(report.summary(), "2 工具 / 1 页面 / 2 配置项");

    let json = report.to_json();
    assert_eq!(json["ok"], true);
    assert_eq!(json["toolCount"], 2);
    assert_eq!(json["issues"].as_array().unwrap().len(), 0);
}

#[test]
fn missing_wasm_is_warning() {
    let dir = clean_plugin("no-wasm");
    std::fs::remove_file(dir.join("hello.wasm")).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert!(report.ok(), "警告不阻断");
    assert_eq!(fields(&report), vec![("wasm", LintLevel::Warning)]);
    assert!(report.issues[0].message.contains("hello.wasm"));
    assert!(report.issues[0].message.contains("不存在"));
    assert_eq!(report.warning_count(), 1);
    assert_eq!(report.to_json()["issues"][0]["level"], "warning");
}

#[test]
fn empty_wasm_is_warning() {
    let dir = clean_plugin("empty-wasm");
    std::fs::write(dir.join("hello.wasm"), b"").unwrap();
    let report = lint_dir(&dir).unwrap();
    assert_eq!(fields(&report), vec![("wasm", LintLevel::Warning)]);
    assert!(report.issues[0].message.contains("0 字节"));
}

#[test]
fn oversize_wasm_is_error() {
    let dir = clean_plugin("huge-wasm");
    // 稀疏文件：大小超过 32 MiB 上限，但不真占磁盘。
    let file = std::fs::File::create(dir.join("hello.wasm")).unwrap();
    file.set_len(32 * 1024 * 1024 + 1).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert!(!report.ok());
    assert_eq!(fields(&report), vec![("wasm", LintLevel::Error)]);
    assert!(report.issues[0].message.contains("超过宿主上限"));
    assert_eq!(report.error_count(), 1);
    assert_eq!(report.to_json()["ok"], false);
}

#[test]
fn missing_page_entry_is_warning() {
    let dir = clean_plugin("no-page");
    std::fs::remove_file(dir.join("docs.html")).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert!(report.ok());
    assert_eq!(
        fields(&report),
        vec![("pages.docs.entry", LintLevel::Warning)]
    );
    assert!(report.issues[0].message.contains("页面 `docs` 的 entry"));
    assert!(report.issues[0].message.contains("docs.html"));
}

#[test]
fn min_lumen_ahead_of_host_is_warning() {
    let dir = clean_plugin("min-lumen");
    let manifest = CLEAN.replace("min_lumen = \"0.20.0\"", "min_lumen = \"99.0.0\"");
    std::fs::write(dir.join("plugin.toml"), manifest.trim_start()).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert!(report.ok());
    assert_eq!(fields(&report), vec![("min_lumen", LintLevel::Warning)]);
    assert!(report.issues[0].message.contains("装了也不会加载"));
    assert!(report.issues[0].message.contains("99.0.0"));
}

#[test]
fn secret_without_description_is_warning() {
    let dir = clean_plugin("secret-doc");
    let manifest = CLEAN.replace("description = \"在控制台「API Keys」里创建\"\n", "");
    std::fs::write(dir.join("plugin.toml"), manifest.trim_start()).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert_eq!(
        fields(&report),
        vec![("config.api_key", LintLevel::Warning)]
    );
    assert!(report.issues[0].message.contains("没有 description"));
}

#[test]
fn tool_without_description_is_warning() {
    let dir = clean_plugin("tool-doc");
    let manifest = CLEAN.replace("description = \"大声打招呼\"\n", "");
    std::fs::write(dir.join("plugin.toml"), manifest.trim_start()).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert_eq!(fields(&report), vec![("tools.shout", LintLevel::Warning)]);
    assert!(report.issues[0].message.contains("没有 description"));
}

/// 钩子只有名字：市场和插件页只能显示「工具调用前」，用户看不出它做什么。
#[test]
fn hook_without_description_is_warning() {
    let dir = clean_plugin("hook-doc");
    let manifest = format!("{}\n[[hooks]]\nname = \"tool.before\"\n", CLEAN.trim_end());
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert_eq!(
        fields(&report),
        vec![("hooks.tool.before", LintLevel::Warning)]
    );
    assert!(report.issues[0].message.contains("没有 description"));
}

/// 声明与实际能力不符：`tool.after` 标成 `gate`、reads 里写了这个点拿不到的字段——
/// 都只是 warning（透明），插件照常可用（`report.ok()`）。
#[test]
fn hook_declaration_mismatch_is_warning() {
    let dir = clean_plugin("hook-kind");
    let manifest = format!(
        "{}\n[[hooks]]\nname = \"tool.after\"\ndescription = \"结果回来记一笔\"\nkind = \"gate\"\nreads = [\"tool.result\", \"turn.text\"]\n",
        CLEAN.trim_end()
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    let report = lint_dir(&dir).unwrap();
    assert_eq!(
        fields(&report),
        vec![
            ("hooks.tool.after", LintLevel::Warning),
            ("hooks.tool.after", LintLevel::Warning),
        ]
    );
    assert!(
        report.ok(),
        "声明面问题不该升级成 Error：{:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.message.contains("声明 kind = \"gate\"")),
        "要指出 kind 与实际能力不符：{:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.message.contains("turn.text")),
        "要指出 turn.text 在这个钩子点读不到：{:?}",
        report.issues
    );
}

/// `reads` / `writes` 里的未知字段是 **Error**：裁剪按字段名逐字比对，写错一个字母
/// 就等于什么都没声明——那是约束失效，不是「表达不准确」。
#[test]
fn hook_unknown_field_is_error() {
    let dir = clean_plugin("hook-unknown");
    let manifest = format!(
        "{}\n[[hooks]]\nname = \"tool.before\"\ndescription = \"调用前看一眼\"\nreads = [\"tool.name\", \"tool.nope\"]\nwrites = [\"turn.nope\"]\n",
        CLEAN.trim_end()
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    let report = lint_dir(&dir).unwrap();

    assert!(!report.ok(), "未知字段必须让体检失败：{:?}", report.issues);
    assert_eq!(
        report.error_count(),
        2,
        "reads / writes 各一条：{:?}",
        report.issues
    );
    assert_eq!(
        fields(&report),
        vec![
            ("hooks.tool.before", LintLevel::Error),
            ("hooks.tool.before", LintLevel::Error),
        ]
    );
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.message.contains("未知字段 `tool.nope`")
                && issue.message.contains("可用 tool.name")),
        "Error 要说清哪个字段、可用字段有哪些：{:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.message.contains("未知字段 `turn.nope`")),
        "writes 里的未知字段同样要报 Error：{:?}",
        report.issues
    );
}

#[test]
fn stray_wasm_and_html_are_warned() {
    let dir = clean_plugin("stray");
    std::fs::write(dir.join("old.wasm"), b"\0asm\x01\0\0\0").unwrap();
    std::fs::write(dir.join("stray.html"), "<p>忘了声明</p>").unwrap();
    let report = lint_dir(&dir).unwrap();
    assert_eq!(
        fields(&report),
        vec![("files", LintLevel::Warning), ("files", LintLevel::Warning)]
    );
    assert!(report.issues[0].message.contains("old.wasm"));
    assert!(report.issues[1].message.contains("stray.html"));
}

#[test]
fn broken_manifest_is_an_error() {
    let dir = temp_dir("broken");
    // 工具名重复：清单层面就该拒绝，体检不必把它改写成 issue。
    let manifest = CLEAN.replace("name = \"shout\"", "name = \"greet\"");
    std::fs::write(dir.join("plugin.toml"), manifest.trim_start()).unwrap();
    std::fs::write(dir.join("hello.wasm"), b"\0asm\x01\0\0\0").unwrap();
    std::fs::write(dir.join("docs.html"), "<p>docs</p>").unwrap();
    let err = lint_dir(&dir).unwrap_err();
    assert!(err.to_string().contains("工具名"), "实际：{err}");
}

#[test]
fn missing_directory_is_an_error() {
    let dir = std::env::temp_dir().join(format!("lumen-plugin-lint-absent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let err = lint_dir(&dir).unwrap_err();
    assert!(err.to_string().contains("目录不存在"), "实际：{err}");
    assert!(err.to_string().contains("lumen-plugin-lint-absent"));
}

#[test]
fn manifest_and_report_line_up() {
    let dir = clean_plugin("manifest");
    let manifest = PluginManifest::from_dir(Path::new(&dir)).unwrap();
    let report = lumen_plugins::lint::lint_manifest(&dir, &manifest);
    assert!(report.ok());
    assert_eq!(report.id, manifest.id);
    assert_eq!(report.tool_count, manifest.tools.len());
}

#[test]
fn config_kinds_get_warned_about_but_still_load() {
    let dir = temp_dir("kinds");
    std::fs::write(
        dir.join("plugin.toml"),
        r#"
id = "kinds"
name = "Kinds"
version = "0.1.0"
wasm = "kinds.wasm"

[[config]]
key = "prompt"
kind = "text"

[[config]]
key = "mapping"
kind = "json"
default = "not-an-object"

[[config]]
key = "template"
kind = "file"
default = "templates/missing.tpl"

[[config]]
key = "mode"
kind = "select"
options = ["a", "b"]
min = 1
"#
        .trim_start(),
    )
    .unwrap();
    std::fs::write(dir.join("kinds.wasm"), b"\0asm\x01\0\0\0").unwrap();
    let report = lint_dir(&dir).expect("坏默认值不该让清单加载失败");
    assert!(report.ok(), "全是警告，不阻断：{:?}", report.issues);
    assert_eq!(
        fields(&report),
        vec![
            ("config.prompt", LintLevel::Warning),
            ("config.mapping", LintLevel::Warning),
            ("config.template", LintLevel::Warning),
            ("config.mode", LintLevel::Warning),
        ],
        "{:?}",
        report.issues
    );
    assert!(report.issues[0].message.contains("没声明 max_chars"));
    assert!(report.issues[0].message.contains("截断"));
    assert!(report.issues[1].message.contains("不是对象或数组"));
    assert!(report.issues[2].message.contains("不存在"));
    assert!(report.issues[3].message.contains("会被忽略"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn astrbot_dict_and_list_get_a_compat_warning() {
    let dir = temp_dir("astrbot");
    std::fs::write(
        dir.join("plugin.toml"),
        r#"
id = "astrbot"
name = "AstrBot"
version = "0.1.0"
description = "从 AstrBot 抄过来的清单"
author = "Lumen"
wasm = "astrbot.wasm"

[[config]]
key = "limits"
kind = "dict"

[[config]]
key = "tags"
kind = "list"
max_bytes = 1024
"#
        .trim_start(),
    )
    .unwrap();
    std::fs::write(dir.join("astrbot.wasm"), b"\0asm\x01\0\0\0").unwrap();
    let report = lint_dir(&dir).expect("dict / list 是合法 kind，加载不该失败");
    assert!(report.ok(), "只是警告，不阻断加载：{:?}", report.issues);
    assert_eq!(
        fields(&report),
        vec![
            ("config.limits", LintLevel::Warning),
            ("config.tags", LintLevel::Warning),
        ],
        "{:?}",
        report.issues
    );
    // 文案要说清三件事：这是兼容写法、等价于 json 加形态约束、新清单写 json。
    let dict = &report.issues[0].message;
    assert!(dict.contains("AstrBot 兼容写法"), "{dict}");
    assert!(dict.contains("只收 JSON 对象"), "{dict}");
    assert!(dict.contains("建议直接写 `json`"), "{dict}");
    let list = &report.issues[1].message;
    assert!(list.contains("只收 JSON 数组"), "{list}");
    std::fs::remove_dir_all(&dir).ok();
}
