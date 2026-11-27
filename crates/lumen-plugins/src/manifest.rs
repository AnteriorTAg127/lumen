//! `plugin.toml` 解析与校验。
//!
//! 一个插件目录至少包含：
//!
//! ```text
//! my-plugin/
//!   plugin.toml   # 清单
//!   my.wasm       # wasm 产物（文件名由 `wasm` 字段指定）
//! ```
//!
//! 清单字段：
//!
//! | 字段 | 必填 | 说明 |
//! | --- | --- | --- |
//! | `id` | 是 | 插件唯一 ID，`[A-Za-z0-9_-]`，≤ 64 字符，同时用作目录名 |
//! | `name` | 是 | 展示名 |
//! | `version` | 是 | 合法 semver |
//! | `description` | 否 | 简介 |
//! | `author` | 否 | 作者 |
//! | `homepage` | 否 | 主页 |
//! | `wasm` | 是 | 相对 `plugin.toml` 的 wasm 文件，必须以 `.wasm` 结尾，禁止绝对路径 / `..` |
//! | `permissions` | 否 | 允许的宿主能力：`kv` / `time` / `http` / `log` |
//! | `[[tools]]` | 否 | 工具声明，见 [`PluginToolDecl`](crate::manifest::PluginToolDecl) |

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};

/// `plugin.toml` 最大字节数（防止误把大文件当清单读进内存）。
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// 插件 ID / 工具名最大长度。
pub const MAX_NAME_LEN: usize = 64;

/// 单个插件允许声明的工具数量上限。
pub const MAX_TOOLS: usize = 64;

/// 工具声明。
///
/// `parameters` 在 TOML 里用内联表书写，最终被解析成 JSON Schema：
///
/// ```toml
/// parameters = { type = "object", properties = { name = { type = "string" } }, required = ["name"] }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginToolDecl {
    /// 工具名（同一插件内唯一，`[A-Za-z0-9_.-]`，≤ 64）。
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// JSON Schema。缺省为空对象 schema。
    #[serde(default = "default_parameters")]
    pub parameters: Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub dangerous: bool,
}

fn default_parameters() -> Value {
    json!({ "type": "object", "properties": {} })
}

impl PluginToolDecl {
    /// 转成内核的 [`ToolSpec`]，并把来源标记为插件。
    pub fn to_spec(&self, plugin_id: &str, plugin_name: &str) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
            read_only: self.read_only,
            dangerous: self.dangerous,
            source: ToolSource::Plugin {
                plugin_id: plugin_id.to_string(),
                plugin_name: plugin_name.to_string(),
            },
        }
    }
}

/// `plugin.toml` 的完整结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// 相对 `plugin.toml` 的 wasm 文件。
    pub wasm: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub tools: Vec<PluginToolDecl>,
}

impl PluginManifest {
    /// 解析并校验清单文本。
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: PluginManifest = toml::from_str(text)
            .map_err(|e| Error::bad_request(format!("解析 plugin.toml 失败: {e}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// 从目录里的 `plugin.toml` 读取。
    pub fn from_dir(dir: &Path) -> Result<Self> {
        let path = dir.join("plugin.toml");
        let meta = std::fs::metadata(&path).map_err(|e| {
            Error::bad_request(format!("读取插件清单 {} 失败: {e}", path.display()))
        })?;
        if meta.len() > MAX_MANIFEST_BYTES {
            return Err(Error::bad_request(format!(
                "插件清单 {} 过大（{} 字节，上限 {}）",
                path.display(),
                meta.len(),
                MAX_MANIFEST_BYTES
            )));
        }
        let text = std::fs::read_to_string(&path)?;
        Self::parse(&text)
    }

    /// 结构 / 安全校验。
    pub fn validate(&self) -> Result<()> {
        validate_ident("插件 id", &self.id)?;
        if self.name.trim().is_empty() {
            return Err(Error::bad_request("plugin.toml 缺少 `name`"));
        }
        semver::Version::parse(self.version.trim()).map_err(|e| {
            Error::bad_request(format!(
                "插件 `{}` 的 version `{}` 不是合法 semver: {e}",
                self.id, self.version
            ))
        })?;
        validate_wasm_file(&self.wasm)?;

        if self.tools.len() > MAX_TOOLS {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个工具，超过上限 {MAX_TOOLS}",
                self.id,
                self.tools.len()
            )));
        }
        let mut seen = std::collections::BTreeSet::new();
        for tool in &self.tools {
            validate_tool_name(&tool.name)?;
            if !seen.insert(tool.name.as_str()) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的工具名 `{}` 重复",
                    self.id, tool.name
                )));
            }
            if !tool.parameters.is_object() {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的工具 `{}` 的 parameters 必须是 JSON Schema 对象",
                    self.id, tool.name
                )));
            }
        }

        for cap in &self.permissions {
            if !crate::abi::Permissions::is_known(cap) {
                tracing::warn!(
                    plugin = %self.id,
                    permission = %cap,
                    "plugin.toml 声明了未知能力，宿主不会授予（已知：kv/time/http/log）"
                );
            }
        }
        Ok(())
    }

    /// wasm 文件的绝对路径（未做规范化，调用方仍需检查越界）。
    pub fn wasm_path(&self, dir: &Path) -> PathBuf {
        dir.join(self.wasm.trim())
    }

    pub fn permissions(&self) -> crate::abi::Permissions {
        crate::abi::Permissions::from_list(self.permissions.iter().cloned())
    }

    /// 全部工具声明转成 [`ToolSpec`]。
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|t| t.to_spec(&self.id, &self.name))
            .collect()
    }

    /// 查找工具声明。
    pub fn tool(&self, name: &str) -> Option<&PluginToolDecl> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// 落库用的 manifest JSON（保留 tools / permissions，供 [`lumen_store::Store::list_plugins`] 回读）。
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn validate_ident(what: &str, id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        return Err(Error::bad_request(format!("{what}不能为空")));
    }
    if id.len() > MAX_NAME_LEN {
        return Err(Error::bad_request(format!(
            "{what} `{id}` 超过 {MAX_NAME_LEN} 字符"
        )));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(Error::bad_request(format!(
            "{what} `{id}` 只能包含字母、数字、`_`、`-`"
        )));
    }
    Ok(())
}

fn validate_tool_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::bad_request("工具名不能为空"));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(Error::bad_request(format!(
            "工具名 `{name}` 超过 {MAX_NAME_LEN} 字符"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(Error::bad_request(format!(
            "工具名 `{name}` 只能包含字母、数字、`_`、`-`、`.`"
        )));
    }
    Ok(())
}

fn validate_wasm_file(raw: &str) -> Result<()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(Error::bad_request("plugin.toml 缺少 `wasm` 字段"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(Error::bad_request(format!(
            "`wasm` 必须是相对 plugin.toml 的路径，不能是绝对路径：{raw}"
        )));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(Error::bad_request(format!(
                    "`wasm` 不能包含 `..` / 根目录等路径段：{raw}"
                )))
            }
        }
    }
    if !raw.to_ascii_lowercase().ends_with(".wasm") {
        return Err(Error::bad_request(format!(
            "`wasm` 必须指向 .wasm 文件：{raw}"
        )));
    }
    Ok(())
}

/// 判断 `target` 是否位于 `root` 内部（用规范化路径比较，避免符号链接逃逸）。
pub fn path_within(root: &Path, target: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target = match target.canonicalize() {
        Ok(p) => p,
        Err(_) => return false,
    };
    target.starts_with(&root)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
id = "hello"
name = "Hello 插件"
version = "0.1.0"
description = "示例插件"
author = "Lumen"
homepage = ""
wasm = "hello.wasm"
permissions = ["kv", "time"]

[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"
read_only = true
dangerous = false
parameters = { type = "object", properties = { name = { type = "string", description = "名字" } }, required = ["name"] }
"#;

    #[test]
    fn parses_inline_parameters_as_json_schema() {
        let m = PluginManifest::parse(SAMPLE).expect("清单应可解析");
        assert_eq!(m.id, "hello");
        assert_eq!(m.tools.len(), 1);
        let params = &m.tools[0].parameters;
        assert_eq!(params["type"], "object");
        assert_eq!(params["properties"]["name"]["type"], "string");
        assert_eq!(params["required"][0], "name");
        assert!(m.permissions().allows("kv"));
        assert!(!m.permissions().allows("http"));

        let specs = m.tool_specs();
        match &specs[0].source {
            ToolSource::Plugin { plugin_id, .. } => assert_eq!(plugin_id, "hello"),
            other => panic!("source 应为 Plugin，实际 {other:?}"),
        }
    }

    #[test]
    fn rejects_path_traversal_and_bad_version() {
        let traversal = SAMPLE.replace("wasm = \"hello.wasm\"", "wasm = \"../../etc/passwd.wasm\"");
        assert!(PluginManifest::parse(&traversal).is_err());

        let bad_version = SAMPLE.replace("version = \"0.1.0\"", "version = \"latest\"");
        assert!(PluginManifest::parse(&bad_version).is_err());

        let bad_id = SAMPLE.replace("id = \"hello\"", "id = \"../hello\"");
        assert!(PluginManifest::parse(&bad_id).is_err());
    }
}
