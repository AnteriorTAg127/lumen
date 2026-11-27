//! 网页抓取工具：把 URL 内容取回来并尽量转成可读文本。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::{
    arg_bool, arg_i64, bool_prop, integer_prop, object_schema, require_str, string_prop, Tool,
    ToolContext, ToolOutput, ToolRegistry,
};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(WebFetch));
}

struct WebFetch;

#[async_trait]
impl Tool for WebFetch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_fetch".to_string(),
            description: "抓取一个网页或 API 的返回内容。HTML 会被转成纯文本；JSON/文本原样返回。"
                .to_string(),
            parameters: object_schema(
                json!({
                    "url": string_prop("完整 URL，必须带 http:// 或 https://"),
                    "raw": bool_prop("为 true 时保留原始 HTML，默认 false（转纯文本）"),
                    "max_chars": integer_prop("最多返回字符数，默认 16000"),
                }),
                &["url"],
            ),
            read_only: true,
            dangerous: false,
            source: ToolSource::Builtin,
        }
    }

    async fn call(&self, _ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let url = require_str(&args, &["url", "href"])?;
        let raw = arg_bool(&args, &["raw"], false);
        let max_chars =
            arg_i64(&args, &["max_chars", "maxChars"], 16_000).clamp(500, 120_000) as usize;
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(Error::bad_request("url 必须以 http:// 或 https:// 开头"));
        }

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .user_agent("lumen/0.1 (+https://github.com/lumen)")
            .redirect(reqwest::redirect::Policy::limited(8))
            .build()
            .map_err(|e| Error::internal(format!("构建 HTTP 客户端失败: {e}")))?;

        let resp = client
            .get(&url)
            .header("accept", "text/html,application/json,text/plain,*/*")
            .send()
            .await
            .map_err(|e| Error::tool(format!("请求失败: {e}")))?;

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = resp
            .text()
            .await
            .map_err(|e| Error::tool(format!("读取响应失败: {e}")))?;

        if !status.is_success() {
            return Ok(ToolOutput::err(format!(
                "HTTP {} {}\n{}",
                status.as_u16(),
                status.canonical_reason().unwrap_or(""),
                crate::truncate_chars(&body, 2000)
            ))
            .with_display(json!({ "status": status.as_u16(), "url": url })));
        }

        let is_html = content_type.contains("html")
            || body.trim_start().starts_with("<!DOCTYPE")
            || body.trim_start().starts_with("<html");
        let text = if is_html && !raw {
            html_to_text(&body)
        } else {
            body
        };
        let truncated = text.chars().count() > max_chars;
        let text = if truncated {
            crate::truncate_chars(&text, max_chars)
        } else {
            text
        };

        Ok(ToolOutput::ok(text).with_display(json!({
            "url": url,
            "status": status.as_u16(),
            "contentType": content_type,
            "html": is_html,
            "truncated": truncated,
        })))
    }
}

/// 极简 HTML → 文本：去掉脚本样式、块级标签转换行、去标签、解常见实体。
pub fn html_to_text(html: &str) -> String {
    let script =
        regex::Regex::new(r"(?is)<(script|style|noscript)[^>]*>.*?</(script|style|noscript)>")
            .unwrap();
    let no_script = script.replace_all(html, " ");
    let block = regex::Regex::new(r"(?i)</?(p|div|br|li|tr|h[1-6]|section|article|header|footer|table|ul|ol|pre|blockquote)[^>]*>").unwrap();
    let with_breaks = block.replace_all(&no_script, "\n");
    let tags = regex::Regex::new(r"(?s)<[^>]+>").unwrap();
    let stripped = tags.replace_all(&with_breaks, " ");
    let decoded = decode_entities(&stripped);
    let space = regex::Regex::new(r"[ \t\u{00a0}]+").unwrap();
    let lines = decoded
        .lines()
        .map(|l| space.replace_all(l.trim(), " ").to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>();
    // 折叠连续空行
    let mut out = String::new();
    let mut blank = 0;
    for line in lines {
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim().to_string()
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…")
        .replace("&copy;", "©")
}
