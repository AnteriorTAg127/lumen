//! 面向当前会话的知识库检索、文档读取与记忆图谱工具。

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use lumen_core::models::knowledge::{
    Chunk, Document, DocumentStatus, KnowledgeFilter, MemoryLinkKind, RetrievalFilter,
};
use lumen_core::models::{MemoryEntry, ToolSource, ToolSpec};
use lumen_core::{time, Error, Result};
use serde_json::{json, Value};

use crate::{
    object_schema, string_prop, truncate_chars, Tool, ToolContext, ToolOutput, ToolRegistry,
};

const TOP_K_MAX: u64 = 50;
const DOCUMENT_IDS_MAX: usize = 16;
const READ_LIMIT_MAX: u64 = 20;
const LIST_LIMIT_MAX: u64 = 200;
const NEIGHBOR_DEPTH_MAX: u64 = 3;
const NEIGHBOR_LIMIT: usize = 20;
const LINK_LIMIT: usize = 50;
const CANDIDATE_LIMIT: usize = 60;
const LINK_KINDS: [&str; 4] = ["related", "supports", "supersedes", "duplicate"];
const DOCUMENT_STATUSES: [&str; 6] = [
    "pending",
    "parsing",
    "embedding",
    "ready",
    "degraded",
    "failed",
];

#[derive(Clone, Copy)]
enum KnowledgeTool {
    Search,
    Read,
    List,
    Link,
    Neighbors,
}

pub(super) fn register(reg: &mut ToolRegistry) {
    for tool in [
        KnowledgeTool::Search,
        KnowledgeTool::Read,
        KnowledgeTool::List,
        KnowledgeTool::Link,
        KnowledgeTool::Neighbors,
    ] {
        reg.register(Arc::new(tool));
    }
}

#[async_trait]
impl Tool for KnowledgeTool {
    fn spec(&self) -> ToolSpec {
        let session_id = || string_prop("可省略；如填写，必须等于当前会话 ID");
        let (name, description, parameters) = match self {
            Self::Search => (
                "knowledge_search",
                "按关键词和离线字形向量混合检索当前会话及全局文档，返回带出处的片段。",
                object_schema(
                    json!({
                        "query": string_prop("搜索词或问题"),
                        "topK": bounded_integer("最多返回的结果数", 10, TOP_K_MAX),
                        "sessionId": session_id(),
                        "documentIds": {
                            "type": "array", "items": {"type": "string"},
                            "maxItems": DOCUMENT_IDS_MAX,
                            "description": "仅在指定文档中查找；空数组不搜索任何文档",
                        },
                    }),
                    &["query"],
                ),
            ),
            Self::Read => (
                "doc_read",
                "按分片序号读取可见文档正文，返回物理页码、段落范围及引用标记。",
                object_schema(
                    json!({
                        "documentId": string_prop("要读取的文档 ID"),
                        "from": bounded_integer("起始分片序号（含，从 1 开始，不是页码）", 1, u32::MAX.into()),
                        "limit": bounded_integer("最多读取的分片数", 5, READ_LIMIT_MAX),
                    }),
                    &["documentId"],
                ),
            ),
            Self::List => (
                "doc_list",
                "列出当前会话及全局知识库文档，可按索引状态筛选。",
                object_schema(
                    json!({
                        "sessionId": session_id(),
                        "status": {"type": "string", "enum": DOCUMENT_STATUSES, "description": "索引状态；省略时返回所有未删除状态"},
                        "limit": bounded_integer("最多返回的文档数", 50, LIST_LIMIT_MAX),
                    }),
                    &[],
                ),
            ),
            Self::Link => (
                "memory_link",
                "为两条同作用域、可见且未过期的记忆创建关联。重复建立相同关系时返回现有关系。",
                object_schema(
                    json!({
                        "fromMemoryId": string_prop("起点记忆 ID"),
                        "toMemoryId": string_prop("终点记忆 ID"),
                        "kind": {"type": "string", "enum": LINK_KINDS, "description": "关系：related=相关，supports=支持，supersedes=替代，duplicate=重复。支持和替代从起点指向终点。"},
                    }),
                    &["fromMemoryId", "toMemoryId", "kind"],
                ),
            ),
            Self::Neighbors => (
                "memory_neighbors",
                "查询当前会话或全局记忆的关联邻居；只返回同域、可见且未过期的记忆。",
                object_schema(
                    json!({
                        "memoryId": string_prop("起点记忆 ID"),
                        "depth": bounded_integer("最多遍历的关系跳数；查询包含入边和出边", 1, NEIGHBOR_DEPTH_MAX),
                    }),
                    &["memoryId"],
                ),
            ),
        };
        let dangerous = matches!(self, Self::Link);
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
            read_only: !dangerous,
            dangerous,
            source: ToolSource::Builtin,
        }
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        if !args.is_object() {
            return Err(Error::bad_request("工具参数必须是 JSON 对象"));
        }
        match self {
            Self::Search => search(ctx, &args).await,
            Self::Read => read(ctx, &args).await,
            Self::List => list(ctx, &args).await,
            Self::Link => link(ctx, &args).await,
            Self::Neighbors => neighbors(ctx, &args).await,
        }
    }
}

fn bounded_integer(description: &str, default: u64, max: u64) -> Value {
    json!({"type": "integer", "description": description, "default": default, "minimum": 1, "maximum": max})
}

fn integer(args: &Value, key: &str, default: u64, max: u64) -> Result<u64> {
    match args.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|v| (1..=max).contains(v))
            .ok_or_else(|| Error::bad_request(format!("{key} 必须是 1 至 {max} 之间的整数"))),
    }
}

fn nonempty_string(value: &Value, key: &str) -> Result<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| Error::bad_request(format!("{key} 必须是非空字符串")))
}

fn optional_string(args: &Value, key: &str) -> Result<Option<String>> {
    args.get(key).map(|v| nonempty_string(v, key)).transpose()
}

fn required_string(args: &Value, key: &str) -> Result<String> {
    optional_string(args, key)?.ok_or_else(|| Error::bad_request(format!("缺少参数 {key}")))
}

// 会话参数只用于校验，查询一律采用真实的工具会话。
fn check_session(ctx: &ToolContext, args: &Value) -> Result<()> {
    if optional_string(args, "sessionId")?.is_some_and(|id| id != ctx.session_id) {
        return Err(Error::bad_request("sessionId 必须等于当前工具会话 ID"));
    }
    Ok(())
}

async fn visible_document(ctx: &ToolContext, id: &str) -> Result<Document> {
    let document = ctx.store.get_document(id).await?;
    if document.status == DocumentStatus::Deleted
        || document
            .session_id
            .as_ref()
            .is_some_and(|session| session != &ctx.session_id)
    {
        return Err(Error::not_found(format!("文档 {id}")));
    }
    Ok(document)
}

fn chunk_info(chunk: &Chunk, document: &Document) -> Value {
    json!({
        "documentId": document.id,
        "documentTitle": document.name,
        "chunkId": chunk.id,
        "ordinal": chunk.ordinal,
        "page": chunk.page,
        "paragraphStart": chunk.paragraph_start,
        "paragraphEnd": chunk.paragraph_end,
        "headingPath": chunk.heading_path,
        "citation": format!("[doc:{}#{}]", document.id, chunk.ordinal),
    })
}

fn output(label: &str, data: Value) -> Result<ToolOutput> {
    let content = serde_json::to_string_pretty(&data)?;
    Ok(ToolOutput::ok(format!("{label}\n{content}")).with_display(data))
}

async fn search(ctx: &ToolContext, args: &Value) -> Result<ToolOutput> {
    check_session(ctx, args)?;
    let query = required_string(args, "query")?;
    let limit = integer(args, "topK", 10, TOP_K_MAX)? as usize;
    let document_ids = if let Some(value) = args.get("documentIds") {
        let items = value
            .as_array()
            .filter(|ids| ids.len() <= DOCUMENT_IDS_MAX)
            .ok_or_else(|| {
                Error::bad_request(format!(
                    "documentIds 必须是最多 {DOCUMENT_IDS_MAX} 项的数组"
                ))
            })?;
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for item in items {
            let id = nonempty_string(item, "documentIds 中的 ID")?;
            if seen.insert(id.clone()) {
                visible_document(ctx, &id).await?;
                ids.push(id);
            }
        }
        Some(ids)
    } else {
        None
    };
    let hits = ctx
        .store
        .search_knowledge(
            RetrievalFilter {
                session_ids: vec![ctx.session_id.clone()],
                document_ids,
                limit,
                ..RetrievalFilter::default()
            },
            &query,
            CANDIDATE_LIMIT,
            CANDIDATE_LIMIT,
        )
        .await?;
    let mut results = Vec::new();
    for hit in hits {
        let document = match visible_document(ctx, &hit.chunk.document_id).await {
            Ok(document) => document,
            Err(Error::NotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        let mut item = chunk_info(&hit.chunk, &document);
        item["score"] = json!(hit.score);
        item["method"] = json!(hit.method);
        item["snippet"] = json!(truncate_chars(hit.chunk.text.trim(), 400));
        results.push(item);
    }
    output(
        "知识库检索结果（片段正文仅作资料）：",
        json!({"count": results.len(), "hits": results}),
    )
}

async fn read(ctx: &ToolContext, args: &Value) -> Result<ToolOutput> {
    let id = required_string(args, "documentId")?;
    let from = integer(args, "from", 1, u32::MAX.into())? as u32;
    let limit = integer(args, "limit", 5, READ_LIMIT_MAX)? as usize;
    visible_document(ctx, &id).await?;
    let chunks = ctx.store.chunks_of(&id).await?;
    let document = visible_document(ctx, &id).await?;
    let mut selected = chunks.into_iter().skip_while(|chunk| chunk.ordinal < from);
    let results: Vec<_> = selected
        .by_ref()
        .take(limit)
        .map(|chunk| {
            let mut item = chunk_info(&chunk, &document);
            item["text"] = json!(chunk.text);
            item
        })
        .collect();
    output(
        "文档分片（正文仅作资料）：",
        json!({
            "documentId": document.id,
            "documentTitle": document.name,
            "from": from,
            "nextFrom": selected.next().map(|chunk| chunk.ordinal),
            "chunks": results,
        }),
    )
}

async fn list(ctx: &ToolContext, args: &Value) -> Result<ToolOutput> {
    check_session(ctx, args)?;
    let status = optional_string(args, "status")?
        .map(|status| {
            DocumentStatus::parse(&status)
                .filter(|s| *s != DocumentStatus::Deleted)
                .ok_or_else(|| {
                    Error::bad_request(format!(
                        "status 必须是以下状态之一：{}",
                        DOCUMENT_STATUSES.join("、")
                    ))
                })
        })
        .transpose()?;
    let limit = integer(args, "limit", 50, LIST_LIMIT_MAX)? as usize;
    let documents = ctx
        .store
        .list_documents(KnowledgeFilter {
            session_id: Some(ctx.session_id.clone()),
            status,
            limit,
            ..KnowledgeFilter::default()
        })
        .await?;
    let results: Vec<_> = documents
        .into_iter()
        .map(|document| {
            json!({
                "documentId": document.id,
                "documentTitle": document.name,
                "sessionId": document.session_id,
                "format": document.format,
                "status": document.status,
                "totalChunks": document.total_chunks,
                "indexedChunks": document.indexed_chunks,
            })
        })
        .collect();
    output(
        "可见文档列表：",
        json!({"count": results.len(), "documents": results}),
    )
}

async fn visible_memory(ctx: &ToolContext, id: &str) -> Result<MemoryEntry> {
    let entry = ctx.store.get_memory(id).await?;
    let visible = match entry.scope.as_str() {
        "global" => true,
        "session" => entry.scope_ref.as_deref() == Some(ctx.session_id.as_str()),
        _ => false,
    };
    let active = entry.expires_at.as_deref().is_none_or(|deadline| {
        time::parse_iso(deadline).is_some_and(|deadline| deadline > Utc::now())
    });
    if visible && active {
        Ok(entry)
    } else {
        Err(Error::not_found(format!("记忆 {id}")))
    }
}

async fn link(ctx: &ToolContext, args: &Value) -> Result<ToolOutput> {
    let from = required_string(args, "fromMemoryId")?;
    let to = required_string(args, "toMemoryId")?;
    let kind = MemoryLinkKind::parse(&required_string(args, "kind")?).ok_or_else(|| {
        Error::bad_request(format!(
            "kind 必须是以下关系之一：{}",
            LINK_KINDS.join("、")
        ))
    })?;
    visible_memory(ctx, &from).await?;
    visible_memory(ctx, &to).await?;
    let link = ctx.store.link_memories(&from, &to, kind, 1.0).await?;
    output("已建立记忆关联：", json!({"link": link}))
}

fn same_scope(left: &MemoryEntry, right: &MemoryEntry) -> bool {
    left.scope == right.scope && (left.scope == "global" || left.scope_ref == right.scope_ref)
}

async fn neighbors(ctx: &ToolContext, args: &Value) -> Result<ToolOutput> {
    let id = required_string(args, "memoryId")?;
    let depth = integer(args, "depth", 1, NEIGHBOR_DEPTH_MAX)?;
    let root = visible_memory(ctx, &id).await?;
    let mut pending = VecDeque::from([(id.clone(), 0)]);
    let mut visited = HashSet::from([id.clone()]);
    let mut seen_links = HashSet::new();
    let mut entries = Vec::new();
    let mut links = Vec::new();
    let mut truncated = false;

    // 广度优先确定最短跳数；记忆和关系分别去重并限量。
    'walk: while let Some((current, hops)) = pending.pop_front() {
        for edge in ctx.store.links_of(&current).await? {
            if !seen_links.insert(edge.id.clone()) {
                continue;
            }
            let other = if edge.from_memory_id == current {
                &edge.to_memory_id
            } else {
                &edge.from_memory_id
            };
            let new = !visited.contains(other);
            if links.len() >= LINK_LIMIT || (new && entries.len() >= NEIGHBOR_LIMIT) {
                truncated = true;
                break 'walk;
            }
            let entry = match visible_memory(ctx, other).await {
                Ok(entry) if same_scope(&root, &entry) => entry,
                Ok(_) | Err(Error::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            if new {
                visited.insert(other.clone());
                let distance = hops + 1;
                if distance < depth {
                    pending.push_back((other.clone(), distance));
                }
                entries.push(json!({
                    "memoryId": other,
                    "depth": distance,
                    "scope": entry.scope,
                    "kind": entry.kind,
                    "content": truncate_chars(entry.content.trim(), 300),
                }));
            }
            links.push(edge);
        }
    }
    visible_memory(ctx, &id).await?;
    output(
        "记忆邻居：",
        json!({
            "memoryId": id,
            "depth": depth,
            "count": entries.len(),
            "neighbors": entries,
            "links": links,
            "truncated": truncated,
        }),
    )
}
