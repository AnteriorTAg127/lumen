//! MCP 工具与 Lumen 工具注册表之间的转换。

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_tools::ToolOutput;
use serde_json::{json, Value};

use crate::protocol::{CallResult, McpTool};

const LIMIT: usize = 512 * 1024;
const TRUNCATED: &str = "\n[MCP 输出超过 512 KiB，已截断]";

fn normalize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn base_name(server: &str, tool: &str) -> String {
    format!("mcp__{}__{}", normalize(server), normalize(tool))
}

pub(crate) fn spec(server: &str, name: String, tool: McpTool) -> ToolSpec {
    ToolSpec {
        name,
        description: tool
            .description
            .unwrap_or_else(|| format!("MCP 工具 {}", tool.name)),
        parameters: tool.input_schema,
        read_only: tool.annotations.read_only_hint.unwrap_or(false),
        dangerous: tool.annotations.destructive_hint.unwrap_or(true),
        source: ToolSource::Mcp {
            server: server.into(),
            tool: tool.name,
        },
    }
}

pub(crate) async fn output(result: CallResult, files: &Path) -> ToolOutput {
    let mut text = String::new();
    let mut attachments = Vec::new();
    let mut image_budget = LIMIT;
    let mut truncated = false;
    for part in &result.content {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => append(
                &mut text,
                part.get("text").and_then(Value::as_str),
                &mut truncated,
            ),
            Some("resource") => append(
                &mut text,
                part["resource"].get("text").and_then(Value::as_str),
                &mut truncated,
            ),
            Some("image") => {
                // 同源文件下载支持内联内容，只允许栅格图像，避免服务器借 SVG 执行脚本。
                let Some(mime) = part.get("mimeType").and_then(Value::as_str) else {
                    continue;
                };
                let extension = match mime {
                    "image/png" => "png",
                    "image/jpeg" => "jpg",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    _ => continue,
                };
                let Some(encoded) = part.get("data").and_then(Value::as_str) else {
                    continue;
                };
                if encoded.len() > image_budget.div_ceil(3) * 4 || attachments.len() >= 16 {
                    truncated = true;
                    continue;
                }
                let Ok(data) = STANDARD.decode(encoded) else {
                    continue;
                };
                if data.is_empty() {
                    continue;
                }
                if data.len() > image_budget {
                    truncated = true;
                    continue;
                }
                let id = format!("f_{}.{}", uuid::Uuid::new_v4().simple(), extension);
                if tokio::fs::write(files.join(&id), &data).await.is_ok() {
                    image_budget -= data.len();
                    attachments
                        .push(json!({"id": id, "mime": mime, "url": format!("/api/files/{id}")}));
                } else {
                    append(&mut text, Some("[MCP 图片保存失败]"), &mut truncated);
                }
            }
            _ => {}
        }
    }
    if let Some(structured) = result.structured_content {
        append(&mut text, Some(&structured.to_string()), &mut truncated);
    }
    if truncated {
        let mut end = text.len().min(LIMIT - TRUNCATED.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(TRUNCATED);
    }
    let mut output = if result.is_error {
        ToolOutput::err(text)
    } else {
        ToolOutput::ok(text)
    };
    if !attachments.is_empty() {
        output = output.with_display(json!({"kind":"attachments","attachments":attachments}));
    }
    output
}

fn append(text: &mut String, part: Option<&str>, truncated: &mut bool) {
    let Some(part) = part.filter(|part| !part.is_empty()) else {
        return;
    };
    let separator = usize::from(!text.is_empty());
    let remaining = LIMIT.saturating_sub(text.len() + separator);
    let mut end = part.len().min(remaining);
    while !part.is_char_boundary(end) {
        end -= 1;
    }
    *truncated |= end < part.len();
    if end > 0 {
        if separator > 0 {
            text.push('\n');
        }
        text.push_str(&part[..end]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn maps_error_and_structured_content_and_truncates_utf8() {
        let result = CallResult {
            content: vec![json!({"type":"text","text":"失败"})],
            is_error: true,
            structured_content: Some(json!({"retry":false})),
        };
        let mapped = output(result, Path::new(".")).await;
        assert!(mapped.is_error);
        assert_eq!(mapped.content, "失败\n{\"retry\":false}");
        let result = CallResult {
            content: vec![json!({"type":"text","text":"测".repeat(LIMIT)})],
            is_error: false,
            structured_content: None,
        };
        let mapped = output(result, Path::new(".")).await;
        assert!(mapped.content.len() <= LIMIT);
        assert!(mapped.content.ends_with(TRUNCATED));
    }
}
