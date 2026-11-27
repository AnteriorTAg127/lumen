//! Google Gemini `streamGenerateContent` 适配器。

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use lumen_core::error::FailureKind;
use lumen_core::models::{ContentPart, Role, Usage};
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
        let mut call_index = 0usize;
        let mut finish = None;
        let mut candidate_tokens = 0u32;
        let mut reported_total = None;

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
            if let Some(u) = v.get("usageMetadata").filter(|v| v.is_object()) {
                update_usage(&mut usage, &mut candidate_tokens, &mut reported_total, u);
                finish_usage(&mut usage, reported_total, model);
                yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            }
            let Some(candidates) = v.get("candidates").and_then(|c| c.as_array()) else {
                continue;
            };
            let Some(cand) = candidates.first() else {
                continue;
            };
            if let Some(reason) = cand["finishReason"].as_str().filter(|v| !v.is_empty() && *v != "FINISH_REASON_UNSPECIFIED") {
                if reason.eq_ignore_ascii_case("error") {
                    yield Err(stream_failure(FailureKind::Unknown, "Gemini finishReason=ERROR", provider, &model.id));
                    return;
                }
                if matches!(reason, "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL") {
                    yield Err(stream_failure(FailureKind::Protocol, reason, provider, &model.id));
                    return;
                }
                finish = Some(match reason {
                    "STOP" => "stop".to_string(),
                    "MAX_TOKENS" => "length".to_string(),
                    "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" => "content_filter".to_string(),
                    other => other.to_lowercase(),
                });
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
                    let Some(name) = call["name"].as_str().filter(|name| !name.trim().is_empty()) else {
                        yield Err(stream_failure(FailureKind::Protocol, "Gemini 工具调用缺少函数名", provider, &model.id));
                        return;
                    };
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    if !args.is_object() {
                        yield Err(stream_failure(FailureKind::Protocol, "Gemini 工具参数不是 JSON 对象", provider, &model.id));
                        return;
                    }
                    let index = call_index;
                    call_index += 1;
                    yield Ok(StreamEvent::ToolCallStart {
                        index,
                        id: format!("gemini_call_{index}"),
                        name: name.to_owned(),
                    });
                    yield Ok(StreamEvent::ToolCallArgs {
                        index,
                        delta: args.to_string(),
                    });
                }
            }
        }

        let finish = match (finish, call_index > 0) {
            (None, false) => {
                yield Err(stream_failure(FailureKind::StreamBroken, "缺少 finishReason 或完整函数调用", provider, &model.id));
                return;
            }
            (None, true) => "tool_calls".to_owned(),
            (Some(reason), true) if reason == "stop" => "tool_calls".to_owned(),
            (Some(reason), _) => reason,
        };
        finish_usage(&mut usage, reported_total, model);
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish { reason: finish });
    }
}

fn update_usage(
    usage: &mut Usage,
    candidate_tokens: &mut u32,
    reported_total: &mut Option<u32>,
    u: &Value,
) {
    if let Some(count) = token_count(&u["promptTokenCount"]) {
        usage.prompt_tokens = count;
    }
    if let Some(count) = token_count(&u["cachedContentTokenCount"]) {
        usage.cached_tokens = count;
    }
    if let Some(count) = token_count(&u["candidatesTokenCount"]) {
        *candidate_tokens = count;
    }
    if let Some(count) = token_count(&u["thoughtsTokenCount"]) {
        usage.reasoning_tokens = count;
    }
    usage.completion_tokens = candidate_tokens.saturating_add(usage.reasoning_tokens);
    if let Some(total) = token_count(&u["totalTokenCount"]) {
        *reported_total = Some(total);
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
