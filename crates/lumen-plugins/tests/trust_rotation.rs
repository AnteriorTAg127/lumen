//! 信任轮换：active / retired / untrusted 三档，以及「active 为空不强制」的老语义。
//!
//! 全部在 `std::env::temp_dir()` 下建仓库，每个用例用不同 tag，避免并行测试互相覆盖。

use std::path::PathBuf;

use lumen_plugins::registry::{
    authorize_signature, generate_signing_key, key_id_of, signature_verdict, trust_of,
    verify_entry_trusted, RegistryIndex, Trust,
};

const PLUGIN_TOML: &str = r#"id = "hello"
name = "Hello"
version = "0.1.0"
description = "信任轮换测试用的示例插件"
author = "Lumen"
wasm = "hello.wasm"
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-plugin-trust-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("repo").join("hello")).unwrap();
    dir
}

/// 建一个只有一个插件的最小仓库，返回 `(仓库目录, 临时根目录)`。
fn repo_with_plugin(tag: &str) -> (PathBuf, PathBuf) {
    let root = temp_dir(tag);
    let repo = root.join("repo");
    std::fs::write(repo.join("hello").join("plugin.toml"), PLUGIN_TOML).unwrap();
    std::fs::write(repo.join("hello").join("hello.wasm"), b"\0asm\x01\0\0\0").unwrap();
    (repo, root)
}

/// 生成一对钥匙并签好索引，返回 `(索引, 公钥 hex, 仓库目录, 临时根目录)`。
fn signed_index(tag: &str) -> (RegistryIndex, String, PathBuf, PathBuf) {
    let (repo, root) = repo_with_plugin(tag);
    let (secret, public) = generate_signing_key();
    let mut index = RegistryIndex::build(&repo, Some("信任轮换".into())).unwrap();
    index.sign(&secret).unwrap();
    (index, public, repo, root)
}

#[test]
fn active_key_is_trusted() {
    let (index, active, _repo, _root) = signed_index("active");
    assert_eq!(
        trust_of(&index, std::slice::from_ref(&active), &[]),
        Trust::Active
    );

    let verdict = signature_verdict(&index, std::slice::from_ref(&active), &[]);
    assert!(verdict.trusted && verdict.verified && verdict.enforced);
    assert_eq!(verdict.trust, Trust::Active);
    assert_eq!(verdict.trust_slug(), "active");
    assert!(verdict.allows_install());
    assert_eq!(verdict.warning(), None);
    assert!(verdict.label().contains("（可信）"), "{}", verdict.label());
    let prefix = verdict.trust_key_prefix().unwrap();
    assert_eq!(prefix, key_id_of(&active)[..8], "前缀取公钥前 8 位");

    // 同一把钥匙同时出现在两栏：active 优先，不能被降级成 retired
    let both = signature_verdict(
        &index,
        std::slice::from_ref(&active),
        std::slice::from_ref(&active),
    );
    assert_eq!(both.trust, Trust::Active);
    assert_eq!(both.warning(), None);
}

#[test]
fn retired_key_is_accepted_with_warning() {
    let (index, old_key, _repo, _root) = signed_index("retired");
    let (_new_secret, new_key) = generate_signing_key();
    // 用户从别处粘过来的退役钥匙可能带 0x 前缀/大写，归一化后仍要命中
    let decorated = format!("0x{}", old_key.to_uppercase());
    let verdict = signature_verdict(
        &index,
        std::slice::from_ref(&new_key),
        std::slice::from_ref(&decorated),
    );

    assert_eq!(
        verdict.trust,
        Trust::Retired {
            key: old_key.clone()
        }
    );
    assert_eq!(verdict.trust_slug(), "retired");
    assert!(verdict.trusted && verdict.verified && verdict.enforced);
    assert!(verdict.allows_install(), "退役密钥必须能装旧包");
    assert_eq!(verdict.trust_key_prefix().unwrap(), old_key[..8]);
    assert!(
        verdict.warning().unwrap().contains("旧密钥签名"),
        "要打标提醒"
    );
    assert!(
        verdict.warning().unwrap().contains("重新索引"),
        "要告诉用户怎么收尾"
    );
    assert!(verdict.label().contains("旧密钥"), "{}", verdict.label());

    // 裁决层同样放行（安装接口随后把 warning 塞进响应）
    let authorized =
        authorize_signature(&index, &[new_key], std::slice::from_ref(&decorated)).unwrap();
    assert_eq!(authorized.trust_slug(), "retired");
}

#[test]
fn key_in_neither_list_is_rejected() {
    let (index, _old_key, _repo, _root) = signed_index("untrusted");
    let (_a_secret, active) = generate_signing_key();
    let (_b_secret, retired) = generate_signing_key();

    let verdict = signature_verdict(&index, std::slice::from_ref(&active), &[retired]);
    assert_eq!(verdict.trust, Trust::Untrusted);
    assert_eq!(verdict.trust_slug(), "untrusted");
    assert!(!verdict.allows_install());
    assert_eq!(verdict.warning(), None);

    let err = authorize_signature(&index, &[active], &[])
        .unwrap_err()
        .to_string();
    assert!(err.contains("签名校验失败"), "{err}");
    assert!(err.contains("不在信任列表"), "{err}");
}

#[test]
fn empty_active_list_does_not_enforce() {
    // 未签名 + 空 active：任何仓库照旧能装（0.26 之前的老语义）
    let (_repo, root) = repo_with_plugin("open-empty");
    let index = RegistryIndex::build(&root.join("repo"), None).unwrap();
    let verdict = authorize_signature(&index, &[], &[]).unwrap();
    assert!(!verdict.enforced && !verdict.signed);
    assert!(verdict.allows_install());
    assert_eq!(verdict.trust_slug(), "unsigned");

    // 只填退役钥匙不算强制：陌生钥匙签的包仍可装，标 unverified
    let (signed, stranger, _repo2, _root2) = signed_index("open-retired-only");
    let (_old_secret, retired) = generate_signing_key();
    let verdict = authorize_signature(&signed, &[], &[retired]).unwrap();
    assert!(!verdict.enforced, "退役密钥不能打开强制开关");
    assert!(verdict.allows_install());
    assert_eq!(verdict.trust_slug(), "unverified");
    assert!(!verdict.trusted && verdict.signed);
    assert_eq!(
        trust_of(&signed, &[], std::slice::from_ref(&stranger)),
        Trust::Retired { key: stranger },
        "没开强制也如实报告命中的档位"
    );
}

#[test]
fn verify_entry_trusted_blocks_untrusted_but_allows_retired() {
    let (index, old_key, repo_dir, _root) = signed_index("entry");
    // 顺手把索引落盘，确认目录结构没问题
    index.write(&repo_dir.join("index.json")).unwrap();
    let index = RegistryIndex::load(&repo_dir).unwrap();
    let entry = &index.plugins[0];
    let (_new_secret, new_key) = generate_signing_key();

    let retired = signature_verdict(&index, std::slice::from_ref(&new_key), &[old_key]);
    let (manifest, dir) =
        verify_entry_trusted(&repo_dir, entry, "0.33.0", false, &retired).unwrap();
    assert_eq!(manifest.id, "hello");
    assert_eq!(dir, repo_dir.join("hello"));

    let untrusted = signature_verdict(&index, std::slice::from_ref(&new_key), &[]);
    let err = verify_entry_trusted(&repo_dir, entry, "0.33.0", false, &untrusted)
        .unwrap_err()
        .to_string();
    assert!(err.contains("签名校验失败"), "{err}");
}
