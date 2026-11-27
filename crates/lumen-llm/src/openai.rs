//! OpenAI Chat Completions 兼容协议适配器。
//!
//! 覆盖 OpenAI、Azure OpenAI（兼容路径）、DeepSeek、Moonshot、智谱、Groq、
//! OpenRouter、xAI、Together、Fireworks、Ollama、vLLM、LM Studio 等。

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use lumen_core::models::{ContentPart, Message, Role, Usage};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::util::{apply_headers, ensure_ok, http_client, split_data_url, trim_base};
use crate::{ChatRequest, StreamEvent};

pub fn stream(req: ChatRequest) -> impl futures_util::Stream<Item = Result<StreamEvent>> + Send {
    async_stream::stream! {
        let model = req.model.clone();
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
        let mut usage: Option<Usage> = None;
        let mut finish: Option<String> = None;
        let mut saw_done = false;

        while let Some(item) = stream.next().await {
            let event = match item {
                Ok(e) => e,
                Err(e) => {
                    yield Err(Error::provider(format!("流式读取失败: {e}")));
                    return;
                }
            };
            let data = event.data.trim().to_string();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                saw_done = true;
                break;
            }
            let chunk: Value = match serde_json::from_str(&data) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Some(err) = chunk.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未知错误");
                yield Err(Error::provider(format!("{}: {msg}", req.provider.name)));
                return;
            }

            if let Some(u) = chunk.get("usage").filter(|v| !v.is_null()) {
                usage = Some(parse_usage(u));
            }

            let Some(choices) = chunk.get("choices").and_then(|c| c.as_array()) else {
                continue;
            };
            let Some(choice) = choices.first() else {
                continue;
            };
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
                            yield Ok(StreamEvent::ToolCallArgs {
                                index,
                                delta: args.to_string(),
                            });
                        }
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                if !reason.is_empty() {
                    finish = Some(reason.to_string());
                }
            }
        }

        let mut usage = usage.unwrap_or_default();
        usage.cost_usd = usage.price(&model);
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish {
            reason: if finish.is_none() && !saw_done {
                "error".to_string()
            } else {
                finish.unwrap_or_else(|| "stop".to_string())
            },
        });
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

fn parse_usage(u: &Value) -> Usage {
    let prompt = u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let completion = u
        .get("completion_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let cached = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_u64())
        .or_else(|| u.get("cache_read_input_tokens").and_then(|v| v.as_u64()))
        .unwrap_or(0) as u32;
    let reasoning = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let total = u
        .get("total_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or((prompt + completion) as u64) as u32;
    Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        cached_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: reasoning,
        total_tokens: total,
        ..Default::default()
    }
}
