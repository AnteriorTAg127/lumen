//! 插件仓库签名链：keygen → sign → verify，以及信任策略的四种组合。
//!
//! 全部在 `std::env::temp_dir()` 下建仓库，不碰用户数据目录；每个用例用不同 tag，
//! 同时跑也不会互相覆盖。

use std::path::{Path, PathBuf};

use lumen_plugins::registry::{
    authorize_signature, generate_signing_key, key_id_of, signature_verdict, RegistryIndex,
};

const PLUGIN_TOML: &str = r#"id = "hello"
name = "Hello"
version = "0.1.0"
description = "签名测试用的示例插件"
author = "Lumen"
wasm = "hello.wasm"

[[tools]]
name = "greet"
description = "打个招呼"
"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lumen-plugin-signature-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("repo").join("hello")).unwrap();
    dir
}

/// 建一个只有一个插件的最小仓库，返回 `(仓库目录, 临时根目录)`。
fn repo_with_plugin(tag: &str) -> (PathBuf, PathBuf) {
    let root = temp_dir(tag);
    let repo = root.join("repo");
    let plugin = repo.join("hello");
    std::fs::write(plugin.join("plugin.toml"), PLUGIN_TOML).unwrap();
    std::fs::write(plugin.join("hello.wasm"), b"\0asm\x01\0\0\0").unwrap();
    (repo, root)
}

/// 生成一对钥匙并签好索引，返回 `(索引, 私钥 hex, 公钥 hex)`。
fn signed_index(tag: &str) -> (RegistryIndex, String, String, PathBuf) {
    let (repo, root) = repo_with_plugin(tag);
    let (secret, public) = generate_signing_key();
    let mut index = RegistryIndex::build(&repo, Some("测试仓库".into())).unwrap();
    index.sign(&secret).unwrap();
    (index, secret, public, root)
}

#[test]
fn keygen_sign_verify_roundtrip() {
    let (index, _secret, public, _root) = signed_index("roundtrip");
    let key_id = index
        .verify_signature()
        .unwrap()
        .expect("签过名就该有 keyId");
    assert_eq!(key_id.len(), 16, "keyId 是 16 位 hex：{key_id}");
    assert!(
        key_id.chars().all(|c| c.is_ascii_hexdigit()),
        "keyId 必须全是 hex：{key_id}"
    );
    // keyId 就是公钥 hex 的前 16 位，密钥轮换时才认得出来
    assert_eq!(key_id, key_id_of(&public));
    assert_eq!(index.key_id(), Some(key_id.as_str()));
    index.verify_with_key(&public).unwrap();
}

#[test]
fn signature_survives_write_and_reload() {
    // 写盘会加缩进、加末尾换行；验签方重新序列化必须得到同一份规范字节。
    let (index, _secret, public, root) = signed_index("reload");
    let path = root.join("repo").join("index.json");
    index.write(&path).unwrap();
    let reloaded = RegistryIndex::load(&root.join("repo")).unwrap();
    assert_eq!(reloaded.signature, index.signature);
    assert_eq!(reloaded.key_id, index.key_id);
    assert_eq!(
        reloaded.canonical_bytes().unwrap(),
        index.canonical_bytes().unwrap(),
        "写盘再读回，规范字节必须一模一样"
    );
    reloaded
        .verify_with_key(&public)
        .expect("落盘再读回仍应验签通过");
}

#[test]
fn changing_one_byte_breaks_signature() {
    let (mut index, _secret, public, _root) = signed_index("tamper");
    // 改一个字段（相当于有人偷偷换了版本号）
    index.plugins[0].version = "9.9.9".into();
    let err = index.verify_with_key(&public).unwrap_err().to_string();
    assert!(
        err.contains("签名与索引内容不匹配"),
        "改内容后应报不匹配，实际：{err}"
    );
    // 结构自检照样通过（签名还解得出 64 字节），所以只有真验签才拦得住
    assert_eq!(index.verify_signature().unwrap().as_deref(), index.key_id());
}

#[test]
fn mangled_signature_is_rejected() {
    let (mut index, _secret, public, _root) = signed_index("mangle");
    let signature = index.signature.clone().unwrap();
    // 换掉最后一个 base64 字符：字节数不变，内容变了
    let last = if signature.ends_with('A') { 'B' } else { 'A' };
    index.signature = Some(format!("{}{last}", &signature[..signature.len() - 1]));
    let err = index.verify_with_key(&public).unwrap_err().to_string();
    assert!(
        err.contains("签名") && (err.contains("不匹配") || err.contains("base64")),
        "坏签名应被拒，实际：{err}"
    );
}

#[test]
fn unsigned_index_reports_none() {
    let (repo, _root) = repo_with_plugin("unsigned");
    let index = RegistryIndex::build(&repo, Some("老仓库".into())).unwrap();
    assert_eq!(index.verify_signature().unwrap(), None, "没签名就是 None");
    assert!(index.key_id().is_none());
    // 序列化时两个字段都不写进 JSON，老程序/老索引互通
    let json = serde_json::to_string(&index).unwrap();
    assert!(!json.contains("signature"), "无签名不该写 signature 字段");
    assert!(!json.contains("keyId"), "无签名不该写 keyId 字段");
}

#[test]
fn empty_trust_list_does_not_enforce() {
    // 默认策略：信任列表为空 → 不强制签名，老仓库照旧能用
    let (repo, _root) = repo_with_plugin("open-empty");
    let index = RegistryIndex::build(&repo, None).unwrap();
    let verdict = authorize_signature(&index, &[], &[]).unwrap();
    assert!(!verdict.signed);
    assert!(!verdict.enforced);
    assert_eq!(verdict.label(), "未签名");

    // 签了名但没开信任列表：只展示 keyId，不当作可信
    let (signed, _secret, _public, _root) = signed_index("open-signed");
    let verdict = authorize_signature(&signed, &[], &[]).unwrap();
    assert!(verdict.signed && !verdict.enforced && !verdict.trusted);
    assert_eq!(
        verdict.label(),
        format!(
            "已签名 · keyId {}…（未强制校验）",
            &key_id_of(&signed.key_id.clone().unwrap())[..8]
        )
    );
}

#[test]
fn untrusted_key_id_is_rejected() {
    let (index, _secret, _public, _root) = signed_index("untrusted");
    let (_other_secret, other_public) = generate_signing_key();
    let err = authorize_signature(&index, &[other_public], &[])
        .unwrap_err()
        .to_string();
    assert!(err.contains("签名校验失败"), "应报签名校验失败：{err}");
    assert!(err.contains("不在信任列表"), "要说明 keyId 不在列表：{err}");
    // 列表里加对钥匙就放行
    let (_s, trusted_public, _r) = {
        let (index2, _s2, p2, r2) = signed_index("untrusted-ok");
        assert!(
            authorize_signature(&index2, std::slice::from_ref(&p2), &[])
                .unwrap()
                .trusted
        );
        (_s2, p2, r2)
    };
    assert_eq!(trusted_public.len(), 64);
}

#[test]
fn unsigned_repo_rejected_when_enforced() {
    let (repo, _root) = repo_with_plugin("enforced");
    let index = RegistryIndex::build(&repo, None).unwrap();
    let (_secret, public) = generate_signing_key();
    let err = authorize_signature(&index, &[public], &[])
        .unwrap_err()
        .to_string();
    assert!(err.contains("签名"), "文案必须提到签名：{err}");
    assert!(
        err.contains("lumen plugin index --sign"),
        "要给出怎么签名的指引：{err}"
    );
    // 列表里混了空串也不该把"强制"打开
    let verdict = signature_verdict(&index, &["".to_string(), "  ".to_string()], &[]);
    assert!(!verdict.enforced, "空白公钥不算信任列表");
    assert!(!verdict.signed && !verdict.trusted && !verdict.verified);
}

#[test]
fn verdict_label_covers_three_states() {
    let (index, _secret, public, _root) = signed_index("labels");
    let trusted = signature_verdict(&index, std::slice::from_ref(&public), &[]);
    assert!(trusted.trusted && trusted.verified);
    assert!(trusted.label().contains("（可信）"), "{}", trusted.label());

    let (_other_secret, other) = generate_signing_key();
    let untrusted = signature_verdict(&index, &[other], &[]);
    assert!(!untrusted.trusted);
    assert!(
        untrusted.label().contains("签名不可信"),
        "{}",
        untrusted.label()
    );

    let (repo, _root) = repo_with_plugin("labels-unsigned");
    let unsigned = signature_verdict(&RegistryIndex::build(&repo, None).unwrap(), &[], &[]);
    assert_eq!(unsigned.label(), "未签名");
}

/// 公钥文件就一行 hex：`0x` 前缀与大写都要能认出来（用户从别处粘过来）。
#[test]
fn trust_entries_tolerate_0x_and_case() {
    let (index, _secret, public, _root) = signed_index("prefix");
    let decorated = format!(" 0x{} ", public.to_uppercase());
    let verdict = authorize_signature(&index, &[decorated], &[]).unwrap();
    assert!(verdict.trusted && verdict.verified, "归一化后应命中");
    assert_eq!(key_id_of(&public.to_uppercase()), key_id_of(&public));
}

/// 仓库里没有 index.json 时要报得清楚（不是"验签失败"）。
#[test]
fn missing_index_is_a_readable_error() {
    let dir = temp_dir("missing");
    let err = RegistryIndex::load(&dir).unwrap_err().to_string();
    assert!(err.contains("index.json"), "{err}");
    assert!(err.contains("lumen plugin index"), "要提示怎么生成：{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 夹具自己也要可信：`Path` 只在错误信息里出现，帮调用方定位临时目录。
#[test]
fn temp_dirs_are_isolated() {
    let a = repo_with_plugin("iso-a").0;
    let b = repo_with_plugin("iso-b").0;
    assert_ne!(a, b);
    assert!(Path::new(&a).is_dir() && Path::new(&b).is_dir());
}
