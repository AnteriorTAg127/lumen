//! 待办工具：会话内的任务清单，供模型规划与汇报进度。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{TodoItem, TodoStatus, ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::{object_schema, string_prop, Tool, ToolContext, ToolOutput, ToolRegistry};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(TodoWrite));
    reg.register(Arc::new(TodoRead));
}

fn spec(name: &str, description: &str, parameters: Value, read_only: bool) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        read_only,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

fn parse_status(raw: Option<&str>) -> TodoStatus {
    let Some(raw) = raw else {
        return TodoStatus::Pending;
    };
    match raw.trim().to_lowercase().as_str() {
        "in_progress" | "in-progress" | "progress" | "进行中" | "进行" => {
            TodoStatus::InProgress
        }
        "completed" | "complete" | "done" | "已完成" | "完成" => TodoStatus::Completed,
        "pending" | "待办" | "未开始" | "todo" => TodoStatus::Pending,
        _ => TodoStatus::Pending,
    }
}

fn status_mark(status: TodoStatus) -> &'static str {
    match status {
        TodoStatus::Completed => "[x]",
        TodoStatus::InProgress => "[~]",
        TodoStatus::Pending => "[ ]",
    }
}

fn render_todos(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "当前没有待办".to_string();
    }
    let mut out = format!("待办清单（{} 项）：\n", items.len());
    for item in items {
        out.push_str(&format!("{} {}\n", status_mark(item.status), item.content));
    }
    let completed = items
        .iter()
        .filter(|i| i.status == TodoStatus::Completed)
        .count();
    let in_progress = items
        .iter()
        .filter(|i| i.status == TodoStatus::InProgress)
        .count();
    out.push_str(&format!(
        "\n进度：{completed}/{} 已完成，{in_progress} 项进行中",
        items.len()
    ));
    out
}

fn items_display(items: &[(String, TodoStatus)]) -> Value {
    json!({
        "items": items
            .iter()
            .map(|(content, status)| json!({ "content": content, "status": status.as_str() }))
            .collect::<Vec<_>>(),
    })
}

struct TodoWrite;

#[async_trait]
impl Tool for TodoWrite {
    fn spec(&self) -> ToolSpec {
        spec(
            "todo_write",
            "整体替换当前会话的待办清单。每次传入完整列表，而不是增量。\n\
             什么时候用：接到多步任务、需要向用户展示计划，或某一步完成/状态变化时更新清单。\n\
             状态：pending（待办）、in_progress（进行中）、completed（已完成）；同一时间尽量只保留一个进行中。",
            object_schema(
                json!({
                    "items": {
                        "type": "array",
                        "description": "完整的待办列表，按执行顺序排列",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": string_prop("待办内容"),
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed", "待办", "进行中", "已完成"],
                                    "description": "状态，默认 pending",
                                },
                            },
                            "required": ["content"],
                        },
                    },
                }),
                &["items"],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let raw_items = args
            .get("items")
            .ok_or_else(|| Error::bad_request("缺少必填参数: items"))?;
        let array = raw_items
            .as_array()
            .ok_or_else(|| Error::bad_request("items 必须是数组"))?;
        let mut items: Vec<(String, TodoStatus)> = Vec::with_capacity(array.len());
        for (idx, item) in array.iter().enumerate() {
            let (content, status_raw) = if let Some(text) = item.as_str() {
                (text.trim().to_string(), None)
            } else if let Some(obj) = item.as_object() {
                let content = obj
                    .get("content")
                    .or_else(|| obj.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let status = obj
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                (content, status)
            } else {
                return Err(Error::bad_request(format!(
                    "items[{idx}] 必须是字符串或 {{content, status}} 对象"
                )));
            };
            if content.is_empty() {
                return Err(Error::bad_request(format!("items[{idx}] 缺少 content")));
            }
            items.push((content, parse_status(status_raw.as_deref())));
        }
        if items.is_empty() {
            // 空数组表示清空清单。
            ctx.store.replace_todos(&ctx.session_id, &items).await?;
            return Ok(
                ToolOutput::ok("已清空待办（当前没有待办）").with_display(items_display(&items))
            );
        }
        let saved = ctx.store.replace_todos(&ctx.session_id, &items).await?;
        Ok(ToolOutput::ok(render_todos(&saved)).with_display(items_display(&items)))
    }
}

struct TodoRead;

#[async_trait]
impl Tool for TodoRead {
    fn spec(&self) -> ToolSpec {
        spec(
            "todo_read",
            "读取当前会话的待办清单。\n\
             什么时候用：继续之前的工作、向用户汇报进度，或不确定清单现状时。",
            object_schema(json!({}), &[]),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, _args: Value) -> Result<ToolOutput> {
        let items = ctx.store.list_todos(&ctx.session_id).await?;
        Ok(ToolOutput::ok(render_todos(&items)).with_display(json!({
            "count": items.len(),
            "items": items.iter().map(|i| json!({
                "content": i.content,
                "status": i.status.as_str(),
                "position": i.position,
            })).collect::<Vec<_>>(),
        })))
    }
}
