//! 钩子契约（`docs/features/plugin-hook-contract.md`）的集成测试。
//!
//! 覆盖三件事：
//!
//! 1. 清单新字段 `description` / `kind` / `reads` / `writes` 能读进来，`kind` 缺省时
//!    按钩子点推导；写坏 `description`（>200 字符）或 `kind`（不在 `gate` / `notify` 里）
//!    是**硬错误**，写坏 `reads` / `writes` 只是 warning。
//! 2. lint 与加载日志能看到「声明与实际能力不符」「钩子没写 description」，但不阻止加载。
//! 3. 索引里的 `hooks` 升级成 `HookEntry` 之后，**老索引（裸字符串数组）的规范字节
//!    逐字节不变**——已签名的老仓库不会因为这次升级验签失败。

use std::path::PathBuf;

use lumen_plugins::manifest::PluginManifest;
use lumen_plugins::registry::{generate_signing_key, HookEntry, RegistryIndex};
use lumen_plugins::MAX_HOOK_DESCRIPTION_LEN;

/// 带完整声明面的清单：`tool.before` 只有 `tool.before` 能拦，别的都是通知。
const DECLARED_TOML: &str = r#"id = "guard"
name = "Guard"
version = "0.5.0"
wasm = "guard.wasm"
permissions = ["kv"]

[[hooks]]
name = "tool.before"
description = "工作目录之外的写入一律拒绝"
kind = "gate"
reads = ["tool.name", "tool.args", "session.id"]
writes = []

[[hooks]]
name = "turn.before"
description = "给本轮补一句环境提示"
kind = "notify"
reads = ["turn.text", "session.id"]
writes = ["turn.note"]
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lumen-plugin-hook-contract-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn hook_decl_reads_the_declaration_surface() {
    let manifest = PluginManifest::parse(DECLARED_TOML).expect("清单应当合法");
    assert_eq!(manifest.hooks.len(), 2);

    let gate = &manifest.hooks[0];
    assert_eq!(gate.name, "tool.before");
    assert_eq!(
        gate.description.as_deref(),
        Some("工作目录之外的写入一律拒绝")
    );
    assert_eq!(gate.declared_kind().as_deref(), Some("gate"));
    assert_eq!(gate.effective_kind(), "gate");
    assert_eq!(gate.reads, ["tool.name", "tool.args", "session.id"]);
    assert!(gate.writes.is_empty());
    assert!(
        gate.warnings().is_empty(),
        "声明与实际能力一致就不该有 warning"
    );

    let notify = &manifest.hooks[1];
    assert_eq!(notify.effective_kind(), "notify");
    assert_eq!(notify.writes, ["turn.note"]);
    assert!(notify.warnings().is_empty());

    // 落库/给前端的那份 JSON 也要带上新字段（老清单不带就是 4 个缺省字段）。
    let json = manifest.to_json();
    assert_eq!(json["hooks"][0]["kind"], "gate");
    assert_eq!(json["hooks"][1]["reads"][0], "turn.text");

    // `kind` 缺省时按钩子点推导：`tool.after` 永远是 notify。
    let bare = PluginManifest::parse(
        "id = \"plain\"\nname = \"Plain\"\nversion = \"0.1.0\"\nwasm = \"plain.wasm\"\n\n[[hooks]]\nname = \"tool.after\"\n",
    )
    .expect("老清单照样合法");
    assert_eq!(bare.hooks[0].declared_kind(), None);
    assert_eq!(bare.hooks[0].effective_kind(), "notify");
    assert_eq!(
        serde_json::to_value(&bare.hooks[0]).unwrap(),
        serde_json::json!({ "name": "tool.after" }),
        "没写的可选字段不能凭空出现在 JSON 里，老清单要一字不变"
    );
}

#[test]
fn manifest_rejects_unknown_hook_kind() {
    let text = r#"id = "bad"
name = "Bad"
version = "0.1.0"
wasm = "bad.wasm"

[[hooks]]
name = "tool.before"
kind = "filter"
"#;
    let err = PluginManifest::parse(text).expect_err("kind 非法必须拒绝");
    let message = err.to_string();
    assert!(
        message.contains("kind = \"filter\" 不认识"),
        "报错要说清哪个 kind 不认识：{message}"
    );
    assert!(
        message.contains("gate / notify"),
        "报错要给出可用值：{message}"
    );
}

#[test]
fn manifest_rejects_too_long_hook_description() {
    let long = "很".repeat(MAX_HOOK_DESCRIPTION_LEN + 1);
    let text = format!(
        "id = \"long\"\nname = \"Long\"\nversion = \"0.1.0\"\nwasm = \"long.wasm\"\n\n[[hooks]]\nname = \"tool.before\"\ndescription = \"{long}\"\n"
    );
    let err = PluginManifest::parse(&text).expect_err("超长 description 必须拒绝");
    let message = err.to_string();
    assert!(
        message.contains("超过上限 200"),
        "报错要给出上限：{message}"
    );

    // 正好 200 字符仍然可以（按 char 算，不按字节）。
    let edge = format!(
        "id = \"edge\"\nname = \"Edge\"\nversion = \"0.1.0\"\nwasm = \"edge.wasm\"\n\n[[hooks]]\nname = \"tool.before\"\ndescription = \"{}\"\n",
        "很".repeat(MAX_HOOK_DESCRIPTION_LEN)
    );
    PluginManifest::parse(&edge).expect("200 字符是允许的");
}

#[test]
fn hook_warnings_flag_mismatch_without_blocking_load() {
    // tool.after 标成 gate（实际返回值被忽略）+ 读了它拿不到的字段 + 想写 turn.note。
    let text = r#"id = "mismatch"
name = "Mismatch"
version = "0.1.0"
wasm = "mismatch.wasm"

[[hooks]]
name = "tool.after"
kind = "gate"
reads = ["tool.result", "turn.note", "tool.nope"]
writes = ["turn.note"]
"#;
    let manifest = PluginManifest::parse(text).expect("声明写错不阻止加载");
    let hook = &manifest.hooks[0];
    assert_eq!(hook.effective_kind(), "notify", "实际能力按钩子点算");

    let warnings = manifest.hook_warnings();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("声明 kind = \"gate\"") && w.contains("实际能力是 `notify`")),
        "kind 不符要说清声明值与实际值：{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("读不到 `turn.note`")),
        "该点读不到的字段要指出来：{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("未知字段 `tool.nope`")),
        "白名单外的字段要指出来：{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("写不了 `turn.note`")),
        "tool.after 改不了任何东西：{warnings:?}"
    );

    // lint 也看得见（同一批 warning + 「没写 description」）。
    let dir = temp_dir("lint");
    std::fs::write(dir.join("plugin.toml"), text).unwrap();
    std::fs::write(dir.join("mismatch.wasm"), b"\0asm\x01\0\0\0").unwrap();
    let report = lumen_plugins::lint::lint_dir(&dir).expect("体检只读，能跑");
    // 0.40 起「声明即边界」：未知字段 = 裁剪失效 = Error；kind / 读不到只是语义提示。
    assert!(!report.ok(), "未知字段必须让体检失败：{:?}", report.issues);
    assert_eq!(
        report.error_count(),
        1,
        "只有 `tool.nope` 是 Error：{:?}",
        report.issues
    );
    let hook_issues: Vec<&str> = report
        .issues
        .iter()
        .filter(|issue| issue.field.starts_with("hooks."))
        .map(|issue| issue.message.as_str())
        .collect();
    assert!(
        hook_issues.iter().any(|m| m.contains("没有 description")),
        "没写 description 要提示：{hook_issues:?}"
    );
    assert!(
        hook_issues
            .iter()
            .any(|m| m.contains("声明 kind = \"gate\"")),
        "声明与实际能力不符要提示：{hook_issues:?}"
    );
    assert!(
        hook_issues
            .iter()
            .any(|m| m.contains("未知字段 `tool.nope`")),
        "未知字段要在体检里出现：{hook_issues:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 老索引：`hooks` 是裸字符串数组，没有 `title` / `kind` / `description` 这些字段。
///
/// 这段 JSON 是 0.34 之前 `canonical_bytes()` 的输出形状（紧凑、无空白、
/// `keyId` / 空 `pages` 直接省掉、字段按声明顺序）。升级后**必须逐字节相同**，
/// 否则已签名的仓库会验签失败。
const OLD_CANONICAL: &str = concat!(
    "{\"schema\":1,\"format\":\"lumen-index/1\",\"name\":\"老仓库\",",
    "\"generatedAt\":\"2025-12-01T00:00:00Z\",\"signature\":\"\",",
    "\"plugins\":[{\"id\":\"hello\",\"name\":\"Hello\",\"version\":\"0.1.0\",",
    "\"description\":null,\"author\":null,\"permissions\":[\"kv\"],",
    "\"tools\":[\"hello_greet\"],\"hooks\":[\"tool.before\",\"tool.after\"],",
    "\"minLumen\":null,\"dependencies\":{},\"sha256\":\"",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "\",\"path\":\"hello\"}]}"
);

#[test]
fn old_index_hooks_strings_keep_canonical_bytes() {
    // 磁盘上的老索引可以缩进、可以乱序、可以带 signature —— 规范化后必须回到同一串字节。
    let on_disk = r#"{
  "plugins": [
    {
      "path": "hello",
      "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
      "dependencies": {},
      "minLumen": null,
      "hooks": ["tool.before", "tool.after"],
      "pages": [],
      "tools": ["hello_greet"],
      "permissions": ["kv"],
      "author": null,
      "description": null,
      "version": "0.1.0",
      "name": "Hello",
      "id": "hello"
    }
  ],
  "signature": "AA==",
  "keyId": null,
  "generatedAt": "2025-12-01T00:00:00Z",
  "name": "老仓库",
  "format": "lumen-index/1",
  "schema": 1
}"#;
    let index: RegistryIndex = serde_json::from_str(on_disk).expect("老索引要能读");
    assert_eq!(
        index.plugins[0].hooks,
        vec![
            HookEntry::named("tool.before"),
            HookEntry::named("tool.after")
        ],
        "裸字符串反序列化后是「只有名字」的条目"
    );
    assert_eq!(
        index.canonical_bytes().unwrap(),
        OLD_CANONICAL.as_bytes(),
        "老索引的规范字节必须与升级前逐字节一致（已签名仓库靠它验签）"
    );

    // 再走一遍签名 → 验签，确认这条链路没被字段升级弄坏。
    let (secret, public) = generate_signing_key();
    let mut signed = index.clone();
    signed.sign(&secret).unwrap();
    signed.verify_with_key(&public).unwrap();
    // 签名只多一个 keyId，`hooks` 仍然是裸字符串——这是「老仓库还能验签」的实质。
    let key_id = signed.key_id().expect("签过名就有 keyId").to_string();
    let expected_signed = OLD_CANONICAL.replacen(
        "\"signature\"",
        &format!("\"keyId\":\"{key_id}\",\"signature\""),
        1,
    );
    assert_eq!(
        signed.canonical_bytes().unwrap(),
        expected_signed.as_bytes(),
        "签名只插入 keyId，钩子的编码不能变"
    );
}

#[test]
fn index_with_hook_details_still_signs() {
    let root = temp_dir("details");
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("guard")).unwrap();
    std::fs::write(repo.join("guard/plugin.toml"), DECLARED_TOML).unwrap();
    std::fs::write(repo.join("guard/guard.wasm"), b"\0asm\x01\0\0\0").unwrap();
    let mut index = RegistryIndex::build(&repo, Some("新仓库".into())).unwrap();
    assert_eq!(index.plugins[0].hooks.len(), 2);

    // 带声明面的条目写成对象，title / kind 由钩子点补齐，市场不必再推导。
    let json = serde_json::to_value(&index.plugins[0]).unwrap();
    assert_eq!(
        json["hooks"][0],
        serde_json::json!({
            "name": "tool.before",
            "title": "工具调用前",
            "kind": "gate",
            "description": "工作目录之外的写入一律拒绝",
            "reads": ["tool.name", "tool.args", "session.id"],
        }),
        "只有名字的条目才退化成字符串"
    );

    let (secret, public) = generate_signing_key();
    index.sign(&secret).unwrap();
    index.verify_with_key(&public).unwrap();
    let round_trip: RegistryIndex =
        serde_json::from_slice(&serde_json::to_vec(&index).unwrap()).unwrap();
    assert_eq!(
        round_trip.canonical_bytes().unwrap(),
        index.canonical_bytes().unwrap(),
        "带详情的新索引也要能签、能验、能往返"
    );
}
