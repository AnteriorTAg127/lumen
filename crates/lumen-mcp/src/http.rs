//! Streamable HTTP：POST 上处理 JSON 与 SSE 响应。

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, OnceLock,
};

use async_trait::async_trait;
use lumen_core::{Error, Result};
use parking_lot::RwLock;
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE},
    Client, Url,
};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{watch, Notify};

use crate::{
    config::ServerConfig,
    protocol::{Notification, Request, Response, Transport, TIMEOUT},
};

const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL_VERSION: &str = "mcp-protocol-version";
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<std::result::Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(TIMEOUT)
                // MCP 的自定义请求头可能带有凭证，绝不把它们转发给重定向目标。
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(|err| Error::internal(format!("创建 MCP HTTP 客户端失败：{err}")))
}

pub(crate) struct Http {
    url: Url,
    headers: HeaderMap,
    session: RwLock<Option<HeaderValue>>,
    version: RwLock<Option<&'static str>>,
    next_id: AtomicU64,
    changed: Arc<Notify>,
    failure: watch::Sender<Option<String>>,
}

impl Http {
    pub(crate) fn new(config: &ServerConfig, changed: Arc<Notify>) -> Result<Self> {
        let raw = config
            .url
            .as_deref()
            .ok_or_else(|| Error::config("MCP 服务没有配置 HTTP URL"))?;
        Ok(Self {
            url: Url::parse(raw).map_err(|_| Error::config("MCP URL 格式不正确"))?,
            headers: config.http_headers()?,
            session: RwLock::new(None),
            version: RwLock::new(None),
            next_id: AtomicU64::new(1),
            changed,
            failure: watch::channel(None).0,
        })
    }

    pub(crate) async fn closed(&self) -> String {
        let mut failure = self.failure.subscribe();
        let reason = failure.wait_for(Option::is_some).await;
        reason
            .ok()
            .and_then(|reason| reason.clone())
            .unwrap_or_else(|| "MCP HTTP 已断开".into())
    }

    async fn post(&self, body: &impl Serialize) -> Result<reqwest::Response> {
        let mut request = client()?
            .post(self.url.clone())
            .headers(self.headers.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .json(body);
        if let Some(session) = self.session.read().clone() {
            request = request.header(SESSION_ID, session);
        }
        if let Some(version) = *self.version.read() {
            request = request.header(PROTOCOL_VERSION, version);
        }
        let response = request.send().await.map_err(|err| {
            let disconnected = err.is_connect();
            let error = http_error(err);
            if disconnected && self.version.read().is_some() {
                self.failure.send_replace(Some(error.to_string()));
            }
            error
        })?;
        if !response.status().is_success() {
            let error = Error::tool(format!("MCP HTTP 服务返回状态 {}", response.status()));
            if response.status() == reqwest::StatusCode::NOT_FOUND && self.session.read().is_some()
            {
                self.failure
                    .send_replace(Some("MCP HTTP 会话已失效（404）".into()));
            }
            return Err(error);
        }
        if let Some(session) = response.headers().get(SESSION_ID) {
            let bytes = session.as_bytes();
            if bytes.is_empty() || !bytes.iter().all(|b| (0x21..=0x7e).contains(b)) {
                return Err(Error::tool("MCP HTTP 服务返回了无效的会话 ID"));
            }
            let mut session = session.clone();
            session.set_sensitive(true);
            *self.session.write() = Some(session);
        }
        Ok(response)
    }

    fn parse_message(&self, bytes: &[u8], id: u64) -> Result<Option<Value>> {
        if let Ok(response) = serde_json::from_slice::<Response>(bytes) {
            if response.id == Some(id) {
                return response.into_result().map(Some);
            }
        } else if let Ok(notification) = serde_json::from_slice::<Notification>(bytes) {
            if notification.jsonrpc == "2.0"
                && notification.method == "notifications/tools/list_changed"
            {
                self.changed.notify_one();
            }
        }
        Ok(None)
    }

    async fn receive_sse(&self, mut response: reqwest::Response, id: u64) -> Result<Value> {
        let mut line = Vec::new();
        let mut event = Event::default();
        let mut after_cr = false;
        let mut first_line = true;
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            for &byte in &chunk {
                if std::mem::replace(&mut after_cr, byte == b'\r') && byte == b'\n' {
                    continue;
                }
                if matches!(byte, b'\r' | b'\n') {
                    let input = if std::mem::take(&mut first_line) {
                        line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line)
                    } else {
                        &line
                    };
                    if input.is_empty() {
                        if event.is_message && !event.data.is_empty() {
                            if let Some(result) = self.parse_message(&event.data, id)? {
                                return Ok(result);
                            }
                        }
                        event = Event::default();
                    } else {
                        event.feed(input)?;
                    }
                    line.clear();
                } else {
                    if line.len() >= MAX_MESSAGE_BYTES {
                        return Err(message_too_large());
                    }
                    line.push(byte);
                }
            }
        }
        Err(Error::tool("MCP SSE 流结束，未收到匹配的 JSON-RPC 响应"))
    }
}

struct Event {
    is_message: bool,
    data: Vec<u8>,
}

impl Default for Event {
    fn default() -> Self {
        Self {
            is_message: true,
            data: Vec::new(),
        }
    }
}

impl Event {
    fn feed(&mut self, line: &[u8]) -> Result<()> {
        let (field, value) = match line.iter().position(|byte| *byte == b':') {
            Some(index) => {
                let value = &line[index + 1..];
                (&line[..index], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (line, &[][..]),
        };
        match field {
            b"event" => self.is_message = value.is_empty() || value == b"message",
            b"data" => {
                if self.data.len() + value.len() >= MAX_MESSAGE_BYTES {
                    return Err(message_too_large());
                }
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
            }
            _ => {}
        }
        Ok(())
    }
}

fn message_too_large() -> Error {
    Error::tool("MCP HTTP 消息超过 8 MiB")
}

fn http_error(err: reqwest::Error) -> Error {
    Error::tool(format!("MCP HTTP 请求失败：{}", err.without_url()))
}

#[async_trait]
impl Transport for Http {
    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut response = self.post(&Request::new(id, method, params)).await?;
        let mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|header| header.to_str().ok())
            .unwrap_or("");
        let mime = mime.split(';').next().unwrap_or("").trim();
        if mime.eq_ignore_ascii_case("text/event-stream") {
            return self.receive_sse(response, id).await;
        }
        if !mime.eq_ignore_ascii_case("application/json") {
            return Err(Error::tool("MCP HTTP 响应不是 JSON 或 SSE"));
        }
        let mut buffer = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            if buffer.len() + chunk.len() > MAX_MESSAGE_BYTES {
                return Err(message_too_large());
            }
            buffer.extend_from_slice(&chunk);
        }
        self.parse_message(&buffer, id)?
            .ok_or_else(|| Error::tool("MCP HTTP 未返回匹配的 JSON-RPC 响应"))
    }

    async fn notify(&self, message: Notification) -> Result<()> {
        self.post(&message).await.map(|_| ())
    }

    fn set_protocol_version(&self, version: &'static str) {
        *self.version.write() = Some(version);
    }

    fn reset_session(&self) {
        *self.session.write() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol;
    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[tokio::test]
    async fn streamable_http_sse_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for step in 0..5 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line, "POST /mcp HTTP/1.1\r\n");
                let mut length = 0;
                let mut headers = std::collections::HashMap::new();
                loop {
                    line.clear();
                    socket.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    let (key, value) = line.split_once(':').unwrap();
                    headers.insert(key.to_ascii_lowercase(), value.trim().to_string());
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                assert_eq!(headers["accept"], "application/json, text/event-stream");
                assert_eq!(headers["x-fixture"], "expected");
                let mut body = vec![0; length];
                socket.read_exact(&mut body).await.unwrap();
                let request: Value = serde_json::from_slice(&body).unwrap();
                let id = &request["id"];
                let response = match step {
                    0 => {
                        assert_eq!(request["params"]["protocolVersion"], "2025-06-18");
                        json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"1990-01-01"}})
                    }
                    1 => {
                        assert_eq!(request["params"]["protocolVersion"], "2024-11-05");
                        assert!(!headers.contains_key(SESSION_ID));
                        json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2024-11-05"}})
                    }
                    _ => {
                        assert_eq!(headers[SESSION_ID], "fixture-session");
                        assert_eq!(headers[PROTOCOL_VERSION], "2024-11-05");
                        match step {
                            2 => {
                                assert_eq!(request["method"], "notifications/initialized");
                                assert!(request.get("id").is_none());
                                socket.get_mut().write_all(b"HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                                continue;
                            }
                            3 => {
                                assert_eq!(request["method"], "tools/list");
                                json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"ping","inputSchema":{"type":"object"}}]}})
                            }
                            _ => {
                                assert_eq!(request["method"], "tools/call");
                                json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"测试 pong"}]}})
                            }
                        }
                    }
                };
                let (kind, payload) = if step == 4 {
                    let result = &response["result"];
                    ("text/event-stream; charset=utf-8", format!(": keepalive\r\n\r\nevent: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{{}}}}\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}}\r\n\r\nevent: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{id},\r\ndata: \"result\":{result}}}\r\n\r\n"))
                } else {
                    ("application/json", response.to_string())
                };
                let header = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nMcp-Session-Id: fixture-session\r\n\r\n", payload.len());
                socket.get_mut().write_all(header.as_bytes()).await.unwrap();
                for chunk in payload.as_bytes().chunks(3) {
                    socket.get_mut().write_all(chunk).await.unwrap();
                    tokio::task::yield_now().await;
                }
            }
        });
        let config: ServerConfig =
            serde_json::from_value(json!({"url":url,"headers":{"x-fixture":"expected"}})).unwrap();
        let changed = Arc::new(Notify::new());
        let http = Http::new(&config, changed.clone()).unwrap();
        protocol::initialize(&http).await.unwrap();
        assert_eq!(
            protocol::list_tools(&http, true).await.unwrap()[0].name,
            "ping"
        );
        let result = protocol::call_tool(&http, "ping", json!({})).await.unwrap();
        assert_eq!(result.content[0]["text"], "测试 pong");
        tokio::time::timeout(std::time::Duration::from_secs(1), changed.notified())
            .await
            .unwrap();
        server.await.unwrap();
    }
}
