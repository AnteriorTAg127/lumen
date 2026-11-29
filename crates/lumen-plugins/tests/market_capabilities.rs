//! 市场索引条目要把「安装前该看到的东西」带上：能力、页面、钩子、依赖。
//!
//! 全部用真实的 [`RegistryIndex::build`] 扫目录，不手搓 JSON——这样索引里少字段、
//! 清单解析漏字段都会在这里暴露。

use std::path::{Path, PathBuf};

use lumen_plugins::registry::RegistryIndex;

const PLUGIN_TOML: &str = r#"id = "netkit"
name = "联网工具箱"
version = "0.4.0"
description = "安装前就能看到它要联网、带两个页面"
author = "Lumen"
wasm = "netkit.wasm"
permissions = ["http", "kv", "log", "time"]

[[tools]]
name = "fetch_url"
description = "抓一个地址"

[[pages]]
name = "overview"
title = "概览"
entry = "overview.html"

[[pages]]
name = "settings-page"
title = "设置"
entry = "settings.html"

[[hooks]]
name = "tool.before"

[dependencies]
base = ">=0.2.0"
"#;

const PLAIN_TOML: &str = r#"id = "plain"
name = "Plain"
version = "0.1.0"
wasm = "plain.wasm"
permissions = ["log"]

[[tools]]
name = "hello"
description = "打个招呼"
"#;

fn temp_repo(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "lumen-market-capabilities-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write_plugin(repo: &Path, dir: &str, id: &str, manifest: &str) {
    let plugin = repo.join(dir);
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.toml"), manifest).unwrap();
    std::fs::write(plugin.join(format!("{id}.wasm")), b"\0asm\x01\0\0\0").unwrap();
}

/// 声明的能力 / 页面 / 钩子 / 依赖都要进索引条目，市场才能安装前摊开。
#[test]
fn index_entry_carries_permissions_pages_hooks_and_dependencies() {
    let repo = temp_repo("full");
    write_plugin(&repo, "netkit", "netkit", PLUGIN_TOML);

    let index = RegistryIndex::build(&repo, Some("能力仓库".into())).unwrap();
    let entry = index.entry("netkit").unwrap();

    assert_eq!(entry.version, "0.4.0");
    assert_eq!(entry.permissions, ["http", "kv", "log", "time"]);
    assert_eq!(entry.tools, ["fetch_url"]);
    assert_eq!(
        entry.pages,
        ["overview", "settings-page"],
        "页面名要按清单顺序带出来"
    );
    assert_eq!(
        entry
            .hooks
            .iter()
            .map(|hook| hook.name.as_str())
            .collect::<Vec<_>>(),
        ["tool.before"]
    );
    assert_eq!(
        entry.dependencies.get("base").map(String::as_str),
        Some(">=0.2.0")
    );

    // 落盘的索引里也必须是这些字段（市场读的是文件，不是内存里的结构）。
    let index_path = repo.join("index.json");
    index.write(&index_path).unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
    let plugin = &raw["plugins"][0];
    assert_eq!(
        plugin["permissions"],
        serde_json::json!(["http", "kv", "log", "time"])
    );
    assert_eq!(
        plugin["pages"],
        serde_json::json!(["overview", "settings-page"])
    );
    assert_eq!(plugin["hooks"], serde_json::json!(["tool.before"]));
    assert_eq!(
        plugin["dependencies"],
        serde_json::json!({ "base": ">=0.2.0" })
    );

    let _ = std::fs::remove_dir_all(&repo);
}

/// 没有页面 / 钩子的插件不写这两个键：老索引（以及老签名）的规范字节保持不变。
#[test]
fn entries_without_pages_or_hooks_keep_the_old_index_shape() {
    let repo = temp_repo("plain");
    write_plugin(&repo, "plain", "plain", PLAIN_TOML);

    let index = RegistryIndex::build(&repo, None).unwrap();
    let entry = index.entry("plain").unwrap();
    assert!(entry.pages.is_empty());
    assert!(entry.hooks.is_empty());

    let raw = serde_json::to_value(&index).unwrap();
    let plugin = &raw["plugins"][0];
    assert!(
        plugin.get("pages").is_none(),
        "空页面不该写进索引：{plugin}"
    );
    assert!(
        plugin.get("hooks").is_none(),
        "空钩子不该写进索引：{plugin}"
    );

    // 读一份没有这两个字段的老索引：按空数组解释，而不是报错。
    let legacy = serde_json::json!({
        "schema": 1,
        "format": "lumen-index/1",
        "name": "旧仓库",
        "generatedAt": "2025-01-01T00:00:00Z",
        "plugins": [{
            "id": "plain",
            "name": "Plain",
            "version": "0.1.0",
            "permissions": ["log"],
            "tools": ["hello"],
            "sha256": "",
            "path": "plain"
        }]
    });
    let parsed: RegistryIndex = serde_json::from_value(legacy).unwrap();
    let entry = parsed.entry("plain").unwrap();
    assert!(entry.pages.is_empty());
    assert!(entry.hooks.is_empty());

    let _ = std::fs::remove_dir_all(&repo);
}
