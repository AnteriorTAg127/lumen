//! 记忆提取与检索。
//!
//! 每轮对话结束后，用 LLM 从「用户 + 助手」片段中抽取少量值得长期保留的事实、
//! 偏好、决定、洞见与任务，写入会话级记忆表；下一轮再由 prompt 组装取回。
//! Mock 提供商直接跳过，避免自调用。

use futures_util::StreamExt;
use lumen_core::models::{
    ContentPart, MemoryEntry, Message, ModelSpec, Provider, ProviderKind, Role,
};
use lumen_core::{ids, time, tokens, Result};
use lumen_llm::{stream_chat, ChatRequest, StreamEvent};
use lumen_store::Store;
use serde::Deserialize;

/// 记忆抽取的系统提示。
const EXTRACT_SYSTEM: &str = "\
你是一个记忆抽取器。从给定的对话片段中抽取值得跨轮次保留的记忆，输出严格 JSON 数组，不要输出任何其它文字。

每条形如：
{\"kind\":\"fact|preference|decision|insight|task\",\"content\":\"一句话中文描述\",\"importance\":0.0,\"tags\":[\"短标签\"]}

规则：
- 只抽稳定、可复用、对后续工作有用的信息；寒暄、临时状态、对本次回答的复述都不要。
- **不要记录一次性的观察**：目录当前为空、命令输出、某次查询结果、工具调用过程——这些下轮就可能失效，一律跳过。
- **不要记录助手自己的身份设定或自我介绍**（人设里已经写了）。
- 同一件事只输出一条；同义改写不要重复输出。
- fact=客观事实，preference=用户偏好，decision=已定方案，insight=结论/经验，task=待办。
- importance 取 0.0-1.0：长期偏好和关键决定高（≥0.6），一次性小事实低（<0.4 就别输出）。
- 最多 4 条；没有值得记的就输出 []。";

/// LLM 返回的单条记忆（宽松解析）。
#[derive(Debug, Clone, Deserialize)]
pub struct RawMemory {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub content: String,
    #[serde(default = "default_importance")]
    pub importance: f64,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_importance() -> f64 {
    0.5
}

/// 从一段对话片段中抽取记忆（多轮拼接后的文本），返回写入条数。
///
/// `min_importance` 用于丢弃低价值碎片（默认取设置里的 `memory_min_importance`）。
pub async fn extract_transcript(
    store: &Store,
    provider: &Provider,
    model: &ModelSpec,
    session_id: &str,
    transcript: &str,
    min_importance: f64,
) -> Result<usize> {
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return Ok(0);
    }
    let body = tokens::truncate_middle(transcript, 4000, "…");
    persist_memories(store, provider, model, session_id, &body, min_importance).await
}

/// 从单轮问答中抽取记忆（保留给测试与单轮场景）。
pub async fn extract_memories(
    store: &Store,
    provider: &Provider,
    model: &ModelSpec,
    session_id: &str,
    user_text: &str,
    assistant_text: &str,
) -> Result<usize> {
    // Mock 提供商不做自调用。
    if provider.kind == ProviderKind::Mock {
        return Ok(0);
    }
    let user_text = user_text.trim();
    let assistant_text = assistant_text.trim();
    if user_text.is_empty() && assistant_text.is_empty() {
        return Ok(0);
    }

    let body = format!(
        "【用户】\n{}\n\n【助手】\n{}",
        tokens::truncate_middle(user_text, 1200, "…"),
        tokens::truncate_middle(assistant_text, 1200, "…")
    );
    persist_memories(store, provider, model, session_id, &body, 0.0).await
}

/// 真正发请求并把结果写库。
async fn persist_memories(
    store: &Store,
    provider: &Provider,
    model: &ModelSpec,
    session_id: &str,
    body: &str,
    min_importance: f64,
) -> Result<usize> {
    let mut message = Message::new(session_id, 1, Role::User);
    message.parts.push(ContentPart::text(body.to_string()));
    message.token_estimate = message.estimate_tokens();

    let request = ChatRequest {
        provider: provider.clone(),
        model: model.clone(),
        system: EXTRACT_SYSTEM.to_string(),
        messages: vec![message],
        tools: Vec::new(),
        temperature: 0.1,
        top_p: 1.0,
        max_tokens: 800,
        enable_cache: false,
    };

    let mut stream = stream_chat(request);
    let mut raw = String::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(StreamEvent::Text(delta)) => raw.push_str(&delta),
            Ok(StreamEvent::Finish { .. }) => break,
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "记忆抽取失败，本轮跳过");
                return Ok(0);
            }
        }
    }

    let memories = parse_memories(&raw);
    if memories.is_empty() {
        return Ok(0);
    }

    let now = time::now_iso();
    let mut written = 0usize;
    for item in memories {
        let content = item.content.trim();
        if content.chars().count() < 6 {
            continue;
        }
        let importance = item.importance.clamp(0.0, 1.0);
        if importance < min_importance {
            continue;
        }
        let entry = MemoryEntry {
            id: ids::new_id(),
            scope: "session".to_string(),
            scope_ref: Some(session_id.to_string()),
            kind: normalize_kind(&item.kind),
            content: content.to_string(),
            tags: item
                .tags
                .into_iter()
                .map(|tag| tag.trim().to_string())
                .filter(|tag| !tag.is_empty())
                .take(8)
                .collect(),
            importance,
            source_session_id: Some(session_id.to_string()),
            source_message_id: None,
            hit_count: 0,
            last_hit_at: None,
            created_at: now.clone(),
            updated_at: now.clone(),
            expires_at: None,
        };
        if store.upsert_memory_by_content(entry).await.is_ok() {
            written += 1;
        }
    }
    Ok(written)
}

/// 与当前问题相关的记忆：会话记忆 + 全局记忆，按相关度排序。
pub async fn relevant_memories(
    store: &Store,
    session_id: &str,
    query: &str,
    limit: i64,
) -> Result<Vec<MemoryEntry>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let limit = limit.clamp(1, 32);
    let hits = store
        .search_memory(query, Some(session_id), true, limit)
        .await?;
    let ids: Vec<String> = hits.iter().map(|hit| hit.entry.id.clone()).collect();
    if !ids.is_empty() {
        let _ = store.touch_memory(&ids).await;
    }
    Ok(hits.into_iter().map(|hit| hit.entry).collect())
}

/// 解析 LLM 输出中的 JSON 数组；容忍 ```json 围栏与前后杂字。
pub fn parse_memories(raw: &str) -> Vec<RawMemory> {
    let text = raw.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let start = text.find('[');
    let end = text.rfind(']');
    let slice = match (start, end) {
        (Some(start), Some(end)) if end > start => &text[start..=end],
        _ => return Vec::new(),
    };
    let parsed: Vec<RawMemory> = match serde_json::from_str(slice) {
        Ok(items) => items,
        Err(err) => {
            tracing::debug!(error = %err, "记忆 JSON 解析失败");
            return Vec::new();
        }
    };
    parsed
        .into_iter()
        .filter(|item| !item.content.trim().is_empty() && valid_kind(&item.kind))
        .collect()
}

fn valid_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_lowercase().as_str(),
        "fact" | "preference" | "decision" | "insight" | "task"
    )
}

fn normalize_kind(kind: &str) -> String {
    let kind = kind.trim().to_lowercase();
    if valid_kind(&kind) {
        kind
    } else {
        "fact".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_json_array() {
        let raw = "```json\n[{\"kind\":\"preference\",\"content\":\"用户偏好中文回答\",\"importance\":0.9,\"tags\":[\"语言\"]}]\n```";
        let items = parse_memories(raw);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "preference");
        assert_eq!(items[0].content, "用户偏好中文回答");
        assert!((items[0].importance - 0.9).abs() < f64::EPSILON);
    }

    #[test]
    fn invalid_json_degrades_to_empty() {
        assert!(parse_memories("这不是 JSON").is_empty());
        assert!(parse_memories("").is_empty());
        assert!(parse_memories("[{broken").is_empty());
    }

    #[test]
    fn filters_unknown_kind_and_empty_content() {
        let raw = r#"[{"kind":"other","content":"x"},{"kind":"fact","content":"  "},{"kind":"task","content":"补测试"}]"#;
        let items = parse_memories(raw);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].content, "补测试");
    }
}
