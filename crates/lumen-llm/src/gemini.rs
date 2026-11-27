//! Google Gemini `streamGenerateContent` 适配器。

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use lumen_core::models::{ContentPart, Role, Usage};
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
        let base = base.trim_end_matches("/v1beta").trim_end_matches("/v1").to_string();
        let model_key = model.id.trim_start_matches("models/").to_string();
        let url = format!("{base}/v1beta/models/{model_key}:streamGenerateContent?alt=sse");

        let body = build_body(&req);
        let mut rb = http_client()
            .post(&url)
            .header("accept", "text/event-stream")
            .json(&body);
        if let Some(key) = req.provider.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            rb = rb.header("x-goog-api-key", key.trim());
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
        let mut call_index = 0usize;
        let mut finish = "stop".to_string();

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
            if let Some(err) = v.get("error") {
                let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("未知错误");
                yield Err(Error::provider(format!("{}: {msg}", req.provider.name)));
                return;
            }
            if let Some(u) = v.get("usageMetadata") {
                usage.prompt_tokens = u.get("promptTokenCount").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                usage.completion_tokens =
                    u.get("candidatesTokenCount").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                usage.cached_tokens = u
                    .get("cachedContentTokenCount")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0) as u32;
                usage.reasoning_tokens = u.get("thoughtsTokenCount").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                if let Some(total) = u.get("totalTokenCount").and_then(|x| x.as_u64()) {
                    usage.total_tokens = total as u32;
                }
            }
            let Some(candidates) = v.get("candidates").and_then(|c| c.as_array()) else {
                continue;
            };
            let Some(cand) = candidates.first() else {
                continue;
            };
            if let Some(reason) = cand.get("finishReason").and_then(|r| r.as_str()) {
                finish = match reason {
                    "STOP" => "stop".to_string(),
                    "MAX_TOKENS" => "length".to_string(),
                    "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" => "content_filter".to_string(),
                    other => other.to_lowercase(),
                };
            }
            let Some(parts) = cand
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
            else {
                continue;
            };
            for part in parts {
                if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        let is_thought = part.get("thought").and_then(|t| t.as_bool()).unwrap_or(false);
                        if is_thought {
                            yield Ok(StreamEvent::Reasoning(text.to_string()));
                        } else {
                            yield Ok(StreamEvent::Text(text.to_string()));
                        }
                    }
                }
                if let Some(call) = part.get("functionCall") {
                    let name = call.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    let index = call_index;
                    call_index += 1;
                    yield Ok(StreamEvent::ToolCallStart {
                        index,
                        id: format!("gemini_call_{index}"),
                        name,
                    });
                    yield Ok(StreamEvent::ToolCallArgs {
                        index,
                        delta: args.to_string(),
                    });
                    finish = "tool_calls".to_string();
                }
            }
        }

        usage.cost_usd = usage.price(&model);
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish { reason: finish });
    }
}

fn build_body(req: &ChatRequest) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    for msg in &req.messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                let mut parts: Vec<Value> = Vec::new();
                let text = msg.text();
                if !text.trim().is_empty() {
                    parts.push(json!({ "text": text }));
                }
                for part in &msg.parts {
                    if let ContentPart::Image { mime, data, .. } = part {
                        let (mime, payload) = split_data_url(data, mime);
                        parts.push(json!({ "inlineData": { "mimeType": mime, "data": payload } }));
                    }
                }
                if !parts.is_empty() {
                    merge_push(&mut contents, "user", parts);
                }
            }
            Role::Assistant => {
                let mut parts: Vec<Value> = Vec::new();
                let text = msg.text();
                if !text.trim().is_empty() {
                    parts.push(json!({ "text": text }));
                }
                for tc in &msg.tool_calls {
                    let args: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    parts.push(json!({ "functionCall": { "name": tc.name, "args": args } }));
                }
                if !parts.is_empty() {
                    merge_push(&mut contents, "model", parts);
                }
            }
            Role::Tool => {
                let name = msg.name.clone().unwrap_or_else(|| "tool".to_string());
                let response = json!({ "result": msg.text() });
                merge_push(
                    &mut contents,
                    "user",
                    vec![json!({ "functionResponse": { "name": name, "response": response } })],
                );
            }
        }
    }

    let mut body = json!({
        "contents": contents,
        "generationConfig": {
            "temperature": req.temperature,
            "topP": req.top_p,
            "maxOutputTokens": req.effective_max_tokens(),
        },
    });
    if !req.system.trim().is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": req.system }] });
    }
    if req.supports_tools() {
        body["tools"] = json!([{
            "functionDeclarations": req
                .tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }))
                .collect::<Vec<_>>()
        }]);
    }
    body
}

fn merge_push(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if let Some(last) = contents.last_mut() {
        if last.get("role").and_then(|r| r.as_str()) == Some(role) {
            if let Some(arr) = last.get_mut("parts").and_then(|p| p.as_array_mut()) {
                arr.extend(parts);
                return;
            }
        }
    }
    contents.push(json!({ "role": role, "parts": parts }));
}
