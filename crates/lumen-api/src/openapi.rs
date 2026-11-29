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
            "/api/routing-rules",
            "costReliability",
            "列出路由规则",
            false,
        ),
        (
            "POST",
            "/api/routing-rules",
            "costReliability",
            "建立路由规则",
            false,
        ),
        (
            "GET",
            "/api/routing-rules/{id}",
            "costReliability",
            "查看规则详情",
            false,
        ),
        (
            "PATCH",
            "/api/routing-rules/{id}",
            "costReliability",
            "更新路由规则",
            false,
        ),
        (
            "DELETE",
            "/api/routing-rules/{id}",
            "costReliability",
            "删除路由规则",
            false,
        ),
        (
            "POST",
            "/api/routing-rules/resolve",
            "costReliability",
            "预览路由匹配",
            false,
        ),
        (
            "GET",
            "/api/budgets",
            "costReliability",
            "查询预算水位",
            false,
        ),
        (
            "PUT",
            "/api/budgets/{scope}",
            "costReliability",
            "写入预算并返回水位",
            false,
        ),
        (
            "GET",
            "/api/provider-health",
            "costReliability",
            "查询提供商熔断状态",
            false,
        ),
        (
            "POST",
            "/api/provider-health/{providerId}/recover",
            "costReliability",
            "恢复已到期的提供商熔断",
            false,
        ),
        (
            "GET",
            "/api/attempts",
            "costReliability",
            "查询尝试账本",
            false,
        ),
        (
            "GET",
            "/api/attempts/{id}",
            "costReliability",
            "查看单条尝试记录",
            false,
        ),
        (
            "GET",
            "/api/prompt-templates",
            "costReliability",
            "查询模板元数据及发布指针",
            false,
        ),
        (
            "POST",
            "/api/prompt-templates",
            "costReliability",
            "建立模板草稿版本",
            false,
        ),
        (
            "POST",
            "/api/prompt-templates/preview",
            "costReliability",
            "渲染模板预览",
            false,
        ),
        (
            "GET",
            "/api/prompt-templates/{name}/{version}",
            "costReliability",
            "查看模板版本",
            false,
        ),
        (
            "PATCH",
            "/api/prompt-templates/{name}/{version}",
            "costReliability",
            "设置模板版本启用状态",
            false,
        ),
        (
            "PUT",
            "/api/prompt-templates/{name}/release",
            "costReliability",
            "比较修订号并更新发布指针",
            false,
        ),
        (
            "GET",
            "/api/prompt-templates/{name}/diff",
            "costReliability",
            "比较两版模板",
            false,
        ),
        (
            "GET",
            "/api/prompt-bindings",
            "costReliability",
            "查询模板绑定",
            false,
        ),
        (
            "PUT",
            "/api/prompt-bindings/{scope}/{id}",
            "costReliability",
            "设置模板绑定",
            false,
        ),
        (
            "DELETE",
            "/api/prompt-bindings/{scope}/{id}",
            "costReliability",
            "删除模板绑定",
            false,
        ),
        (
            "GET",
            "/api/traces",
            "costReliability",
            "分页查询回合 Trace",
            false,
        ),
        (
            "GET",
            "/api/traces/{id}",
            "costReliability",
            "查看 Trace、Span 和尝试",
            false,
        ),
        (
            "GET",
            "/api/stats/reliability",
            "costReliability",
            "查看成本与可靠性汇总",
            false,
        ),
        (
            "POST",
            "/api/maintenance/purge",
            "costReliability",
            "清理超过保留阈值的 Trace",
            false,
        ),
        (
            "POST",
            "/api/maintenance/recover",
            "costReliability",
            "恢复遗留账本、熔断与 Trace",
            false,
        ),
        (
            "GET",
            "/api/health",
            "meta",
            "健康检查（唯一无需令牌的接口）",
            false,
        ),
        ("GET", "/api/meta", "meta", "服务元信息与计数", false),
        (
            "GET",
            "/api/devices",
            "协作",
            "设备列表（含本机与待处理冲突数）",
            false,
        ),
        (
            "POST",
            "/api/devices",
            "协作",
            "手工登记对端（配对后回登共享密钥）",
            false,
        ),
        (
            "GET",
            "/api/devices/self",
            "协作",
            "本机身份与服务地址",
            false,
        ),
        (
            "PATCH",
            "/api/devices/{id}",
            "协作",
            "修改设备名/能力/地址",
            false,
        ),
        ("DELETE", "/api/devices/{id}", "协作", "删除设备记录", false),
        (
            "POST",
            "/api/devices/{id}/revoke",
            "协作",
            "撤销设备（清空能力）",
            false,
        ),
        (
            "PUT",
            "/api/devices/{id}/remote-tools",
            "协作",
            "设置某台对端可调用的本机工具",
            false,
        ),
        (
            "GET",
            "/api/remote/tools",
            "协作",
            "本机可被对端调用的工具清单与默认值",
            false,
        ),
        (
            "POST",
            "/api/remote/tools/{tool}/call",
            "协作",
            "对端带 HMAC 票据调用本机工具（免令牌）",
            false,
        ),
        ("GET", "/api/device-events", "协作", "设备审计事件", false),
        ("POST", "/api/pair/codes", "协作", "生成一次性配对码", false),
        (
            "POST",
            "/api/pair/claim",
            "协作",
            "用配对码登记本设备（免令牌）",
            false,
        ),
        (
            "GET",
            "/api/diagnostics",
            "meta",
            "运行诊断：表规模、悬挂任务、存储体积与集成状态",
            false,
        ),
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
        (
            "POST",
            "/api/providers/{id}/discover-models",
            "providers",
            "拉取已保存提供商的远程模型列表",
            false,
        ),
        (
            "POST",
            "/api/providers/discover-models",
            "providers",
            "用临时配置拉取远程模型列表",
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
            "/api/blocks/{block_id}",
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
        ("GET", "/api/skills", "skills", "技能列表", false),
        ("GET", "/api/skills/{name}", "skills", "技能全文", false),
        (
            "PUT",
            "/api/skills/{name}",
            "skills",
            "新建或覆盖技能",
            false,
        ),
        ("PATCH", "/api/skills/{name}", "skills", "启停技能", false),
        ("DELETE", "/api/skills/{name}", "skills", "删除技能", false),
        (
            "GET",
            "/api/plugins",
            "plugins",
            "插件列表（每项带 hooks：已声明的钩子名）",
            false,
        ),
        (
            "GET",
            "/api/commands",
            "plugins",
            "插件斜杠指令列表（含参数模板，不进模型的快捷方式）",
            false,
        ),
        ("GET", "/api/plugins/{id}", "plugins", "插件详情", false),
        (
            "POST",
            "/api/plugins/scan",
            "plugins",
            "扫描插件目录",
            false,
        ),
        (
            "POST",
            "/api/plugins/validate",
            "plugins",
            "插件清单体检",
            false,
        ),
        ("POST", "/api/plugins/install", "plugins", "安装插件", false),
        (
            "POST",
            "/api/plugins/install-order",
            "plugins",
            "预览插件安装顺序（order / missing / errors）",
            false,
        ),
        (
            "GET",
            "/api/plugins/graph",
            "plugins",
            "插件依赖图（nodes / edges / order / cycles / missing）",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/enabled",
            "plugins",
            "启用/禁用插件",
            false,
        ),
        ("DELETE", "/api/plugins/{id}", "plugins", "卸载插件", false),
        (
            "DELETE",
            "/api/plugins/{id}/delete",
            "plugins",
            "卸载插件（同 DELETE /plugins/{id} 的兼容别名）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/config",
            "plugins",
            "读取插件配置项与取值",
            false,
        ),
        (
            "PUT",
            "/api/plugins/{id}/config",
            "plugins",
            "保存插件配置",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/config/history",
            "plugins",
            "列出插件配置的历史版本（新 → 旧，含每版变化的键）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/config/history/{file}",
            "plugins",
            "读取某一版历史配置（密钥掩码为 ••••）",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/config/rollback",
            "plugins",
            "回滚插件配置到某一版（写回旧值并再记一条快照）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/pages",
            "plugins",
            "列出插件页面",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/pages/{name}",
            "plugins",
            "读取插件页面（CSP sandbox，页面拿不到宿主 DOM / Cookie / 接口）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/hooks",
            "plugins",
            "列出插件声明的钩子（名字 + 中文说明）",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/hooks/{point}/try",
            "plugins",
            "试跑一次插件钩子（可带 payload，返回 allow/deny、耗时与原始 JSON）",
            false,
        ),
        (
            "GET",
            "/api/plugins/export",
            "plugins",
            "导出插件启用状态与配置（密钥默认抹掉）",
            false,
        ),
        (
            "POST",
            "/api/plugins/import",
            "plugins",
            "导入插件状态（只对齐已安装插件，支持预演；includeHistory 合并配置历史）",
            false,
        ),
        (
            "GET",
            "/api/plugins/market",
            "plugins",
            "列出插件仓库索引（含已安装与兼容标记）",
            false,
        ),
        (
            "POST",
            "/api/plugins/market/install",
            "plugins",
            "按仓库索引校验后安装插件",
            false,
        ),
        (
            "POST",
            "/api/plugins/reload",
            "plugins",
            "重新加载插件",
            false,
        ),
        (
            "GET",
            "/api/sync/info",
            "sync",
            "同步身份、密钥指纹与待处理冲突数",
            false,
        ),
        (
            "POST",
            "/api/sync/export",
            "sync",
            "导出会话为加密同步包（可指定对端共享密钥）",
            false,
        ),
        (
            "GET",
            "/api/sync/bundles",
            "sync",
            "导出/导入历史（按会话或条数过滤）",
            false,
        ),
        (
            "GET",
            "/api/sync/bundles/{id}/download",
            "sync",
            "下载 .lumen 同步包（application/octet-stream）",
            false,
        ),
        (
            "POST",
            "/api/sync/import",
            "sync",
            "导入会话同步包（合并到已有会话或新建）",
            false,
        ),
        (
            "POST",
            "/api/sync/push",
            "sync",
            "把同步包推送到对端 /api/sync/import",
            false,
        ),
        (
            "GET",
            "/api/sync/conflicts",
            "sync",
            "冲突列表（默认只看 pending，消息与插件状态同一个池子）",
            false,
        ),
        (
            "GET",
            "/api/sync/conflicts/stats",
            "sync",
            "冲突计数（pending / resolved）",
            false,
        ),
        (
            "POST",
            "/api/sync/conflicts/prune",
            "sync",
            "清理历史已裁决冲突（支持 dryRun 预演，pending 永不删）",
            false,
        ),
        (
            "POST",
            "/api/sync/conflicts/{id}/resolve",
            "sync",
            "裁决冲突（只改状态，不动任何数据）",
            false,
        ),
        (
            "POST",
            "/api/sync/conflicts/{id}/apply",
            "sync",
            "裁决插件状态冲突（remote 把包里的值写回本机，local 保留本地值）",
            false,
        ),
        (
            "POST",
            "/api/sync/plugin-state/export",
            "sync",
            "导出插件状态（启用情况 + 配置，密钥默认挖掉；includeHistory 带配置历史）",
            false,
        ),
        (
            "POST",
            "/api/sync/plugin-state/import",
            "sync",
            "导入插件状态（只对齐已安装插件，支持预演；includeHistory 合并配置历史）",
            false,
        ),
        (
            "POST",
            "/api/sync/plugin-state/push",
            "sync",
            "按设备直推插件状态（现导现推，不落盘；includeHistory 带配置历史）",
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
        ("GET", "/api/network", "network", "出网代理状态", false),
        (
            "POST",
            "/api/network/test",
            "network",
            "探测出网连通性",
            false,
        ),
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
        ("GET", "/api/workflows", "编排", "列出工作流", false),
        ("POST", "/api/workflows", "编排", "创建工作流", false),
        ("GET", "/api/workflows/{id}", "编排", "读取工作流", false),
        ("PATCH", "/api/workflows/{id}", "编排", "更新工作流", false),
        ("GET", "/api/schedules", "编排", "列出计划", false),
        ("POST", "/api/schedules", "编排", "创建计划", false),
        ("PATCH", "/api/schedules", "编排", "更新计划", false),
        ("POST", "/api/teams/roots", "编排", "创建根会话", false),
        ("GET", "/api/teams/runs", "编排", "列出运行", false),
        ("POST", "/api/teams/runs", "编排", "创建运行", false),
        ("GET", "/api/teams/runs/{id}", "编排", "读取运行状态", false),
        (
            "POST",
            "/api/teams/runs/{id}/start",
            "编排",
            "启动运行并接收事件",
            true,
        ),
        (
            "POST",
            "/api/teams/runs/{id}/cancel",
            "编排",
            "取消运行",
            false,
        ),
        (
            "GET",
            "/api/teams/runs/{id}/tasks",
            "编排",
            "读取运行所属任务板",
            false,
        ),
        (
            "GET",
            "/api/teams/runs/{id}/events",
            "编排",
            "读取持久运行事件与信箱",
            false,
        ),
        (
            "GET",
            "/api/teams/runs/{id}/mailbox",
            "编排",
            "读取运行信箱",
            false,
        ),
        ("GET", "/api/teams/tasks", "编排", "列出任务板任务", false),
        ("POST", "/api/teams/tasks", "编排", "创建任务", false),
        ("GET", "/api/teams/tasks/{id}", "编排", "读取任务", false),
        ("PATCH", "/api/teams/tasks/{id}", "编排", "更新任务", false),
        (
            "GET",
            "/api/teams/tasks/{id}/dependencies",
            "编排",
            "读取任务依赖",
            false,
        ),
        (
            "POST",
            "/api/teams/tasks/{id}/dependencies",
            "编排",
            "添加任务依赖",
            false,
        ),
        (
            "GET",
            "/api/teams/tasks/conflicts",
            "编排",
            "检查任务写范围冲突",
            false,
        ),
        ("GET", "/api/teammates", "编排", "列出队友", false),
        ("GET", "/api/teammates/{id}", "编排", "读取队友", false),
        ("GET", "/api/documents", "知识", "列出文档", false),
        (
            "POST",
            "/api/documents",
            "知识",
            "上传文档（multipart）",
            false,
        ),
        ("GET", "/api/documents/{id}", "知识", "读取文档", false),
        ("DELETE", "/api/documents/{id}", "知识", "删除文档", false),
        (
            "GET",
            "/api/documents/{id}/chunks",
            "知识",
            "读取文档分片",
            false,
        ),
        ("GET", "/api/knowledge/search", "知识", "检索知识库", false),
        (
            "GET",
            "/api/knowledge/stats",
            "知识",
            "读取知识库统计",
            false,
        ),
        (
            "POST",
            "/api/knowledge/embed-pending",
            "知识",
            "补齐缺失的嵌入",
            false,
        ),
        (
            "POST",
            "/api/knowledge/cleanup",
            "知识",
            "排入清理任务",
            false,
        ),
        (
            "GET",
            "/api/memory/{id}/links",
            "知识",
            "读取记忆关系",
            false,
        ),
        ("POST", "/api/memory/links", "知识", "创建记忆关系", false),
        (
            "DELETE",
            "/api/memory/links/{id}",
            "知识",
            "删除记忆关系",
            false,
        ),
        (
            "GET",
            "/api/memory/{id}/neighbors",
            "知识",
            "读取记忆邻居",
            false,
        ),
    ]
}

/// 从路径模板里抽出 `{param}`，生成 path 参数描述（名字与 axum 里 `Path` 绑定的一致）。
fn path_parameters(path: &str) -> Vec<Value> {
    path.split('{')
        .skip(1)
        .filter_map(|tail| tail.split_once('}').map(|(name, _)| name))
        .map(|name| {
            json!({
                "name": name,
                "in": "path",
                "required": true,
                "schema": { "type": "string" }
            })
        })
        .collect()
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
        if matches!(
            (method, path),
            ("PUT", "/api/prompt-templates/{name}/release")
                | ("PATCH", "/api/prompt-templates/{name}/{version}")
                | ("POST", "/api/maintenance/recover")
                | ("POST", "/api/sync/conflicts/{id}/resolve")
                | ("POST", "/api/sync/conflicts/{id}/apply")
        ) {
            op["responses"]["409"] = json!({"description": "状态冲突"});
        }
        // 路径占位符按 `{name}` 自动补成 path 参数，省得每条手写一遍。
        let params = path_parameters(path);
        if !params.is_empty() {
            op["parameters"] = Value::Array(params);
        }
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
