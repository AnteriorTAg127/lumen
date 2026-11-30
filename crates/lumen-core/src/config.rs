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
///
/// 两侧都先做「尽量规范化」：目标文件往往还不存在（写新文件），而它的父目录
/// 可能带 Windows 8.3 短名（`RUNNER~1`）或 symlink。直接 `canonicalize` 会失败，
/// 退化成原始字符串比较就会把合法写入判成越界。这里改成「找到最近的已存在祖先
/// 规范化，再把剩余部分接回去」，Windows 上再按大小写不敏感比较。
pub fn path_within(root: &Path, target: &Path) -> bool {
    let root = normalize_lexically(&canonicalizing(root));
    let target = normalize_lexically(&canonicalizing(target));
    if target.starts_with(&root) {
        return true;
    }
    #[cfg(windows)]
    {
        // Windows 路径大小写不敏感，且 canonicalize 可能给 root 补 `\\?\` 前缀。
        let root = strip_verbatim(&root).to_string_lossy().to_lowercase();
        let target = strip_verbatim(&target).to_string_lossy().to_lowercase();
        let root = root.replace('/', "\\");
        let target = target.replace('/', "\\");
        if root.is_empty() {
            return false;
        }
        target == root || target.starts_with(&format!("{root}\\")) || root == "\\"
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 规范化路径：能 canonicalize 就 canonicalize；不能（文件还不存在）就找到最近的
/// 已存在祖先规范化，再把剩下的组件接回去。
fn canonicalizing(path: &Path) -> PathBuf {
    if let Ok(done) = path.canonicalize() {
        return done;
    }
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    while let Some(name) = cur.file_name() {
        rest.push(name.to_os_string());
        if !cur.pop() {
            break;
        }
        if let Ok(mut base) = cur.canonicalize() {
            for name in rest.iter().rev() {
                base.push(name);
            }
            return base;
        }
    }
    path.to_path_buf()
}

/// 去掉 `.`、消解 `..`，只做字符串层面处理。
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Windows 的 `\\?\C:\...` 前缀在比较时要摘掉。
#[cfg(windows)]
fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumen-path-{label}-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 新文件还不存在时也必须认作「在工作区内」——Windows 上临时目录常是
    /// `RUNNER~1` 这种短名，`canonicalize()` 直接对不存在的路径会失败。
    #[test]
    fn allows_targets_that_do_not_exist_yet() {
        let root = temp_dir("new");
        let target = root.join("notes").join("deep").join("auto.txt");
        assert!(path_within(&root, &target));
        assert!(path_within(&root, &root));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_parent_escape() {
        let root = temp_dir("escape");
        let target = root.join("..").join("lumen-outside.txt");
        assert!(!path_within(&root, &target));
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_that_points_outside() {
        let root = temp_dir("link");
        let outside = temp_dir("link-outside");
        let link = root.join("jump");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        // 链接本身存在，链接下的文件不存在：父目录被 canonicalize 到外面。
        assert!(!path_within(&root, &link.join("secret.txt")));
        assert!(path_within(&root, &root.join("inside.txt")));
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }
}
