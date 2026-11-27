//! OpenAI Chat Completions 兼容协议适配器。
//!
//! 覆盖 OpenAI、Azure OpenAI（兼容路径）、DeepSeek、Moonshot、智谱、Groq、
//! OpenRouter、xAI、Together、Fireworks、Ollama、vLLM、LM Studio 等。

use std::collections::BTreeMap;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use lumen_core::error::FailureKind;
use lumen_core::models::{ContentPart, Message, Role, Usage};
use lumen_core::Result;
use serde_json::{json, Value};

use crate::util::{
    apply_headers, ensure_ok, finish_usage, http_client, parse_stream_event, send_with_deadline,
    split_data_url, stream_failure, stream_read_failure, token_count, trim_base,
};
use crate::{ChatRequest, StreamEvent};

pub fn stream(req: ChatRequest) -> impl futures_util::Stream<Item = Result<StreamEvent>> + Send {
    async_stream::stream! {
        let model = &req.model;
        let provider = &req.provider.id;
        let base = if req.provider.base_url.trim().is_empty() {
            crate::util::default_base_url(req.provider.kind).to_string()
        } else {
            trim_base(&req.provider.base_url)
        };
        let url = if base.ends_with("/chat/completions") {
            base.clone()
        } else if base.ends_with("/v1") || base.contains("/v1/") {
            format!("{base}/chat/completions")
        } else {
            format!("{base}/v1/chat/completions")
        };

        let body = build_body(&req);
        let mut rb = http_client().post(&url).json(&body);
        if let Some(key) = req.provider.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            rb = rb.bearer_auth(key.trim());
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
        let mut reported_total = None;
        let mut tool_args = BTreeMap::<usize, String>::new();
        let mut finish: Option<String> = None;
        let mut saw_done = false;

        while let Some(item) = stream.next().await {
            let event = match item {
                Ok(e) => e,
                Err(e) => {
                    yield Err(stream_read_failure(&e, provider, &model.id));
                    return;
                }
            };
            let data = event.data.trim();
            if data.is_empty() && event.event != "error" {
                continue;
            }
            if data == "[DONE]" && event.event != "error" {
                saw_done = true;
                break;
            }
            let chunk = match parse_stream_event(&event, provider, &model.id) {
                Ok(chunk) => chunk,
                Err(err) => {
                    yield Err(err);
                    return;
                }
            };

            if let Some(u) = chunk.get("usage").filter(|v| v.is_object()) {
                update_usage(&mut usage, &mut reported_total, u);
                finish_usage(&mut usage, reported_total, model);
                yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            }

            let Some(choices) = chunk.get("choices").and_then(|c| c.as_array()) else {
                continue;
            };
            let Some(choice) = choices.first() else {
                continue;
            };
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                if reason == "error" {
                    yield Err(stream_failure(FailureKind::Unknown, "OpenAI finish_reason=error", provider, &model.id));
                    return;
                }
                finish = Some(reason.to_owned());
            }
            let delta = choice.get("delta").cloned().unwrap_or(Value::Null);

            if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    yield Ok(StreamEvent::Text(text.to_string()));
                }
            }
            for key in ["reasoning_content", "reasoning", "thinking"] {
                if let Some(text) = delta.get(key).and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        yield Ok(StreamEvent::Reasoning(text.to_string()));
                    }
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for (pos, call) in calls.iter().enumerate() {
                    let index = call
                        .get("index")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize)
                        .unwrap_or(pos);
                    let id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name = call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let full_args = tool_args.entry(index).or_default();
                    if !id.is_empty() || !name.is_empty() {
                        yield Ok(StreamEvent::ToolCallStart {
                            index,
                            id: id.to_string(),
                            name: name.to_string(),
                        });
                    }
                    if let Some(args) = call
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(|v| v.as_str())
                    {
                        if !args.is_empty() {
                            full_args.push_str(args);
                            yield Ok(StreamEvent::ToolCallArgs {
                                index,
                                delta: args.to_string(),
                            });
                        }
                    }
                }
            }
        }

        if !saw_done && finish.is_none() {
            yield Err(stream_failure(FailureKind::StreamBroken, "缺少 [DONE] 或 finish_reason", provider, &model.id));
            return;
        }
        if tool_args.values().any(|args| !crate::util::valid_tool_args(args)) {
            yield Err(stream_failure(FailureKind::Protocol, "OpenAI 工具参数不是有效的 JSON 对象", provider, &model.id));
            return;
        }
        finish_usage(&mut usage, reported_total, model);
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish { reason: finish.unwrap_or_else(|| "stop".to_owned()) });
    }
}

fn build_body(req: &ChatRequest) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if !req.system.trim().is_empty() {
        messages.push(json!({ "role": "system", "content": req.system }));
    }
    for msg in &req.messages {
        if let Some(v) = wire_message(msg) {
            messages.push(v);
        }
    }

    let mut body = json!({
        "model": req.model.id,
        "messages": messages,
        "stream": true,
        "temperature": req.temperature,
        "top_p": req.top_p,
        "max_tokens": req.effective_max_tokens(),
    });
    if req.model.stream_usage {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if req.supports_tools() {
        body["tools"] = json!(req
            .tools
            .iter()
            .map(|t| json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
            }))
            .collect::<Vec<_>>());
        body["parallel_tool_calls"] = json!(true);
    }
    body
}

fn wire_message(msg: &Message) -> Option<Value> {
    match msg.role {
        Role::System => {
            let text = msg.text();
            if text.trim().is_empty() {
                None
            } else {
                Some(json!({ "role": "system", "content": text }))
            }
        }
        Role::User => {
            let images: Vec<&ContentPart> = msg
                .parts
                .iter()
                .filter(|p| matches!(p, ContentPart::Image { .. }))
                .collect();
            let text = msg.text();
            if images.is_empty() {
                Some(json!({ "role": "user", "content": text }))
            } else {
                let mut parts = vec![json!({ "type": "text", "text": text })];
                for img in images {
                    if let ContentPart::Image { mime, data, .. } = img {
                        let (mime, payload) = split_data_url(data, mime);
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime};base64,{payload}") }
                        }));
                    }
                }
                Some(json!({ "role": "user", "content": parts }))
            }
        }
        Role::Assistant => {
            let text = msg.text();
            let mut obj = json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { Value::String(text) } });
            if !msg.tool_calls.is_empty() {
                obj["tool_calls"] = json!(msg
                    .tool_calls
                    .iter()
                    .map(|tc| json!({
                        "id": tc.id,
                        "type": "function",
                        "function": { "name": tc.name, "arguments": if tc.arguments.is_empty() { "{}".to_string() } else { tc.arguments.clone() } }
                    }))
                    .collect::<Vec<_>>());
            }
            Some(obj)
        }
        Role::Tool => Some(json!({
            "role": "tool",
            "tool_call_id": msg.tool_call_id.clone().unwrap_or_default(),
            "content": msg.text(),
        })),
    }
}

fn update_usage(usage: &mut Usage, reported_total: &mut Option<u32>, u: &Value) {
    // 主计数已包含缓存和推理；部分帧省略的字段沿用旧快照。
    if let Some(count) = token_count(&u["prompt_tokens"]) {
        usage.prompt_tokens = count;
    }
    if let Some(count) = token_count(&u["completion_tokens"]) {
        usage.completion_tokens = count;
    }
    if let Some(count) = token_count(&u["prompt_tokens_details"]["cached_tokens"])
        .or_else(|| token_count(&u["cache_read_input_tokens"]))
    {
        usage.cached_tokens = count;
    }
    if let Some(count) = token_count(&u["completion_tokens_details"]["reasoning_tokens"]) {
        usage.reasoning_tokens = count;
    }
    if let Some(total) = token_count(&u["total_tokens"]) {
        *reported_total = Some(total);
    }
}
