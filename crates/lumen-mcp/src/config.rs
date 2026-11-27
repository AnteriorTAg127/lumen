//! Claude Desktop 兼容配置。

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use lumen_core::{Error, Result};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    Url,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MASK: &str = "********";

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(rename = "mcpServers")]
    pub servers: BTreeMap<String, ServerConfig>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    #[default]
    Inherit,
    Auto,
    Ask,
    ReadOnly,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub approval: Approval,
}

fn enabled() -> bool {
    true
}

impl ServerConfig {
    pub fn validate(&self, name: &str) -> Result<()> {
        let invalid = |msg: &str| Error::config(format!("MCP 服务 {name}：{msg}"));
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(Error::config(
                "MCP 服务名只允许英文字母、数字、下划线、连字符",
            ));
        }
        match (&self.command, &self.url) {
            (Some(command), None) if !command.trim().is_empty() && !command.contains('\0') => {}
            (None, Some(raw_url)) => {
                let url = Url::parse(raw_url).map_err(|_| invalid("URL 格式不正确"))?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                {
                    return Err(invalid("URL 必须为不含用户名、密码和片段的 HTTP(S) 地址"));
                }
                self.http_headers()?;
            }
            _ => return Err(invalid("command 与 url 必须且只能配置一项")),
        }
        if self
            .env
            .keys()
            .any(|key| key.eq_ignore_ascii_case("LUMEN_TOKEN"))
        {
            return Err(invalid("env 禁止设置 LUMEN_TOKEN"));
        }
        if self
            .env
            .iter()
            .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
            || self.args.iter().any(|arg| arg.contains('\0'))
        {
            return Err(invalid("命令参数或环境变量含有无效字符"));
        }
        Ok(())
    }

    pub(crate) fn http_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        for (key, value) in &self.headers {
            let key = HeaderName::from_bytes(key.as_bytes())
                .map_err(|_| Error::config("MCP HTTP 请求头名称不正确"))?;
            if matches!(
                key.as_str(),
                "accept"
                    | "content-type"
                    | "content-length"
                    | "host"
                    | "transfer-encoding"
                    | "mcp-session-id"
                    | "mcp-protocol-version"
            ) {
                return Err(Error::config(format!("MCP HTTP 请求头 {key} 由客户端管理")));
            }
            let mut value = HeaderValue::from_str(value)
                .map_err(|_| Error::config(format!("MCP HTTP 请求头 {key} 的值不正确")))?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        Ok(headers)
    }

    pub(crate) fn executable(&self) -> Result<PathBuf> {
        let command = self
            .command
            .as_deref()
            .ok_or_else(|| Error::config("MCP 服务没有配置 stdio 命令"))?;
        let path = Path::new(command);
        let base = std::env::current_dir()?;
        let cwd = self
            .cwd
            .as_ref()
            .map_or_else(|| base.clone(), |cwd| base.join(cwd));
        // 预先解析绝对路径，避免 stdio 的 cwd 同时改变命令定位方式。
        let found =
            if path.is_absolute() || path.components().count() > 1 || command.starts_with('.') {
                executable_file(&cwd.join(path))
            } else {
                let path = self
                    .env
                    .iter()
                    .find(|(key, _)| env_key(key, "PATH"))
                    .map(|(_, value)| OsStr::new(value).to_os_string())
                    .or_else(|| std::env::var_os("PATH"));
                path.and_then(|path| {
                    std::env::split_paths(&path)
                        .find_map(|dir| executable_file(&cwd.join(dir).join(command)))
                })
            };
        found.ok_or_else(|| Error::config("MCP stdio 命令不存在或不可执行"))
    }

    pub(crate) fn restore_masks(&mut self, previous: Option<&Self>) -> Result<()> {
        for (values, old, field) in [
            (&mut self.env, previous.map(|p| &p.env), "env"),
            (&mut self.headers, previous.map(|p| &p.headers), "headers"),
        ] {
            for (key, value) in values {
                if value == MASK {
                    *value = old.and_then(|old| old.get(key)).cloned().ok_or_else(|| {
                        Error::config(format!("MCP {field}.{key} 没有可保留的原值"))
                    })?;
                }
            }
        }
        Ok(())
    }
}

fn env_key(actual: &str, desired: &str) -> bool {
    if cfg!(windows) {
        actual.eq_ignore_ascii_case(desired)
    } else {
        actual == desired
    }
}

#[cfg(not(windows))]
fn executable_file(path: &Path) -> Option<PathBuf> {
    let metadata = path.metadata().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    metadata.is_file().then(|| path.to_path_buf())
}

#[cfg(windows)]
fn executable_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if path.extension().is_some() {
        return None;
    }
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    extensions
        .split(';')
        .map(|ext| path.with_extension(ext.trim_start_matches('.')))
        .find(|path| path.is_file())
}

impl McpConfig {
    pub fn parse(text: &str) -> Result<Self> {
        serde_json::from_str(text).map_err(|err| {
            Error::config(format!(
                "MCP 配置 JSON 格式错误（第 {} 行，第 {} 列）",
                err.line(),
                err.column()
            ))
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn masked_text(&self) -> Result<String> {
        let mut masked = self.clone();
        for server in masked.servers.values_mut() {
            for value in server.env.values_mut().chain(server.headers.values_mut()) {
                *value = MASK.into();
            }
        }
        Ok(serde_json::to_string_pretty(&masked)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let temp = parent.join(format!(".mcp-{}.tmp", Uuid::new_v4()));
        let content = serde_json::to_vec_pretty(self)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        let write = file
            .write_all(&content)
            .and_then(|_| file.write_all(b"\n"))
            .and_then(|_| file.sync_all());
        drop(file);
        if let Err(err) = write.and_then(|_| fs::rename(&temp, path)) {
            let _ = fs::remove_file(&temp);
            return Err(err.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> McpConfig {
        McpConfig::parse(
            r#"{"mcpServers":{"example":{"command":"fixture","env":{"SECRET":"secret-value"}}}}"#,
        )
        .unwrap()
    }

    #[test]
    fn rejects_unknown_transport_and_token_override() {
        let mut config = example();
        let cfg = config.servers.get_mut("example").unwrap();
        assert!(cfg.enabled);
        assert!(cfg.validate("bad/name").is_err());
        cfg.url = Some("https://example.com/mcp".into());
        assert!(cfg.validate("example").is_err());
        cfg.command = None;
        assert!(cfg.validate("example").is_ok());
        cfg.url = Some("file:///tmp/server".into());
        assert!(cfg.validate("example").is_err());
        cfg.url = None;
        cfg.command = Some("fixture".into());
        cfg.env.insert("LUMEN_TOKEN".into(), "x".into());
        assert!(cfg.validate("example").is_err());
    }

    #[test]
    fn masks_env_values_and_preserves_secrets_on_round_trip() {
        let conf = example();
        let text = conf.masked_text().unwrap();
        assert!(!text.contains("secret-value"));
        let redacted = McpConfig::parse(&text).unwrap();
        let mut cfg = redacted.servers["example"].clone();
        assert_eq!(cfg.env["SECRET"], MASK);
        cfg.restore_masks(Some(&conf.servers["example"])).unwrap();
        assert_eq!(cfg.env["SECRET"], "secret-value");
    }
}
