//! 插件仓库索引：发现、校验与安装前的完整性检查。
//!
//! 仓库就是一个含 `index.json` 的目录，里面每个插件是一个子目录（含
//! `plugin.toml` 与 wasm）。索引记录每个插件的**wasm 摘要**与**最低 Lumen
//! 版本**，安装前先核对，避免"装进来才发现跑不起来"。
//!
//! # 签名链（`lumen-index/1`）
//!
//! 摘要只能证明「文件和索引一致」；索引本身被改，摘要再准也没意义。签名补上这一段：
//!
//! ```text
//! 作者私钥 ──sign──▶ index.json 的 signature 字段
//!                                   │
//! 宿主信任列表里的公钥 ──verify──────┘  通过才允许安装
//! ```
//!
//! **签名的对象**（规范字节）有严格定义，否则序列化顺序一变就验不过：
//!
//! 1. 取整个 `index.json` 反序列化后的 [`RegistryIndex`]；
//! 2. 把 `signature` 字段置为空串 `""`——字段本身保留占位，避免"签名覆盖不到自己"
//!    这类歧义；`keyId` 保持原值（密钥轮换时可辨识是哪把钥匙签的）；
//! 3. 用 `serde_json::to_vec` 序列化成紧凑 JSON：字段顺序就是结构体
//!    `#[derive(Serialize)]` 的声明顺序（`schema`、`format`、`name`、`generatedAt`、
//!    `keyId`、`signature`、`plugins`，条目内按 [`RegistryEntry`] 的声明顺序），
//!    无空白、无缩进，非 ASCII 原样输出，`None` 输出 `null`；
//!    唯一的例外是 `plugins[].hooks[]`：只有名字的条目写成裸字符串
//!    （[`HookEntry`] 的自定义序列化），保证 0.34 之前生成的索引逐字节不变。
//! 4. 对这串字节做 ed25519 签名，`signature` 写回 base64（标准字母表，带 `=`）。
//!
//! 验签方只要用同一个结构体反序列化再走一遍 2~3 步，就得到逐字节相同的输入——
//! 与磁盘上的缩进、键序、空白都无关。`keyId` 是**公钥 hex 的前 16 位**。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use lumen_core::models::PluginInfo;
use lumen_core::{Error, Result};

use crate::manifest::PluginManifest;

/// 索引结构版本。结构变化时递增，旧索引直接拒绝加载。
pub const REGISTRY_SCHEMA: u32 = 1;

/// 索引格式标识：带签名的新索引写这个值。
pub const REGISTRY_FORMAT: &str = "lumen-index/1";

/// 签名算法（文档与错误文案里展示用）。
pub const SIGNATURE_ALG: &str = "ed25519";

/// `keyId` 取公钥 hex 的前多少个字符。
pub const KEY_ID_LEN: usize = 16;

fn default_format() -> String {
    REGISTRY_FORMAT.to_string()
}

/// 仓库索引文件默认名。
pub const INDEX_FILE: &str = "index.json";

/// `index.json` 的结构。
///
/// 字段声明顺序是**规范**的一部分：签名就是按这个顺序序列化出的字节（见模块文档）。
/// 追加字段只能加在 `plugins` 之后，并同步递增 [`REGISTRY_FORMAT`]。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryIndex {
    pub schema: u32,
    /// 格式标识；0.26 之前的老索引没有这个字段，读入时按 `lumen-index/1` 补齐（无签名）。
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub generated_at: String,
    /// 签名公钥的 keyId（公钥 hex 前 16 位）；没签名时这个字段不写进 JSON。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// 规范字节的 ed25519 签名（base64，64 字节）；没签名时这个字段不写进 JSON。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default)]
    pub plugins: Vec<RegistryEntry>,
}

/// 索引里的一条钩子声明：`name` + 可选的人读声明面。
///
/// 序列化有**两个形态**，这是老索引兼容的关键：
///
/// - 只有名字（其余字段全空）→ 写成裸字符串 `"tool.before"`；
/// - 带 `description` / `reads` / `writes` 等 → 写成对象。
///
/// 因此 0.34 之前的索引（`hooks: ["tool.before"]`）反序列化再序列化回来逐字节不变，
/// 已签名的老仓库不会因为这次升级验签失败——见 `crates/lumen-plugins/tests/hook_contract.rs`
/// 里 `old_index_hooks_strings_keep_canonical_bytes`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookEntry {
    /// 钩子名（`tool.before` 等）。
    pub name: String,
    /// 中文名（`工具调用前`）；可由 `name` 推导，索引里可选。
    pub title: Option<String>,
    /// 实际能力：`gate` / `notify`；由钩子点推导，索引里可选。
    pub kind: Option<String>,
    /// 它做什么（清单里的 `description`）。
    pub description: Option<String>,
    /// 能读到的 payload 字段（清单里的 `reads`）。
    pub reads: Vec<String>,
    /// 能改写的宿主状态（清单里的 `writes`）。
    pub writes: Vec<String>,
}

impl HookEntry {
    /// 只有名字的一条（老索引形态）。
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// 从清单声明建条目：`title` / `kind` 由钩子点填好，市场条目不需要再推导一遍。
    pub fn from_decl(decl: &crate::manifest::PluginHookDecl) -> Self {
        let description = decl
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        let reads = clean_fields(&decl.reads);
        let writes = clean_fields(&decl.writes);
        // 只写了 `name` 的老清单继续落成裸字符串：仓库把索引重签一遍时，
        // `canonical_bytes()` 与升级前的构建结果逐字节相同，已签名仓库不会白丢签名。
        // 展示层要的 title / kind 由 `to_detail_json()` 按钩子点推导，不靠索引里存。
        if description.is_none()
            && decl.declared_kind().is_none()
            && reads.is_empty()
            && writes.is_empty()
        {
            return Self::named(decl.name.trim());
        }
        let point = decl.point();
        Self {
            name: decl.name.trim().to_string(),
            title: point.map(|p| p.label().to_string()),
            kind: point.map(|p| p.kind().to_string()),
            description,
            reads,
            writes,
        }
    }

    /// 从落库的清单 JSON 的一条 `hooks[]` 建条目（`GET /api/plugins` 走这条）。
    pub fn from_manifest_hook(hook: &serde_json::Value) -> Option<Self> {
        let name = hook.get("name").and_then(serde_json::Value::as_str)?.trim();
        if name.is_empty() {
            return None;
        }
        let point = crate::hooks::HookPoint::parse(name);
        let fields = |key: &str| -> Vec<String> {
            hook.get(key)
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            name: name.to_string(),
            title: point.map(|p| p.label().to_string()),
            kind: point.map(|p| p.kind().to_string()),
            description: hook
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            reads: fields("reads"),
            writes: fields("writes"),
        })
    }

    /// 实际能力：永远按钩子点推导，不信索引里的 `kind`。
    pub fn effective_kind(&self) -> &'static str {
        crate::hooks::HookPoint::parse(&self.name)
            .map(|p| p.kind())
            .unwrap_or("notify")
    }

    /// 中文名：索引里没写就从名字推导。
    pub fn label(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| crate::hooks::label(&self.name))
    }

    /// 只带名字（序列化成裸字符串，与老索引逐字节一致）。
    fn is_bare(&self) -> bool {
        self.title.is_none()
            && self.kind.is_none()
            && self.description.is_none()
            && self.reads.is_empty()
            && self.writes.is_empty()
    }

    /// API/前端用的详情对象：`title` / `kind` 一定填好，缺省字段是 `null` / `[]`。
    ///
    /// `enforced` 表示这个钩子的声明会被宿主执行：写了 `reads`（载荷裁剪）或
    /// `writes`（写回裁剪）就是 `true`；空声明 = 老清单语义，收全量、写回不受限。
    pub fn to_detail_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "title": self.label(),
            "kind": self.effective_kind(),
            "description": self.description,
            "reads": self.reads,
            "writes": self.writes,
            "enforced": !(self.reads.is_empty() && self.writes.is_empty()),
        })
    }
}

/// 去空白、丢空串：清单里手写的 `reads = [" tool.name ", ""]` 不该进索引。
fn clean_fields(fields: &[String]) -> Vec<String> {
    fields
        .iter()
        .map(|field| field.trim())
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect()
}

impl Serialize for HookEntry {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if self.is_bare() {
            return serializer.serialize_str(&self.name);
        }
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("name", &self.name)?;
        if let Some(title) = &self.title {
            map.serialize_entry("title", title)?;
        }
        if let Some(kind) = &self.kind {
            map.serialize_entry("kind", kind)?;
        }
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        if !self.reads.is_empty() {
            map.serialize_entry("reads", &self.reads)?;
        }
        if !self.writes.is_empty() {
            map.serialize_entry("writes", &self.writes)?;
        }
        map.end()
    }
}

/// 反序列化形状：裸字符串 = 老索引，对象 = 带声明面的新索引。
#[derive(Deserialize)]
#[serde(untagged)]
enum HookEntryRepr {
    Name(String),
    Full {
        name: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        reads: Vec<String>,
        #[serde(default)]
        writes: Vec<String>,
    },
}

impl<'de> Deserialize<'de> for HookEntry {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(match HookEntryRepr::deserialize(deserializer)? {
            HookEntryRepr::Name(name) => Self::named(name),
            HookEntryRepr::Full {
                name,
                title,
                kind,
                description,
                reads,
                writes,
            } => Self {
                name,
                title,
                kind,
                description,
                reads,
                writes,
            },
        })
    }
}

/// 索引里的单个插件条目。
///
/// `pages` / `hooks` 是 0.31 追加的字段：空值不写进 JSON，老索引（以及用它算出的
/// 规范字节）因此逐字节不变，已签名的老索引仍然验得过；声明了页面/钩子的新条目
/// 会把它们一起纳入签名。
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
    /// 申请的能力（宿主 ABI 白名单：`log` / `kv` / `http` / `time`）。
    #[serde(default)]
    pub permissions: Vec<String>,
    /// 对外提供的工具名。
    #[serde(default)]
    pub tools: Vec<String>,
    /// 自带的页面名（`[[pages]] name`）：安装前就能看到它会往设置里加哪些界面。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<String>,
    /// 订阅的钩子（`[[hooks]]`）：老索引是裸字符串数组，新索引会带上
    /// `description` / `reads` / `writes` / `title` / `kind`。
    ///
    /// 只带名字时不写对象，与老索引逐字节一致（见 [`HookEntry`]）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookEntry>,
    /// 需要的最低 Lumen 版本（semver，含预发布时按原文比较）。
    #[serde(default)]
    pub min_lumen: Option<String>,
    /// 依赖的其它插件（键是插件 id，值是版本约束）。旧索引没有这个字段时按「无依赖」处理。
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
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
        Self::parse(&text, &path)
    }

    /// 从具体文件读索引（`lumen plugin verify <index.json>` 用），校验同样严格。
    pub fn load_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            Error::bad_request(format!("读取仓库索引 {} 失败：{e}", path.display()))
        })?;
        Self::parse(&text, path)
    }

    /// 解析 + schema/format 校验。
    fn parse(text: &str, path: &Path) -> Result<Self> {
        let index: RegistryIndex = serde_json::from_str(text).map_err(|e| {
            Error::bad_request(format!("解析仓库索引 {} 失败：{e}", path.display()))
        })?;
        if index.schema != REGISTRY_SCHEMA {
            return Err(Error::bad_request(format!(
                "仓库索引 schema 为 {}，当前程序只支持 {REGISTRY_SCHEMA}",
                index.schema
            )));
        }
        if index.format != REGISTRY_FORMAT {
            return Err(Error::bad_request(format!(
                "仓库索引格式为 `{}`，当前程序只认识 `{REGISTRY_FORMAT}`；请用同一版本的 Lumen 重新生成索引",
                index.format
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
                pages: manifest.pages.iter().map(|p| p.name.clone()).collect(),
                hooks: manifest.hooks.iter().map(HookEntry::from_decl).collect(),
                min_lumen: manifest.min_lumen.clone(),
                dependencies: manifest.dependencies.clone(),
                sha256,
                path: relative,
            });
        }

        Ok(RegistryIndex {
            schema: REGISTRY_SCHEMA,
            format: default_format(),
            name: name.unwrap_or_else(|| {
                repo.file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "lumen-plugins".into())
            }),
            generated_at: lumen_core::time::now_iso(),
            key_id: None,
            signature: None,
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

    /// 签名要覆盖的规范化字节（见模块文档）。
    ///
    /// 把 `signature` 置为空串、其余原样，用 `serde_json::to_vec` 输出紧凑 JSON。
    /// 发布出去的 `index.json` 有多少缩进都不影响结果——验签方重新走一遍就一致。
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        let mut canonical = self.clone();
        canonical.signature = Some(String::new());
        serde_json::to_vec(&canonical)
            .map_err(|e| Error::internal(format!("序列化仓库索引规范字节失败：{e}")))
    }

    /// 索引声明的 keyId（公钥 hex 前 16 位）。
    pub fn key_id(&self) -> Option<&str> {
        self.key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// 结构自检：签名字段存在、base64 解得出 64 字节、keyId 是 16 位 hex。
    ///
    /// 这一步不需要公钥，因此可以离线判断"索引看起来像不像被签名过"：
    /// - `Ok(None)`：没有签名（0.26 之前的老索引）；
    /// - `Ok(Some(keyId))`：形状正确，真正的密码学校验见 [`Self::verify_with_key`]；
    /// - `Err`：声明了签名但形状就是坏的（大概率被改过）。
    pub fn verify_signature(&self) -> Result<Option<String>> {
        let raw_signature = self.signature.as_deref().map(str::trim).unwrap_or_default();
        if raw_signature.is_empty() {
            return Ok(None);
        }
        let key_id = self.key_id().unwrap_or_default();
        if key_id.len() != KEY_ID_LEN || !key_id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::bad_request(format!(
                "插件仓库签名校验失败：keyId `{key_id}` 不是 {KEY_ID_LEN} 位十六进制（索引可能被改过）"
            )));
        }
        let decoded = decode_signature(raw_signature)?;
        if decoded.len() != 64 {
            return Err(Error::bad_request(format!(
                "插件仓库签名校验失败：签名解出 {} 字节，ed25519 需要 64 字节（索引可能被改过）",
                decoded.len()
            )));
        }
        Ok(Some(key_id.to_ascii_lowercase()))
    }

    /// 用一把公钥做真实验签：keyId 必须与公钥对得上，签名必须覆盖规范字节。
    pub fn verify_with_key(&self, public_key_hex: &str) -> Result<()> {
        let Some(key_id) = self.verify_signature()? else {
            return Err(Error::bad_request(
                "插件仓库签名校验失败：这个索引没有签名（让作者用 `lumen plugin index --sign` 重新生成）",
            ));
        };
        let expected = key_id_of(public_key_hex);
        if expected != key_id {
            return Err(Error::bad_request(format!(
                "插件仓库签名校验失败：索引声明的 keyId 是 {key_id}，这把公钥的 keyId 是 {expected}（不是同一把钥匙）"
            )));
        }
        let public = decode_key_hex(public_key_hex, "公钥")?;
        let verifying = VerifyingKey::from_bytes(&public).map_err(|e| {
            Error::bad_request(format!(
                "插件仓库签名校验失败：公钥不是合法的 ed25519 点（{e}）"
            ))
        })?;
        let decoded = decode_signature(self.signature.as_deref().unwrap_or_default())?;
        let signature = Signature::from_slice(&decoded).map_err(|e| {
            Error::bad_request(format!("插件仓库签名校验失败：签名格式非法（{e}）"))
        })?;
        verifying
            .verify(&self.canonical_bytes()?, &signature)
            .map_err(|_| {
                Error::bad_request(
                    "插件仓库签名校验失败：签名与索引内容不匹配（index.json 被改过，或签名时用的不是这把钥匙）",
                )
            })?;
        Ok(())
    }

    /// 用私钥（32 字节 hex）签名，写入 `keyId` 与 `signature`，返回 keyId。
    pub fn sign(&mut self, signing_key_hex: &str) -> Result<String> {
        let key = signing_key_from_hex(signing_key_hex)?;
        let public_hex = hex_encode(key.verifying_key().as_bytes());
        let key_id = key_id_of(&public_hex);
        self.format = default_format();
        self.key_id = Some(key_id.clone());
        // 先占位再取规范字节：签名覆盖的正是"signature 为空"的那一版
        self.signature = Some(String::new());
        let bytes = self.canonical_bytes()?;
        let signature = key.sign(&bytes);
        self.signature =
            Some(base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()));
        Ok(key_id)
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

// ---------------------------------------------------------------------------
// 插件依赖：版本约束
// ---------------------------------------------------------------------------

/// 依赖的版本约束。`plugin.toml` 的 `[dependencies]` 只接受三种形状：
/// `*` / `>=1.2.3` / `=1.2.3`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionConstraint {
    /// `*`：只要装了就行，不限版本。
    Any,
    /// `>=x.y.z`：不低于该版本。
    AtLeast(semver::Version),
    /// `=x.y.z`：正好这一版。
    Exact(semver::Version),
}

/// 约束检查失败的原因。要能区分「约束写得不对」和「版本号本身非法」，
/// 前者是清单错误，后者往往是被依赖插件的 `version` 有问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstraintError {
    /// 不是 `*` / `>=x.y.z` / `=x.y.z` 三种形状之一。
    Shape(String),
    /// 形状对，但约束里的版本号不是合法 semver。
    ConstraintVersion(String),
    /// 被检查的版本号本身非法，无法判断。
    Version(String),
}

impl ConstraintError {
    /// 面向用户的中文说明（`key` 是依赖的插件 id）。
    pub fn message(&self, key: &str) -> String {
        match self {
            ConstraintError::Shape(raw) => format!(
                "`{key}` 的版本约束 `{raw}` 不支持；可用 `*`、`>=1.2.3`、`=1.2.3`"
            ),
            ConstraintError::ConstraintVersion(raw) => format!(
                "`{key}` 的版本约束 `{raw}` 里的版本号不是合法 semver；可用 `*`、`>=1.2.3`、`=1.2.3`"
            ),
            ConstraintError::Version(raw) => {
                format!("版本号 `{raw}` 不是合法 semver，无法判断是否满足对 `{key}` 的约束")
            }
        }
    }
}

/// 解析版本约束（两侧空白忽略）。
pub fn parse_constraint(raw: &str) -> std::result::Result<VersionConstraint, ConstraintError> {
    let raw = raw.trim();
    if raw == "*" {
        return Ok(VersionConstraint::Any);
    }
    let (at_least, rest) = if let Some(rest) = raw.strip_prefix(">=") {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix('=') {
        (false, rest)
    } else {
        return Err(ConstraintError::Shape(raw.to_string()));
    };
    let rest = rest.trim();
    let version = semver::Version::parse(rest)
        .map_err(|_| ConstraintError::ConstraintVersion(raw.to_string()))?;
    Ok(if at_least {
        VersionConstraint::AtLeast(version)
    } else {
        VersionConstraint::Exact(version)
    })
}

/// 判断版本是否满足约束。任一侧非法都返回 `false`；需要原因用 [`check_constraint`]。
pub fn satisfies(version: &str, constraint: &str) -> bool {
    matches!(check_constraint(version, constraint), Ok(true))
}

/// 带原因的判断：约束形状非法 / 版本号非法时给出 [`ConstraintError`]。
pub fn check_constraint(
    version: &str,
    constraint: &str,
) -> std::result::Result<bool, ConstraintError> {
    let parsed = parse_constraint(constraint)?;
    // 先单独确认候选版本本身合法，这样「版本号非法」不会和「不满足」混在一起。
    semver::Version::parse(version.trim())
        .map_err(|_| ConstraintError::Version(version.trim().to_string()))?;
    Ok(match parsed {
        VersionConstraint::Any => true,
        VersionConstraint::AtLeast(min) => matches!(
            compare_versions(version, &min.to_string()),
            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        ),
        VersionConstraint::Exact(want) => {
            matches!(
                compare_versions(version, &want.to_string()),
                Some(std::cmp::Ordering::Equal)
            )
        }
    })
}

/// 一条依赖请求的人类可读写法：`base-tools >=0.2.0`。
pub fn requirement_label(key: &str, constraint: &str) -> String {
    format!("{key} {}", constraint.trim())
}

/// 一条没被满足的依赖。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyGap {
    /// 依赖的插件 id。
    pub key: String,
    /// 清单里写的版本约束。
    pub constraint: String,
    /// 已安装的版本；`None` 表示没装。
    pub installed: Option<String>,
}

impl DependencyGap {
    /// 依赖请求本身：`base-tools >=0.2.0`。
    pub fn label(&self) -> String {
        requirement_label(&self.key, &self.constraint)
    }

    /// 带原因的文案：`` `base-tools >=0.2.0`（当前未安装） ``。
    pub fn describe(&self) -> String {
        match &self.installed {
            Some(version) => format!("`{}`（当前 {version}）", self.label()),
            None => format!("`{}`（当前未安装）", self.label()),
        }
    }

    /// 纯文本一行（给界面 / JSON 用）：`base-tools >=0.2.0（当前未安装）`。
    pub fn line(&self) -> String {
        match &self.installed {
            Some(version) => format!("{}（当前 {version}）", self.label()),
            None => format!("{}（当前未安装）", self.label()),
        }
    }
}

/// 清单里声明的依赖中，`installed`（id, version）满足不了的那些（按依赖表顺序）。
pub fn missing_details(
    manifest: &PluginManifest,
    installed: &[(String, String)],
) -> Vec<DependencyGap> {
    let mut out = Vec::new();
    for (key, constraint) in &manifest.dependencies {
        let found = installed.iter().find(|(id, _)| id == key);
        let satisfied = found
            .map(|(_, version)| satisfies(version, constraint))
            .unwrap_or(false);
        if !satisfied {
            out.push(DependencyGap {
                key: key.clone(),
                constraint: constraint.trim().to_string(),
                installed: found.map(|(_, version)| version.clone()),
            });
        }
    }
    out
}

/// 清单里声明的依赖中，`installed`（id, version）满足不了的那些。
///
/// 每条形如 `base-tools >=0.2.0（当前未安装）` / `base-tools >=0.2.0（当前 0.1.0）`；
/// 按 [`BTreeMap`] 顺序输出，结果稳定。
pub fn missing_dependencies(
    manifest: &PluginManifest,
    installed: &[(String, String)],
) -> Vec<String> {
    missing_details(manifest, installed)
        .iter()
        .map(DependencyGap::line)
        .collect()
}

// ---------------------------------------------------------------------------
// 插件依赖：拓扑序
// ---------------------------------------------------------------------------

/// [`resolve_order_nodes`] 的输入单元：`(插件 id, 版本, 依赖表)`。
///
/// 之所以不直接用 [`PluginManifest`]，是因为远程市场只有 `index.json`、
/// 没有 wasm 与完整清单，只能拿索引里的声明参与排序。
pub type DependencyNode = (String, String, BTreeMap<String, String>);

/// 从仓库索引构造排序输入。
pub fn dependency_nodes(entries: &[RegistryEntry]) -> Vec<DependencyNode> {
    entries
        .iter()
        .map(|e| (e.id.clone(), e.version.clone(), e.dependencies.clone()))
        .collect()
}

/// 算插件的安装顺序（被依赖的排在前面）。
///
/// 确定性：就绪队列是 [`BTreeSet`]，每轮取字典序最小的那个，因此
/// **同一层按 id 字典序**输出，且与输入顺序无关。
///
/// 失败时返回人类可读的错误列表：缺失依赖、版本不满足、依赖成环
/// （环给出闭环路径，如 `a → b → a`）。
pub fn resolve_order(
    manifests: &[PluginManifest],
) -> std::result::Result<Vec<String>, Vec<String>> {
    let nodes: Vec<DependencyNode> = manifests
        .iter()
        .map(|m| {
            (
                m.id.clone(),
                m.version.trim().to_string(),
                m.dependencies.clone(),
            )
        })
        .collect();
    resolve_order_nodes(&nodes)
}

/// 依赖图：节点、边、可加载的拓扑序、**所有**环、缺失的依赖。
///
/// `GET /api/plugins/graph` 与 `lumen plugin graph` 直接序列化它；[`resolve_order_nodes`]
/// 也在同一份分析上排序，所以「画出来的图」与「排出来的顺序」不会各说各话。
///
/// 字段都是单层的（JSON 里同名字段，无嵌套）：
///
/// - `nodes`：去重后的插件 id，字典序；
/// - `edges`：有向边 `(依赖方, 被依赖方)`，字典序；自依赖 `a → a` 也留着（要画得出来）；
/// - `order`：可加载部分的分层拓扑序（被依赖的在前，同层按 id 字典序），
///   成环的节点排不出来、不在里面；
/// - `cycles`：每个带环的强连通分量给**一条闭环路径**（首尾同 id，如 `a → b → a`），
///   自依赖是 `a → a`；
/// - `missing`：`(依赖方, 缺的依赖或版本不符的依赖)`，标签形如 `base >=0.2.0`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Graph {
    pub nodes: Vec<String>,
    pub edges: Vec<(String, String)>,
    pub order: Vec<String>,
    pub cycles: Vec<Vec<String>>,
    pub missing: Vec<(String, String)>,
}

/// 从落库的插件记录算依赖图（路由层 `GET /api/plugins/graph` 只有 `PluginInfo`）。
///
/// `PluginInfo.manifest` 是清单的 JSON（[`PluginManifest::to_json`]），依赖在里面是
/// `dependencies: { "base": ">=0.2.0" }`；解不出来的记录当「没声明依赖」。
pub fn dependency_graph(plugins: &[PluginInfo]) -> Graph {
    let nodes: Vec<DependencyNode> = plugins
        .iter()
        .map(|plugin| {
            let dependencies: BTreeMap<String, String> = plugin
                .manifest
                .get("dependencies")
                .and_then(serde_json::Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter_map(|(key, value)| {
                            value.as_str().map(|raw| (key.clone(), raw.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            (plugin.id.clone(), plugin.version.clone(), dependencies)
        })
        .collect();
    dependency_graph_nodes(&nodes)
}

/// [`dependency_graph`] 的「只有 id / 版本 / 依赖」版本：远程索引与插件目录走这里。
pub fn dependency_graph_nodes(nodes: &[DependencyNode]) -> Graph {
    analyze(nodes).0
}

/// 环的可读文案：`检测到依赖环：a → b → a`。
///
/// 环在 [`Graph::cycles`] 里已经是一条路径，这里只负责统一措辞，
/// 免得 HTTP、CLI、宿主三处各写一套。
pub fn cycle_message(cycle: &[String]) -> String {
    format!("检测到依赖环：{}", cycle.join(" → "))
}

/// 算依赖图，同时给出与旧版逐字一致的错误列表（顺序也一样：先逐条依赖，再环）。
///
/// 排序与画图共用这一份结果：`errors` 非空时 [`resolve_order_nodes`] 直接失败，
/// 但 [`Graph::order`] 仍然给出「环外那部分还能怎么排」。
fn analyze(nodes: &[DependencyNode]) -> (Graph, Vec<String>) {
    let mut versions: BTreeMap<String, String> = BTreeMap::new();
    let mut declared: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (id, version, deps) in nodes {
        if versions.contains_key(id) {
            continue; // 同 id 只认第一条，重复输入不会放大图
        }
        versions.insert(id.clone(), version.trim().to_string());
        declared.insert(id.clone(), deps.clone());
    }

    let mut errors: Vec<String> = Vec::new();
    let mut edges: Vec<(String, String)> = Vec::new();
    let mut missing: Vec<(String, String)> = Vec::new();
    let mut self_loops: BTreeSet<String> = BTreeSet::new();
    // 「我依赖谁」的**可加载**邻接表：只收两端都在、约束满足的边。
    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (id, deps) in &declared {
        let mut targets: Vec<String> = Vec::new();
        for (key, constraint) in deps {
            let label = requirement_label(key, constraint);
            if key == id {
                // 自依赖：文案被测试钉住，单独报；它不进邻接表（否则会顶掉 Kahn 的出队），
                // 但图上是一个环，所以 `edges` / `cycles` 里照样有它。
                errors.push(format!(
                    "插件 `{id}` 依赖自己（`{id}` → `{id}`），永远不会装得上"
                ));
                edges.push((id.clone(), key.clone()));
                self_loops.insert(id.clone());
                continue;
            }
            let Some(version) = versions.get(key) else {
                errors.push(format!("插件 `{id}` 缺少依赖 `{label}`"));
                missing.push((id.clone(), label));
                continue;
            };
            match check_constraint(version, constraint) {
                Ok(true) => {
                    edges.push((id.clone(), key.clone()));
                    targets.push(key.clone());
                }
                Ok(false) => {
                    errors.push(format!("插件 `{id}` 需要 `{label}`，但这里是 {version}"));
                    missing.push((id.clone(), label));
                }
                Err(err) => {
                    errors.push(format!("插件 `{id}` 的依赖 {}", err.message(key)));
                    missing.push((id.clone(), label));
                }
            }
        }
        targets.sort();
        targets.dedup();
        adjacency.insert(id.clone(), targets);
    }
    edges.sort();
    edges.dedup();
    missing.sort();
    missing.dedup();

    // Kahn：`adjacency` 是「我依赖谁」，排序要反过来——先把没人依赖的（叶子依赖）排前面。
    // 入度为 0 的节点按 id 字典序出队。
    let mut indegree: BTreeMap<String, usize> =
        declared.keys().map(|id| (id.clone(), 0usize)).collect();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, targets) in &adjacency {
        for target in targets {
            if let Some(slot) = indegree.get_mut(id) {
                *slot += 1;
            }
            dependents
                .entry(target.clone())
                .or_default()
                .push(id.clone());
        }
    }
    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut order: Vec<String> = Vec::with_capacity(declared.len());
    while let Some(next) = ready.iter().next().cloned() {
        ready.remove(&next);
        if let Some(users) = dependents.get(&next).cloned() {
            for user in users {
                if let Some(slot) = indegree.get_mut(&user) {
                    *slot = slot.saturating_sub(1);
                    if *slot == 0 {
                        ready.insert(user);
                    }
                }
            }
        }
        order.push(next);
    }

    // 环：自依赖各算一个 `a → a`，其余按强连通分量给一条闭环路径。
    let mut cycles: Vec<Vec<String>> = self_loops
        .iter()
        .map(|id| vec![id.clone(), id.clone()])
        .collect();
    for component in strongly_connected(&adjacency) {
        if component.len() < 2 {
            continue; // 单节点分量不算环（自环已经在上面的 `self_loops` 里）
        }
        let members: BTreeSet<String> = component.iter().cloned().collect();
        let start = component[0].clone(); // 分量已按字典序排好，从最小的出发
        cycles.push(walk_cycle(&start, &adjacency, &members));
    }
    cycles.sort();
    cycles.dedup();
    // 自依赖已经有「依赖自己」那条专门文案了，不再重复报「成环」。
    for cycle in cycles.iter().filter(|cycle| cycle.len() > 2) {
        errors.push(format!("依赖成环：`{}`", cycle.join(" → ")));
    }

    // 分层：`order` 已是合法拓扑序，顺着它就能算出每个插件在第几层
    // （没有依赖的在第 0 层，其余是「依赖里最深的 +1」）。
    let mut depth: BTreeMap<String, usize> = BTreeMap::new();
    for id in &order {
        let level = adjacency
            .get(id)
            .and_then(|deps| deps.iter().filter_map(|dep| depth.get(dep)).max())
            .map(|deepest| deepest + 1)
            .unwrap_or(0);
        depth.insert(id.clone(), level);
    }
    let mut layered: Vec<String> = order;
    layered.sort_by(|left, right| {
        depth
            .get(left)
            .copied()
            .unwrap_or(0)
            .cmp(&depth.get(right).copied().unwrap_or(0))
            .then_with(|| left.cmp(right))
    });
    // 环上的插件一个都装不上，`order` 里不该留着它们（自依赖也一样：Kahn 会把它当
    // 入度 0 排出来，但那个插件真装不上）。无环时这一步什么都不摘，顺序与老实现一致。
    let stuck: BTreeSet<String> = cycles.iter().flatten().cloned().collect();
    let layered: Vec<String> = layered
        .into_iter()
        .filter(|id| !stuck.contains(id))
        .collect();

    let graph = Graph {
        nodes: declared.keys().cloned().collect(),
        edges,
        order: layered,
        cycles,
        missing,
    };
    (graph, errors)
}

/// Tarjan 求强连通分量，返回的分量内部按 id 字典序，整体按首元素字典序。
///
/// 选 Tarjan 而不是「DFS 回溯枚举所有简单环」：这里要的是**所有的环在哪**（画图要标红
/// 每一处、预览要把环都列出来），不是一个分量里能凑出多少条简单环——四个节点两两互指
/// 会有十几条简单环，逐个列只会把 errors 撑爆。Tarjan 是 O(V+E)，一次调用覆盖全部环，
/// 自环单独处理（它不进邻接表）。
fn strongly_connected(adjacency: &BTreeMap<String, Vec<String>>) -> Vec<Vec<String>> {
    struct Tarjan<'a> {
        adjacency: &'a BTreeMap<String, Vec<String>>,
        next_index: usize,
        indices: BTreeMap<String, usize>,
        lowlink: BTreeMap<String, usize>,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        out: Vec<Vec<String>>,
    }

    impl Tarjan<'_> {
        fn visit(&mut self, node: &str) {
            self.indices.insert(node.to_string(), self.next_index);
            self.lowlink.insert(node.to_string(), self.next_index);
            self.next_index += 1;
            self.stack.push(node.to_string());
            self.on_stack.insert(node.to_string());
            // 先拷一份出边：下面递归要可变借用 self。
            let targets = self.adjacency.get(node).cloned().unwrap_or_default();
            for target in &targets {
                if !self.indices.contains_key(target) {
                    self.visit(target);
                    let low = self.lowlink[target];
                    let current = self.lowlink[node];
                    self.lowlink.insert(node.to_string(), current.min(low));
                } else if self.on_stack.contains(target) {
                    let seen = self.indices[target];
                    let current = self.lowlink[node];
                    self.lowlink.insert(node.to_string(), current.min(seen));
                }
            }
            if self.lowlink[node] == self.indices[node] {
                let mut component: Vec<String> = Vec::new();
                while let Some(top) = self.stack.pop() {
                    self.on_stack.remove(&top);
                    component.push(top.clone());
                    if top == node {
                        break;
                    }
                }
                component.sort();
                self.out.push(component);
            }
        }
    }

    let mut tarjan = Tarjan {
        adjacency,
        next_index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        out: Vec::new(),
    };
    for node in adjacency.keys() {
        if !tarjan.indices.contains_key(node) {
            tarjan.visit(node);
        }
    }
    let mut out = tarjan.out;
    out.sort();
    out
}

/// 从 `start` 沿分量的边走到回到 `start`，返回闭环路径（首尾同一个 id）。
///
/// 强连通分量里每个节点都在某个环上，所以从任何一个起点出发都走得回去；
/// 真走不回去（图被人为篡改成不自洽）时退回自环 `start → start`，不让调用方拿到空路径。
fn walk_cycle(
    start: &str,
    adjacency: &BTreeMap<String, Vec<String>>,
    members: &BTreeSet<String>,
) -> Vec<String> {
    fn walk(
        node: &str,
        start: &str,
        adjacency: &BTreeMap<String, Vec<String>>,
        members: &BTreeSet<String>,
        path: &mut Vec<String>,
        seen: &mut BTreeSet<String>,
    ) -> bool {
        let targets = adjacency.get(node).cloned().unwrap_or_default();
        for target in &targets {
            if !members.contains(target) {
                continue;
            }
            if target == start {
                path.push(start.to_string());
                return true;
            }
            if !seen.insert(target.clone()) {
                continue;
            }
            path.push(target.clone());
            if walk(target, start, adjacency, members, path, seen) {
                return true;
            }
            path.pop();
        }
        false
    }

    let mut path = vec![start.to_string()];
    let mut seen: BTreeSet<String> = BTreeSet::from([start.to_string()]);
    if walk(start, start, adjacency, members, &mut path, &mut seen) {
        path
    } else {
        vec![start.to_string(), start.to_string()]
    }
}

/// [`resolve_order`] 的「只有 id / 版本 / 依赖」版本，市场预览走这里。
///
/// 与 [`dependency_graph_nodes`] 共用同一份分析：有缺依赖 / 版本不满足 / 约束写错 /
/// 成环任意一种就返回错误列表（文案与旧版逐字一致），否则返回分层拓扑序。
pub fn resolve_order_nodes(
    nodes: &[DependencyNode],
) -> std::result::Result<Vec<String>, Vec<String>> {
    let (graph, errors) = analyze(nodes);
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(graph.order)
}

// ---------------------------------------------------------------------------
// 插件依赖：安装计划
// ---------------------------------------------------------------------------

/// 一次「从仓库装某个插件」的安装计划。
///
/// 只算账、不碰磁盘：待装的闭包全部来自同一个仓库索引（远程仓库先取
/// `index.json`），本机已装的版本由调用方传进来——插件 crate 不认识宿主。
///
/// `order` 与 `already` 是**互斥**的两拨：进 `order` 的这次都会装，进
/// `already` 的一个都不碰。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallPlan {
    /// 这次真的要装的插件，按依赖在前排序（不含 [`Self::already`]）。
    pub order: Vec<String>,
    /// 本机已有且版本满足、因此不用重装的依赖（字典序）。
    pub already: Vec<String>,
    /// 本机装了但版本不满足：`(插件 id, 它没满足的版本约束)`。
    ///
    /// 不擅自降级/升级：怎么处理由调用方决定（HTTP 400 让用户自己带 `upgrade`）。
    pub version_issues: Vec<(String, String)>,
    /// 仓库里没有的依赖：`(依赖方, 需求标签)`，标签形如 `base >=0.2.0`。
    pub missing: Vec<(String, String)>,
}

impl InstallPlan {
    /// 有没有挡路的东西（缺依赖 / 版本不满足）。
    pub fn blocked(&self) -> bool {
        !self.missing.is_empty() || !self.version_issues.is_empty()
    }

    /// 挡路的原因，逐条人话；空表示可以照 [`Self::order`] 装。
    ///
    /// `installed` 只用来在「版本不满足」里报出本机当前版本。
    pub fn blockers(&self, installed: &BTreeMap<String, String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (dependent, label) in &self.missing {
            out.push(format!("插件 `{dependent}` 需要 `{label}`，仓库里没有"));
        }
        for (key, constraint) in &self.version_issues {
            let current = installed.get(key).map(String::as_str).unwrap_or("未知版本");
            out.push(format!("本机 `{key}` 是 {current}，不满足 `{constraint}`"));
        }
        out
    }

    /// 挡路的一句话原因（多条用「；」连起来），HTTP 400 / CLI 直接用这句。
    pub fn blocked_reason(&self, installed: &BTreeMap<String, String>) -> Option<String> {
        let blockers = self.blockers(installed);
        if blockers.is_empty() {
            None
        } else {
            Some(blockers.join("；"))
        }
    }
}

/// 算安装计划：挡路的东西**不报错**，留在 [`InstallPlan::missing`] /
/// [`InstallPlan::version_issues`] 里——界面要能拿出原因来显示，而不是只收到一句 400。
///
/// 从 `target` 出发按 `dependencies` 递归取闭包，每个依赖按四选一处理：
///
/// 1. 本机已装、版本满足 → `already`，不重装，也不再往下走它的依赖；
/// 2. 本机已装、版本不满足 → `version_issues`（不擅自升降级）；
/// 3. 本机没装、仓库里有 → 收进待装闭包，继续递归它自己的依赖；
/// 4. 本机没装、仓库里也没有 → `missing`。
///
/// 待装闭包交给 [`resolve_order_nodes`] 排序；`target` 不在仓库里、或闭包成环
/// （含自依赖）时返回 `Err`——环排不出顺序，也就没法装。
pub fn plan_install_report(
    index: &RegistryIndex,
    installed: &BTreeMap<String, String>,
    target: &str,
) -> Result<InstallPlan> {
    let root = index.entry(target)?;
    // 待装闭包：id → 索引条目（BTreeMap 让结果与遍历顺序无关）
    let mut todo: BTreeMap<String, &RegistryEntry> = BTreeMap::new();
    todo.insert(root.id.clone(), root);
    let mut queue: Vec<&RegistryEntry> = vec![root];
    let mut already: BTreeSet<String> = BTreeSet::new();
    let mut version_issues: BTreeSet<(String, String)> = BTreeSet::new();
    let mut missing: BTreeSet<(String, String)> = BTreeSet::new();
    while let Some(entry) = queue.pop() {
        for (key, constraint) in &entry.dependencies {
            // 自依赖排不进顺序，留给下面的拓扑排序按环报错
            if key == &entry.id {
                continue;
            }
            match installed.get(key) {
                Some(version) => {
                    if satisfies(version, constraint) {
                        already.insert(key.clone());
                    } else {
                        version_issues.insert((key.clone(), constraint.trim().to_string()));
                    }
                }
                None => match index.entry(key) {
                    Ok(found) => {
                        if !todo.contains_key(&found.id) {
                            todo.insert(found.id.clone(), found);
                            queue.push(found);
                        }
                    }
                    Err(_) => {
                        missing.insert((entry.id.clone(), requirement_label(key, constraint)));
                    }
                },
            }
        }
    }

    // 只把「这次真要装」的依赖留给排序：已满足的和仓库里没有的已经记在案上了，
    // 再塞进排序输入会让 resolve_order_nodes 把它们当成缺依赖重报一遍。
    let nodes: Vec<DependencyNode> = todo
        .iter()
        .map(|(id, entry)| {
            let dependencies: BTreeMap<String, String> = entry
                .dependencies
                .iter()
                .filter(|(key, _)| todo.contains_key(*key))
                .map(|(key, constraint)| (key.clone(), constraint.clone()))
                .collect();
            (id.clone(), entry.version.clone(), dependencies)
        })
        .collect();
    let order = match resolve_order_nodes(&nodes) {
        Ok(order) => order,
        Err(errors) => {
            // 输入里只剩真要装的条目，走到这里只可能是环（含自依赖）
            let graph = dependency_graph_nodes(&nodes);
            let message = graph
                .cycles
                .first()
                .map(|cycle| cycle_message(cycle))
                .unwrap_or_else(|| errors.join("；"));
            return Err(Error::bad_request(message));
        }
    };

    Ok(InstallPlan {
        order,
        already: already.into_iter().collect(),
        version_issues: version_issues.into_iter().collect(),
        missing: missing.into_iter().collect(),
    })
}

/// [`plan_install_report`] 的裁决版：缺依赖 / 版本不满足 / 成环一律 `Err`。
///
/// 文案直接给人看，HTTP 400 与 CLI 用的是同一句：
/// `插件 \`kit\` 需要 \`base ^0.2\`，仓库里没有` /
/// `本机 \`base\` 是 0.1.0，不满足 \`>=0.2.0\``。
pub fn plan_install(
    index: &RegistryIndex,
    installed: &BTreeMap<String, String>,
    target: &str,
) -> Result<InstallPlan> {
    let plan = plan_install_report(index, installed, target)?;
    match plan.blocked_reason(installed) {
        Some(reason) => Err(Error::bad_request(reason)),
        None => Ok(plan),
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

/// [`verify_entry`] 的信任层重载：先按验签裁决决定能不能装，再走原有清单/摘要校验。
///
/// 保留 [`verify_entry`] 的四参数形状，现有调用点不需要跟着改。
pub fn verify_entry_trusted(
    repo: &Path,
    entry: &RegistryEntry,
    current_version: &str,
    allow_hash_mismatch: bool,
    verdict: &SignatureVerdict,
) -> Result<(PluginManifest, PathBuf)> {
    if !verdict.allows_install() {
        return Err(Error::bad_request(format!(
            "插件仓库签名校验失败：{}",
            verdict.detail
        )));
    }
    verify_entry(repo, entry, current_version, allow_hash_mismatch)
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

// ---------------------------------------------------------------------------
// 签名链：密钥、keyId 与信任裁决
// ---------------------------------------------------------------------------

/// 字节 → 小写 hex。
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 小写 hex → 字节；长度为奇数或含非 hex 字符时报错。
pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    // 允许 `0x` 前缀，方便从别处粘过来
    let text = text.strip_prefix("0x").unwrap_or(text);
    if text.len() % 2 != 0 {
        return Err(Error::bad_request(format!(
            "hex 长度必须是偶数，收到 {} 个字符",
            text.len()
        )));
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let pair = std::str::from_utf8(pair)
            .map_err(|_| Error::bad_request("hex 里出现了非 ASCII 字符"))?;
        let byte = u8::from_str_radix(pair, 16)
            .map_err(|_| Error::bad_request(format!("`{pair}` 不是合法 hex")))?;
        out.push(byte);
    }
    Ok(out)
}

/// 把一段 hex 解成 32 字节的 ed25519 密钥（`label` 用于错误提示）。
fn decode_key_hex(text: &str, label: &str) -> Result<[u8; 32]> {
    let bytes = hex_decode(text)?;
    if bytes.len() != 32 {
        return Err(Error::bad_request(format!(
            "{label}应该是 32 字节（64 位 hex），收到 {} 字节",
            bytes.len()
        )));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn decode_signature(text: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|e| {
            Error::bad_request(format!(
                "插件仓库签名校验失败：签名不是合法 base64（{e}）；索引可能被改过"
            ))
        })
}

fn signing_key_from_hex(text: &str) -> Result<SigningKey> {
    Ok(SigningKey::from_bytes(&decode_key_hex(text, "私钥")?))
}

/// 生成一对 ed25519 密钥，返回 `(私钥 hex, 公钥 hex)`，各 32 字节。
pub fn generate_signing_key() -> (String, String) {
    let mut rng = rand_core::OsRng;
    let key = SigningKey::generate(&mut rng);
    (
        hex_encode(key.as_bytes()),
        hex_encode(key.verifying_key().as_bytes()),
    )
}

/// 由私钥 hex 推出公钥 hex。
pub fn public_key_hex(signing_key_hex: &str) -> Result<String> {
    Ok(hex_encode(
        signing_key_from_hex(signing_key_hex)?
            .verifying_key()
            .as_bytes(),
    ))
}

/// keyId = 公钥 hex 的前 [`KEY_ID_LEN`] 位（小写）。
///
/// 只是公钥的短标识，不是密钥本身，可以公开显示。
pub fn key_id_of(public_key_hex: &str) -> String {
    let normalized = public_key_hex
        .trim()
        .trim_start_matches("0x")
        .to_ascii_lowercase();
    normalized.chars().take(KEY_ID_LEN).collect()
}

/// 一把签名公钥在信任策略里的位置。
///
/// 签名本身永远用 ed25519 真实验过；这里只决定「验过之后算哪一档」。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Trust {
    /// 命中「当前密钥」：新包用，必须验过。
    Active,
    /// 命中「已退役密钥」：旧包还能装，但打标提醒用新密钥重签。
    Retired {
        /// 归一化后的完整公钥。
        key: String,
    },
    /// 两边都没命中，或签名根本验不过。
    #[default]
    Untrusted,
}

impl Trust {
    /// 命中的退役公钥；`Active` / `Untrusted` 为 `None`。
    pub fn key(&self) -> Option<&str> {
        match self {
            Trust::Retired { key } => Some(key),
            _ => None,
        }
    }
}

/// 只看签名：keyId 命中了 active 还是 retired，以及是否真的验过。
///
/// 这是纯函数版的信任判定，市场列表与安装裁决共用它；签名仍然只用 ed25519
/// 验证，信任判定是集合比较。
pub fn trust_of(index: &RegistryIndex, active: &[String], retired: &[String]) -> Trust {
    let key_id = match index.verify_signature() {
        Ok(Some(key_id)) => key_id,
        // 未签名，或签名结构坏到连 keyId 都拿不到
        Ok(None) | Err(_) => return Trust::Untrusted,
    };
    for key in normalize_trust_keys(active) {
        if key_id_of(&key) == key_id && index.verify_with_key(&key).is_ok() {
            return Trust::Active;
        }
    }
    for key in normalize_trust_keys(retired) {
        if key_id_of(&key) == key_id && index.verify_with_key(&key).is_ok() {
            return Trust::Retired { key };
        }
    }
    Trust::Untrusted
}

fn normalize_trust_keys(keys: &[String]) -> Vec<String> {
    keys.iter()
        .map(|key| key.trim().trim_start_matches("0x").to_ascii_lowercase())
        .filter(|key| !key.is_empty())
        .collect()
}

/// 一个仓库索引的签名状态（市场接口直接把它塞进响应）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureVerdict {
    /// `index.json` 带签名（不代表可信，只代表作者签过）。
    pub signed: bool,
    /// 作者声明的 keyId；无签名时为 `None`。
    pub key_id: Option<String>,
    /// keyId 命中了信任列表里的某把公钥（含退役）。
    pub trusted: bool,
    /// 用那把公钥真的验过签，且内容与签名一致。
    pub verified: bool,
    /// 是否启用了信任策略（**当前密钥**列表非空；退役密钥不产生强制力）。
    pub enforced: bool,
    /// 一句中文说明，界面直接显示。
    pub detail: String,
    /// 命中的是哪一档；不参与 JSON 序列化（对外形状由 API 手工拼）。
    #[serde(skip)]
    pub trust: Trust,
}

impl SignatureVerdict {
    /// 未签名：不强制时照旧可用，强制时 `detail` 就是给用户看的指引。
    fn unsigned(enforced: bool) -> Self {
        Self {
            signed: false,
            key_id: None,
            trusted: false,
            verified: false,
            enforced,
            detail: if enforced {
                UNSIGNED_HINT.into()
            } else {
                "未签名（信任列表为空，未强制校验）".into()
            },
            trust: Trust::Untrusted,
        }
    }

    /// 有签名但没通过（keyId 对不上、验签失败、签名格式坏）。
    fn failed(key_id: Option<&str>, detail: &str, enforced: bool) -> Self {
        Self {
            signed: true,
            key_id: key_id.map(str::to_string),
            trusted: false,
            verified: false,
            enforced,
            detail: detail.into(),
            trust: Trust::Untrusted,
        }
    }

    /// 已签名但没开信任校验：能看到 keyId，但不代表可信。
    fn signed_open(key_id: String) -> Self {
        Self {
            signed: true,
            key_id: Some(key_id),
            trusted: false,
            verified: false,
            enforced: false,
            detail: "已签名（信任列表为空，未强制校验）".into(),
            trust: Trust::Untrusted,
        }
    }

    fn trusted(key_id: String) -> Self {
        Self {
            signed: true,
            key_id: Some(key_id),
            trusted: true,
            verified: true,
            enforced: true,
            detail: "已签名且通过信任校验".into(),
            trust: Trust::Active,
        }
    }

    /// 退役密钥验过：允许安装，但带一句重签提示。
    fn retired(key_id: String, key: &str, enforced: bool) -> Self {
        let short: String = key_id.chars().take(8).collect();
        Self {
            signed: true,
            key_id: Some(key_id),
            trusted: true,
            verified: true,
            enforced,
            detail: format!("旧密钥签名：keyId {short}…（建议用新密钥重签后重新索引）"),
            trust: Trust::Retired {
                key: key.to_string(),
            },
        }
    }

    /// 界面用的短标签：`已签名 · keyId abc…（可信）` / `未签名` / `签名不可信` /
    /// `已签名 · keyId abc…（旧密钥，建议重签）`。
    pub fn label(&self) -> String {
        if !self.signed {
            return "未签名".into();
        }
        let short: String = self
            .key_id
            .as_deref()
            .map(|id| id.chars().take(8).collect())
            .unwrap_or_else(|| "—".into());
        if self.trusted && self.verified {
            if matches!(self.trust, Trust::Retired { .. }) {
                format!("已签名 · keyId {short}…（旧密钥，建议重签）")
            } else {
                format!("已签名 · keyId {short}…（可信）")
            }
        } else if self.enforced {
            format!("签名不可信 · keyId {short}…")
        } else {
            format!("已签名 · keyId {short}…（未强制校验）")
        }
    }

    /// 能否安装：没开强制策略就放行；开了则必须命中 active 或 retired。
    pub fn allows_install(&self) -> bool {
        !self.enforced || matches!(self.trust, Trust::Active | Trust::Retired { .. })
    }

    /// 退役密钥命中时的安装提示；其他情况为 `None`。
    pub fn warning(&self) -> Option<String> {
        match self.trust {
            Trust::Retired { .. } => Some(self.detail.clone()),
            _ => None,
        }
    }

    /// API 用的信任档位：`active` / `retired` / `untrusted` / `unverified` / `unsigned`。
    pub fn trust_slug(&self) -> &'static str {
        if !self.signed {
            return "unsigned";
        }
        match self.trust {
            Trust::Active => "active",
            Trust::Retired { .. } => "retired",
            Trust::Untrusted if self.enforced => "untrusted",
            Trust::Untrusted => "unverified",
        }
    }

    /// 命中钥匙的前 8 位 hex；用于 API 的 `trustKeyPrefix`。
    pub fn trust_key_prefix(&self) -> Option<String> {
        match &self.trust {
            Trust::Retired { key } => Some(key.chars().take(8).collect()),
            _ => self
                .key_id
                .as_deref()
                .map(|id| id.chars().take(8).collect()),
        }
    }
}

/// 没签名、但信任列表非空时给的指引：告诉用户两条出路，而不是只说"拒绝"。
pub const UNSIGNED_HINT: &str = "这个仓库没有签名；若要强制签名，先在设置的「插件」里加信任公钥，或让作者用 `lumen plugin index --sign` 重新生成";

/// 只看状态、不做裁决：市场列表要把它显示成胶囊，所以坏签名也只写进 `detail`，不报错。
///
/// - 当前密钥为空 → `enforced=false`，只展示作者签没签；
/// - 当前密钥非空 → 先按 active 验，再按 retired 验；都不中才算不可信。
pub fn signature_verdict(
    index: &RegistryIndex,
    active_keys: &[String],
    retired_keys: &[String],
) -> SignatureVerdict {
    let keys = normalize_trust_keys(active_keys);
    let retired = normalize_trust_keys(retired_keys);
    let enforced = !keys.is_empty();
    let key_id = match index.verify_signature() {
        Ok(Some(key_id)) => key_id,
        Ok(None) => return SignatureVerdict::unsigned(enforced),
        // 声明了签名却解不开：这是"签名不可信"最硬的一种，直接判失败
        Err(err) => return SignatureVerdict::failed(None, &plain_message(&err), enforced),
    };
    if let Some(key) = keys.iter().find(|key| key_id_of(key) == key_id) {
        return match index.verify_with_key(key) {
            Ok(()) => SignatureVerdict::trusted(key_id),
            Err(err) => SignatureVerdict::failed(Some(&key_id), &plain_message(&err), enforced),
        };
    }
    if let Some(key) = retired.iter().find(|key| key_id_of(key) == key_id) {
        return match index.verify_with_key(key) {
            Ok(()) => SignatureVerdict::retired(key_id, key, enforced),
            Err(err) => SignatureVerdict::failed(Some(&key_id), &plain_message(&err), enforced),
        };
    }
    if !enforced {
        return SignatureVerdict::signed_open(key_id);
    }
    let scope = if retired.is_empty() {
        format!("{} 把公钥都没对上", keys.len())
    } else {
        format!(
            "当前 {} 把、退役 {} 把公钥都没对上",
            keys.len(),
            retired.len()
        )
    };
    SignatureVerdict::failed(
        Some(&key_id),
        &format!(
            "签名 keyId 是 {key_id}，不在信任列表里（{scope}）。把作者的公钥加进设置的「插件」→「信任的插件仓库公钥」，或让作者用 `lumen plugin index --sign` 换你的公钥重签"
        ),
        true,
    )
}

/// 按信任策略裁决一个索引能不能用。
///
/// - **当前密钥**列表为空：不强制签名（向后兼容），任何情况都放行；
/// - 非空：必须签名、keyId 命中当前或退役列表、且签名真的验过，否则拒绝并说明怎么修。
///   命中退役列表时放行，由调用方用 [`SignatureVerdict::warning`] 打标。
pub fn authorize_signature(
    index: &RegistryIndex,
    active_keys: &[String],
    retired_keys: &[String],
) -> Result<SignatureVerdict> {
    let verdict = signature_verdict(index, active_keys, retired_keys);
    if !verdict.allows_install() {
        return Err(Error::bad_request(format!(
            "插件仓库签名校验失败：{}",
            verdict.detail
        )));
    }
    Ok(verdict)
}

/// 去掉 `Error` 的 `"请求无效: "` 前缀，只留正文（`detail` 要重新拼前缀）。
fn plain_message(err: &Error) -> String {
    match err {
        Error::BadRequest(msg) | Error::Conflict(msg) | Error::NotFound(msg) => msg.clone(),
        other => other.to_string(),
    }
}

/// 信任列表里的一段公钥是否合法（32 字节 hex）。设置接口用它挡掉手抖。
pub fn is_valid_public_key(text: &str) -> bool {
    decode_key_hex(text, "公钥").is_ok()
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
