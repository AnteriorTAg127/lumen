//! 上下文管理工具：查看占用、压缩、解压与检索已折叠的上下文块。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::Result;
use serde_json::{json, Value};

use crate::{
    arg_i64, arg_str, integer_prop, object_schema, require_str, string_prop, ContextOps, Tool,
    ToolContext, ToolOutput, ToolRegistry,
};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(ContextStatus));
    reg.register(Arc::new(ContextCompress));
    reg.register(Arc::new(ContextDecompress));
    reg.register(Arc::new(ContextSearch));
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

fn resolve_ops(ctx: &ToolContext) -> Option<&Arc<dyn ContextOps>> {
    ctx.context_ops.as_ref()
}

async fn pretty(value: Value) -> Result<ToolOutput> {
    let text = serde_json::to_string_pretty(&value)?;
    Ok(ToolOutput::ok(text).with_display(value))
}

fn optional_usize(args: &Value, keys: &[&str]) -> Option<usize> {
    for key in keys {
        if let Some(value) = args.get(*key) {
            if let Some(n) = value.as_u64() {
                return Some(n as usize);
            }
            if let Some(s) = value.as_str() {
                if let Ok(n) = s.trim().parse::<usize>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

struct ContextStatus;

#[async_trait]
impl Tool for ContextStatus {
    fn spec(&self) -> ToolSpec {
        spec(
            "context_status",
            "查看当前上下文占用情况：已用 token、窗口大小、占用比例、已折叠块与可压缩区间。\n\
             什么时候用：回答“上下文还剩多少”、判断是否需要压缩，或压缩前后确认效果时。",
            object_schema(json!({}), &[]),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, _args: Value) -> Result<ToolOutput> {
        let Some(ops) = resolve_ops(ctx) else {
            return Ok(ToolOutput::err("上下文管理不可用"));
        };
        pretty(ops.status().await?).await
    }
}

struct ContextCompress;

#[async_trait]
impl Tool for ContextCompress {
    fn spec(&self) -> ToolSpec {
        spec(
            "context_compress",
            "把较早的消息折叠成摘要块，释放上下文窗口；最近的消息会保留原文。\n\
             什么时候用：上下文接近上限、对话很长且早期内容不再需要逐字保留，或用户明确要求压缩时。\n\
             focus 用来提示摘要应重点保留什么；keep_recent 指定保留最近多少条消息。",
            object_schema(
                json!({
                    "focus": string_prop("可选：摘要重点，例如“保留所有文件路径与待办”"),
                    "keep_recent": integer_prop("可选：保留最近多少条消息不折叠；缺省用设置里的 compact_keep_recent"),
                }),
                &[],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let Some(ops) = resolve_ops(ctx) else {
            return Ok(ToolOutput::err("上下文管理不可用"));
        };
        let focus = arg_str(&args, &["focus", "hint"]);
        let keep_recent = optional_usize(&args, &["keep_recent", "keepRecent"]).map(|n| n.min(500));
        pretty(ops.compress(focus, keep_recent).await?).await
    }
}

struct ContextDecompress;

#[async_trait]
impl Tool for ContextDecompress {
    fn spec(&self) -> ToolSpec {
        spec(
            "context_decompress",
            "还原一个已压缩的上下文块，把原始消息重新放回上下文。\n\
             什么时候用：摘要不够用、需要某个块里的精确原文（代码、数字、路径），或用户要求展开 bNNN 时。\n\
             注意：还原会重新占用大量 token，确认必要再调用。",
            object_schema(
                json!({
                    "block_ref": string_prop("上下文块引用，形如 b1、b2（来自 context_status 或压缩结果）"),
                }),
                &["block_ref"],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let Some(ops) = resolve_ops(ctx) else {
            return Ok(ToolOutput::err("上下文管理不可用"));
        };
        let block_ref = require_str(&args, &["block_ref", "blockRef", "block"])?;
        pretty(ops.decompress(block_ref.trim().to_string()).await?).await
    }
}

struct ContextSearch;

#[async_trait]
impl Tool for ContextSearch {
    fn spec(&self) -> ToolSpec {
        spec(
            "context_search",
            "在已压缩的上下文块摘要中按关键词检索，用于定位应该展开哪个块。\n\
             什么时候用：记得早期聊过某件事但原文已被折叠，需要先找到对应的 bNNN 再决定是否 decompress 时。",
            object_schema(
                json!({
                    "query": string_prop("检索关键词"),
                    "limit": integer_prop("最多返回条数，默认 8"),
                }),
                &["query"],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let Some(ops) = resolve_ops(ctx) else {
            return Ok(ToolOutput::err("上下文管理不可用"));
        };
        let query = require_str(&args, &["query", "q"])?;
        let limit = arg_i64(&args, &["limit"], 8).clamp(1, 50) as usize;
        pretty(ops.search(query, limit).await?).await
    }
}
