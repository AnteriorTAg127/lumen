//! 知识库与语义记忆 API。

use std::{
    collections::{HashSet, VecDeque},
    path::Path as FsPath,
    sync::Arc,
};

use axum::{
    extract::{
        multipart::MultipartRejection,
        rejection::{JsonRejection, PathRejection, QueryRejection},
        DefaultBodyLimit, Multipart, Path, Query, State,
    },
    http::Uri,
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use lumen_agent::knowledge::{BytesOrPath, IngestInput};
use lumen_core::models::{knowledge::*, MemoryEntry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::teams::{body, path, query};
use crate::{
    error::{ApiError, ApiResult, IntoApi},
    state::AppState,
    util,
};

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_NEIGHBORS: usize = 200;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/documents",
            post(upload)
                .layer(DefaultBodyLimit::max(MAX_BYTES + 1024 * 1024))
                .get(list_documents),
        )
        .route("/documents/{id}", get(get_document).delete(delete_document))
        .route("/documents/{id}/chunks", get(document_chunks))
        .route("/knowledge/search", get(search))
        .route("/knowledge/stats", get(stats))
        .route("/knowledge/embed-pending", post(embed_pending))
        .route("/knowledge/cleanup", post(cleanup))
        .route("/memory/{id}/links", get(memory_links))
        .route("/memory/links", post(create_link))
        .route("/memory/links/{id}", delete(delete_link))
        .route("/memory/{id}/neighbors", get(neighbors))
}

fn bounded(value: Option<usize>, default: usize, max: usize, field: &str) -> ApiResult<usize> {
    let value = value.unwrap_or(default);
    if !(1..=max).contains(&value) {
        return Err(ApiError::bad_request(format!(
            "{field} 必须在 1 到 {max} 之间"
        )));
    }
    Ok(value)
}

async fn session_id(state: &AppState, value: Option<&str>) -> ApiResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let id = util::required(Some(value), "sessionId")?;
    state.store.get_session(&id).await.api()?;
    Ok(Some(id))
}

#[derive(Default)]
struct Upload {
    file: Option<(Option<String>, Vec<u8>)>,
    text: Option<String>,
    title: Option<String>,
    session_id: Option<String>,
    format: Option<String>,
    source_url: Option<String>,
    keep_content: Option<String>,
}

async fn upload(
    State(state): State<Arc<AppState>>,
    multipart: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Document>> {
    let mut multipart = multipart.map_err(|err| {
        ApiError::bad_request("文档上传必须使用有效的 multipart/form-data")
            .with_detail(err.body_text())
    })?;
    let mut input = Upload::default();
    let mut seen = HashSet::new();
    while let Some(field) = multipart.next_field().await? {
        let name = util::required(field.name(), "multipart 字段名")?;
        if !seen.insert(name.clone()) {
            return Err(ApiError::bad_request(format!("上传字段重复：{name}")));
        }
        if name == "file" {
            let filename = field.file_name().map(str::to_owned);
            let bytes = field.bytes().await?;
            input.file = Some((filename, bytes.to_vec()));
        } else {
            let target = match name.as_str() {
                "text" => &mut input.text,
                "title" => &mut input.title,
                "sessionId" => &mut input.session_id,
                "format" => &mut input.format,
                "sourceUrl" => &mut input.source_url,
                "keepContent" => &mut input.keep_content,
                _ => return Err(ApiError::bad_request(format!("未知的上传字段：{name}"))),
            };
            let bytes = field.bytes().await?;
            let text = String::from_utf8(bytes.to_vec())
                .map_err(|_| ApiError::bad_request(format!("上传字段 {name} 不是有效的 UTF-8")))?;
            *target = Some(text);
        }
    }
    let (filename, bytes, fallback_format) = match (input.file, input.text) {
        (Some((filename, bytes)), None) => {
            // 文件名仅作标题和格式提示，不用来读取或拼接服务端路径。
            let filename = filename
                .as_deref()
                .and_then(|name| name.rsplit(['/', '\\']).next())
                .and_then(|name| util::non_empty(Some(name.to_owned())));
            let inferred = filename
                .as_deref()
                .and_then(|name| FsPath::new(name).extension())
                .and_then(|ext| ext.to_str())
                .and_then(|ext| DocumentFormat::parse(&ext.to_ascii_lowercase()));
            (filename, bytes, inferred)
        }
        (None, Some(text)) => (None, text.into_bytes(), Some(DocumentFormat::Txt)),
        _ => return Err(ApiError::bad_request("必须且只能上传 file 或 text")),
    };
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(ApiError::bad_request("文档为空或超过 64 MiB"));
    }
    let title = util::required(input.title.as_deref().or(filename.as_deref()), "title")?;
    let format = match input.format {
        Some(format) => DocumentFormat::parse(&format.trim().to_ascii_lowercase()),
        None => fallback_format,
    }
    .ok_or_else(|| ApiError::bad_request("文档格式须为 md、txt、pdf 或 docx"))?;
    let keep_content = input
        .keep_content
        .as_deref()
        .map(str::trim)
        .unwrap_or("false")
        .parse::<bool>()
        .map_err(|_| ApiError::bad_request("keepContent 必须为 true 或 false"))?;
    let source_url = input
        .source_url
        .map(|raw| {
            let raw = util::required(Some(&raw), "sourceUrl")?;
            let url: Uri = raw
                .parse()
                .map_err(|_| ApiError::bad_request("sourceUrl 不是有效的 URL"))?;
            if !matches!(url.scheme_str(), Some("http" | "https")) || url.host().is_none() {
                return Err(ApiError::bad_request("sourceUrl 必须是绝对 HTTP(S) URL"));
            }
            Ok(raw)
        })
        .transpose()?;
    let session_id = session_id(&state, input.session_id.as_deref()).await?;
    Ok(Json(
        state
            .knowledge
            .ingest(IngestInput {
                session_id,
                title,
                format,
                bytes_or_path: BytesOrPath::Bytes(bytes),
                source_url,
                keep_content,
            })
            .await
            .api()?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListDocuments {
    session_id: Option<String>,
    include_global: Option<bool>,
    status: Option<DocumentStatus>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn list_documents(
    State(state): State<Arc<AppState>>,
    q: Result<Query<ListDocuments>, QueryRejection>,
) -> ApiResult<Json<Vec<Document>>> {
    let q = query(q)?;
    let session_id = session_id(&state, q.session_id.as_deref()).await?;
    let status = q.status;
    if status == Some(DocumentStatus::Deleted) {
        return Err(ApiError::bad_request("不能查询已删除文档"));
    }
    Ok(Json(
        state
            .store
            .list_documents(KnowledgeFilter {
                session_id,
                status,
                include_global: q.include_global.unwrap_or(true),
                limit: bounded(q.limit, 50, 200, "limit")?,
                offset: q.offset.unwrap_or(0),
                ..KnowledgeFilter::default()
            })
            .await
            .api()?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentQuery {
    session_id: Option<String>,
    from: Option<u32>,
    limit: Option<usize>,
}

async fn visible_document(
    state: &AppState,
    id: &str,
    session: Option<&str>,
) -> ApiResult<Document> {
    let doc = state.store.get_document(id).await.api()?;
    if doc.status == DocumentStatus::Deleted
        || (doc.session_id.is_some() && doc.session_id.as_deref() != session)
    {
        return Err(ApiError::not_found(format!("文档 {id}")));
    }
    Ok(doc)
}

async fn get_document(
    State(state): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<DocumentQuery>, QueryRejection>,
) -> ApiResult<Json<Document>> {
    let id = path(id)?;
    let q = query(q)?;
    let session = session_id(&state, q.session_id.as_deref()).await?;
    Ok(Json(
        visible_document(&state, &id, session.as_deref()).await?,
    ))
}

async fn delete_document(
    State(state): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<DocumentQuery>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let id = path(id)?;
    let q = query(q)?;
    let session = session_id(&state, q.session_id.as_deref()).await?;
    visible_document(&state, &id, session.as_deref()).await?;
    state.store.delete_document(&id).await.api()?;
    Ok(Json(json!({"ok": true, "deleted": id})))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocumentChunks {
    document_id: String,
    document_title: String,
    from: u32,
    next_from: Option<u32>,
    chunks: Vec<Chunk>,
}

async fn document_chunks(
    State(state): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<DocumentQuery>, QueryRejection>,
) -> ApiResult<Json<DocumentChunks>> {
    let id = path(id)?;
    let q = query(q)?;
    let session = session_id(&state, q.session_id.as_deref()).await?;
    let from = q.from.unwrap_or(1);
    if from == 0 {
        return Err(ApiError::bad_request("from 必须为正整数"));
    }
    let limit = bounded(q.limit, 5, 50, "limit")?;
    visible_document(&state, &id, session.as_deref()).await?;
    let mut selected = state
        .store
        .chunks_of(&id)
        .await
        .api()?
        .into_iter()
        .skip_while(|chunk| chunk.ordinal < from);
    let doc = visible_document(&state, &id, session.as_deref()).await?;
    let chunks = selected.by_ref().take(limit).collect();
    Ok(Json(DocumentChunks {
        document_id: doc.id,
        document_title: doc.name,
        from,
        next_from: selected.next().map(|chunk| chunk.ordinal),
        chunks,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    q: String,
    session_id: Option<String>,
    top_k: Option<usize>,
    document_ids: Option<String>,
}

async fn search(
    State(state): State<Arc<AppState>>,
    q: Result<Query<SearchQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<RetrievedChunk>>> {
    let q = query(q)?;
    let text = util::required(Some(&q.q), "q")?;
    let top_k = bounded(q.top_k, 10, 50, "topK")?;
    let session = session_id(&state, q.session_id.as_deref()).await?;
    let document_ids = if let Some(ids) = q.document_ids {
        let mut documents = Vec::new();
        if !ids.is_empty() {
            for (i, id) in ids.split(',').enumerate() {
                if i >= 16 {
                    return Err(ApiError::bad_request("documentIds 最多接收 16 个文档标识"));
                }
                let id = util::required(Some(id), "documentIds")?;
                if !documents.contains(&id) {
                    visible_document(&state, &id, session.as_deref()).await?;
                    documents.push(id);
                }
            }
        }
        if documents.is_empty() {
            return Ok(Json(Vec::new()));
        }
        Some(documents)
    } else {
        None
    };
    let filter = RetrievalFilter {
        session_ids: session.into_iter().collect(),
        document_ids,
        ..RetrievalFilter::default()
    };
    Ok(Json(
        state.knowledge.search(filter, &text, top_k).await.api()?,
    ))
}

async fn stats(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(state.knowledge.stats_async().await.api()?))
}

#[derive(Deserialize)]
struct EmbedPending {
    limit: Option<usize>,
}

async fn embed_pending(
    State(state): State<Arc<AppState>>,
    input: Result<Json<EmbedPending>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let limit = bounded(body(input)?.limit, 64, 256, "limit")?;
    Ok(Json(
        json!({"embedded": state.knowledge.embed_pending(limit).await.api()?}),
    ))
}

async fn cleanup(State(state): State<Arc<AppState>>) -> ApiResult<Json<KnowledgeJob>> {
    Ok(Json(state.knowledge.enqueue_cleanup().await.api()?))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryVisibility {
    session_id: Option<String>,
    project_ref: Option<String>,
    depth: Option<usize>,
}

impl MemoryVisibility {
    fn includes(&self, memory: &MemoryEntry, now: DateTime<Utc>) -> bool {
        let scope = match (memory.scope.as_str(), memory.scope_ref.as_ref()) {
            ("global", _) => true,
            ("session", Some(id)) => self.session_id.as_ref() == Some(id),
            ("project", Some(id)) => self.project_ref.as_ref() == Some(id),
            _ => false,
        };
        scope
            && memory.expires_at.as_deref().is_none_or(|value| {
                DateTime::parse_from_rfc3339(value).is_ok_and(|deadline| deadline > now)
            })
    }

    async fn normalize(mut self, state: &AppState) -> ApiResult<Self> {
        self.session_id = session_id(state, self.session_id.as_deref()).await?;
        self.project_ref = self
            .project_ref
            .as_deref()
            .map(|value| util::required(Some(value), "projectRef"))
            .transpose()?;
        Ok(self)
    }
}

async fn visible_memory(
    state: &AppState,
    id: &str,
    visibility: &MemoryVisibility,
    now: DateTime<Utc>,
) -> ApiResult<MemoryEntry> {
    let memory = state.store.get_memory(id).await.api()?;
    if !visibility.includes(&memory, now) {
        return Err(ApiError::not_found(format!("记忆 {id}")));
    }
    Ok(memory)
}

async fn memory_links(
    State(state): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<MemoryVisibility>, QueryRejection>,
) -> ApiResult<Json<Vec<MemoryLink>>> {
    let id = path(id)?;
    let visibility = query(q)?.normalize(&state).await?;
    visible_memory(&state, &id, &visibility, Utc::now()).await?;
    Ok(Json(state.store.links_of(&id).await.api()?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateLink {
    from_memory_id: String,
    to_memory_id: String,
    kind: MemoryLinkKind,
}

async fn create_link(
    State(state): State<Arc<AppState>>,
    q: Result<Query<MemoryVisibility>, QueryRejection>,
    input: Result<Json<CreateLink>, JsonRejection>,
) -> ApiResult<Json<MemoryLink>> {
    let input = body(input)?;
    let from = util::required(Some(&input.from_memory_id), "fromMemoryId")?;
    let to = util::required(Some(&input.to_memory_id), "toMemoryId")?;
    let visibility = query(q)?.normalize(&state).await?;
    let now = Utc::now();
    visible_memory(&state, &from, &visibility, now).await?;
    visible_memory(&state, &to, &visibility, now).await?;
    Ok(Json(
        state
            .store
            .link_memories(&from, &to, input.kind, 1.0)
            .await
            .api()?,
    ))
}

async fn delete_link(
    State(state): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<MemoryVisibility>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let id = path(id)?;
    let visibility = query(q)?.normalize(&state).await?;
    let key = id.clone();
    let now = lumen_core::time::now_iso();
    // Store 的 delete_link 不返回受影响行数，也不校验作用域。把鉴权与删除合为一条语句。
    let deleted = state.store.call(move |conn| {
        conn.execute(
            "DELETE FROM memory_links AS link WHERE id = ?1 AND EXISTS (
                SELECT 1 FROM memory_entries AS a JOIN memory_entries AS b ON b.id = link.to_memory_id
                WHERE a.id = link.from_memory_id AND a.scope = b.scope
                AND (a.scope = 'global' OR (a.scope_ref = b.scope_ref AND (
                    (a.scope = 'session' AND a.scope_ref = ?2) OR (a.scope = 'project' AND a.scope_ref = ?3)
                )))
                AND (a.expires_at IS NULL OR julianday(a.expires_at) > julianday(?4))
                AND (b.expires_at IS NULL OR julianday(b.expires_at) > julianday(?4))
            )",
            (key, visibility.session_id, visibility.project_ref, now),
        ).map_err(|_| lumen_core::Error::internal("删除记忆关系失败"))
    }).await.api()?;
    if deleted == 0 {
        return Err(ApiError::not_found(format!("记忆关系 {id}")));
    }
    Ok(Json(json!({"ok": true, "deleted": id})))
}

#[derive(Serialize)]
struct MemoryNeighbor {
    memory: MemoryEntry,
    depth: usize,
    via: MemoryLink,
}

async fn neighbors(
    State(state): State<Arc<AppState>>,
    id: Result<Path<String>, PathRejection>,
    q: Result<Query<MemoryVisibility>, QueryRejection>,
) -> ApiResult<Json<Vec<MemoryNeighbor>>> {
    let id = path(id)?;
    let visibility = query(q)?.normalize(&state).await?;
    let depth = bounded(visibility.depth, 1, 5, "depth")?;
    let now = Utc::now();
    visible_memory(&state, &id, &visibility, now).await?;
    // 广度优先、按最短路径去重；沿入边和出边发现邻居，但保留边的原方向。
    let mut seen = HashSet::from([id.clone()]);
    let mut frontier = VecDeque::from([(id, 0)]);
    let mut result = Vec::new();
    while let Some((current, level)) = frontier.pop_front() {
        for link in state.store.links_of(&current).await.api()? {
            let other = if current == link.from_memory_id {
                &link.to_memory_id
            } else {
                &link.from_memory_id
            };
            if !seen.insert(other.clone()) {
                continue;
            }
            let memory = match visible_memory(&state, other, &visibility, now).await {
                Ok(memory) => memory,
                Err(error) if error.status() == axum::http::StatusCode::NOT_FOUND => continue,
                Err(error) => return Err(error),
            };
            if level + 1 < depth {
                frontier.push_back((other.clone(), level + 1));
            }
            result.push(MemoryNeighbor {
                memory,
                depth: level + 1,
                via: link,
            });
            if result.len() == MAX_NEIGHBORS {
                return Ok(Json(result));
            }
        }
    }
    Ok(Json(result))
}
