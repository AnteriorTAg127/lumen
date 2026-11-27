//! Lumen 内嵌前端静态资源。
//!
//! 构建期把 `web/dist` 整个目录嵌进二进制（`rust-embed`），运行期不依赖磁盘上的前端文件。
//! 路由约定：
//! - `GET /` → `index.html`
//! - `GET /assets/...` → 命中则原样返回（Vite 文件名带 hash，长缓存）
//! - 未命中的路径：无扩展名视为前端路由 → 回 `index.html`；有扩展名 → 404
//!   （避免把缺失的 JS/CSS 的 404 变成一段 HTML，前端会报 "Unexpected token '<'"）
//!
//! 用法（`lumen-api` 里）：
//! ```ignore
//! let app = Router::new()
//!     .nest("/api", api)
//!     .fallback_service(lumen_webui::spa_router())
//!     .with_state(state);
//! ```

use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::path::Path as FsPath;

use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct Assets;

/// 站点入口文件。
pub const INDEX_FILE: &str = "index.html";

/// Vite 默认的哈希资源目录。
const HASHED_PREFIX: &str = "assets/";

/// 判断二进制里是否嵌入了前端产物（没构建 `web/dist` 时为 false）。
pub fn has_assets() -> bool {
    Assets::get(INDEX_FILE).is_some()
}

/// 列出所有嵌入的文件（调试用）。
pub fn embedded_files() -> Vec<String> {
    Assets::iter().map(|p| p.to_string()).collect()
}

/// 把 URL 路径规范化成资源 key；含 `..` 或非法片段时返回 None。
fn normalize(raw: &str) -> Option<String> {
    let mut path = raw.trim().replace('\\', "/");
    while path.starts_with('/') {
        path.remove(0);
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Some(INDEX_FILE.to_string());
    }
    Some(parts.join("/"))
}

fn has_extension(path: &str) -> bool {
    match path.rsplit('/').next() {
        Some(name) => {
            let name = name.trim_end_matches('.');
            !name.is_empty() && name.contains('.')
        }
        None => false,
    }
}

fn cache_control(path: &str) -> &'static str {
    if path == INDEX_FILE {
        "no-cache"
    } else if path.starts_with(HASHED_PREFIX) {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    }
}

fn content_type(path: &str) -> String {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    match mime.essence_str() {
        "text/html"
        | "text/css"
        | "text/javascript"
        | "application/javascript"
        | "application/json"
        | "image/svg+xml"
        | "text/plain" => format!("{}; charset=utf-8", mime.essence_str()),
        other => other.to_string(),
    }
}

fn asset_response(path: &str, data: Vec<u8>) -> Response {
    let mut res = Response::new(Body::from(data));
    *res.status_mut() = StatusCode::OK;
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type(path))
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control(path)),
    );
    res
}

fn not_found(message: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message.to_string(),
    )
        .into_response()
}

/// 按 URL 路径返回资源（找不到时按 SPA 规则回退到 index.html）。
pub fn serve_path(raw: &str) -> Response {
    let Some(path) = normalize(raw) else {
        return not_found("非法资源路径");
    };
    if let Some(file) = Assets::get(&path) {
        return asset_response(&path, file.data.into_owned());
    }
    if has_extension(&path) {
        return not_found(&format!("资源不存在：{path}"));
    }
    // SPA 路由：无扩展名 → 交给前端 router
    match Assets::get(INDEX_FILE) {
        Some(file) => {
            let mut res = asset_response(INDEX_FILE, file.data.into_owned());
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            res
        }
        None => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><meta charset=\"utf-8\"><title>Lumen</title>\
             <p>前端资源尚未构建：请在 <code>web/</code> 目录执行 <code>pnpm install &amp;&amp; pnpm build</code>。</p>"
                .to_string(),
        )
            .into_response(),
    }
}

/// 从磁盘目录返回资源（开发时用 `--web-dir web/dist`，改前端不必重编二进制）。
///
/// 与内嵌版语义一致：带扩展名找不到就 404，无扩展名回退 index.html。
pub fn serve_dir(root: &FsPath, raw: &str) -> Response {
    let Some(path) = normalize(raw) else {
        return not_found("非法资源路径");
    };
    let root = root.to_path_buf();
    // 无扩展名视为前端路由：读不到就回退 index.html；带扩展名缺失则 404。
    if let Some(res) = read_from_dir(&root, &path, !has_extension(&path)) {
        return res;
    }
    if has_extension(&path) {
        return not_found(&format!("资源不存在：{path}"));
    }
    match read_from_dir(&root, INDEX_FILE, true) {
        Some(mut res) => {
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            res
        }
        None => not_found(&format!(
            "前端目录 {} 缺少 {}，请先执行 pnpm build",
            root.display(),
            INDEX_FILE
        )),
    }
}

fn read_from_dir(root: &FsPath, path: &str, missing_ok: bool) -> Option<Response> {
    let candidate = root.join(path);
    if !lumen_core::config::path_within(root, &candidate) {
        return Some(not_found("资源路径越界"));
    }
    match std::fs::read(&candidate) {
        Ok(data) => Some(asset_response(path, data)),
        Err(err) if missing_ok => {
            tracing::debug!(path = %candidate.display(), error = %err, "静态资源读取失败");
            None
        }
        Err(err) => Some(not_found(&format!("资源读取失败：{err}"))),
    }
}

/// `GET /` 的 handler。
pub async fn index_handler() -> Response {
    serve_path("")
}

/// `GET /{*path}` 的 handler。
pub async fn static_handler(Path(path): Path<String>) -> Response {
    serve_path(&path)
}

async fn fallback(method: Method) -> Response {
    if method == Method::GET || method == Method::HEAD {
        serve_path("")
    } else {
        (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, HeaderValue::from_static("GET, HEAD"))],
            "Method Not Allowed",
        )
            .into_response()
    }
}

/// 静态资源 + SPA 回退的路由（状态无关，可直接 `fallback_service` 进任意 Router）。
pub fn spa_router() -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/{*path}", get(static_handler))
        .fallback(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize("").as_deref(), Some("index.html"));
        assert_eq!(normalize("/").as_deref(), Some("index.html"));
        assert_eq!(
            normalize("/assets/app.js").as_deref(),
            Some("assets/app.js")
        );
        assert_eq!(normalize("//a//b.css").as_deref(), Some("a/b.css"));
        assert!(normalize("/../etc/passwd").is_none());
        assert!(normalize("/a/../../b").is_none());
    }

    #[test]
    fn detects_extensions() {
        assert!(has_extension("assets/app.4f2a.js"));
        assert!(has_extension("favicon.ico"));
        assert!(!has_extension("sessions/abc"));
        assert!(!has_extension("foo."));
    }

    #[test]
    fn cache_policy() {
        assert_eq!(cache_control("index.html"), "no-cache");
        assert!(cache_control("assets/x-1a2b3c.js").contains("immutable"));
        assert_eq!(cache_control("favicon.ico"), "public, max-age=3600");
    }

    #[test]
    fn disk_dir_serves_spa_routes_and_404s_assets() {
        let root = std::env::temp_dir().join(format!("lumen-webui-{}", crate::tests::stamp()));
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("index.html"), "<div id=\"root\"></div>").unwrap();
        std::fs::write(root.join("assets/app.js"), "console.log(1)").unwrap();

        assert_eq!(serve_dir(&root, "/").status(), StatusCode::OK);
        // 无扩展名的前端路由回退 index.html
        let spa = serve_dir(&root, "/settings");
        assert_eq!(spa.status(), StatusCode::OK);
        assert_eq!(
            spa.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
        // 存在的资源正常返回，缺失的带扩展名资源 404（不回退）
        assert_eq!(serve_dir(&root, "/assets/app.js").status(), StatusCode::OK);
        assert_eq!(
            serve_dir(&root, "/assets/nope.js").status(),
            StatusCode::NOT_FOUND
        );
        // 越界路径不可读
        assert_ne!(serve_dir(&root, "/../secret.txt").status(), StatusCode::OK);

        std::fs::remove_dir_all(&root).unwrap();
    }

    fn stamp() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    }

    #[test]
    fn index_is_embedded() {
        // 仓库里的占位 index.html 保证构建产物存在；前端代理覆盖 dist 后依然成立。
        assert!(
            has_assets(),
            "web/dist/index.html 必须存在（占位页也要保留）"
        );
    }
}
