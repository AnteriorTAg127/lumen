//! 插件仓库索引：发现、校验与安装前的完整性检查。
//!
//! 仓库就是一个含 `index.json` 的目录，里面每个插件是一个子目录（含
//! `plugin.toml` 与 wasm）。索引记录每个插件的**wasm 摘要**与**最低 Lumen
//! 版本**，安装前先核对，避免"装进来才发现跑不起来"。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use lumen_core::{Error, Result};

use crate::manifest::PluginManifest;

/// 索引格式版本。结构变化时递增，旧索引直接拒绝加载。
pub const REGISTRY_SCHEMA: u32 = 1;

/// 仓库索引文件默认名。
pub const INDEX_FILE: &str = "index.json";

/// `index.json` 的结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryIndex {
    pub schema: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub plugins: Vec<RegistryEntry>,
}

/// 索引里的单个插件条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    /// 需要的最低 Lumen 版本（semver，含预发布时按原文比较）。
    #[serde(default)]
    pub min_lumen: Option<String>,
    /// wasm 文件的 SHA-256（小写 hex）。
    #[serde(default)]
    pub sha256: String,
    /// 相对仓库根的插件目录。
    pub path: String,
}

impl RegistryIndex {
    /// 读取仓库根目录下的 `index.json`。
    pub fn load(repo: &Path) -> Result<Self> {
        let path = repo.join(INDEX_FILE);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            Error::bad_request(format!(
                "读取仓库索引 {} 失败：{e}（可以先跑 `lumen plugin index {}` 生成）",
                path.display(),
                repo.display()
            ))
        })?;
        let index: RegistryIndex = serde_json::from_str(&text).map_err(|e| {
            Error::bad_request(format!("解析仓库索引 {} 失败：{e}", path.display()))
        })?;
        if index.schema != REGISTRY_SCHEMA {
            return Err(Error::bad_request(format!(
                "仓库索引 schema 为 {}，当前程序只支持 {REGISTRY_SCHEMA}",
                index.schema
            )));
        }
        Ok(index)
    }

    /// 按插件 id 查找条目。
    pub fn entry(&self, id: &str) -> Result<&RegistryEntry> {
        self.plugins.iter().find(|p| p.id == id).ok_or_else(|| {
            let known: Vec<&str> = self.plugins.iter().map(|p| p.id.as_str()).collect();
            Error::not_found(format!(
                "仓库 {} 里没有插件 `{id}`；可用：{}",
                if self.name.is_empty() {
                    "（未命名）"
                } else {
                    self.name.as_str()
                },
                if known.is_empty() {
                    "（空仓库）".to_string()
                } else {
                    known.join(", ")
                }
            ))
        })
    }

    /// 扫描目录生成索引：每个含 `plugin.toml` 的直接子目录算一个插件。
    pub fn build(repo: &Path, name: Option<String>) -> Result<Self> {
        let mut plugins = Vec::new();
        let entries = std::fs::read_dir(repo).map_err(|e| {
            Error::bad_request(format!("读取仓库目录 {} 失败：{e}", repo.display()))
        })?;
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("plugin.toml").is_file())
            .collect();
        dirs.sort();

        for dir in dirs {
            let manifest = PluginManifest::from_dir(&dir)?;
            let wasm_path = dir.join(&manifest.wasm);
            let sha256 = file_sha256(&wasm_path)?;
            let relative = dir
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            plugins.push(RegistryEntry {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                version: manifest.version.clone(),
                description: manifest.description.clone(),
                author: manifest.author.clone(),
                permissions: manifest.permissions.clone(),
                tools: manifest.tools.iter().map(|t| t.name.clone()).collect(),
                min_lumen: manifest.min_lumen.clone(),
                sha256,
                path: relative,
            });
        }

        Ok(RegistryIndex {
            schema: REGISTRY_SCHEMA,
            name: name.unwrap_or_else(|| {
                repo.file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "lumen-plugins".into())
            }),
            generated_at: lumen_core::time::now_iso(),
            plugins,
        })
    }

    /// 写入 `index.json`（缩进 2，末尾换行）。
    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| Error::internal(format!("序列化仓库索引失败：{e}")))?;
        std::fs::write(path, text + "\n")?;
        Ok(())
    }
}

impl RegistryEntry {
    /// 该条目在仓库里的绝对目录。
    pub fn dir(&self, repo: &Path) -> PathBuf {
        repo.join(&self.path)
    }
}

/// 比较两个版本号（与 `meets_min_lumen` 同一套 semver 解析）。
///
/// 返回 `None` 表示至少一边不是合法 semver——调用方按「无法比较」处理，
/// 既不当升级、也不当降级，交回原有的覆盖安装行为。
pub fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    match (
        semver::Version::parse(left.trim()),
        semver::Version::parse(right.trim()),
    ) {
        (Ok(left), Ok(right)) => Some(left.cmp(&right)),
        _ => None,
    }
}

/// 当前版本是否满足插件要求的最低版本（解析失败时放行，交给清单校验去报错）。
pub fn meets_min_lumen(current: &str, min: &str) -> bool {
    match compare_versions(current, min) {
        Some(std::cmp::Ordering::Less) => false,
        Some(_) => true,
        None => true,
    }
}

/// 文件 SHA-256（小写 hex）。
pub fn file_sha256(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)
        .map_err(|e| Error::bad_request(format!("读取 {} 失败：{e}", path.display())))?;
    Ok(sha256_hex(&bytes))
}

/// 字节序列 SHA-256（小写 hex）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 安装前的仓库校验：清单、摘要、最低版本。
///
/// 返回校验通过的清单与插件目录，交给宿主安装。
pub fn verify_entry(
    repo: &Path,
    entry: &RegistryEntry,
    current_version: &str,
    allow_hash_mismatch: bool,
) -> Result<(PluginManifest, PathBuf)> {
    let dir = entry.dir(repo);
    let manifest = PluginManifest::from_dir(&dir)?;
    if manifest.id != entry.id {
        return Err(Error::bad_request(format!(
            "索引里的 id 是 `{}`，但目录里的 plugin.toml 声明的是 `{}`",
            entry.id, manifest.id
        )));
    }
    if manifest.version != entry.version {
        return Err(Error::bad_request(format!(
            "索引里的版本是 `{}`，但 plugin.toml 声明的是 `{}`；请重新生成索引",
            entry.version, manifest.version
        )));
    }

    if let Some(min) = entry.min_lumen.as_deref() {
        let min = semver::Version::parse(min.trim()).map_err(|e| {
            Error::bad_request(format!(
                "插件 `{}` 的 minLumen `{min}` 不是合法 semver：{e}",
                entry.id
            ))
        })?;
        let current = semver::Version::parse(current_version.trim()).map_err(|e| {
            Error::internal(format!(
                "当前程序版本 `{current_version}` 不是合法 semver：{e}"
            ))
        })?;
        if current < min {
            return Err(Error::bad_request(format!(
                "插件 `{}` 需要 Lumen ≥ {min}，当前是 {current}",
                entry.id
            )));
        }
    }

    let wasm_path = dir.join(&manifest.wasm);
    let actual = file_sha256(&wasm_path)?;
    if !entry.sha256.is_empty() && actual != entry.sha256 {
        if !allow_hash_mismatch {
            return Err(Error::bad_request(format!(
                "插件 `{}` 的 wasm 摘要不匹配（索引 {}，实际 {}）。确认来源可信后可加 --allow-hash-mismatch",
                entry.id, entry.sha256, actual
            )));
        }
        tracing::warn!(plugin = %entry.id, expected = %entry.sha256, actual = %actual, "wasm 摘要不匹配，按参数继续安装");
    }

    Ok((manifest, dir))
}

/// 权限的中文说明，安装确认时展示。
pub fn describe_permission(cap: &str) -> &'static str {
    match cap {
        "kv" => "读写本插件自己的键值空间（plugin_kv）",
        "log" => "向宿主日志写入",
        "time" => "读取宿主当前时间",
        "http" => "对外发起 HTTP 请求（受宿主超时与体积限制）",
        _ => "未知能力（宿主不会授予）",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin(dir: &Path, id: &str, version: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "id = \"{id}\"\nname = \"测试 {id}\"\nversion = \"{version}\"\nwasm = \"demo.wasm\"\npermissions = [\"kv\"]\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("demo.wasm"), b"\0asm-fake").unwrap();
    }

    #[test]
    fn build_index_and_load_roundtrip() {
        let root = std::env::temp_dir().join(format!("lumen-registry-{}", lumen_core::new_id()));
        write_plugin(&root.join("alpha"), "alpha", "0.1.0");
        write_plugin(&root.join("beta"), "beta", "0.2.0");

        let index = RegistryIndex::build(&root, None).unwrap();
        assert_eq!(index.schema, REGISTRY_SCHEMA);
        assert_eq!(index.plugins.len(), 2);
        assert_eq!(index.plugins[0].id, "alpha");
        assert_eq!(index.plugins[0].permissions, vec!["kv".to_string()]);
        assert!(!index.plugins[0].sha256.is_empty());

        index.write(&root.join(INDEX_FILE)).unwrap();
        let loaded = RegistryIndex::load(&root).unwrap();
        assert_eq!(loaded.plugins.len(), 2);
        assert!(loaded.entry("alpha").is_ok());
        assert!(loaded.entry("missing").is_err());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_detects_hash_mismatch_and_low_version() {
        let root = std::env::temp_dir().join(format!("lumen-registry-{}", lumen_core::new_id()));
        write_plugin(&root.join("alpha"), "alpha", "0.1.0");
        let mut index = RegistryIndex::build(&root, None).unwrap();
        index.plugins[0].sha256 = "deadbeef".into();
        index.plugins[0].min_lumen = Some("99.0.0".into());

        let err = verify_entry(&root, &index.plugins[0], "0.5.0", false).unwrap_err();
        assert!(err.to_string().contains("需要 Lumen"), "{err}");

        index.plugins[0].min_lumen = None;
        let err = verify_entry(&root, &index.plugins[0], "0.5.0", false).unwrap_err();
        assert!(err.to_string().contains("摘要不匹配"), "{err}");

        assert!(verify_entry(&root, &index.plugins[0], "0.5.0", true).is_ok());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn compare_versions_orders_like_semver() {
        use std::cmp::Ordering;
        assert_eq!(compare_versions("0.1.0", "0.2.0"), Some(Ordering::Less));
        // semver 不认 `v` 前缀（和 meets_min_lumen 一致：解析失败就放行，不当升级也不当降级）
        assert_eq!(compare_versions("v0.2.0", "0.2.0"), None);
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Some(Ordering::Greater));
        assert_eq!(
            compare_versions("1.0.0-rc.1", "1.0.0"),
            Some(Ordering::Less)
        );
        assert_eq!(compare_versions("not-a-version", "0.2.0"), None);
        // 解析失败时放行，交给清单校验报错——和 0.13.0 以来的行为一致
        assert!(meets_min_lumen("0.21.0", "not-a-version"));
        assert!(meets_min_lumen("0.21.0", "0.21.0"));
        assert!(!meets_min_lumen("0.20.0", "0.21.0"));
    }

    #[test]
    fn permission_descriptions_are_chinese() {
        for cap in ["kv", "log", "time", "http"] {
            let text = describe_permission(cap);
            assert!(!text.contains("未知"), "{cap}");
        }
    }
}
