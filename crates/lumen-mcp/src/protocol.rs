//! MCP 的 JSON-RPC 消息及版本协商。

use std::{collections::HashSet, time::Duration};

use async_trait::async_trait;
use lumen_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const TIMEOUT: Duration = Duration::from_secs(120);
const VERSIONS: [&str; 2] = ["2025-06-18", "2024-11-05"];
const MAX_TOOLS: usize = 500;

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    pub fn new(id: u64, method: &str, params: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Notification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    pub fn new(method: &str) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResponseBody {
    Error { error: RpcError },
    Success { result: Value },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Option<u64>,
    #[serde(flatten)]
    pub body: ResponseBody,
}

impl Response {
    pub(crate) fn into_result(self) -> Result<Value> {
        if self.jsonrpc != "2.0" {
            return Err(Error::tool("MCP 响应不是 JSON-RPC 2.0"));
        }
        match self.body {
            ResponseBody::Error { error } => Err(Error::tool(format!(
                "MCP RPC 错误 {}：{}",
                error.code, error.message
            ))),
            ResponseBody::Success { result } => Ok(result),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: String,
    pub capabilities: Value,
    pub client_info: ClientInfo,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitializeResult {
    protocol_version: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotations {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: Value,
    #[serde(default)]
    pub annotations: Annotations,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolsPage {
    tools: Vec<McpTool>,
    next_cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallResult {
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
}

#[async_trait]
pub(crate) trait Transport: Send + Sync {
    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value>;
    async fn notify(&self, message: Notification) -> Result<()>;
    fn set_protocol_version(&self, _version: &'static str) {}
    fn reset_session(&self) {}
}

pub(crate) async fn initialize(transport: &dyn Transport) -> Result<()> {
    let mut failure = None;
    for requested in VERSIONS {
        let params = InitializeParams {
            protocol_version: requested.into(),
            capabilities: json!({}),
            client_info: ClientInfo {
                name: "lumen".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
        };
        let result = transport
            .request("initialize", Some(serde_json::to_value(params)?))
            .await
            .and_then(decode::<InitializeResult>)
            .and_then(|response| {
                VERSIONS
                    .into_iter()
                    .find(|version| *version == response.protocol_version)
                    .ok_or_else(|| {
                        Error::tool(format!(
                            "MCP 协议版本不受支持：{}",
                            response.protocol_version
                        ))
                    })
            });
        match result {
            Ok(version) => {
                transport.set_protocol_version(version);
                transport
                    .notify(Notification::new("notifications/initialized"))
                    .await?;
                return Ok(());
            }
            Err(err) => {
                failure = Some(err);
                transport.reset_session();
            }
        }
    }
    Err(failure.unwrap_or_else(|| Error::tool("MCP 初始化失败")))
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|err| Error::tool(format!("MCP 响应格式错误：{err}")))
}

pub(crate) async fn list_tools(transport: &dyn Transport, retry: bool) -> Result<Vec<McpTool>> {
    let mut tools = Vec::new();
    let mut params = None;
    let mut seen = HashSet::new();
    // 有些服务器会返回空页或重复游标，仍需给分页一个明确的终点。
    for _ in 0..MAX_TOOLS {
        let mut page = transport.request("tools/list", params.clone()).await;
        if retry && page.is_err() {
            page = transport.request("tools/list", params.clone()).await;
        }
        let page: ToolsPage = decode(page?)?;
        tools.extend(page.tools.into_iter().take(MAX_TOOLS - tools.len()));
        if tools.len() == MAX_TOOLS {
            return Ok(tools);
        }
        let Some(cursor) = page.next_cursor else {
            return Ok(tools);
        };
        if !seen.insert(cursor.clone()) {
            return Err(Error::tool("MCP 工具列表返回了重复游标"));
        }
        params = Some(json!({"cursor": cursor}));
    }
    Err(Error::tool("MCP 工具列表分页过多"))
}

pub(crate) async fn call_tool(
    transport: &dyn Transport,
    name: &str,
    arguments: Value,
) -> Result<CallResult> {
    if !arguments.is_object() {
        return Err(Error::bad_request("MCP 工具参数必须为 JSON 对象"));
    }
    decode(
        transport
            .request(
                "tools/call",
                Some(json!({"name":name,"arguments":arguments})),
            )
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_fields_and_errors() {
        let params = InitializeParams {
            protocol_version: VERSIONS[0].into(),
            capabilities: json!({}),
            client_info: ClientInfo {
                name: "lumen".into(),
                version: "1".into(),
            },
        };
        let request = Request::new(1, "initialize", Some(serde_json::to_value(params).unwrap()));
        let wire = serde_json::to_value(request).unwrap();
        assert_eq!(wire["jsonrpc"], "2.0");
        assert_eq!(wire["params"]["protocolVersion"], "2025-06-18");
        assert_eq!(wire["params"]["clientInfo"]["name"], "lumen");
        let notification =
            serde_json::to_value(Notification::new("notifications/initialized")).unwrap();
        assert!(notification.get("id").is_none());
        let response: Response = serde_json::from_value(
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"missing"}}),
        )
        .unwrap();
        assert!(response
            .into_result()
            .unwrap_err()
            .to_string()
            .contains("-32601"));
        let response: Response =
            serde_json::from_value(json!({"jsonrpc":"2.0","id":1,"result":null})).unwrap();
        assert!(response.into_result().unwrap().is_null());
        let output: CallResult =
            serde_json::from_value(json!({"isError":true,"structuredContent":{"x":1}})).unwrap();
        assert!(output.is_error);
        assert_eq!(output.structured_content.unwrap()["x"], 1);
    }
}
