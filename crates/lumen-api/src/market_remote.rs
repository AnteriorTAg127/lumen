//! 远程插件仓库：`repo` 是 http(s) 地址时，索引与插件文件都从网上取。
//!
//! 只信任索引里写下的 sha256：下载完先算摘要，对不上就拒绝（除非显式 `allowHashMismatch`）。
//! 所有请求走 `lumen_llm::net` 的共享客户端，因此代理设置对插件市场同样生效。

use std::path::{Path, PathBuf};
use std::time::Duration;

use lumen_plugins::manifest::PluginManifest;
use lumen_plugins::registry::{sha256_hex, RegistryEntry, RegistryIndex};
use serde::Serialize;
use serde_json::Value;

use crate::error::{ApiError, ApiResult};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
const MAX_WASM_BYTES: usize = 64 * 1024 * 1024;

/// 仓库地址是不是 http(s)。
pub fn is_remote(repo: &str) -> bool {
    let repo = repo.trim();
    repo.starts_with("http://") || repo.starts_with("https://")
}

/// 远程仓库的根地址（去掉末尾 `/`；`index.json` 结尾时退到它所在目录）。
fn base_of(repo: &str) -> String {
    let repo = repo.trim().trim_end_matches('/');
    match repo.rsplit_once('/') {
        Some((head, "index.json")) => head.to_string(),
        _ => repo.to_string(),
    }
}

async fn get(url: &str, limit: usize) -> ApiResult<Vec<u8>> {
    let client = lumen_llm::net::client();
    let response = tokio::time::timeout(TIMEOUT, client.get(url).send())
        .await
        .map_err(|_| ApiError::bad_request(format!("请求 {url} 超时（{}s）", TIMEOUT.as_secs())))?
        .map_err(|err| {
            ApiError::bad_request(format!(
                "请求 {url} 失败：{}",
                lumen_llm::net::describe_error(&err)
            ))
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(ApiError::bad_request(format!(
            "请求 {url} 返回 HTTP {}",
            status.as_u16()
        )));
    }
    if let Some(len) = response.content_length() {
        if len as usize > limit {
            return Err(ApiError::bad_request(format!(
                "{url} 有 {len} 字节，超过 {} KB 上限",
                limit / 1024
            )));
        }
    }
    let bytes = tokio::time::timeout(TIMEOUT, response.bytes())
        .await
        .map_err(|_| ApiError::bad_request(format!("读取 {url} 超时")))?
        .map_err(|err| ApiError::bad_request(format!("读取 {url} 失败：{err}")))?;
    if bytes.len() > limit {
        return Err(ApiError::bad_request(format!(
            "{url} 有 {} 字节，超过 {} KB 上限",
            bytes.len(),
            limit / 1024
        )));
    }
    Ok(bytes.to_vec())
}

/// 拉取远程索引。
pub async fn fetch_index(repo: &str) -> ApiResult<(String, RegistryIndex)> {
    let base = base_of(repo);
    let url = if repo.trim().ends_with(".json") {
        repo.trim().to_string()
    } else {
        format!("{base}/index.json")
    };
    let bytes = get(&url, MAX_INDEX_BYTES).await?;
    let index: RegistryIndex = serde_json::from_slice(&bytes)
        .map_err(|err| ApiError::bad_request(format!("{url} 不是合法的仓库索引：{err}")))?;
    Ok((base, index))
}

/// 把索引里的一个插件下载到临时目录，返回目录与校验过的摘要。
///
/// 目录由调用方在安装后删除（宿主会把文件复制到自己的插件目录）。
pub async fn materialize(
    base: &str,
    entry: &RegistryEntry,
    allow_hash_mismatch: bool,
) -> ApiResult<PathBuf> {
    let dir_url = format!("{base}/{}", entry.path.trim_matches('/'));
    let manifest_url = format!("{dir_url}/plugin.toml");
    let manifest_text = String::from_utf8(get(&manifest_url, 512 * 1024).await?)
        .map_err(|_| ApiError::bad_request(format!("{manifest_url} 不是 UTF-8 文本")))?;
    let manifest = PluginManifest::parse(&manifest_text).map_err(ApiError::from)?;
    if manifest.id != entry.id {
        return Err(ApiError::bad_request(format!(
            "索引里的 id 是 `{}`，但远程 plugin.toml 声明的是 `{}`",
            entry.id, manifest.id
        )));
    }

    let wasm_url = format!("{dir_url}/{}", manifest.wasm.trim_start_matches('/'));
    let wasm = get(&wasm_url, MAX_WASM_BYTES).await?;
    let digest = sha256_hex(&wasm);
    if !entry.sha256.is_empty() && !allow_hash_mismatch && digest != entry.sha256.to_lowercase() {
        return Err(ApiError::bad_request(format!(
            "插件 `{}` 的 wasm 摘要不匹配：索引 {}，下载到 {digest}",
            entry.id, entry.sha256
        )));
    }

    let dir =
        std::env::temp_dir().join(format!("lumen-market-{}-{}", entry.id, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| ApiError::internal(format!("创建临时目录失败：{err}")))?;
    std::fs::write(dir.join("plugin.toml"), manifest_text)
        .map_err(|err| ApiError::internal(format!("写入清单失败：{err}")))?;
    std::fs::write(dir.join(&manifest.wasm), &wasm)
        .map_err(|err| ApiError::internal(format!("写入 wasm 失败：{err}")))?;

    // 页面也要一起搬，否则装完页面 404
    for page in &manifest.pages {
        let page_url = format!("{dir_url}/{}", page.entry.trim_start_matches('/'));
        let Ok(bytes) = get(&page_url, 512 * 1024).await else {
            continue;
        };
        let target = dir.join(&page.entry);
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(target, bytes);
    }
    Ok(dir)
}

/// 远程条目的展示用 JSON（与本地仓库同形）。
///
/// `signature` 是仓库维度的签名裁决（`index.json` 的签名 + 本地信任策略），
/// 每个条目共享同一档 `trust`，但字段仍然逐条带上，前端不必回看顶层。
pub fn entry_json(
    entry: &RegistryEntry,
    installed: bool,
    compatible: bool,
    signature: &lumen_plugins::registry::SignatureVerdict,
) -> Value {
    serde_json::json!({
        "id": entry.id,
        "name": entry.name,
        "version": entry.version,
        "description": entry.description,
        "author": entry.author,
        "permissions": entry.permissions,
        // 市场只展示工具数量；工具名属于插件详情，不在这里摊开。
        "tools": entry.tools.len(),
        "pages": entry.pages,
        // `hooks` 保持字符串数组（老契约）；`hookDetails` 给「钩子 · 工具调用前（拦截）· 读…」那一行。
        "hooks": entry.hooks.iter().map(|hook| hook.name.clone()).collect::<Vec<_>>(),
        "hookDetails": entry.hooks.iter().map(|hook| hook.to_detail_json()).collect::<Vec<_>>(),
        "minLumen": entry.min_lumen,
        "sha256": entry.sha256,
        "path": entry.path,
        "installed": installed,
        "compatible": compatible,
        "signed": signature.signed,
        "trust": signature.trust_slug(),
        "trustKeyPrefix": signature.trust_key_prefix(),
    })
}

/// 清理临时目录（尽力而为）。
pub fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// 方便路由层判断版本兼容。
pub fn compatible(entry: &RegistryEntry) -> bool {
    match entry.min_lumen.as_deref() {
        Some(min) => lumen_plugins::registry::meets_min_lumen(env!("CARGO_PKG_VERSION"), min),
        None => true,
    }
}

/// 单个收藏仓库的探测结果（`GET /api/plugins/market/repos` 的条目）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketRepoProbe {
    /// 收藏时保存的原始地址（已规范化：trim、绝对路径或 http(s)）。
    pub url: String,
    /// `remote` 或 `local`，供前端选图标/文案。
    pub kind: String,
    /// 索引里的仓库名；索引读不到时退化为地址末段，保证下拉框总有可显示的名字。
    pub name: String,
    /// 索引是否真的读到了。
    pub reachable: bool,
    /// 索引里的插件数量；不可达时为 0。
    pub plugins: usize,
    /// 不可达原因（一句话）；可达时为 `null`。
    pub error: Option<String>,
}

/// 探测一个仓库的索引。失败不返回 Err，而是落成 `reachable:false` + `error`。
pub async fn probe_repo(repo: &str) -> MarketRepoProbe {
    let repo = repo.trim();
    let remote = is_remote(repo);
    let mut probe = MarketRepoProbe {
        url: repo.to_string(),
        kind: if remote { "remote" } else { "local" }.to_string(),
        name: fallback_repo_name(repo),
        reachable: false,
        plugins: 0,
        error: None,
    };

    let loaded = if remote {
        fetch_index(repo).await.map(|(_, index)| index)
    } else {
        RegistryIndex::load(Path::new(repo)).map_err(ApiError::from)
    };

    match loaded {
        Ok(index) => {
            if !index.name.trim().is_empty() {
                probe.name = index.name.trim().to_string();
            }
            probe.plugins = index.plugins.len();
            probe.reachable = true;
        }
        Err(err) => probe.error = Some(format!("读取仓库索引失败：{}", err.err)),
    }
    probe
}

/// 并发探测多个仓库（最多 4 个并发），结果顺序与输入一致。
pub async fn probe_repos(repos: &[String]) -> Vec<MarketRepoProbe> {
    use futures_util::stream::StreamExt;

    futures_util::stream::iter(repos.iter().cloned())
        .map(|repo| async move { probe_repo(&repo).await })
        .buffered(4)
        .collect()
        .await
}

/// 索引读不到时的仓库显示名：本地取目录名，远程取 URL 末段。
fn fallback_repo_name(repo: &str) -> String {
    if is_remote(repo) {
        let without_fragment = repo.split(['?', '#']).next().unwrap_or(repo);
        without_fragment
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(repo)
            .to_string()
    } else {
        let trimmed = repo.trim_end_matches('/');
        Path::new(trimmed)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(trimmed)
            .to_string()
    }
}
