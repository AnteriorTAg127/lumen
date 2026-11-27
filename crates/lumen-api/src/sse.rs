//! SSE 输出：把 `ChatEvent` 转成 `text/event-stream` 帧。
//!
//! 帧格式与 `lumen_core::events::SseFrame::encode` 完全一致：
//! ```text
//! event: text_delta
//! data: {"type":"textDelta",...}
//!
//! ```
//! 没有事件时每 15 秒发一次 `heartbeat`（`data: {"type":"heartbeat"}`），
//! 保证反向代理/浏览器不会因为长时间静默断开连接。

use std::convert::Infallible;
use std::time::Duration;

use axum::http::{header, HeaderName, HeaderValue};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use lumen_core::events::ChatEvent;
use tokio::sync::mpsc;

/// 心跳间隔（秒）。
pub const HEARTBEAT_SECS: u64 = 15;

/// 单条 `ChatEvent` → SSE Event。
pub fn event(ev: &ChatEvent) -> Event {
    Event::default().event(ev.name()).data(ev.to_json())
}

/// 把事件通道包装成带心跳的 SSE 流；收到终止事件（`turn_finished`）后自动结束。
pub fn stream(
    rx: mpsc::Receiver<ChatEvent>,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    async_stream::stream! {
        let mut rx = rx;
        loop {
            match tokio::time::timeout(Duration::from_secs(HEARTBEAT_SECS), rx.recv()).await {
                Ok(Some(ev)) => {
                    let terminal = ev.is_terminal();
                    yield Ok(event(&ev));
                    if terminal {
                        break;
                    }
                }
                // 发送端全部 drop：本轮结束
                Ok(None) => break,
                // 静默超时：发心跳
                Err(_) => yield Ok(event(&ChatEvent::Heartbeat)),
            }
        }
    }
}

/// 组装 SSE 响应，并关掉各级缓存/缓冲。
pub fn response(rx: mpsc::Receiver<ChatEvent>) -> Response {
    let mut res = Sse::new(stream(rx)).into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::models::ContentPart;

    #[test]
    fn sse_event_names_are_snake_case() {
        let ev = ChatEvent::TextDelta {
            message_id: "m1".into(),
            delta: "hi".into(),
        };
        assert_eq!(ev.name(), "text_delta");
    }

    #[test]
    fn payload_field_naming_is_camel_case() {
        let ev = ChatEvent::ToolFinished {
            call_id: "c1".into(),
            name: "fs_read".into(),
            content: "ok".into(),
            is_error: false,
            duration_ms: 7,
            truncated: false,
            display: None,
        };
        let json = ev.to_json();
        assert!(json.contains("\"type\":\"toolFinished\""), "{json}");
        assert!(json.contains("\"callId\""), "{json}");
        assert!(json.contains("\"isError\""), "{json}");
        assert!(json.contains("\"durationMs\""), "{json}");

        let part = ContentPart::File {
            name: "a.txt".into(),
            mime: "text/plain".into(),
            path: "/tmp/a.txt".into(),
            size: 3,
            extracted_text: Some("abc".into()),
        };
        let value = serde_json::to_string(&part).unwrap();
        assert!(value.contains("\"type\":\"file\""), "{value}");
        // 注意：ContentPart 的字段没有做 camelCase（serde 的 rename_all 只作用于变体名）
        assert!(value.contains("\"extracted_text\""), "{value}");
    }
}
