//! Anthropic Messages API 适配器。
//!
//! 关键点：
//! - `system` 是顶层字段，用 `cache_control: ephemeral` 在稳定前缀末尾打断点；
//! - 工具结果必须放进 user 消息的 `tool_result` 块；
//! - 思维链增量是 `thinking_delta`；
//! - `message_start` / `message_delta` 里带完整 usage（含缓存命中与写入）。

use std::collections::BTreeMap;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use lumen_core::error::FailureKind;
use lumen_core::models::{ContentPart, Role, Usage};
use lumen_core::Result;
use serde_json::{json, Value};

use crate::util::{
    apply_headers, ensure_ok, finish_usage, http_client, parse_stream_event, send_with_deadline,
    split_data_url, stream_failure, stream_read_failure, token_count, trim_base, truncate,
    valid_tool_args,
};
use crate::{ChatRequest, StreamEvent};

const ANTHROPIC_VERSION: &str = "2023-06-01";

pub fn stream(req: ChatRequest) -> impl futures_util::Stream<Item = Result<StreamEvent>> + Send {
    async_stream::stream! {
        let model = &req.model;
        let provider = &req.provider.id;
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

        let mut resp = match send_with_deadline(rb, provider, &model.id).await {
            Ok(r) => r,
            Err(e) => {
                yield Err(e);
                return;
            }
        };
        if let Err(err) = ensure_ok(&mut resp, provider, &model.id).await {
            yield Err(err);
            return;
        }

        let mut stream = resp.bytes_stream().eventsource();
        let mut usage = Usage::default();
        let mut finish: Option<String> = None;
        let mut input_tokens = 0u32;
        let mut saw_stop = false;
        let mut tool_args = BTreeMap::<usize, String>::new();

        while let Some(item) = stream.next().await {
            let event = match item {
                Ok(e) => e,
                Err(e) => {
                    yield Err(stream_read_failure(&e, provider, &model.id));
                    return;
                }
            };
            if event.data.trim().is_empty() && event.event != "error" {
                continue;
            }
            let v = match parse_stream_event(&event, provider, &model.id) {
                Ok(v) => v,
                Err(err) => {
                    yield Err(err);
                    return;
                }
            };
            let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "message_stop" {
                saw_stop = true;
                break;
            }
            let reported_usage = match kind {
                "message_start" => &v["message"]["usage"],
                "message_delta" => &v["usage"],
                _ => &Value::Null,
            };
            if reported_usage.is_object() {
                update_usage(&mut usage, &mut input_tokens, reported_usage);
                finish_usage(&mut usage, None, model);
                yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            }
            match kind {
                "content_block_start" => {
                    let index = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let block = v.get("content_block").cloned().unwrap_or(Value::Null);
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        let input = &block["input"];
                        if !input.is_null() && !input.is_object() {
                            yield Err(stream_failure(FailureKind::Protocol, "Anthropic 工具参数不是 JSON 对象", provider, &model.id));
                            return;
                        }
                        tool_args.entry(index).or_default();
                        yield Ok(StreamEvent::ToolCallStart {
                            index,
                            id: block.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            name: block.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        });
                        if input.as_object().is_some_and(|obj| !obj.is_empty()) {
                            let delta = input.to_string();
                            tool_args.insert(index, delta.clone());
                            yield Ok(StreamEvent::ToolCallArgs { index, delta });
                        }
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
                                    tool_args.entry(index).or_default().push_str(part);
                                    yield Ok(StreamEvent::ToolCallArgs {
                                        index,
                                        delta: part.to_string(),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "message_delta" => {
                    if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                        if reason == "error" {
                            yield Err(stream_failure(FailureKind::Unknown, "Anthropic stop_reason=error", provider, &model.id));
                            return;
                        }
                        finish = Some(map_stop_reason(reason));
                    }
                }
                _ => {}
            }
        }

        if !saw_stop {
            yield Err(stream_failure(FailureKind::StreamBroken, "缺少 message_stop", provider, &model.id));
            return;
        }
        if tool_args.values().any(|args| !valid_tool_args(args)) {
            yield Err(stream_failure(FailureKind::Protocol, "Anthropic 工具参数不是有效的 JSON 对象", provider, &model.id));
            return;
        }
        finish_usage(&mut usage, None, model);
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish {
            reason: finish.unwrap_or_else(|| "stop".to_string()),
        });
    }
}

fn update_usage(usage: &mut Usage, input_tokens: &mut u32, u: &Value) {
    if let Some(count) = token_count(&u["input_tokens"]) {
        *input_tokens = count;
    }
    if let Some(count) = token_count(&u["cache_read_input_tokens"]) {
        usage.cached_tokens = count;
    }
    if let Some(count) = token_count(&u["cache_creation_input_tokens"]) {
        usage.cache_write_tokens = count;
    }
    usage.prompt_tokens = input_tokens
        .saturating_add(usage.cached_tokens)
        .saturating_add(usage.cache_write_tokens);
    if let Some(count) = token_count(&u["output_tokens"]) {
        // Anthropic 只提供含推理的累计输出，不逐帧求和。
        usage.completion_tokens = count;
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

    if req.enable_cache {
        // 滚动断点：打在「上一条消息」的末尾，下一轮之前的内容全部命中缓存，
        // 只有本轮新增的尾部需要重算。
        add_rolling_breakpoint(&mut messages);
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

/// 把缓存断点打在倒数第二条消息的最后一个可缓存块上（三断点策略的第三个）。
fn add_rolling_breakpoint(messages: &mut [Value]) {
    let Some(index) = messages.len().checked_sub(2) else {
        return;
    };
    let Some(blocks) = messages[index]
        .get_mut("content")
        .and_then(|content| content.as_array_mut())
    else {
        return;
    };
    for block in blocks.iter_mut().rev() {
        let kind = block
            .get("type")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if matches!(kind, "text" | "tool_result" | "tool_use" | "image") {
            block["cache_control"] = json!({ "type": "ephemeral" });
            return;
        }
    }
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
