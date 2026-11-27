//! 文件上传与下载：落盘到 `config.files_dir()`，id 即磁盘文件名。

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use axum::Router;
use lumen_core::ids::prefixed;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 单文件上限 64 MiB（内存里过一遍，够用且不会把进程撑爆）。
const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/files", post(upload))
        .route("/files/{id}", get(download))
        // axum 默认请求体上限 2 MiB，会把稍大的附件挡在 413/400；
        // 这里按单文件上限放宽（multipart 有边界开销，留 1 MiB 余量）。
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES + 1024 * 1024))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileQuery {
    /// `true` 时加 `Content-Disposition: attachment`。
    #[serde(default)]
    pub download: Option<bool>,
}

async fn upload(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let dir = state.config.files_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(ApiError::from)?;

    let Some(field) = multipart.next_field().await.map_err(ApiError::from)? else {
        return Err(ApiError::bad_request(
            "请求里没有文件字段（multipart/form-data）",
        ));
    };
    let original_name = field
        .file_name()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "upload.bin".to_string());
    let declared_mime = field
        .content_type()
        .map(|mime| mime.to_string())
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let data = field.bytes().await.map_err(ApiError::from)?;
    if data.is_empty() {
        return Err(ApiError::bad_request("上传内容为空"));
    }
    if data.len() > MAX_UPLOAD_BYTES {
        return Err(ApiError::bad_request(format!(
            "文件太大：{} 字节，上限 {} 字节",
            data.len(),
            MAX_UPLOAD_BYTES
        )));
    }

    let ext = safe_extension(&original_name);
    let id = format!("{}{}", prefixed("f"), ext);
    let target = dir.join(&id);
    tokio::fs::write(&target, &data)
        .await
        .map_err(ApiError::from)?;

    let mime = if declared_mime == "application/octet-stream" {
        guess_mime(&target)
    } else {
        declared_mime
    };

    Ok(Json(json!({
    "id": id,
    "name": original_name,
    "size": data.len(),
    "mime": mime,
    "url": format!("/api/files/{id}")
    })))
}

async fn download(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> ApiResult<Response> {
    let id = id.trim();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(ApiError::bad_request("非法的文件 id"));
    }
    let path = state.config.files_dir().join(id);
    if !path.is_file() {
        return Err(ApiError::not_found(format!("文件 {id}")));
    }
    let bytes = tokio::fs::read(&path).await.map_err(ApiError::from)?;
    let mime = guess_mime(&path);

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    let disposition = if query.download.unwrap_or(false) {
        format!("attachment; filename=\"{}\"", display_name(id))
    } else {
        format!("inline; filename=\"{}\"", display_name(id))
    };
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    // 上传内容按 id 寻址、不可变，可以长缓存。
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}

fn display_name(id: &str) -> String {
    id.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
        .collect()
}

fn guess_mime(path: &FsPath) -> String {
    mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_string()
}

fn safe_extension(name: &str) -> String {
    let ext = PathBuf::from(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if ext.is_empty() || ext.len() > 12 || !ext.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        String::new()
    } else {
        format!(".{ext}")
    }
}
