//! 运行配置：端口、数据目录、认证 token、工作区根目录等。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    /// 前端静态资源目录；为空时使用内嵌产物。
    #[serde(default)]
    pub web_dir: Option<PathBuf>,
    /// 访问 token；为空表示本机无认证。
    #[serde(default)]
    pub token: Option<String>,
    pub open_browser: bool,
    pub log_level: String,
    /// 默认工作区根目录。
    pub workspace_root: PathBuf,
    /// 插件目录（默认为数据目录/plugins）。
    pub plugins_dir: PathBuf,
}

impl AppConfig {
    pub fn resolve(data_dir: Option<PathBuf>, web_dir: Option<PathBuf>) -> Result<Self> {
        let data_dir = match data_dir {
            Some(p) => p,
            None => default_data_dir()?,
        };
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| Error::config(format!("无法创建数据目录 {}: {e}", data_dir.display())))?;
        let workspace_root = data_dir.join("workspace");
        std::fs::create_dir_all(&workspace_root)?;
        let plugins_dir = data_dir.join("plugins");
        std::fs::create_dir_all(&plugins_dir)?;

        Ok(Self {
            host: std::env::var("LUMEN_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port: std::env::var("LUMEN_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(7787),
            data_dir: data_dir.clone(),
            web_dir,
            token: std::env::var("LUMEN_TOKEN").ok().filter(|s| !s.is_empty()),
            open_browser: std::env::var("LUMEN_OPEN")
                .map(|v| v != "0")
                .unwrap_or(true),
            log_level: std::env::var("LUMEN_LOG").unwrap_or_else(|_| "info,lumen=debug".into()),
            workspace_root,
            plugins_dir,
        })
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("lumen.db")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.data_dir.join("sessions")
    }

    pub fn mcp_config_path(&self) -> PathBuf {
        std::env::var_os("LUMEN_MCP_CONFIG")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_dir.join("mcp.json"))
    }

    pub fn files_dir(&self) -> PathBuf {
        self.data_dir.join("files")
    }

    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.sessions_dir(),
            self.files_dir(),
            self.plugins_dir.clone(),
        ] {
            std::fs::create_dir_all(&dir)?;
        }
        Ok(())
    }
}

fn default_data_dir() -> Result<PathBuf> {
    if let Ok(v) = std::env::var("LUMEN_DATA_DIR") {
        if !v.is_empty() {
            return Ok(PathBuf::from(v));
        }
    }
    if let Some(dirs) = dirs::data_dir() {
        return Ok(dirs.join("lumen"));
    }
    let cwd = std::env::current_dir()?;
    Ok(cwd.join(".lumen"))
}

/// 把用户提供的路径解析为绝对路径（相对路径按工作区根目录解析）。
pub fn resolve_workspace_path(root: &Path, raw: &str) -> Result<PathBuf> {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    // 归一化 . 与 ..，避免简单的路径逃逸。
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    Ok(out)
}

/// 判断 target 是否位于 root 内部（防止工具越界访问）。
pub fn path_within(root: &Path, target: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target = target
        .canonicalize()
        .unwrap_or_else(|_| target.to_path_buf());
    target.starts_with(&root)
}
