//! 搜索工具：跨会话检索历史消息。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::ids;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::Result;
use serde_json::{json, Value};

use crate::{
    arg_i64, integer_prop, object_schema, require_str, string_prop, Tool, ToolContext, ToolOutput,
    ToolRegistry,
};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(SessionSearch));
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

struct SessionSearch;

#[async_trait]
impl Tool for SessionSearch {
    fn spec(&self) -> ToolSpec {
        spec(
            "session_search",
            "跨会话搜索历史消息内容（包含用户与助手的文本，含已折叠消息）。\n\
             什么时候用：用户提到“之前聊过 / 上次说过”、需要找回旧会话里的结论、代码或链接时。\n\
             结果中的 mNNNNN 是会话内消息引用，可配合上下文工具继续查看。",
            object_schema(
                json!({
                    "query": string_prop("搜索关键词或短语，中文英文都可以"),
                    "limit": integer_prop("最多返回条数，默认 10"),
                }),
                &["query"],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let query = require_str(&args, &["query", "q"])?;
        let limit = arg_i64(&args, &["limit"], 10).clamp(1, 50);
        let hits = ctx.store.search_messages(&query, limit).await?;
        if hits.is_empty() {
            return Ok(ToolOutput::ok(format!("没有找到包含 `{query}` 的历史消息")));
        }
        let mut out = format!("找到 {} 条历史消息：\n", hits.len());
        for (idx, hit) in hits.iter().enumerate() {
            out.push_str(&format!(
                "{}. {} · {} · {}\n   {}\n",
                idx + 1,
                hit.session_title.trim(),
                ids::message_ref(hit.seq),
                hit.role,
                hit.snippet.trim()
            ));
        }
        Ok(ToolOutput::ok(out).with_display(json!({
            "count": hits.len(),
            "hits": hits.iter().map(|h| json!({
                "sessionId": h.session_id,
                "sessionTitle": h.session_title,
                "ref": ids::message_ref(h.seq),
                "role": h.role,
                "snippet": h.snippet,
                "createdAt": h.created_at,
            })).collect::<Vec<_>>(),
        })))
    }
}
