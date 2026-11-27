//! 记忆工具：跨会话保存/检索事实、偏好、决定与洞察。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{MemoryEntry, ToolSource, ToolSpec};
use lumen_core::{ids, time, Error, Result};
use serde_json::{json, Value};

use crate::{
    arg_f64, arg_i64, arg_str, integer_prop, number_prop, object_schema, require_str, string_prop,
    truncate_chars, Tool, ToolContext, ToolOutput, ToolRegistry,
};

const KINDS: [&str; 5] = ["fact", "preference", "decision", "insight", "task"];

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(MemorySave));
    reg.register(Arc::new(MemorySearch));
    reg.register(Arc::new(MemoryList));
    reg.register(Arc::new(MemoryDelete));
}

fn spec(name: &str, description: &str, parameters: Value, read_only: bool) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        read_only,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

/// 解析 tags：支持字符串数组，也支持逗号 / 顿号分隔的字符串。
fn parse_tags(args: &Value) -> Vec<String> {
    let Some(value) = args.get("tags").or_else(|| args.get("tag")) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let tag = raw.trim();
        if !tag.is_empty() && !out.iter().any(|t| t == tag) {
            out.push(tag.to_string());
        }
    };
    match value {
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    push(s);
                }
            }
        }
        Value::String(s) => {
            for part in s.split([',', '，', '、', ';', '；']) {
                push(part);
            }
        }
        _ => {}
    }
    out.truncate(12);
    out
}

fn scope_of(entry: &MemoryEntry) -> String {
    match entry.scope.as_str() {
        "global" => "global".to_string(),
        other => other.to_string(),
    }
}

fn render_entry(prefix: &str, entry: &MemoryEntry, max_content: usize) -> String {
    let mut line = format!(
        "{prefix}[{}] {} · 重要度 {:.2} · id={}\n   {}",
        scope_of(entry),
        entry.kind,
        entry.importance,
        entry.id,
        truncate_chars(entry.content.trim(), max_content)
    );
    if !entry.tags.is_empty() {
        line.push_str(&format!("\n   标签：{}", entry.tags.join(", ")));
    }
    line
}

struct MemorySave;

#[async_trait]
impl Tool for MemorySave {
    fn spec(&self) -> ToolSpec {
        spec(
            "memory_save",
            "保存一条值得长期记住的信息（事实、用户偏好、已做的决定、洞察或待办事项）。\n\
             什么时候用：用户透露稳定的偏好/背景、明确要求记住某事、做出重要决定，或你发现以后还会用到的结论时。\n\
             相同内容会自动去重更新，不必担心重复保存。scope=session 只在本会话可见，scope=global 跨会话可见。",
            object_schema(
                json!({
                    "content": string_prop("要记住的内容，一句话写清，避免含糊"),
                    "kind": {
                        "type": "string",
                        "enum": KINDS,
                        "description": "记忆类型：fact=客观事实，preference=偏好，decision=决定，insight=洞察，task=待办事项；默认 fact",
                    },
                    "importance": number_prop("重要度 0..1，默认 0.5；越重要越容易在检索中排前"),
                    "scope": {
                        "type": "string",
                        "enum": ["session", "global"],
                        "description": "作用域：session=仅当前会话（默认），global=所有会话可见",
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "标签数组，便于检索；也接受逗号分隔字符串",
                    },
                }),
                &["content"],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let content = require_str(&args, &["content", "text"])?;
        let kind = arg_str(&args, &["kind"])
            .unwrap_or_else(|| "fact".to_string())
            .trim()
            .to_lowercase();
        if !KINDS.contains(&kind.as_str()) {
            return Err(Error::bad_request(format!(
                "kind 只能是 {} 之一，收到: {kind}",
                KINDS.join(" / ")
            )));
        }
        let importance = arg_f64(&args, &["importance"], 0.5).clamp(0.0, 1.0);
        let scope = match arg_str(&args, &["scope"]) {
            None => "session".to_string(),
            Some(s) => match s.trim().to_lowercase().as_str() {
                "session" | "会话" | "当前会话" => "session".to_string(),
                "global" | "全局" => "global".to_string(),
                other => {
                    return Err(Error::bad_request(format!(
                        "scope 只能是 session 或 global，收到: {other}"
                    )))
                }
            },
        };
        let tags = parse_tags(&args);
        let now = time::now_iso();
        let scope_ref = if scope == "session" {
            Some(ctx.session_id.clone())
        } else {
            None
        };
        let entry = MemoryEntry {
            id: ids::new_id(),
            scope: scope.clone(),
            scope_ref,
            kind: kind.clone(),
            content: content.trim().to_string(),
            tags: tags.clone(),
            importance,
            source_session_id: Some(ctx.session_id.clone()),
            source_message_id: ctx.message_id.clone(),
            hit_count: 0,
            last_hit_at: None,
            created_at: now.clone(),
            updated_at: now,
            expires_at: None,
        };
        let saved = ctx.store.upsert_memory_by_content(entry).await?;
        let mut content_out = format!(
            "已保存记忆 id={}（scope={}，kind={}，重要度 {:.2}）\n内容：{}",
            saved.id, saved.scope, saved.kind, saved.importance, saved.content
        );
        if !saved.tags.is_empty() {
            content_out.push_str(&format!("\n标签：{}", saved.tags.join(", ")));
        }
        Ok(ToolOutput::ok(content_out).with_display(serde_json::to_value(&saved)?))
    }
}

struct MemorySearch;

#[async_trait]
impl Tool for MemorySearch {
    fn spec(&self) -> ToolSpec {
        spec(
            "memory_search",
            "按关键词检索长期记忆（含当前会话记忆与 global 记忆），按相关度排序。\n\
             什么时候用：开始新任务、用户提到“之前说过 / 上次的决定”、需要回忆用户偏好或旧结论时。",
            object_schema(
                json!({
                    "query": string_prop("检索关键词，用用户原话里的关键词效果最好"),
                    "limit": integer_prop("最多返回条数，默认 8"),
                }),
                &["query"],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let query = require_str(&args, &["query", "q"])?;
        let limit = arg_i64(&args, &["limit"], 8).clamp(1, 50);
        let hits = ctx
            .store
            .search_memory(&query, Some(&ctx.session_id), true, limit)
            .await?;
        if hits.is_empty() {
            return Ok(ToolOutput::ok(format!("没有找到与 `{query}` 相关的记忆")));
        }
        let mut out = format!("找到 {} 条相关记忆：\n", hits.len());
        for (idx, hit) in hits.iter().enumerate() {
            out.push_str(&format!(
                "{}. [得分 {:.2}] {}\n",
                idx + 1,
                hit.score,
                render_entry("", &hit.entry, 300)
            ));
        }
        Ok(ToolOutput::ok(out).with_display(json!({
            "count": hits.len(),
            "hits": hits.iter().map(|h| json!({
                "id": h.entry.id,
                "score": h.score,
                "kind": h.entry.kind,
                "scope": h.entry.scope,
                "content": h.entry.content,
            })).collect::<Vec<_>>(),
        })))
    }
}

struct MemoryList;

#[async_trait]
impl Tool for MemoryList {
    fn spec(&self) -> ToolSpec {
        spec(
            "memory_list",
            "列出当前可见的记忆（global 或本会话），按重要度与更新时间排序。\n\
             什么时候用：需要盘点和清理记忆、确认某条信息是否已保存、或用户问“你记得什么”时。",
            object_schema(
                json!({
                    "limit": integer_prop("最多返回条数，默认 20"),
                    "kind": string_prop("只看某类记忆：fact / preference / decision / insight / task，缺省为全部"),
                }),
                &[],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let limit = arg_i64(&args, &["limit"], 20).clamp(1, 100);
        let kind = arg_str(&args, &["kind"]).map(|k| k.trim().to_lowercase());
        // 注意：`lumen_store::memory::MemoryFilter` 所在模块未公开导出，外部无法命名该类型，
        // 只能传入 Default 值（store 侧上限 200 条）；scope 与 kind 过滤在内存里完成。
        let all = ctx.store.list_memory(Default::default()).await?;
        let entries: Vec<MemoryEntry> = all
            .into_iter()
            .filter(|e| {
                e.scope == "global" || e.scope_ref.as_deref() == Some(ctx.session_id.as_str())
            })
            .filter(|e| kind.as_deref().map(|k| e.kind == k).unwrap_or(true))
            .take(limit as usize)
            .collect();
        if entries.is_empty() {
            let suffix = kind
                .as_deref()
                .map(|k| format!("（kind={k}）"))
                .unwrap_or_default();
            return Ok(ToolOutput::ok(format!("当前没有记忆{suffix}")));
        }
        let mut out = format!("记忆清单（{} 条）：\n", entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            out.push_str(&render_entry(&format!("{}. ", idx + 1), entry, 240));
            out.push('\n');
        }
        Ok(ToolOutput::ok(out).with_display(json!({ "count": entries.len() })))
    }
}

struct MemoryDelete;

#[async_trait]
impl Tool for MemoryDelete {
    fn spec(&self) -> ToolSpec {
        spec(
            "memory_delete",
            "按 id 删除一条记忆。\n\
             什么时候用：用户要求忘掉某事、记忆内容过时或错误、或清理重复条目时。id 可从 memory_list / memory_search 结果中获得。",
            object_schema(
                json!({
                    "id": string_prop("要删除的记忆 id"),
                }),
                &["id"],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let id = require_str(&args, &["id", "memory_id"])?;
        ctx.store.delete_memory(&id).await?;
        Ok(ToolOutput::ok(format!("已删除记忆 id={id}"))
            .with_display(json!({ "id": id, "deleted": true })))
    }
}
