//! 简易 OpenAPI 3.1 描述（`GET /api/openapi.json`）。
//!
//! 完整字段级文档在 `docs/API.md`；这里的目的是让前端/调试工具能拿到路由清单。

use serde_json::{json, Map, Value};

use crate::VERSION;

/// (方法, 路径, 分组, 摘要, 是否 SSE)
type Route = (&'static str, &'static str, &'static str, &'static str, bool);

/// 全部路由。
pub fn routes() -> Vec<Route> {
    vec![
        (
            "GET",
            "/api/health",
            "meta",
            "健康检查（唯一无需令牌的接口）",
            false,
        ),
        ("GET", "/api/meta", "meta", "服务元信息与计数", false),
        ("GET", "/api/openapi.json", "meta", "路由表", false),
        ("GET", "/api/mcp/servers", "mcp", "列出 MCP 服务状态", false),
        (
            "POST",
            "/api/mcp/servers",
            "mcp",
            "新增或更新 MCP 服务",
            false,
        ),
        (
            "DELETE",
            "/api/mcp/servers/{name}",
            "mcp",
            "移除 MCP 服务",
            false,
        ),
        (
            "POST",
            "/api/mcp/servers/{name}/reload",
            "mcp",
            "重新连接 MCP 服务",
            false,
        ),
        (
            "GET",
            "/api/mcp/servers/{name}/tools",
            "mcp",
            "列出 MCP 服务工具",
            false,
        ),
        (
            "GET",
            "/api/mcp/config",
            "mcp",
            "读取脱敏后的 MCP 配置",
            false,
        ),
        ("PUT", "/api/mcp/config", "mcp", "整体替换 MCP 配置", false),
        ("GET", "/api/providers", "providers", "列出提供商", false),
        ("POST", "/api/providers", "providers", "新建提供商", false),
        (
            "PATCH",
            "/api/providers/{id}",
            "providers",
            "更新提供商",
            false,
        ),
        (
            "DELETE",
            "/api/providers/{id}",
            "providers",
            "删除提供商",
            false,
        ),
        (
            "POST",
            "/api/providers/{id}/test",
            "providers",
            "连通性测试",
            false,
        ),
        ("GET", "/api/models", "providers", "扁平化模型列表", false),
        ("GET", "/api/personas", "personas", "列出人设", false),
        ("POST", "/api/personas", "personas", "新建人设", false),
        ("PATCH", "/api/personas/{id}", "personas", "更新人设", false),
        (
            "DELETE",
            "/api/personas/{id}",
            "personas",
            "删除人设",
            false,
        ),
        (
            "POST",
            "/api/personas/{id}/default",
            "personas",
            "设为默认人设",
            false,
        ),
        ("GET", "/api/sessions", "sessions", "会话列表", false),
        ("POST", "/api/sessions", "sessions", "新建会话", false),
        ("GET", "/api/sessions/{id}", "sessions", "会话详情", false),
        ("PATCH", "/api/sessions/{id}", "sessions", "更新会话", false),
        (
            "DELETE",
            "/api/sessions/{id}",
            "sessions",
            "删除会话",
            false,
        ),
        (
            "POST",
            "/api/sessions/{id}/fork",
            "sessions",
            "分叉会话",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/messages",
            "messages",
            "消息列表",
            false,
        ),
        (
            "POST",
            "/api/sessions/{id}/messages",
            "messages",
            "发消息（SSE 流）",
            true,
        ),
        (
            "DELETE",
            "/api/sessions/{id}/messages/{message_id}",
            "messages",
            "删除该消息及其之后",
            false,
        ),
        (
            "POST",
            "/api/sessions/{id}/regenerate",
            "messages",
            "重新生成（SSE 流）",
            true,
        ),
        (
            "POST",
            "/api/sessions/{id}/cancel",
            "messages",
            "取消进行中的回合",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/context",
            "context",
            "上下文状态",
            false,
        ),
        (
            "POST",
            "/api/sessions/{id}/compact",
            "context",
            "手动折叠上下文",
            false,
        ),
        (
            "POST",
            "/api/sessions/{id}/context/decompress",
            "context",
            "展开上下文块",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/context/search",
            "context",
            "上下文内搜索",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/blocks",
            "context",
            "上下文块列表",
            false,
        ),
        (
            "GET",
            "/api/blocks/{blockId}",
            "context",
            "块详情 + 内部消息",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/system-prompt",
            "context",
            "预览系统提示",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/stats",
            "stats",
            "会话统计",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/todos",
            "todos",
            "待办列表",
            false,
        ),
        (
            "PUT",
            "/api/sessions/{id}/todos",
            "todos",
            "整体替换待办",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/tool-calls",
            "tools",
            "工具调用日志",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/export",
            "sessions",
            "导出会话（json/markdown）",
            false,
        ),
        ("GET", "/api/memory", "memory", "记忆列表", false),
        ("POST", "/api/memory", "memory", "新增记忆", false),
        ("PATCH", "/api/memory/{id}", "memory", "更新记忆", false),
        ("DELETE", "/api/memory/{id}", "memory", "删除记忆", false),
        ("GET", "/api/memory/search", "memory", "记忆检索", false),
        ("GET", "/api/plugins", "plugins", "插件列表", false),
        ("GET", "/api/plugins/{id}", "plugins", "插件详情", false),
        (
            "POST",
            "/api/plugins/scan",
            "plugins",
            "扫描插件目录",
            false,
        ),
        ("POST", "/api/plugins/install", "plugins", "安装插件", false),
        (
            "POST",
            "/api/plugins/{id}/enabled",
            "plugins",
            "启用/禁用插件",
            false,
        ),
        ("DELETE", "/api/plugins/{id}", "plugins", "卸载插件", false),
        (
            "POST",
            "/api/plugins/reload",
            "plugins",
            "重新加载插件",
            false,
        ),
        (
            "GET",
            "/api/tools",
            "tools",
            "工具列表（含插件工具）",
            false,
        ),
        (
            "POST",
            "/api/tools/{name}/call",
            "tools",
            "直接调用工具",
            false,
        ),
        ("GET", "/api/settings", "settings", "读取设置", false),
        ("PATCH", "/api/settings", "settings", "更新设置", false),
        ("GET", "/api/stats", "stats", "全局用量统计", false),
        ("GET", "/api/search", "search", "跨会话消息搜索", false),
        ("GET", "/api/approvals", "approvals", "待审批请求", false),
        (
            "POST",
            "/api/approvals/{id}",
            "approvals",
            "审批决定",
            false,
        ),
        (
            "POST",
            "/api/files",
            "files",
            "上传文件（multipart）",
            false,
        ),
        ("GET", "/api/files/{id}", "files", "下载文件", false),
    ]
}

pub fn document() -> Value {
    let mut paths: Map<String, Value> = Map::new();
    for (method, path, tag, summary, sse) in routes() {
        let mut op = json!({
            "tags": [tag],
            "summary": summary,
            "responses": {
                "200": if sse {
                    json!({"description": "text/event-stream（Server-Sent Events）"})
                } else {
                    json!({"description": "JSON"})
                },
                "400": json!({"description": "请求参数错误"}),
                "404": json!({"description": "资源不存在"})
            }
        });
        if sse {
            op["x-sse"] = json!(true);
        }
        paths
            .entry(path.to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("path entry is object")
            .insert(method.to_lowercase(), op);
    }

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Lumen API",
            "version": VERSION,
            "description": "Lumen 本地优先 AI 对话服务：REST + SSE。所有路径以 /api 为前缀，成功响应都是裸对象/数组。"
        },
        "servers": [{ "url": "/api" }],
        "components": {
            "securitySchemes": {
                "bearer": { "type": "http", "scheme": "bearer", "description": "启动时 --token 或 LUMEN_TOKEN 设置" }
            },
            "schemas": {
                "Error": {
                    "type": "object",
                    "required": ["error", "code", "detail"],
                    "properties": {
                        "error": { "type": "string" },
                        "code": { "type": "string" },
                        "detail": { "type": ["string", "null"] }
                    }
                }
            }
        },
        "security": [{ "bearer": [] }],
        "paths": Value::Object(paths)
    })
}
