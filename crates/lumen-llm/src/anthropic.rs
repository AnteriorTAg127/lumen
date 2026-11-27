//! Anthropic Messages API 适配器。
//!
//! 关键点：
//! - `system` 是顶层字段，用 `cache_control: ephemeral` 在稳定前缀末尾打断点；
//! - 工具结果必须放进 user 消息的 `tool_result` 块；
//! - 思维链增量是 `thinking_delta`；
//! - `message_start` / `message_delta` 里带完整 usage（含缓存命中与写入）。

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use lumen_core::models::{ContentPart, Role, Usage};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::util::{apply_headers, ensure_ok, http_client, split_data_url, trim_base, truncate};
use crate::{ChatRequest, StreamEvent};

const ANTHROPIC_VERSION: &str = "2023-06-01";

pub fn stream(req: ChatRequest) -> impl futures_util::Stream<Item = Result<StreamEvent>> + Send {
    async_stream::stream! {
        let model = req.model.clone();
        let base = if req.provider.base_url.trim().is_empty() {
            crate::util::default_base_url(req.provider.kind).to_string()
        } else {
            trim_base(&req.provider.base_url)
        };
        let url = if base.ends_with("/messages") {
            base.clone()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };

        let body = build_body(&req);
        let mut rb = http_client()
            .post(&url)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("accept", "text/event-stream")
            .json(&body);
        if let Some(key) = req.provider.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            rb = rb.header("x-api-key", key.trim());
        }
        rb = apply_headers(rb, &req.provider);

        let resp = match rb.send().await {
            Ok(r) => r,
            Err(e) => {
                yield Err(Error::provider(format!("连接 {} 失败: {e}", req.provider.name)));
                return;
            }
        };
        let resp = match ensure_ok(resp, &req.provider.name).await {
            Ok(r) => r,
            Err(e) => {
                yield Err(e);
                return;
            }
        };

        let mut stream = resp.bytes_stream().eventsource();
        let mut usage = Usage::default();
        let mut finish: Option<String> = None;
        let mut tool_index: Option<usize> = None;

        while let Some(item) = stream.next().await {
            let event = match item {
                Ok(e) => e,
                Err(e) => {
                    yield Err(Error::provider(format!("流式读取失败: {e}")));
                    return;
                }
            };
            let data = event.data.trim();
            if data.is_empty() {
                continue;
            }
            let v: Value = match serde_json::from_str(data) {
                Ok(v) => v,
                Err(_) => continue,
            };
            match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "message_start" => {
                    if let Some(u) = v.get("message").and_then(|m| m.get("usage")) {
                        usage.prompt_tokens = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                        usage.cached_tokens = u
                            .get("cache_read_input_tokens")
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0) as u32;
                        usage.cache_write_tokens = u
                            .get("cache_creation_input_tokens")
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0) as u32;
                        usage.completion_tokens =
                            u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    }
                }
                "content_block_start" => {
                    let index = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let block = v.get("content_block").cloned().unwrap_or(Value::Null);
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        tool_index = Some(index);
                        yield Ok(StreamEvent::ToolCallStart {
                            index,
                            id: block.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            name: block.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        });
                    }
                }
                "content_block_delta" => {
                    let index = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let delta = v.get("delta").cloned().unwrap_or(Value::Null);
                    match delta.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "text_delta" => {
                            if let Some(text) = delta.get("text").and_then(|t| t.as_str()) {
                                if !text.is_empty() {
                                    yield Ok(StreamEvent::Text(text.to_string()));
                                }
                            }
                        }
                        "thinking_delta" => {
                            if let Some(text) = delta.get("thinking").and_then(|t| t.as_str()) {
                                if !text.is_empty() {
                                    yield Ok(StreamEvent::Reasoning(text.to_string()));
                                }
                            }
                        }
                        "input_json_delta" => {
                            if let Some(part) = delta.get("partial_json").and_then(|t| t.as_str()) {
                                if !part.is_empty() {
                                    yield Ok(StreamEvent::ToolCallArgs {
                                        index: tool_index.unwrap_or(index),
                                        delta: part.to_string(),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "message_delta" => {
                    if let Some(u) = v.get("usage") {
                        if let Some(out) = u.get("output_tokens").and_then(|x| x.as_u64()) {
                            usage.completion_tokens = out as u32;
                        }
                    }
                    if let Some(reason) = v.get("delta").and_then(|d| d.get("stop_reason")).and_then(|x| x.as_str()) {
                        finish = Some(map_stop_reason(reason));
                    }
                }
                "error" => {
                    let msg = v
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                        .unwrap_or("未知错误");
                    yield Err(Error::provider(format!("{}: {msg}", req.provider.name)));
                    return;
                }
                _ => {}
            }
        }

        usage.cost_usd = usage.price(&model);
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish {
            reason: finish.unwrap_or_else(|| "stop".to_string()),
        });
    }
}

fn map_stop_reason(reason: &str) -> String {
    match reason {
        "tool_use" => "tool_calls".to_string(),
        "max_tokens" => "length".to_string(),
        "refusal" => "content_filter".to_string(),
        other => other.to_string(),
    }
}

fn build_body(req: &ChatRequest) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for msg in &req.messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                let mut blocks: Vec<Value> = Vec::new();
                let text = msg.text();
                if !text.trim().is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for part in &msg.parts {
                    if let ContentPart::Image { mime, data, .. } = part {
                        let (mime, payload) = split_data_url(data, mime);
                        blocks.push(json!({
                            "type": "image",
                            "source": { "type": "base64", "media_type": mime, "data": payload }
                        }));
                    }
                }
                if blocks.is_empty() {
                    continue;
                }
                merge_push(&mut messages, "user", blocks);
            }
            Role::Assistant => {
                let mut blocks: Vec<Value> = Vec::new();
                let text = msg.text();
                let thinking = msg.reasoning();
                if !thinking.trim().is_empty() {
                    blocks.push(json!({ "type": "thinking", "thinking": thinking }));
                }
                if !text.trim().is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for tc in &msg.tool_calls {
                    let input: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": if tc.id.is_empty() { format!("toolu_{}", crate::util::rand_suffix()) } else { tc.id.clone() },
                        "name": tc.name,
                        "input": input,
                    }));
                }
                if blocks.is_empty() {
                    continue;
                }
                merge_push(&mut messages, "assistant", blocks);
            }
            Role::Tool => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "content": truncate(&msg.text(), 200_000),
                });
                merge_push(&mut messages, "user", vec![block]);
            }
        }
    }

    let mut body = json!({
        "model": req.model.id,
        "messages": messages,
        "max_tokens": req.effective_max_tokens(),
        "temperature": req.temperature,
        "top_p": req.top_p,
        "stream": true,
    });

    let system = req.system.trim();
    if !system.is_empty() {
        if req.enable_cache {
            body["system"] = json!([{
                "type": "text",
                "text": system,
                "cache_control": { "type": "ephemeral" }
            }]);
        } else {
            body["system"] = json!(system);
        }
    }

    if req.supports_tools() {
        let mut tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        if req.enable_cache {
            if let Some(last) = tools.last_mut() {
                last["cache_control"] = json!({ "type": "ephemeral" });
            }
        }
        body["tools"] = json!(tools);
    }

    body
}

/// Anthropic 要求 user/assistant 交替；把连续同角色消息的 content 块合并。
fn merge_push(messages: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(|r| r.as_str()) == Some(role) {
            if let Some(arr) = last.get_mut("content").and_then(|c| c.as_array_mut()) {
                arr.extend(blocks);
                return;
            }
        }
    }
    messages.push(json!({ "role": role, "content": blocks }));
}
