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
        (
            "GET",
            "/api/doctor",
            "meta",
            "体检：十五项固定检查（数据目录/实例锁/数据库/插件/授权/提供商/出网/磁盘/备份/自动升级/会话引用/定时任务），每项带 hint；schedules.failing 与 schedules.empty-streak 没有对应任务时不占行",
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
        ("GET", "/api/presets", "presets", "列出会话预设", false),
        ("POST", "/api/presets", "presets", "新建会话预设", false),
        ("POST", "/api/presets/import", "presets", "导入会话预设", false),
        ("GET", "/api/presets/{id}", "presets", "查看会话预设", false),
        ("PATCH", "/api/presets/{id}", "presets", "更新会话预设", false),
        (
            "DELETE",
            "/api/presets/{id}",
            "presets",
            "删除会话预设",
            false,
        ),
        (
            "POST",
            "/api/presets/{id}/duplicate",
            "presets",
            "复制会话预设",
            false,
        ),
        (
            "GET",
            "/api/presets/{id}/export",
            "presets",
            "导出会话预设（配方 JSON）",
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
            "POST",
            "/api/sessions/{id}/preset",
            "sessions",
            "把预设套用到会话",
            false,
        ),
        (
            "GET",
            "/api/sessions/{id}/preset/{preset_id}/preview",
            "presets",
            "预览套用预设（只读，不落库）",
            false,
        ),
        (
            "POST",
            "/api/sessions/{id}/preset/undo",
            "sessions",
            "撤销最近一次预设套用（只回退一步）",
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
        // 检索与索引体检都是静态段，必须在 `/api/skills/{name}` 之前登记：
        // 否则 `search` / `index` 会被当成技能名。
        (
            "GET",
            "/api/skills/search",
            "skills",
            "按内容检索技能（倒排索引）",
            false,
        ),
        (
            "GET",
            "/api/skills/index",
            "skills",
            "检索索引规模与刷新状态",
            false,
        ),
        // 使用台账也是静态段：`usage` 必须排在 `/api/skills/{name}` 之前。
        (
            "GET",
            "/api/skills/usage",
            "skills",
            "技能使用台账（按 UTC 天累加，只读）",
            false,
        ),
        // 候选技能：`/api/skills/drafts` 先于 `/api/skills/{name}` 注册，避免被当成技能名。
        ("GET", "/api/skills/drafts", "skills", "候选技能列表", false),
        ("POST", "/api/skills/drafts", "skills", "写候选技能", false),
        (
            "POST",
            "/api/skills/drafts/purge",
            "skills",
            "批量清理沉睡候选（人的动作）",
            false,
        ),
        (
            "GET",
            "/api/skills/drafts/{name}",
            "skills",
            "候选技能详情",
            false,
        ),
        (
            "DELETE",
            "/api/skills/drafts/{name}",
            "skills",
            "丢弃候选技能",
            false,
        ),
        (
            "POST",
            "/api/skills/drafts/{name}/promote",
            "skills",
            "采纳候选技能（人的动作）",
            false,
        ),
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
            "GET",
            "/api/plugins/{id}/config/history/{file}/diff",
            "plugins",
            "对比某一版历史配置（?against=current|文件名；逐键 before/after，密钥掩码为 ••••）",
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
            "读取插件页面清单与内容（CSP sandbox，页面拿不到宿主 DOM / Cookie / 接口；清单含 actions 与需要确认的 confirm）",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/pages/{name}/actions/{tool}",
            "plugins",
            "执行插件页面动作（只读工具直接执行；会改动机器的工具返回 202 + 待确认号，等宿主界面确认；成功后写一条工具审计）",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/pages/{name}/actions/{tool}/confirm",
            "plugins",
            "确认并执行插件页面动作（待确认号一次性、120 秒过期；确认与否都留审计）",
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
            "试跑一次插件钩子（载荷可手填，或取自审计记录 / 会话里的真实调用；返回 allow/deny、来源、脱敏后的载荷预览）",
            false,
        ),
        (
            "GET",
            "/api/plugins/hook-calls",
            "plugins",
            "某个会话里最近的工具调用清单（供试跑取样，按工具名去重）",
            false,
        ),
        (
            "GET",
            "/api/plugins/grants",
            "plugins",
            "全部插件的能力授权视图（declared / granted / pending）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/grants",
            "plugins",
            "单个插件的能力授权视图",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/grants",
            "plugins",
            "授予/撤销一项能力（成功即重载该插件）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/grants/events",
            "plugins",
            "最近 50 条能力授权事件（grant / revoke / auto）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/logs",
            "plugins",
            "插件最近的运行日志（新的在前，limit 默认 200、上限 500，可按会话与 since 筛，total 是筛后全量条数）",
            false,
        ),
        (
            "DELETE",
            "/api/plugins/{id}/logs",
            "plugins",
            "清空某个插件的运行日志（返回删掉的条数）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/logs/sessions",
            "plugins",
            "按会话汇总某个插件的日志（可带 since；warn/error 计数与首末时间；未归属回合单独聚合在 orphan，不占会话名额）",
            false,
        ),
        (
            "GET",
            "/api/plugins/logs",
            "plugins",
            "跨插件日志聚合：级别阈值 + 时间窗 + plugin=a,b，返回 items/levels/plugins/hasMore（(at,id) 游标）",
            false,
        ),
        (
            "GET",
            "/api/plugins/logs/export",
            "plugins",
            "按列表同一套筛选（level/since/until/plugin/search）导出日志：csv（BOM + CRLF + RFC4180）或 json；上限 5000 行，超了带 x-lumen-truncated: 1，不接 beforeId",
            false,
        ),
        (
            "GET",
            "/api/plugins/log-counts",
            "plugins",
            "全部插件的日志条数（可按 sessionId 与 since 筛，没有日志的插件不出现）",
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
            "GET",
            "/api/plugins/market/repos",
            "plugins",
            "列出收藏的插件仓库（最多 4 个并发探测可达性，单个失败不影响其它）",
            false,
        ),
        (
            "GET",
            "/api/plugins/market/health",
            "plugins",
            "巡检收藏的插件源健康状况：可达性、签名档位、索引新鲜度、minLumen 高于宿主版本的条目数（summary 由服务端汇总）",
            false,
        ),
        (
            "GET",
            "/api/plugins/stats",
            "plugins",
            "插件运行时台账：每个插件被调用/失败/钩子/超时次数与最近一次错误（宿主机内存，重启清零）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/stats",
            "plugins",
            "单个插件的运行时台账（没有记录返回 404）",
            false,
        ),
        (
            "POST",
            "/api/plugins/{id}/stats/reset",
            "plugins",
            "清零单个插件的运行时台账（幂等，不动插件自己写的日志）",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/hook-log",
            "plugins",
            "单个插件最近 500 次钩子调用（只记键名与字节数，不存 payload 内容；point 可选，limit 夹 1..200）",
            false,
        ),
        (
            "DELETE",
            "/api/plugins/{id}/hook-log",
            "plugins",
            "清空这个插件的钩子调用记录（幂等）",
            false,
        ),
        (
            "GET",
            "/api/plugins/stats/history",
            "plugins",
            "按天台账（跨重启留存）：宿主每 60 秒把内存增量按 UTC 日期累加进 plugin_stats_daily，保留 90 天；days 夹 1..90，plugin 为空表示全部",
            false,
        ),
        (
            "GET",
            "/api/plugins/{id}/stats/history",
            "plugins",
            "单个插件的按天台账（同上，只给一个插件）",
            false,
        ),
        (
            "GET",
            "/api/plugins/page-actions/pending",
            "plugins",
            "列出插件页面动作的待确认号（宿主内存，含剩余有效期）",
            false,
        ),
        (
            "POST",
            "/api/plugins/page-actions/{id}/cancel",
            "plugins",
            "撤回一个待确认的页面动作：作废令牌并写一条 deny 审计",
            false,
        ),
        (
            "GET",
            "/api/plugins/market/plan",
            "plugins",
            "算一次带依赖安装的计划：会装谁、谁已满足、谁挡住（挡路也返回 200，原因在 blocked 里）",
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
            "/api/plugins/market/upgrade-all",
            "plugins",
            "一键升级已装且仓库有更新的插件：按依赖拓扑序逐个装，单个失败不中断；dryRun 只算不装",
            false,
        ),
        (
            "GET",
            "/api/plugins/market/upgrade-plan",
            "plugins",
            "按自动升级策略给出建议：每条是 upgrade / skip / blocked 与原因，不落盘",
            false,
        ),
        (
            "GET",
            "/api/plugins/market/upgrade-plan/last",
            "plugins",
            "上一次定期检查的结论（进程内快照，只读，不触发新检查；含每源可升/挡住与下次检查时间）",
            false,
        ),
        (
            "POST",
            "/api/plugins/market/upgrade-plan/apply",
            "plugins",
            "执行升级计划：只装计划里的 upgrade 条目，dryRun 只算不装",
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
        (
            "GET",
            "/api/approvals/inbox",
            "approvals",
            "待确认收件箱：工具审批 + 插件页面动作，统一形状（detail 已脱敏）",
            false,
        ),
        (
            "POST",
            "/api/approvals/resolve",
            "approvals",
            "唯一的裁决入口：按 id 前缀分流（pa_ 为页面动作），过期返回 410",
            false,
        ),
        (
            "POST",
            "/api/approvals/resolve-batch",
            "approvals",
            "批量裁决：逐条返回结果，单条失败不影响整批（固定 200，页面动作不支持批量 always）",
            false,
        ),
        (
            "GET",
            "/api/audit",
            "approvals",
            "统一审批日志（工具审批 + 插件授权，倒序，只读）",
            false,
        ),
        (
            "GET",
            "/api/audit/page",
            "approvals",
            "审批日志游标分页（items / nextCursor / total，含 metaView）",
            false,
        ),
        (
            "GET",
            "/api/audit/summary",
            "approvals",
            "审批日志聚合视图（按对象 / 按天 / 合计）",
            false,
        ),
        (
            "GET",
            "/api/audit/export",
            "approvals",
            "导出审批日志（json / csv，沿用列表过滤条件，上限 5000 条）",
            false,
        ),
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
        // 会话定时任务（0.95.0）。注意 `/api/schedules` 这三个路径是 **0.94.0 的编排
        // 计划**（teams.rs 里 GET/POST/PATCH 三条，要 rootSessionId + workflowId + cron），
        // 不是这里的会话定时任务；两者撞在同一个 collection 上，axum 会直接 panic
        // （`Overlapping method route. Handler for GET /schedules already exists`），
        // 所以新资源落在 `/api/session-schedules`，与表名 `session_schedules` 一致。
        ("GET", "/api/session-schedules", "编排", "列出会话定时任务", false),
        ("POST", "/api/session-schedules", "编排", "新建会话定时任务", false),
        // 0.108.0：跨任务停因透视。排在 `{id}` **之前**——它与 `{id}` 同形状
        // （单段），清单顺序与路由注册顺序保持一致，读的人不必去猜哪个先生效。
        (
            "GET",
            "/api/session-schedules/insights",
            "编排",
            "跨任务停因透视",
            false,
        ),
        ("GET", "/api/session-schedules/{id}", "编排", "读取会话定时任务", false),
        (
            "PATCH",
            "/api/session-schedules/{id}",
            "编排",
            "更新会话定时任务",
            false,
        ),
        (
            "DELETE",
            "/api/session-schedules/{id}",
            "编排",
            "删除会话定时任务",
            false,
        ),
        (
            "POST",
            "/api/session-schedules/{id}/run",
            "编排",
            "手动置到期（不执行）",
            false,
        ),
        // 0.102.0：恢复被自动暂停的任务（没有 `/pause`：暂停是调度器的判断）。
        (
            "POST",
            "/api/session-schedules/{id}/resume",
            "编排",
            "恢复自动暂停的任务",
            false,
        ),
        // 0.99.0：运行历史。一个任务最多留 50 轮，读接口的 limit 允许 1–200。
        (
            "GET",
            "/api/session-schedules/{id}/runs",
            "编排",
            "读取运行历史",
            false,
        ),
        // 0.103.0：抢救建议（为什么被暂停 / 下一步改什么 / 草稿提示词）。只读：
        // 不恢复任务、不改库，恢复仍然只有 POST …/resume。
        (
            "GET",
            "/api/session-schedules/{id}/rescue",
            "编排",
            "诊断自动暂停的任务并给出建议",
            false,
        ),
        // 0.105.0：恢复尝试时间线。只读「带 verdict 的那几轮」（= 每次恢复后的第一轮），
        // 外加一句纯算出来的趋势建议；`items` 与 `trend` 同源，`limit` 只决定看得见几条。
        (
            "GET",
            "/api/session-schedules/{id}/attempts",
            "编排",
            "读取恢复尝试时间线与趋势",
            false,
        ),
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

/// 会话定时任务的读形状（对外 schema 名 `Schedule`）。
fn schedule_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "id", "sessionId", "name", "prompt", "everySecs", "enabled",
            "lastRunAt", "nextRunAt", "lastError", "lastMessageId", "lastSummary",
            "runs", "createdAt", "updatedAt", "pausedReason", "recoveredAt"
        ],
        "properties": {
            "id": { "type": "string", "description": "`sched_` + 32 个 hex 字符" },
            "sessionId": { "type": "string", "description": "归属会话；建任务时该会话必须存在，否则 404" },
            "name": { "type": "string", "minLength": 1, "maxLength": 80, "description": "trim 后 1..=80 个字符（按字符计）" },
            "prompt": {
                "type": "string",
                "minLength": 1,
                "maxLength": 8000,
                "description": "trim 后 1..=8000 个字符；每轮原样作为用户输入喂给会话"
            },
            "everySecs": {
                "type": "integer",
                "minimum": 60,
                "maximum": 2592000,
                "description": "间隔秒数：60（1 分钟）..=2592000（30 天），越界 400，不做 clamp"
            },
            "enabled": { "type": "boolean", "description": "禁用中的任务不会被 tick 领走，也无法手动置到期" },
            "lastRunAt": {
                "type": ["string", "null"],
                "description": "最近一次**真正执行**的时刻（RFC3339 毫秒）；从没跑过是 null"
            },
            "nextRunAt": {
                "type": "string",
                "description": "下一次到期时刻（RFC3339 毫秒）：创建 = now + everySecs；改 everySecs 或 false→true 时从 now 重算；禁用保留原值"
            },
            "lastError": {
                "type": ["string", "null"],
                "description": "最近一轮的失败摘要；成功一轮清回 null"
            },
            "lastMessageId": {
                "type": ["string", "null"],
                "description": "最近一次**成功**一轮产出的消息 id（0.97.0）；失败轮不覆盖上一次成功的值，从没成功过是 null"
            },
            "lastSummary": {
                "type": ["string", "null"],
                "description": "最近一次**成功**一轮的一句话摘要（0.97.0）；失败轮保留上一次成功的摘要，所以「上次跑出什么」+「这次为什么失败」能同时显示；从没成功过是 null"
            },
            "runs": {
                "type": "integer",
                "minimum": 0,
                "description": "真正执行过的轮数；`/run` 只置到期，不增这个数"
            },
            "createdAt": { "type": "string", "description": "RFC3339 毫秒时间戳" },
            "updatedAt": { "type": "string", "description": "RFC3339 毫秒时间戳；任何一次写都会刷新" },
            "pausedReason": {
                "type": ["string", "null"],
                "description": "自动暂停的原因（0.102.0），例如「连续 5 轮没有产出」；                    只用于展示，不参与调度判定。用户手工停用 / 恢复后是 null——                    「我主动关的」与「系统替我关的」必须能区分。没有 /pause 路由：                    暂停是调度器的判断，人想停用 PATCH enabled=false"
            },
            "recoveredAt": {
                "type": ["string", "null"],
                "description": "「恢复的时刻」（0.104.0，RFC3339 毫秒）。POST …/resume 写 now，                   恢复后的**第一轮运行记下来之后**清回 null——它不是审计字段，而是一个开关：                   非 null 表示「下一次运行才是对比的对象」。所以它回答的是「我刚改完提示词、                   点了恢复，下一轮到底比之前好还是差」；看 ScheduleRun.verdict 拿结论。                   **不影响 nextRunAt**：恢复不是重置周期。从没恢复过是 null"
            }
        }
    })
}

/// 新建请求体（对外 schema 名 `NewSchedule`）。`enabled` 缺省为 true。
fn new_schedule_schema() -> Value {
    json!({
        "type": "object",
        "required": ["sessionId", "name", "prompt", "everySecs"],
        "properties": {
            "sessionId": { "type": "string", "description": "已存在的会话 id" },
            "name": { "type": "string", "minLength": 1, "maxLength": 80 },
            "prompt": { "type": "string", "minLength": 1, "maxLength": 8000 },
            "everySecs": { "type": "integer", "minimum": 60, "maximum": 2592000 },
            "enabled": { "type": "boolean", "default": true, "description": "缺省 true" }
        }
    })
}

/// 局部更新请求体（对外 schema 名 `SchedulePatch`）：字段缺省即「这一项没动」。
fn schedule_patch_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "minLength": 1, "maxLength": 80 },
            "prompt": { "type": "string", "minLength": 1, "maxLength": 8000 },
            "everySecs": {
                "type": "integer",
                "minimum": 60,
                "maximum": 2592000,
                "description": "改这一项会从 now 重算 nextRunAt"
            },
            "enabled": {
                "type": "boolean",
                "description": "false 保留 nextRunAt；true（从 false 变过来）会从 now 重算"
            }
        }
    })
}

/// 运行历史的一条（对外 schema 名 `ScheduleRun`，0.99.0）。
///
/// `outcome` 的三个值是封闭集合：库里那一列有
/// `CHECK (outcome IN ('ok','empty','failed'))` 兜着，任何别的拼写都不可能落库，
/// 所以 schema 里直接写 `enum`，不用再解释「未知值怎么办」。
fn schedule_run_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "id", "scheduleId", "ranAt", "outcome", "messageId", "error", "steps", "stopReason",
            "verdict", "baselineRuns", "baselineOk"
        ],
        "properties": {
            "id": { "type": "string", "description": "`srun_` + 32 个 hex 字符" },
            "scheduleId": { "type": "string", "description": "归属任务；任务删掉后历史也被一起清掉" },
            "ranAt": { "type": "string", "description": "这一轮开始的时刻（RFC3339 毫秒）；排序键，字典序即时间序" },
            "outcome": {
                "type": "string",
                "enum": ["ok", "empty", "failed"],
                "description": "ok = 有产出；empty = 跑完没报错但没有可展示产出；\
                    failed = 这一轮报错。empty 与 failed 必须分开：连续多次 empty 说明提示词该改了，\
                    但它不该把任务标红"
            },
            "messageId": {
                "type": ["string", "null"],
                "description": "这一轮产出的 assistant 消息 id；empty / failed 是 null。\
                    注意它与 Schedule.lastMessageId 不同：后者只在成功轮更新、失败轮保留旧值"
            },
            "error": {
                "type": ["string", "null"],
                "description": "这一轮的报错摘要；ok / empty 是 null"
            },
            "steps": {
                "type": "integer",
                "minimum": 0,
                "description": "这一轮实际执行了多少步（0.100.0）。旧库（schema < v22）的行是 0，\
                    表示升级前没记录。整数不设上限：步数上限由调度器配置决定"
            },
            "stopReason": {
                "type": ["string", "null"],
                "description": "这一轮为什么停下（0.100.0）：text（正常说完）/ tools（只调了工具就停）/ \
                    max_steps（撞上步数上限）/ empty（没有可展示产出）/ canceled（被取消）/ error（报错）。\
                    写入侧（调度器）保证取值集合，库列没有 CHECK——它是诊断标签，不是状态机，\
                    将来多一个取值不该要一次迁移。旧行与老调用方是 null"
            },
            "verdict": {
                "type": ["string", "null"],
                "description": "恢复后第一轮的对比结论（0.104.0）：better / same / worse。                    **只写在「有 recoveredAt 的那一轮」**，之后的轮次一律 null——不做长期对比，                   长期对比要有个地方记住基线，会让「值不值得跑」随历史漂移。                   边界：恢复后第一轮就是 failed 时 verdict 照样写（worse 或 same），否则用户会以为                    「没有对比 = 没改好也没改坏」；读侧不认枚举，遇到不认识的标签原样带出来"
            },
            "baselineRuns": {
                "type": ["integer", "null"],
                "minimum": 0,
                "description": "这一轮拿来对比的基线：恢复**之前**该任务跑过多少轮（0.104.0）。                   没有对比时是 null（0 是合法的基线：恢复前一轮都没跑过）。不含这一轮自己"
            },
            "baselineOk": {
                "type": ["integer", "null"],
                "minimum": 0,
                "description": "基线里有多少轮 ok（0.104.0）。与 verdict 一起存是因为「better」单独出现                   没法复核：三轮回两轮 ok 与三轮回零轮，同一个 better 的分量完全不同"
            }
        }
    })
}

/// 一版被替换掉的提示词（对外 schema 名 `SchedulePrompt`，0.105.0）。
///
/// 只出现在 `/rescue` 的 `previousPrompts` 里：`/attempts` 讲的是「改完有没有用」，
/// 这一项讲的是「上一版写的是什么」。独立 schema 而不是内联对象，是为了让前端
/// 回退按钮拿到的形状有名字可引用。
fn schedule_prompt_schema() -> Value {
    json!({
        "type": "object",
        "required": ["prompt", "replacedAt"],
        "properties": {
            "prompt": {
                "type": "string",
                "minLength": 1,
                "maxLength": 8000,
                "description": "被替换掉的原文（不 trim、不重排：回退要能逐字退回）"
            },
            "replacedAt": {
                "type": "string",
                "description": "它**不再是当前提示词**的时刻（RFC3339 毫秒，字典序即时间序）。\
                    与「写下来的时刻」在本实现里相同，但语义上要按前者理解"
            }
        }
    })
}

/// 一次恢复后的第一轮（对外 schema 名 `RecoveryAttempt`，0.105.0；0.106.0 加 `promptIndex`）。
///
/// 只挑「判断这次改动有没有用」需要的最小集：结论、基线与基线里多少轮 ok、停因与
/// 步数。完整一轮（消息 id、报错原文）在 `/runs` 的 `ScheduleRun` 里。`verdict`
/// 写成 `string` 而不是 `enum`：和 `ScheduleRun.verdict` 同一个理由——历史是只读
/// 证据，遇到不认识的标签原样带出来比整次查询失败有用。
///
/// `promptIndex` 是 0.106.0 的**新增**，而且进 `required`：它是这次恢复「用的哪一版
/// 提示词」的唯一凭据，缺了它前端就只能靠猜时间先后。可空是为了兼容退化路径
/// （历史读不出来），正常响应一定带值。
fn recovery_attempt_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "ranAt", "verdict", "baselineRuns", "baselineOk", "stopReason", "steps", "outcome",
            "promptIndex"
        ],
        "properties": {
            "ranAt": { "type": "string", "description": "这一轮跑的时刻（RFC3339 毫秒）；排序键" },
            "verdict": {
                "type": "string",
                "description": "结论：better / same / worse（写侧保证取值，读侧不认枚举）"
            },
            "baselineRuns": {
                "type": "integer",
                "minimum": 0,
                "description": "恢复之前跑过多少轮（基线大小）。列可空，本接口把 null 读成 0"
            },
            "baselineOk": {
                "type": "integer",
                "minimum": 0,
                "description": "基线里有多少轮 ok。列可空，本接口把 null 读成 0"
            },
            "stopReason": {
                "type": ["string", "null"],
                "description": "这一轮为什么停下（text / tools / max_steps / empty / canceled / error）；旧行是 null"
            },
            "steps": {
                "type": "integer",
                "minimum": 0,
                "description": "这一轮执行了多少步；旧行是 0（没记录）"
            },
            "outcome": {
                "type": "string",
                "enum": ["ok", "empty", "failed"],
                "description": "这一轮的结局。empty 与 failed 分开：前者说「提示词该改了」，后者说「它报错了」"
            },
            "promptIndex": {
                "type": ["integer", "null"],
                "minimum": 0,
                "description": "这一轮用的是哪一版提示词（0 = 历史里最早那一版，最后一版 = 当前 prompt）。\
                    与 versions[].index 同一套编号；null 只出现在历史读不出来的退化路径上"
            }
        }
    })
}

/// 某一版提示词的战绩（对外 schema 名 `PromptVersion`，0.106.0）。
///
/// 一版的任期由 `since` / `replacedAt` 夹出来：最早那版没有 `since`（历史只记「被替换」
/// 的时刻），当前那版没有 `replacedAt`（还没被换掉）。两个键**恒在**、值可为 null：
/// 「边界外」要说出来，而不是把字段删掉让前端追问「这个字段是没写还是不存在」。
///
/// 四个计数是**全量**恢复尝试按版本归堆的结果，不随 `/attempts?limit=` 变——这是它
/// 与 `items` 的区别：`items` 是这一页看见的时间线，`versions` 是这一版到底赢过几次。
///
/// 0.107.0 多两个字段：`diff`（相对上一版的行级差异，只含变化行）与 `diffTruncated`
/// （是否被 40 行上限截断）。两者都**必填**：`diff` 的「空」是有意义的事实（最早那一版
/// 没有上一版、或这一版与上一版逐行相同），做成可选会让人分不清「没变」与「没实现」。
fn prompt_version_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "index", "preview", "prompt", "since", "replacedAt",
            "attempts", "better", "same", "worse", "diff", "diffTruncated"
        ],
        "properties": {
            "index": {
                "type": "integer",
                "minimum": 0,
                "description": "版本号，从 0 起、由旧到新；最后一版就是当前 prompt"
            },
            "preview": {
                "type": "string",
                "description": "首行压平空白后按字符截到 60（多出的补 …）；整段空白给「（空）」。只用来认版本，不保证唯一"
            },
            "prompt": {
                "type": "string",
                "description": "原样文案（不 trim、不重排：回退要能逐字退回）"
            },
            "since": {
                "type": ["string", "null"],
                "description": "这一版什么时候开始生效（RFC3339 毫秒）；最早那一版是 null（不知道它之前发生过什么）"
            },
            "replacedAt": {
                "type": ["string", "null"],
                "description": "这一版什么时候被换掉；当前那一版是 null（还没被换掉）"
            },
            "attempts": {
                "type": "integer",
                "minimum": 0,
                "description": "这一版任期内发生过多少次恢复尝试（全量，不受 limit 影响）"
            },
            "better": { "type": "integer", "minimum": 0, "description": "其中 verdict=better 的次数" },
            "same": { "type": "integer", "minimum": 0, "description": "其中 verdict=same（及任何非 better/worse 标签）的次数" },
            "worse": { "type": "integer", "minimum": 0, "description": "其中 verdict=worse 的次数" },
            "diff": {
                "type": "array",
                "maxItems": 40,
                "items": { "$ref": "#/components/schemas/PromptDiffLine" },
                "description": "这一版相对**上一版**的行级差异：只含变化行（相同行不出现），顺序固定为先 removed 再 added，最多 40 条。\
                    行按 \\n 切、保留空行，比较前每行 trimEnd（纯尾随空格不算改动）。\
                    最早那一版恒为空数组——它没有「上一版」，编一段「全是你新加的」会让人以为前面还删过一整版"
            },
            "diffTruncated": {
                "type": "boolean",
                "description": "diff 是否被截断：true 表示变化的行超过 40 条，这里只给了前 40 条（先 removals 后 additions 里被截掉的是尾部）。\
                    false 且 diff 为空 = 这一版与上一版逐行相同"
            }
        }
    })
}

/// 一行提示词差异（对外 schema 名 `PromptDiffLine`，0.107.0）。
///
/// `kind` 只有两个取值、`text` 是那一行的原文（已 trimEnd）。不给 `context` 行：差异行
/// 回答的是「改了哪几句」，把没动的上下文也塞回来，用户就得自己在几十行里找带 +/-
/// 的那几行。
fn prompt_diff_line_schema() -> Value {
    json!({
        "type": "object",
        "required": ["kind", "text"],
        "properties": {
            "kind": {
                "type": "string",
                "enum": ["added", "removed"],
                "description": "added = 这一版新加的一行；removed = 这一版删掉的一行（上一版有、这一版没有）"
            },
            "text": {
                "type": "string",
                "description": "那一行的原文（trimEnd 之后；行内空白原样保留）"
            }
        }
    })
}

/// 恢复尝试的趋势判读（对外 schema 名 `RecoveryTrend`，0.105.0）。
///
/// 三个计数是**累计数**（窗口内各结局的条数），不是连续数；「此刻该不该再改」只看
/// 最新两条（见 `Store::recovery_trend` 的文档），所以 `advice` 与 `latest` 必须
/// 一起读：只看计数会把「好-坏-好」看成「还不错」。
fn recovery_trend_schema() -> Value {
    json!({
        "type": "object",
        "required": ["attempts", "improving", "regressing", "stuck", "latest", "advice"],
        "properties": {
            "attempts": {
                "type": "integer",
                "minimum": 0,
                "maximum": 20,
                "description": "参与判读的恢复尝试条数（最多 20：趋势窗口）"
            },
            "improving": { "type": "integer", "minimum": 0, "description": "窗口内 verdict=better 的条数（累计数，不是连续数）" },
            "regressing": { "type": "integer", "minimum": 0, "description": "窗口内 verdict=worse 的条数（累计数，不是连续数）" },
            "stuck": { "type": "integer", "minimum": 0, "description": "窗口内 verdict=same（及任何非 better/worse 标签）的条数" },
            "latest": {
                "oneOf": [
                    { "$ref": "#/components/schemas/RecoveryAttempt" },
                    { "type": "null" }
                ],
                "description": "最新那一条恢复尝试（与 items[0] 同一条）；没有任何恢复尝试时是 null"
            },
            "advice": {
                "type": "string",
                "description": "此刻的建议。空串 = 「没有值得打断用户的话」，不是「数据缺失」：0 条或 1 条时恒为空串；\
                    最新两条都 worse → 建议先回退上一版提示词；最新一条 better → 空串；其余 → 建议先看停因、别再改提示词。\
                    0.106.0 追加：落到「其余」时，若当前那版 2 次以上都没变好（better=0）而 versions 里某一版曾经变好过 → \
                    改成「回到第 N 版再换个角度」（N 从 1 起）。只改文案，三个计数口径不变"
            }
        }
    })
}

/// 跨任务透视里的一个停因桶（0.108.0）。
fn stop_reason_bucket_schema() -> Value {
    json!({
           "type": "object",
           "required": ["reason", "label", "runs", "ok", "empty", "failed", "better", "same", "worse", "advice"],
           "properties": {
               "reason": {
                   "type": ["string", "null"],
                   "enum": ["text", "tools", "max_steps", "empty", "canceled", "error", null],
    "description": "库里的原始停因标签。null 是 0.100.0 之前那些没记停因的行——不是「未知标签」，是那一列当时还不存在；这个桶一定会出现在 byStopReason 里（排最后），丢掉它会让 runs 与各桶之和对不上"
               },
               "label": {
                   "type": "string",
                   "description": "中文说法。reason=null 时固定为「没记录（0.100.0 之前）」"
               },
               "runs": { "type": "integer", "minimum": 1, "description": "这一桶在窗口内的轮数" },
               "ok": { "type": "integer", "minimum": 0, "description": "其中 outcome=ok 的轮数" },
               "empty": { "type": "integer", "minimum": 0, "description": "其中 outcome=empty 的轮数（没报错但没产出）" },
               "failed": { "type": "integer", "minimum": 0, "description": "其中 outcome=failed 的轮数" },
               "better": { "type": "integer", "minimum": 0, "description": "只统计 verdict 非空的行：verdict=better 的轮数" },
               "same": { "type": "integer", "minimum": 0, "description": "只统计 verdict 非空的行：verdict=same 的轮数" },
               "worse": { "type": "integer", "minimum": 0, "description": "只统计 verdict 非空的行：verdict=worse 的轮数" },
               "advice": {
                   "type": "string",
    "description": "针对这一桶的一句话；没有针对性建议时是空串（不是「无建议」的另一种说法）。max_steps 桶建议先调 max_turn_steps；worse>better 建议回退上一版；failed 或 empty 占 40% 以上分别建议看错误文本 / 补收敛条件；NULL 桶建议先升级版本"
               }
           }
       })
}

/// 跨任务透视里的一条「该动手」任务（0.109.0）。
fn insight_target_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "scheduleId",
            "name",
            "runs",
            "failed",
            "empty",
            "lastLabel",
            "enabled",
            "lastMessageId"
        ],
        "properties": {
            "scheduleId": {
                "type": "string",
                "description": "任务 id，可直接拼 /api/session-schedules/{id} 去看它的时间线"
            },
            "name": { "type": "string", "description": "任务名（用户起的名，不是 id）" },
            "runs": {
                "type": "integer",
                "minimum": 2,
                "description": "这条任务在窗口内该停因（max_steps）的轮数，只数这些轮；至少 2 轮才会出现"
            },
            "failed": { "type": "integer", "minimum": 0, "description": "其中 outcome=failed 的轮数" },
            "empty": { "type": "integer", "minimum": 0, "description": "其中 outcome=empty 的轮数（没报错但没产出）" },
            "lastLabel": {
                "type": "string",
                "description": "这条任务在该停因最后一次出现时的中文标签；当前只收 max_steps，所以恒为「撞到步数上限」"
            },
            "enabled": {
                "type": "boolean",
                "description": "是否仍启用。名单只含 enabled=true 的任务，所以这里恒为 true；字段仍返回，供前端直接渲染开关而不必再查一次"
            },
            "lastMessageId": {
                "type": ["string", "null"],
                "description": "窗口内最近一轮 max_steps 的 message_id（0.111.0）：界面靠它给出「去看那一轮」的入口，点进去就是会话里最上面那条撞线的助手消息。null = 那几轮都没记 id（旧数据），不是「没有轮次」"
            }
        }
    })
}

/// `GET /api/session-schedules/insights` 的回执（0.108.0）。
fn schedule_insights_schema() -> Value {
    json!({
           "type": "object",
           "required": ["days", "since", "runs", "tasks", "byStopReason", "targets", "advice", "capacity"],
           "properties": {
               "days": { "type": "integer", "minimum": 1, "maximum": 365, "description": "实际生效的窗口天数（夹过之后的值）" },
               "since": {
                   "type": "string",
    "description": "窗口起点的 UTC 时刻（YYYY-MM-DDT00:00:00Z）。窗口按 ran_at >= 这一天的零点算，含当天；口径与 /api/skills/usage 一致（往前 days-1 天那天起）"
               },
               "runs": { "type": "integer", "minimum": 0, "description": "窗口内总轮数（等于各桶 runs 之和）" },
               "tasks": { "type": "integer", "minimum": 0, "description": "窗口内有过轮次的任务数（COUNT(DISTINCT schedule_id)）" },
               "byStopReason": {
                   "type": "array",
                   "items": { "$ref": "#/components/schemas/StopReasonBucket" },
                   "description": "按 runs 降序、reason 升序（同轮数时具体停因排在 NULL 桶之前）。NULL 桶一定在其中"
               },
               "targets": {
                   "type": "array",
                   "maxItems": 5,
                   "items": { "$ref": "#/components/schemas/InsightTarget" },
    "description": "该动手的具体任务（0.109.0）：只针对 max_steps（唯一「改容量就能解决、与措辞无关」的停因），只含 enabled 的任务，按该停因轮数降序、名字升序，最多 5 条。空数组是正常结果（没有集中的容量问题），不是错误"
               },
               "advice": {
                   "type": "array",
                   "maxItems": 3,
                   "items": { "type": "string" },
    "description": "全局结论，0–3 条：某停因 worse>better 且 runs>=3 → 建议停手别加字；max_steps 占 >=40% → 容量问题；empty 占 >=40% → 缺收敛条件；failed 占 >=40% → 先看错误与鉴权；都没命中 → 一条「没有明显集中的停因：继续按单条任务的时间线看」"
               },
               "capacity": {
                   "type": ["object", "null"],
                   "description": "「提高步数上限之后到底有没有用」（0.110.0）。null 表示从未记录过容量变更——那是「还没动手」，与「动了没管用」是两件事，不能混成一个值",
                   "required": ["changedAt", "field", "fromValue", "toValue", "runs", "stillMaxSteps", "verdict", "noEffectStreak", "advice"],
                   "properties": {
                       "changedAt": { "type": "string", "description": "最近一次容量变更的 UTC 时刻（RFC3339 毫秒），也是「变更前 / 变更后」的分界线" },
                       "field": { "type": "string", "description": "被改的容量字段；目前只有 maxTurnSteps" },
                       "fromValue": { "type": ["integer", "null"], "description": "改之前的值。null = 当时库里还没有这个值（首次显式设置）" },
                       "toValue": { "type": "integer", "description": "改之后的值" },
                       "runs": { "type": "integer", "minimum": 0, "description": "变更之后、**变更前曾撞过 max_steps 的那批任务**的轮数总数。不限时间窗口：这个问题的主语是一次具体的改动，不是「最近 30 天」" },
                       "stillMaxSteps": { "type": "integer", "minimum": 0, "description": "上述轮次中仍然以 max_steps 结束的条数" },
                       "verdict": {
                           "type": "string",
                           "enum": ["pending", "worked", "no-effect"],
                           "description": "三态：pending = 变更后还没有这类任务的轮次（不知道，不是没用）；worked = 那批任务一轮都没再撞线；no-effect = 仍然撞线（至少一轮 max_steps）"
                       },
                       "noEffectStreak": {
                           "type": "integer",
                           "minimum": 0,
                           "description": "连续几次容量改动的结论是 no-effect（0.111.0）。从最近一次往旧数，中间夹一次 worked 或 pending 就断；每条改动只看自己的窗口 [本次改动, 下一次改动)，最新一次到 now 为止"
                       },
                       "advice": {
                           "type": ["string", "null"],
                           "description": "只在 noEffectStreak>=2 时有值：连续两次调高上限都没用，就该承认「步数不是瓶颈」，去看这几条任务的工具调用为什么没收敛。括号里给出那两次改动的 N → M，便于复核是哪两次"
                       }
                   }
               }
           }
       })
}

/// `ScheduleInsights.capacity` 的独立 schema（0.110.0；组件区引用它）。
fn capacity_followup_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "description": "「提高步数上限之后到底有没有用」。null 表示从未记录过容量变更；判定只看变更前撞过 max_steps 的那批任务——把没撞过线的任务算进来，worked 会被稀释成必然",
        "required": ["changedAt", "field", "fromValue", "toValue", "runs", "stillMaxSteps", "verdict", "noEffectStreak", "advice"],
        "properties": {
            "changedAt": { "type": "string", "description": "最近一次容量变更的 UTC 时刻（RFC3339 毫秒），也是「变更前 / 变更后」的分界线" },
            "field": { "type": "string", "description": "被改的容量字段；目前只有 maxTurnSteps" },
            "fromValue": { "type": ["integer", "null"], "description": "改之前的值。null = 当时库里还没有这个值（首次显式设置）" },
            "toValue": { "type": "integer", "description": "改之后的值" },
            "runs": { "type": "integer", "minimum": 0, "description": "变更之后、变更前曾撞过 max_steps 的那批任务的轮数总数（不限窗口）" },
            "stillMaxSteps": { "type": "integer", "minimum": 0, "description": "上述轮次中仍然以 max_steps 结束的条数" },
            "verdict": {
                "type": "string",
                "enum": ["pending", "worked", "no-effect"],
                "description": "三态：pending = 变更后还没有这类任务的轮次（不知道，不是没用）；worked = 那批任务一轮都没再撞线；no-effect = 仍然撞线"
            },
            "noEffectStreak": {
                "type": "integer",
                "minimum": 0,
                "description": "连续几次容量改动的结论是 no-effect（0.111.0）：从最近一次往旧数，遇到 worked 或 pending 就断。窗口上界是「下一次改动」而不是 now——把后面几次的效果算进上一次，就会把「第一次没用」误判成「用了之后有效」"
            },
            "advice": {
                "type": ["string", "null"],
                "description": "只在 noEffectStreak>=2 时有值：连续两次调高上限都没用，步数就不是瓶颈。文案里带那两次改动的 N → M"
            }
        }
    })
}

/// 预设请求体 schema（POST 与 PATCH 共用；PATCH 靠“字段缺省即不改”实现局部更新）。
fn preset_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {
                "type": "string",
                "minLength": 1,
                "maxLength": 40,
                "description": "去首尾空白后 1..=40 个字符（按字符计），全局唯一，大小写不折叠"
            },
            "description": { "type": ["string", "null"] },
            "systemPrompt": { "type": "string", "description": "缺省空串；套用时原样写进物化人格" },
            "providerId": { "type": ["string", "null"] },
            "modelId": { "type": ["string", "null"] },
            "temperature": {
                "type": "number",
                "minimum": 0,
                "maximum": 2,
                "default": 0.7,
                "description": "越界 400，不做 clamp"
            },
            "topP": {
                "type": "number",
                "minimum": 0,
                "maximum": 1,
                "default": 1.0,
                "description": "越界 400，不做 clamp"
            },
            "maxTokens": {
                "type": "integer",
                "minimum": 1,
                "maximum": 200000,
                "default": 4096,
                "description": "越界 400，不做 clamp"
            },
            "approval": { "type": "string", "enum": ["auto", "ask", "read_only"], "default": "ask" },
            "allowedTools": {
                "type": "array",
                "maxItems": 64,
                "items": { "type": "string" },
                "description": "逐项 trim、去空、去重；空数组 = 不限制工具（与人设语义一致）"
            },
            "skills": {
                "type": "array",
                "maxItems": 32,
                "items": {
                    "type": "string",
                    "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$"
                },
                "description": "技能白名单：逐项 trim、去空、去重（保序），最多 32 项；\
                    每项须匹配 ^[a-z0-9][a-z0-9_-]{0,63}$，否则 400。\
                    套用后写进会话 meta.skills；空数组 = 不限制（meta 里移除该键）。\
                    白名单里允许写尚不存在的技能名，只影响过滤"
            },
            "memoryScope": { "type": "string", "enum": ["off", "session", "global"], "default": "session" },
            "timeAwareness": { "type": "boolean", "default": true },
            "autoCompact": { "type": "boolean", "default": true },
            "promptTemplate": {
                "type": ["string", "null"],
                "description": "提示词模板名；本机不认识也照存，只在 notice 里提示"
            },
            "workspaceDir": {
                "type": ["string", "null"],
                "description": "必须是绝对路径，否则 400；套用时写进会话，空值不动会话原值"
            }
        }
    })
}

/// 预设实例 schema（响应侧）：与 [`preset_schema`]（请求体）不同，这里只读，
/// 并且包含两个**服务端维护**的字段——`useCount` / `lastUsedAt`。
///
/// 客户端在 `POST` / `PATCH` 里传这两个键会被忽略（请求 schema 里也没有它们），
/// 它们只随「真正落库的套用」变化，`docs/API.md` 与
/// `docs/features/agent-presets.md` 的「使用计数」小节是同一份说明。
/// `SkillSummary`：`GET /api/skills` 的每项、`GET /api/skills/{name}` 的 `summary`，
/// 以及 `skill list --json` 的同一份形状。
///
/// `descriptionChars`（0.88.0）与 `thinDescription`（0.83.0）是一对派生字段：**都由服务端
/// 算好、永远下发**（不是客户端的判断），且**同源**——同一次 `trim` 得出的字符数，布尔就是
/// 它 `< 12`。所以两个都进 `required`：客户端（编辑器字数提示、CLI 的 `~`、体检）拿它们互相
/// 印证，响应里不会出现「12 字却算 thin」这种自相矛盾。
fn skill_summary_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "name", "description", "descriptionChars", "thinDescription", "enabled",
            "bytes", "updatedAt", "path", "warnings"
        ],
        "properties": {
            "name": { "type": "string", "description": "技能名，也是目录名" },
            "description": { "type": "string", "description": "一行说明；缺这段就由正文首行回落" },
            "descriptionChars": {
                "type": "integer",
                "minimum": 0,
                "description": "description 去首尾空白后的字符数（`trim().chars().count()`，\
                    一个汉字算 1，不按字节也不按显示宽度）。由 \
                    `lumen_store::description_chars` 算出，与 `thinDescription` 同一个 \
                    trim 结果；编辑器只显示这个数，不再自己数"
            },
            "thinDescription": {
                "type": "boolean",
                "description": "description 去空白后按字符数 < 12（中文字按 1 个字符算，不按显示宽度）。\
                    只是启发式：短描述的技能照样能用，只说明模型难判断什么时候该用它；\
                    `GET /api/doctor` 的 skills.thin-description 汇总的就是这个布尔"
            },
            "enabled": { "type": "boolean", "description": "是否注入清单" },
            "bytes": { "type": "integer", "description": "SKILL.md 字节数" },
            "updatedAt": { "type": "string", "description": "文件 mtime（RFC3339 毫秒）；取不到时退回读取时刻" },
            "path": { "type": "string", "description": "SKILL.md 的绝对路径（不是技能目录）" },
            "warnings": {
                "type": "array",
                "items": { "type": "string" },
                "description": "解析期间的软问题（frontmatter 名不一致、enabled 值不认识等）"
            }
        }
    })
}

/// `DraftSummary`：候选技能的列表项与详情头（详情只多一个 `body`）。
///
/// 与 [`skill_summary_schema`] 一样把 `descriptionChars` / `thinDescription` 声明成
/// `required`：草稿允许空描述（半成品也值得先落下来），所以空描述的草稿是 `0 字` +
/// `thinDescription: true`，它说的是「采纳前记得补一句什么时候该用它」，不是「这份草稿坏了」。
fn draft_summary_schema() -> Value {
    json!({
        "type": "object",
        "required": [
            "name", "description", "descriptionChars", "thinDescription", "proposedBy", "proposedAt",
            "sourceSession", "bytes", "updatedAt", "ageDays", "bucket", "warnings"
        ],
        "properties": {
            "name": { "type": "string", "description": "候选名（文件名），与技能名同规则" },
            "description": { "type": "string", "description": "一行说明；**允许为空串**" },
            "descriptionChars": {
                "type": "integer",
                "minimum": 0,
                "description": "与 SkillSummary.descriptionChars 同一口径（`trim()` 后按字符数）；\
                    空描述的草稿是 0，于是 `thinDescription` 必为 true"
            },
            "thinDescription": {
                "type": "boolean",
                "description": "与 SkillSummary.thinDescription 同一口径（trim 后 < 12 字符）；\
                    空描述的草稿必然是 true"
            },
            "proposedBy": { "type": "string", "description": "谁提的：session:s_xxx / agent / api" },
            "proposedAt": { "type": "string", "description": "提议时间（RFC3339）；frontmatter 坏了就退回 mtime" },
            "sourceSession": { "type": ["string", "null"], "description": "来自哪个会话；没有就 null" },
            "bytes": { "type": "integer", "description": "候选文件的字符数（含 frontmatter）" },
            "updatedAt": { "type": "string", "description": "沉睡分档的权威时间（RFC3339）" },
            "ageDays": { "type": "integer", "description": "updatedAt 距今天数（向下取整，未来时间算 0）" },
            "bucket": {
                "type": "string",
                "enum": ["fresh", "stale", "sleeping"],
                "description": "fresh < 7 天 ≤ stale < 30 天 ≤ sleeping"
            },
            "warnings": {
                "type": "array",
                "items": { "type": "string" },
                "description": "解析期间的软问题"
            }
        }
    })
}

fn agent_preset_schema() -> Value {
    let mut schema = preset_schema();
    let map = schema
        .as_object_mut()
        .expect("preset_schema() 恒为 JSON 对象");
    map.insert(
        "required".into(),
        json!(["id", "name", "createdAt", "updatedAt"]),
    );
    let properties = map["properties"]
        .as_object_mut()
        .expect("preset_schema() 恒有 properties");
    properties.insert(
        "id".into(),
        json!({ "type": "string", "description": "`pres_` + 16 个 hex 字符" }),
    );
    properties.insert(
        "createdAt".into(),
        json!({ "type": "string", "description": "RFC3339 毫秒时间戳" }),
    );
    properties.insert(
        "updatedAt".into(),
        json!({ "type": "string", "description": "RFC3339 毫秒时间戳；只有改内容才刷新" }),
    );
    properties.insert(
        "useCount".into(),
        json!({
            "type": "integer",
            "minimum": 0,
            "default": 0,
            "description": "被真正套用（落库到会话）的次数；预览不增、撤销不回退；\
                客户端传这个键会被忽略"
        }),
    );
    properties.insert(
        "lastUsedAt".into(),
        json!({
            "type": ["string", "null"],
            "description": "最近一次真正套用的 RFC3339 毫秒时间戳；从没套用过是 null；\
                客户端传这个键会被忽略"
        }),
    );
    schema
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
        // 查询参数先攒着：路径占位符是最后一并补的，这里直接写 `op["parameters"]`
        // 会被下面的 `path_parameters` 覆盖掉。
        let mut query_parameters: Vec<Value> = Vec::new();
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
        // 技能列表：每项是 SkillSummary（含 0.88.0 的 `descriptionChars` 与 `thinDescription`）。
        // 列表本身不做分页（技能是本地磁盘上几十个文件，`?query=` 在服务端过滤）。
        if method == "GET" && path == "/api/skills" {
            op["responses"]["200"] = json!({
                "description": "技能列表：{ items: [SkillSummary…], root }；items 按 name 升序，\
                    `descriptionChars`（trim 后字符数）与 `thinDescription`（该数 < 12）都由服务端\
                    算好、同源。\
                    ?enabledOnly=true 只留启用的，?query= 按名字或描述做小写子串过滤",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["items", "root"],
                            "properties": {
                                "items": {
                                    "type": "array",
                                    "items": { "$ref": "#/components/schemas/SkillSummary" }
                                },
                                "root": { "type": "string", "description": "技能根目录（<dataDir>/skills）" }
                            }
                        }
                    }
                }
            });
        }
        // 候选技能：模型只能「提」，采纳与丢弃只由人在页面/HTTP 触发。
        // 这里把五个接口的形状写清：`proposedBy` 缺省记 `api`，`overwrite` 缺省 false
        // （同名技能已存在时 409，指向 skill_write / /skills 页）。
        if let Some(rest) = path.strip_prefix("/api/skills/drafts") {
            match (method, rest) {
                ("GET", "") => {
                    query_parameters.push(json!({
                        "name": "bucket",
                        "in": "query",
                        "required": false,
                        "schema": {
                            "type": "string",
                            "enum": ["fresh", "stale", "sleeping"]
                        },
                        "description": "按沉睡分档过滤（大小写不敏感）：fresh = updatedAt 不到 7 天，\
                            stale = 7–29 天，sleeping = 30 天及以上；缺省返回全部。\
                            其它值 400（bucket 只能是 fresh / stale / sleeping）"
                    }));
                    op["responses"]["200"] = json!({
                        "description": "候选列表：{ count, items: [DraftSummary…] }；count 是过滤后的条数；\
                            items 按 proposedAt 降序、同名升序。每项带 descriptionChars 与 thinDescription\
                            （空描述的草稿是 0 字，必然 thin）",
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["count", "items"],
                                    "properties": {
                                        "count": { "type": "integer" },
                                        "items": {
                                            "type": "array",
                                            "items": { "$ref": "#/components/schemas/DraftSummary" }
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                ("POST", "/purge") => {
                    op["requestBody"] = json!({
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["olderThanDays"],
                                    "properties": {
                                        "olderThanDays": {
                                            "type": "integer",
                                            "minimum": 1,
                                            "maximum": 3650,
                                            "description": "按 updatedAt 的沉睡天数阈值（闭区间：>= 这个天数就命中）。\
                                                缺失、非整数或越界一律 400"
                                        },
                                        "dryRun": {
                                            "type": "boolean",
                                            "default": false,
                                            "description": "只算不删：matched/names 照常给，deleted 恒为 0"
                                        }
                                    }
                                }
                            }
                        }
                    });
                    op["responses"]["200"] = json!({
                        "description": "PurgeReport：{ matched, deleted, names }；names 按 updatedAt 升序（最久没动的在前），\
                            最多 200 个；单个文件删失败不中断，deleted 只算真删掉的。\
                            `/skills/drafts/purge` 是静态段，注册在 `/skills/drafts/{name}` 之前"
                    });
                }
                ("POST", "") => {
                    op["requestBody"] = json!({
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "required": ["name", "body"],
                                    "properties": {
                                        "name": {
                                            "type": "string",
                                            "description": "候选名：1–64 字符，小写字母或数字开头，只允许 a-z、0-9、_、-；与技能名同规则"
                                        },
                                        "description": {
                                            "type": "string",
                                            "description": "一行说明；缺省由正文首行回落"
                                        },
                                        "body": {
                                            "type": "string",
                                            "description": "Markdown 正文（不含 frontmatter），上限 256 KiB"
                                        },
                                        "sourceSession": {
                                            "type": "string",
                                            "description": "可选。这条经验来自哪个会话"
                                        },
                                        "proposedBy": {
                                            "type": "string",
                                            "description": "可选。谁提的：session:s_xxx / agent / api；缺省记 api"
                                        }
                                    }
                                }
                            }
                        }
                    });
                    op["responses"]["200"] = json!({
                        "description": "DraftSummary（name/description/descriptionChars/thinDescription/proposedBy/proposedAt/sourceSession/bytes/updatedAt/ageDays/bucket/warnings）；同名候选覆盖，同名真技能 409"
                    });
                    op["responses"]["409"] = json!({
                        "description": "同名技能已经存在：要改它用 PUT /api/skills/{name}（skill_write）"
                    });
                }
                ("GET", "/{name}") => {
                    op["responses"]["200"] = json!({
                        "description": "候选详情：{ ...DraftSummary, body }；名字不合法 400，不存在 404"
                    });
                }
                ("DELETE", "/{name}") => {
                    op["responses"]["200"] = json!({
                        "description": "{ deleted: true, name }；候选是人裁决出来的草稿，这里就是「丢弃」"
                    });
                }
                ("POST", "/{name}/promote") => {
                    op["requestBody"] = json!({
                        "required": false,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "type": "object",
                                    "properties": {
                                        "overwrite": {
                                            "type": "boolean",
                                            "default": false,
                                            "description": "同名技能已存在时是否覆盖；默认 false → 409"
                                        }
                                    }
                                }
                            }
                        }
                    });
                    op["responses"]["200"] = json!({
                        "description": "{ skill: <与 GET /api/skills/{name} 同形状>, promoted: true }；候选文件随即删除"
                    });
                    op["responses"]["409"] = json!({
                        "description": "同名技能已存在且 overwrite 不为 true"
                    });
                }
                _ => {}
            }
        }
        // 批量裁决：HTTP 整体 200，逐条结果自带 ok / code。这里把请求/响应形状与
        // 400 的四种成因写清，前端不必去猜 `byCode` 里是哪四个桶。
        if matches!((method, path), ("POST", "/api/approvals/resolve-batch")) {
            op["requestBody"] = json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["ids", "decision"],
                            "properties": {
                                "ids": {
                                    "type": "array",
                                    "minItems": 1,
                                    "maxItems": 200,
                                    "items": { "type": "string" },
                                    "description": "待裁决的 id；按请求顺序逐条处理，重复项只处理一次"
                                },
                                "decision": {
                                    "type": "string",
                                    "enum": ["allow", "deny"],
                                    "description": "同时收 approve / reject 作为同义词"
                                },
                                "scope": {
                                    "type": "string",
                                    "enum": ["once", "always"],
                                    "default": "once",
                                    "description": "always 只对工具审批有意义；批次里含页面动作（pa_）时整批 400"
                                },
                                "note": {
                                    "type": "string",
                                    "description": "只用于页面动作的 deny（撤回理由）；配 allow 时整批 400"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["200"] = json!({
                "description": "逐条结果：200 里可能混着 ok:false，单条失败不会把整批变成 4xx/5xx",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["results", "summary"],
                            "properties": {
                                "results": {
                                    "type": "array",
                                    "description": "顺序与请求里的 ids 一致（已去重）",
                                    "items": {
                                        "type": "object",
                                        "required": ["id", "ok"],
                                        "properties": {
                                            "id": { "type": "string" },
                                            "ok": { "type": "boolean" },
                                            "source": { "type": "string", "enum": ["tool", "page"] },
                                            "decision": { "type": "string", "enum": ["allow", "deny"] },
                                            "code": {
                                                "type": "string",
                                                "enum": ["not_found", "gone", "bad_request", "internal"]
                                            },
                                            "error": { "type": "string" }
                                        }
                                    }
                                },
                                "summary": {
                                    "type": "object",
                                    "required": ["total", "ok", "failed", "byCode"],
                                    "properties": {
                                        "total": { "type": "integer" },
                                        "ok": { "type": "integer" },
                                        "failed": { "type": "integer" },
                                        "byCode": {
                                            "type": "object",
                                            "required": ["not_found", "gone", "bad_request", "internal"],
                                            "properties": {
                                                "not_found": { "type": "integer" },
                                                "gone": { "type": "integer" },
                                                "bad_request": { "type": "integer" },
                                                "internal": { "type": "integer" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["400"] = json!({
                "description": "整批请求不成立：ids 为空 / 超过 200 条 / note 配 allow / scope=always 且含页面动作"
            });
            // 单条 id 不存在不是 404，而是 results 里的 ok:false + code:not_found。
            if let Some(responses) = op["responses"].as_object_mut() {
                responses.remove("404");
            }
        }
        // 预设列表：顺序是契约（名字升序，不随用量重排），所以写进 description；
        // 每项的 useCount / lastUsedAt 来自 `components.schemas.AgentPreset`。
        if matches!((method, path), ("GET", "/api/presets")) {
            op["responses"]["200"] = json!({
                "description": "按 `name ASC, id ASC` 排序（顺序不随使用计数变化）；\
                    每项的 `useCount` / `lastUsedAt` 只是展示用的历史事实",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["items", "count"],
                            "properties": {
                                "items": {
                                    "type": "array",
                                    "items": { "$ref": "#/components/schemas/AgentPreset" }
                                },
                                "count": { "type": "integer" }
                            }
                        }
                    }
                }
            });
        }
        // 单条预设读回来也是可读的 `AgentPreset`（含使用计数），不是请求体形状。
        if matches!((method, path), ("GET", "/api/presets/{id}")) {
            op["responses"]["200"] = json!({
                "description": "一条预设（含服务端维护的 useCount / lastUsedAt）",
                "content": {
                    "application/json": {
                        "schema": { "$ref": "#/components/schemas/AgentPreset" }
                    }
                }
            });
        }
        // 会话预设：可选字段多，把字段名与取值约束一次写全，前端不用回头翻 docs。
        if matches!(
            (method, path),
            ("POST", "/api/presets") | ("PATCH", "/api/presets/{id}")
        ) {
            let mut schema = preset_schema();
            if method == "POST" {
                schema["required"] = json!(["name"]);
            }
            op["requestBody"] = json!({
                "required": method == "POST",
                "content": { "application/json": { "schema": schema } }
            });
            op["responses"]["409"] = json!({
                "description": "预设名冲突：name 已被另一条预设占用（trim 后比较，大小写不折叠）"
            });
        }
        // 会话定时任务（0.95.0）。schema 名用对外形状 `Schedule` / `NewSchedule` /
        // `SchedulePatch`；Rust 侧类型叫 `SessionSchedule*` 只是因为 0.94.0 的编排计划
        // 已经占了 `Schedule` 与 `create_schedule` 那组方法名（见
        // `lumen-store/src/session_schedules.rs` 的模块注释）。
        match (method, path) {
            ("GET", "/api/session-schedules") => {
                query_parameters.push(json!({
                    "name": "session",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "string" },
                    "description": "只列某个会话的定时任务；空串或缺省 = 全库"
                }));
                op["responses"]["200"] = json!({
                    "description": "定时任务列表：{ items: [Schedule…], count }，按 nextRunAt 升序、id 兜底",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": ["items", "count"],
                                "properties": {
                                    "items": {
                                        "type": "array",
                                        "items": { "$ref": "#/components/schemas/Schedule" }
                                    },
                                    "count": { "type": "integer", "minimum": 0 }
                                }
                            }
                        }
                    }
                });
            }
            ("POST", "/api/session-schedules") => {
                op["requestBody"] = json!({
                    "required": true,
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/NewSchedule" }
                        }
                    }
                });
                op["responses"]["201"] = json!({
                    "description": "已创建；nextRunAt = now + everySecs（创建不立刻跑，避免保存瞬间凭空多出一轮）",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/Schedule" }
                        }
                    }
                });
                op["responses"]["400"] = json!({
                    "description": "everySecs 越界（「everySecs 必须在 60 到 2592000 之间（秒）」）、\
                        name/prompt 为空或过长、sessionId 为空"
                });
            }
            ("GET", "/api/session-schedules/insights") => {
                query_parameters.push(json!({
                    "name": "days",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "integer", "minimum": 1, "maximum": 365, "default": 30 },
                    "description": "时间窗天数，缺省 30。显式值必须是 1–365 的整数，0 / 366 / -1 / abc / 小数 / 空串 → 400，\
                        消息固定为「days 必须是 1–365 的整数」；越界不 clamp——窗口会改变结论，\
                        悄悄改成 30 天等于替调用方回答了一个他没问的问题"
                }));
                op["responses"]["200"] = json!({
                    "description": "{ days, since, runs, tasks, byStopReason: [StopReasonBucket…], targets: [InsightTarget…], advice: [string…] }（0.108.0 / targets 0.109.0）。\
                        两条 SQL（同一窗口）：GROUP BY stop_reason, outcome, verdict 归桶；\
                        再 JOIN 任务表按 schedule_id, stop_reason, outcome 聚合出 targets，都没有 N+1。\
                        byStopReason 按 runs 降序、reason 升序（同轮数时具体停因排在 NULL 桶之前）；\
                        reason 为 null 的那一桶**一定存在**：那是 0.100.0 之前的行（当时还没有 stop_reason 列），\
                        标签固定「没记录（0.100.0 之前）」——把它丢掉会让 runs 与各桶之和对不上，\
                        而「数据比行为少」正是读这份回执时最该知道的事。\
                        better/same/worse 只统计 verdict 非空的行（verdict 只写在「恢复后第一轮」），\
                        不认识的 verdict 标签不计数：读侧不认识它，就不能替它宣称任何一种结局。\
                        targets 只针对 max_steps（唯一「改容量就能解决、与措辞无关」的停因）、只含 enabled 的任务，\
                        按该停因轮数降序、名字升序，最多 5 条；空数组是正常结果，不是错误。\
                        顶层 advice 是 0–3 条全局结论；每桶的 advice 可以是空串（没有针对性建议就不硬凑）。\
                        没有任务、或窗口内没跑过 → 仍是 200（runs: 0、tasks: 0、空数组 + 一句兜底建议）",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/ScheduleInsights" }
                        }
                    }
                });
                op["responses"]["400"] = json!({
                    "description": "days 不是 1–365 的整数（含 0 / 366 / -1 / abc / 小数 / 空串）；\
                        文案固定为「days 必须是 1–365 的整数」"
                });
                // 这条路径没有 id：没有「不存在的资源」可查，默认那条 404「资源不存在」
                // 在这里是假的可能性。文档多给一个错误码，客户端就会多写一条永远进不去的
                // 分支——与冲突裁决那条同理。
                if let Some(responses) = op["responses"].as_object_mut() {
                    responses.remove("404");
                }
            }
            ("GET", "/api/session-schedules/{id}") => {
                op["responses"]["200"] = json!({
                    "description": "一条定时任务",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/Schedule" }
                        }
                    }
                });
            }
            ("PATCH", "/api/session-schedules/{id}") => {
                op["requestBody"] = json!({
                    "required": true,
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/SchedulePatch" }
                        }
                    }
                });
                op["responses"]["200"] = json!({
                    "description": "更新后的整行；只有改 everySecs、或 enabled 从 false 变 true 才重算 nextRunAt\
                        （改名字/提示词不动时间表；禁用保留原值）",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/Schedule" }
                        }
                    }
                });
            }
            ("DELETE", "/api/session-schedules/{id}") => {
                op["responses"]["204"] = json!({ "description": "已删除（无响应体）" });
                op["responses"]["404"] = json!({
                    "description": "定时任务不存在（重复删除同样是 404，不静默成功）"
                });
            }
            ("POST", "/api/session-schedules/{id}/run") => {
                op["responses"]["200"] = json!({
                    "description": "{ due: true, schedule }：只把 nextRunAt 拉到 now，真正执行由下一轮 tick 负责，\
                        因此 runs / lastRunAt 都不变",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": ["due", "schedule"],
                                "properties": {
                                    "due": { "type": "boolean" },
                                    "schedule": { "$ref": "#/components/schemas/Schedule" }
                                }
                            }
                        }
                    }
                });
                op["responses"]["400"] = json!({
                    "description": "任务已禁用：先启用再手动触发（置了 due 也不会被调度器领走）"
                });
            }
            ("POST", "/api/session-schedules/{id}/resume") => {
                op["responses"]["200"] = json!({
                    "description": "恢复后的整行：enabled=true、pausedReason=null、\
                        recoveredAt=now（0.104.0，「恢复的时刻」）。\
                        **不改 nextRunAt**——已经到点的任务会被下一轮 tick 立刻领走（这就是\
                        「点开始马上跑一轮」），没到点则保持原节奏（恢复不是重置周期）。\
                        两个字段分工不同：nextRunAt 说「下次什么时候跑」，recoveredAt 说\
                        「改动发生在什么时候」——后者是「恢复后第一轮要不要做对比」的开关，\
                        该轮记完之后自己清回 null",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/Schedule" }
                        }
                    }
                });
                op["responses"]["404"] = json!({
                    "description": "定时任务不存在（「定时任务 {id} 不存在」）"
                });
            }
            ("GET", "/api/session-schedules/{id}/runs") => {
                query_parameters.push(json!({
                    "name": "limit",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 },
                    "description": "最多读多少轮，缺省 20。显式值必须是 1–200 的整数，\
                        0 / 201 / -1 / abc / 小数 / 空串 → 400，消息固定为「limit 必须是 1–200 的整数」；\
                        越界不 clamp：静默截断会让客户端按没生效的页长算「还有没有下一轮」"
                }));
                op["responses"]["200"] = json!({
                    "description": "{ count, items: [ScheduleRun…] }，按 ranAt 降序、id 兜底（最新在前）。\
                        count 是**本次返回的条数**，不是历史总数：每任务只留最新 50 轮（0.99.0），\
                        报「总数」会让人以为能翻页。\
                        0.104.0 起每项还带 verdict / baselineRuns / baselineOk：这三列只在\
                        「恢复后第一轮」有值，其余轮次（含所有旧行）是 null——读法上「最近一条\
                        带 verdict 的历史」就是「改动生效后的那一轮」，不需要客户端自己找分界点",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": ["count", "items"],
                                "properties": {
                                    "count": { "type": "integer", "minimum": 0, "maximum": 200 },
                                    "items": {
                                        "type": "array",
                                        "items": { "$ref": "#/components/schemas/ScheduleRun" }
                                    }
                                }
                            }
                        }
                    }
                });
                op["responses"]["400"] = json!({
                    "description": "limit 不是 1–200 的整数（含 0 / 201 / -1 / abc / 小数 / 空串）；\
                        文案固定为「limit 必须是 1–200 的整数」。参数校验排在 404 之前"
                });
                op["responses"]["404"] = json!({
                    "description": "定时任务不存在（「定时任务 {id} 不存在」）。删掉的任务再查历史是 404，\
                        不是空数组——空数组会被误读成「任务还在，只是最近没跑过」"
                });
            }
            ("GET", "/api/session-schedules/{id}/rescue") => {
                op["responses"]["200"] = json!({
                    "description": "{ schedule, pausedReason, runs, diagnosis, suggestions, draftPrompt, alreadyHasClause, previousPrompts }（0.103.0，previousPrompts 为 0.105.0 新增）。\
                        只读：不恢复任务、不改库、不调用模型。runs 固定取最近 5 条（最新在前），\
                        每项只带 ranAt / outcome / steps / stopReason / summary / error —— summary 恒为 null，\
                        历史表里没有逐轮摘要（lastSummary 只在任务行上保留最近一次）。\
                        diagnosis.stopReasons 按停因分组计数，count 降序、同 count 按 label 升序；\
                        outcome=failed 的轮次优先归入 reason=error/label=出错，stopReason 为 NULL 时不算「没记录停因」。\
                        pausedReason 为 null（没被暂停）时仍是 200：headline 写「这个任务没有被自动暂停」、\
                        suggestions 只剩「把触发间隔调大」一条、draftPrompt 原样返回。\
                        previousPrompts 是被**替换掉**的旧提示词（最新在前，最多 5 条），**不含当前这一版**：\
                        每任务最多留 20 条（写侧剪枝），读侧取 20 条再过滤掉与当前文案逐字相同的（A→B→A 会产生这种条目）、\
                        截到 5 条；没有任何历史就是空数组（不是 null），未知 id 仍是 404",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": [
                                    "schedule", "pausedReason", "runs", "diagnosis", "suggestions",
                                    "draftPrompt", "alreadyHasClause", "previousPrompts"
                                ],
                                "properties": {
                                    "schedule": { "$ref": "#/components/schemas/Schedule" },
                                    "pausedReason": { "type": ["string", "null"] },
                                    "runs": { "type": "array", "items": { "type": "object" } },
                                    "diagnosis": { "type": "object" },
                                    "suggestions": { "type": "array", "items": { "type": "string" } },
                                    "draftPrompt": { "type": "string" },
                                    "alreadyHasClause": { "type": "boolean" },
                                    "previousPrompts": {
                                        "type": "array",
                                        "maxItems": 5,
                                        "items": { "$ref": "#/components/schemas/SchedulePrompt" },
                                        "description": "被替换掉的旧提示词，最新在前，最多 5 条，不含当前这一版；没有历史是空数组"
                                    }
                                }
                            }
                        }
                    }
                });
                op["responses"]["404"] = json!({
                    "description": "定时任务不存在（「定时任务 {id} 不存在」）"
                });
            }
            ("GET", "/api/session-schedules/{id}/attempts") => {
                query_parameters.push(json!({
                    "name": "limit",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 },
                    "description": "最多读多少条恢复尝试，缺省 10。显式值必须是 1–50 的整数，\
                        0 / 51 / -1 / abc / 小数 / 空串 → 400，消息固定为「limit 必须是 1–50 的整数」；\
                        越界不 clamp。它只决定 items 看到几条；trend 固定看最近 20 条，\
                        versions 恒为全量（版本数由提示词历史决定，战绩也是全量统计）"
                }));
                op["responses"]["200"] = json!({
                    "description": "{ items: [RecoveryAttempt…], trend: RecoveryTrend, versions: [PromptVersion…] }\
                        （0.106.0 起多 versions；items/trend 的字段名与含义未变，items[] 多 promptIndex）。\
                        items 只含 `verdict IS NOT NULL` 的行——那正是每一次「恢复后的第一轮」，\
                        按 ranAt 降序、id 兜底（最新在前），`limit` 缺省 10、上限 50；\
                        每条的 promptIndex 说明它跑的时候用的是哪一版提示词。\
                        trend 与 items **同源**（同一张表、同一条过滤），内部固定读最近 20 条：\
                        attempts 是窗口内条数，improving / regressing / stuck 是窗口内各结局的**累计数**（不是连续数），\
                        latest 是最新那一条（没有恢复尝试时是 null），advice 是「此刻该不该再改提示词」的一句话\
                        （0 条或 1 条时为空串；最新两条都 worse → 建议回退上一版；最新一条 better → 空串；\
                        其余 → 建议先看停因、别再改提示词；当前那版 2 次以上都没变好但某版曾经变好过 → 建议回到第 N 版）。\
                        因为 trend.latest 与 items[0] 都是「最新一条」，两者恒等——limit 传 1 也够拿到完整判读。\
                        versions 由旧到新、最后一版即当前 prompt，**不受 limit 影响**（版本数最多 21：20 行历史 + 当前），\
                        每版的 attempts/better/same/worse 是**全量**统计——不随翻页变，这是它与 items 的口径区别；\
                        每版另带 diff / diffTruncated（0.107.0）：相对上一版的行级差异，只含变化行、\
                        先 removed 后 added、最多 40 条（超了置 diffTruncated=true），最早那一版恒为空数组",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": ["items", "trend", "versions"],
                                "properties": {
                                    "items": {
                                        "type": "array",
                                        "maxItems": 50,
                                        "items": { "$ref": "#/components/schemas/RecoveryAttempt" }
                                    },
                                    "trend": { "$ref": "#/components/schemas/RecoveryTrend" },
                                    "versions": {
                                        "type": "array",
                                        "minItems": 1,
                                        "maxItems": 21,
                                        "items": { "$ref": "#/components/schemas/PromptVersion" }
                                    }
                                }
                            }
                        }
                    }
                });
                op["responses"]["400"] = json!({
                    "description": "limit 不是 1–50 的整数（含 0 / 51 / -1 / abc / 小数 / 空串）；\
                        文案固定为「limit 必须是 1–50 的整数」。参数校验排在 404 之前"
                });
                op["responses"]["404"] = json!({
                    "description": "定时任务不存在（「定时任务 {id} 不存在」）。\
                        没有任何恢复尝试是 200 + 空 items（trend.latest=null、advice 为空串），不是 404"
                });
            }
            _ => {}
        }
        // 套用预设是唯一会同时动人格与会话的路由：响应里把两部分都回给前端。
        if matches!((method, path), ("POST", "/api/sessions/{id}/preset")) {
            op["requestBody"] = json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["presetId"],
                            "properties": {
                                "presetId": {
                                    "type": "string",
                                    "description": "预设 id（pres_ 开头）；不存在返回 404"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["200"] = json!({
                "description": "套用结果：session 为新状态，persona 为物化的人格（id 恒为 preset:<presetId>）",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["session", "persona", "notice"],
                            "properties": {
                                "session": { "type": "object" },
                                "persona": { "type": "object" },
                                "notice": {
                                    "type": "string",
                                    "description": "说明真正改了哪几项，例如「已套用「深度研究」：人设、模型 x、工具白名单 3 个」"
                                }
                            }
                        }
                    }
                }
            });
        }
        // 预览套用：与 POST 套用共用同一份计算，但只读不写。
        if matches!(
            (method, path),
            ("GET", "/api/sessions/{id}/preset/{preset_id}/preview")
        ) {
            op["responses"]["200"] = json!({
                "description": "预览结果：不写会话与人格（personaCreated=true 只表示套用时会新建）",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["notice", "applied", "changes", "persona"],
                            "properties": {
                                "notice": {
                                    "type": "string",
                                    "description": "与套用同构、前缀为「将套用」，例如「将套用「深度研究」：人设、模型 x、技能白名单 2 项」"
                                },
                                "applied": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "将变化的项，与 notice 冒号后的列表逐项一致"
                                },
                                "changes": {
                                    "type": "array",
                                    "description": "逐字段差异；before=null 表示原来没有，after=null 表示将被移除（如清空技能白名单时 meta.skills 被删）",
                                    "items": {
                                        "type": "object",
                                        "required": ["field", "label", "before", "after"],
                                        "properties": {
                                            "field": {
                                                "type": "string",
                                                "enum": ["personaId", "providerId", "modelId", "workspaceDir", "promptTemplate", "allowedTools", "skills"]
                                            },
                                            "label": { "type": "string" },
                                            "before": {},
                                            "after": {}
                                        }
                                    }
                                },
                                "persona": {
                                    "type": ["object", "null"],
                                    "description": "将要物化/刷新的那条人格（id 恒为 preset:<presetId>）",
                                    "properties": {
                                        "id": { "type": "string" },
                                        "name": { "type": "string" }
                                    }
                                },
                                "personaCreated": {
                                    "type": "boolean",
                                    "description": "人格行当前不存在：套用会新建，预览不会"
                                }
                            }
                        }
                    }
                }
            });
        }
        // 撤销预设：只按 meta.presetUndo 回退一步；两次 409（没得撤 / 改过）文案不同。
        if matches!((method, path), ("POST", "/api/sessions/{id}/preset/undo")) {
            op["responses"]["200"] = json!({
                "description": "撤销结果：session 为还原后的状态；restored 与 notice 冒号后的列表逐项一致",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["session", "restored", "notice"],
                            "properties": {
                                "session": { "type": "object" },
                                "restored": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "真正还原的项，例如 [\"人设\", \"模型 m1\", \"技能白名单\"]；值为 null 的字段记作「<项>（已清除）」"
                                },
                                "notice": {
                                    "type": "string",
                                    "description": "例如「已撤销「深度研究」：人设、模型 m1、技能白名单」"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["409"] = json!({
                "description": "两种冲突：会话没有 meta.presetUndo（这个会话没有可撤销的预设套用）；或套用之后又被改过，文案列出字段名（如「模型、技能白名单」）"
            });
            if let Some(responses) = op["responses"].as_object_mut() {
                responses.insert("404".to_string(), json!({ "description": "会话不存在" }));
            }
        }
        // 新建会话可以带 presetId：等价「建会话 → 立刻套用该预设」，响应形状不变。
        if matches!((method, path), ("POST", "/api/sessions")) {
            op["requestBody"] = json!({
                "required": false,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "title": { "type": "string" },
                                "personaId": { "type": "string" },
                                "providerId": { "type": "string", "description": "显式值优先于预设" },
                                "modelId": { "type": "string", "description": "显式值优先于预设" },
                                "workspaceDir": { "type": "string", "description": "显式值优先于预设" },
                                "systemPromptOverride": { "type": "string" },
                                "presetId": {
                                    "type": "string",
                                    "description": "存在则建会话后立刻套用：物化 persona:preset:<id>，写 meta.presetId/presetAppliedAt；不存在返回 404"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["200"] = json!({
                "description": "Session（与不带 presetId 时形状相同；套用产生的 notice 不进响应）"
            });
        }
        // 会话 PATCH：除常规字段外，`skills` 让会话自己设技能白名单——与预设写的
        // 是同一个 `meta.skills`，只是不走预设；后写的一方覆盖先写的。
        if matches!((method, path), ("PATCH", "/api/sessions/{id}")) {
            op["requestBody"] = json!({
                "required": false,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "title": {
                                    "type": ["string", "null"],
                                    "description": "空白不改；超过 120 字符截到前 120 个字符"
                                },
                                "personaId": { "type": ["string", "null"], "description": "空白不改" },
                                "providerId": { "type": ["string", "null"], "description": "空白不改" },
                                "modelId": { "type": ["string", "null"], "description": "空白不改" },
                                "systemPromptOverride": {
                                    "type": ["string", "null"],
                                    "description": "空串清除，null 不改"
                                },
                                "archived": { "type": ["boolean", "null"], "description": "写 status: archived/active" },
                                "pinned": { "type": ["boolean", "null"] },
                                "workspaceDir": {
                                    "type": ["string", "null"],
                                    "description": "相对启动根解析；空串重置到根"
                                },
                                "routingMode": {
                                    "type": ["string", "null"],
                                    "enum": ["fixed", "auto", ""],
                                    "description": "写 meta.routing；空白移除该键"
                                },
                                "skills": {
                                    "type": "array",
                                    "maxItems": 32,
                                    "items": {
                                        "type": "string",
                                        "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$"
                                    },
                                    "description": concat!(
                                        "技能白名单：逐项 trim、去空、去重（保序），最多 32 项；",
                                        "每项须匹配 ^[a-z0-9][a-z0-9_-]{0,63}$，否则 400（技能名不合法）。",
                                        "非空写进会话 meta.skills；空数组 [] = 不限制，并**移除 meta.skills 键**；",
                                        "字段缺省则保持原值。与预设套用写的是同一个键，后写覆盖先写"
                                    )
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["500"] = json!({
                "description": "会话 meta 不是对象（数据损坏）"
            });
        }
        // 复制：名字按「副本 / 副本 2 …」顺延，试到 20 个仍被占才 409；不物化人格。
        if matches!((method, path), ("POST", "/api/presets/{id}/duplicate")) {
            op["responses"]["200"] = json!({
                "description": "复制结果：preset 为新预设（名字带「副本」编号），notice 说明最终名字",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["preset", "notice"],
                            "properties": {
                                "preset": { "type": "object" },
                                "notice": {
                                    "type": "string",
                                    "description": "例如「已复制为「深度研究 副本 2」」"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["409"] = json!({
                "description": "「副本」编号 1..=20 全被占用"
            });
        }
        // 导出：返回的是「配方」，响应头带 attachment 文件名（ASCII slug）。
        // 默认 `/1`（只带白名单名字）；`?withSkills=1` 升到 `/2`，把技能正文一起带走。
        if matches!((method, path), ("GET", "/api/presets/{id}/export")) {
            query_parameters.push(json!({
                "name": "withSkills",
                "in": "query",
                "required": false,
                "schema": { "type": "string", "enum": ["1", "true"] },
                "description": "只有 `1` / `true` 生效（大小写不敏感，其余值一律当没传）：\
                    带上技能正文时 format 为 lumen-preset/2 并多出 skills / skillsOmitted；\
                    不带时输出与 lumen-preset/1 逐字节一致"
            }));
            op["responses"]["200"] = json!({
                "description": "预设配方 JSON：{format, exportedAt, preset}，不含 id/createdAt/updatedAt。\
                    默认 format=lumen-preset/1、只有 preset.skills 里的名字；\
                    withSkills=1 时 format=lumen-preset/2，额外带 skills:[{name,content}]（按 preset.skills \
                    顺序、只含确实存在的技能）与 skillsOmitted:[name]（缺失/读失败的名字，没有则整个键省略）。\
                    响应头 content-type: application/json; charset=utf-8、\
                    content-disposition: attachment; filename=\"lumen-preset-<slug>.json\"",
                "headers": {
                    "content-disposition": {
                        "schema": { "type": "string" },
                        "description": "attachment; filename=\"lumen-preset-<slug>.json\"；slug 只保留名字里的 ASCII 字母数字，空则用 preset"
                    }
                },
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["format", "exportedAt", "preset"],
                            "properties": {
                                "format": {
                                    "type": "string",
                                    "enum": [
                                        crate::routes::presets::PRESET_FORMAT,
                                        crate::routes::presets::PRESET_FORMAT_V2
                                    ],
                                    "description": "lumen-preset/1（默认）或 lumen-preset/2（withSkills=1）"
                                },
                                "exportedAt": { "type": "string", "format": "date-time" },
                                "preset": { "type": "object", "description": "不含 id / createdAt / updatedAt" },
                                "skills": {
                                    "type": "array",
                                    "description": "仅 lumen-preset/2 出现；顺序与 preset.skills 一致，只收确实存在、读得出来的技能",
                                    "items": {
                                        "type": "object",
                                        "required": ["name", "content"],
                                        "properties": {
                                            "name": { "type": "string" },
                                            "content": { "type": "string", "description": "SKILL.md 原文（含 frontmatter）" }
                                        }
                                    }
                                },
                                "skillsOmitted": {
                                    "type": "array",
                                    "description": "仅当有缺失/读失败的名字时出现：这些名字还在 preset.skills 里，但正文没带走",
                                    "items": { "type": "string" }
                                }
                            }
                        }
                    }
                }
            });
        }
        // 导入：外部文件不可信，preset 整份重校验；format 不对 400，重名看 renameOnConflict。
        // `/2` 额外带技能：先写技能再建预设，改名/跳过之后白名单改成实际落地的名字。
        if matches!((method, path), ("POST", "/api/presets/import")) {
            let mut inner = preset_schema();
            inner["required"] = json!(["name"]);
            op["requestBody"] = json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["format", "preset"],
                            "properties": {
                                "format": {
                                    "type": "string",
                                    "enum": [
                                        crate::routes::presets::PRESET_FORMAT,
                                        crate::routes::presets::PRESET_FORMAT_V2
                                    ],
                                    "description": "只认 lumen-preset/1 与 lumen-preset/2，其余 400：\
                                        不认识的预设格式：X（期望 lumen-preset/1 或 lumen-preset/2）。\
                                        /1 里的 skills 不读（旧格式语义就是只搬名字）"
                                },
                                "preset": inner,
                                "renameOnConflict": {
                                    "type": "boolean",
                                    "default": false,
                                    "description": "为真时重名自动改名（同 duplicate 的编号规则）；为假 409"
                                },
                                "skills": {
                                    "type": "array",
                                    "description": "lumen-preset/2 的技能正文；名字不在 preset.skills 白名单里的条目\
                                        不落地，计入响应 skills.ignored",
                                    "items": {
                                        "type": "object",
                                        "required": ["name", "content"],
                                        "properties": {
                                            "name": { "type": "string", "description": "小写字母/数字/连字符/下划线，1–64 字符" },
                                            "content": { "type": "string", "description": "SKILL.md 原文，非空且 ≤256 KiB" }
                                        }
                                    }
                                },
                                "skillConflict": {
                                    "type": "string",
                                    "enum": ["rename", "skip", "overwrite"],
                                    "default": "rename",
                                    "description": "同名技能已存在时：rename 用 名字-2…名字-21 找空位\
                                        （20 个都占满则 409 并点名技能）；skip 保留本机的、跳过这条；\
                                        overwrite 用包里的正文覆盖"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["200"] = json!({
                "description": "导入结果：renamed 表示预设是否因重名改了名字；skills 是技能落地统计。\
                    /1 导入时 skills 恒为全 0、names 为空数组",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["preset", "notice", "renamed", "skills"],
                            "properties": {
                                "preset": { "type": "object" },
                                "notice": { "type": "string" },
                                "renamed": { "type": "boolean" },
                                "skills": {
                                    "type": "object",
                                    "required": ["imported", "renamed", "skipped", "overwritten", "ignored", "names"],
                                    "properties": {
                                        "imported": { "type": "integer", "description": "新写入的技能数" },
                                        "renamed": { "type": "integer", "description": "改名后写入的技能数" },
                                        "skipped": { "type": "integer", "description": "skillConflict=skip 时保留本机、未写入的技能数" },
                                        "overwritten": { "type": "integer", "description": "skillConflict=overwrite 覆盖写入的技能数" },
                                        "ignored": { "type": "integer", "description": "包里有但没落地的条目数：名字不在 preset.skills 白名单里，或同名重复出现" },
                                        "names": {
                                            "type": "array",
                                            "description": "预设最终引用的技能名（顺序同 preset.skills；改名/跳过后是落地后的名字）",
                                            "items": { "type": "string" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["400"] = json!({
                "description": "format 不是 lumen-preset/1 或 /2、preset 任一字段非法、skillConflict 不是三个值之一，\
                    或技能条目非法（技能名不合法 / 正文为空 / 正文 >256 KiB / 技能正文总量 >4 MiB，消息里点名是哪个技能）"
            });
            op["responses"]["409"] = json!({
                "description": "名称已存在且 renameOnConflict 为 false；或 skillConflict=rename 时 名字-2…名字-21 都被占用"
            });
        }
        // 技能检索：`q` 必填（trim 后为空 400），`limit` 缺省 10、夹到 1–50。
        // 响应里的 `partial` 由 `total > hits.length` 推出，`refreshed` 是本次
        // 因指纹变化重读的篇数（0 = 命中进程内缓存）。
        if method == "GET" && path == "/api/skills/search" {
            query_parameters.push(json!({
                "name": "q",
                "in": "query",
                "required": true,
                "schema": { "type": "string" },
                "description": "查询串。缺失或 trim 后为空 → 400「q 不能为空」"
            }));
            query_parameters.push(json!({
                "name": "limit",
                "in": "query",
                "required": false,
                "schema": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 },
                "description": "返回条数；缺省 10，越界夹到 1–50（0 → 1，999 → 50）"
            }));
            op["responses"]["200"] = json!({
                "description": "检索结果。total 是命中总数（不受 limit 影响）；scanned 是索引比对过的\
                    篇数（技能白名单等过滤都在其后）；refreshed 是本次因 (name, bytes, updatedAt)\
                    指纹变化而重读的篇数（0 = 全命中缓存）；partial = total > hits.length。\
                    HTTP 没有会话上下文，不套会话/预设的技能白名单：搜的是整个库",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["query", "total", "scanned", "refreshed", "partial", "hits"],
                            "properties": {
                                "query": { "type": "string", "description": "原样 trim 后的查询串" },
                                "total": { "type": "integer", "description": "命中的技能总数（可大于 hits.length）" },
                                "scanned": { "type": "integer", "description": "本次索引比对过的篇数" },
                                "refreshed": { "type": "integer", "description": "因指纹变化重读的篇数；0 表示命中缓存" },
                                "partial": { "type": "boolean", "description": "total > hits.length" },
                                "hits": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["name", "description", "enabled", "score", "lines"],
                                        "properties": {
                                            "name": { "type": "string" },
                                            "description": { "type": "string" },
                                            "enabled": { "type": "boolean" },
                                            "score": {
                                                "type": "integer",
                                                "description": "命中 token 分 + 稀有词/字段加权；只用于排序"
                                            },
                                            "lines": {
                                                "type": "array",
                                                "items": { "type": "string" },
                                                "description": "正文里的命中行（最多 3 条、每条截到 160 字符）；\
                                                    只在名字/说明里命中时为空数组"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["400"] = json!({
                "description": "q 缺失或 trim 后为空（「q 不能为空」）；limit 不是整数"
            });
        }
        // 索引体检：每次都先 refresh 再取 stats，所以数字一定是当前的。
        if method == "GET" && path == "/api/skills/index" {
            op["responses"]["200"] = json!({
                "description": "索引规模。请求先按指纹 refresh 再取 stats；refreshed 是这次 refresh\
                    重读的篇数（0 = 目录没变）",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["docs", "tokens", "postings", "droppedDocs", "droppedTokens", "refreshed"],
                            "properties": {
                                "docs": { "type": "integer", "description": "已索引的技能篇数（单库上限 2000）" },
                                "tokens": { "type": "integer", "description": "词表大小（上限 10 万）" },
                                "postings": { "type": "integer", "description": "倒排项总数（上限 200 万）" },
                                "droppedDocs": { "type": "integer", "description": "因篇数上限而未收录的技能数" },
                                "droppedTokens": { "type": "integer", "description": "因词表/倒排项上限而未收录的 token 数" },
                                "refreshed": { "type": "integer", "description": "本次 refresh 重读的篇数" }
                            }
                        }
                    }
                }
            });
        }
        // 技能使用台账：只读窗口。`days` 缺省 7，非整数/越界一律 400（同一句文案），
        // 不做 clamp；`since` 与 `day` 全部按 UTC 天算。没有写入口是刻意的：
        // 台账由程序写（提示词挑中 / 检索命中 / `skill_read` 成功），不是用户写。
        if method == "GET" && path == "/api/skills/usage" {
            query_parameters.push(json!({
                "name": "days",
                "in": "query",
                "required": false,
                "schema": { "type": "integer", "minimum": 1, "maximum": 365, "default": 7 },
                "description": "窗口天数（UTC 天）。缺省 7；非整数或越界 → 400，\
                    消息固定为「days 必须是 1–365 的整数」，不静默 clamp"
            }));
            query_parameters.push(json!({
                "name": "thinOnly",
                "in": "query",
                "required": false,
                "schema": { "type": "boolean", "default": false },
                "description": "只回描述薄的缺口。接受 1/true（大小写不敏感）为真，\
                    0/false 或缺省为假；其它值 → 400，消息固定为「thinOnly 只能是 1 / 0 / true / false（空值视为不筛选）」。\
                    只筛 gaps[]（上限随之放到 50 条），totals 与 items 全量不变——\
                    totals 是分母，不跟着视图走。响应里的 thinOnly 回显服务端理解到的值"
            }));
            // 0.86.0：名单翻页。两个参数只切 `gaps[]`，`totals`/`items` 一次都不少。
            query_parameters.push(json!({
                "name": "limit",
                "in": "query",
                "required": false,
                "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 },
                "description": "页长：gaps[] 一次回几条。缺省跟着视图走——thinOnly 为真 50、\
                    否则 20（正好是 0.85.0 之前数组的长度上限，所以不带分页参数的响应不变）；\
                    显式值必须是 1–200 的整数，0 / 201 / abc / 小数 / 空串 → 400，\
                    消息固定为「limit 必须是 1–200 的整数」。越界不 clamp：静默截断会让\
                    客户端按下发的 limit 算页数、却拿到更少的条数。响应里的 limit 回显生效值"
            }));
            query_parameters.push(json!({
                "name": "offset",
                "in": "query",
                "required": false,
                "schema": { "type": "integer", "minimum": 0, "default": 0 },
                "description": "起点：跳过名单里的前多少条。缺省 0；显式值必须是 ≥0 的整数，\
                    -1 / abc / 小数 / 空串 → 400，消息固定为「offset 必须是 ≥0 的整数」\
                    （空串不当 0：分页参数静默当 0 会让人以为翻页成功）。offset 超过 matched\
                    不报错：回空数组 + hasMore=false，matched 照旧回显该视图的总条数"
            }));
            op["responses"]["200"] = json!({
                "description": "按天累加的使用台账。items 已按 skill 跨天聚合，\
                    按 picked+searched+read 降序、同分按 skill 升序；totals.skills 是\
                    窗口里出现过的不同技能数（不是行数）。since = 今天-(days-1)，UTC 日期。\
                    每行另带派生列 unread = max(picked-read, 0) 与 firstSeenAt（首见登记，\
                    没有登记为 null）；gaps 是「被挑中却没读过」的复盘名单（gap>0，按 gap 降序、\
                    同 gap 时描述薄的在前、再按 skill 升序，最多 20 条），每条带 kind\
                    （newcomer/stale）与 thinDescription（描述是否短于 12 字符——这个缺口的\
                    已知原因）；每行与 totals 另带 blocked（被白名单挡掉的次数，0.89.0；\
                    白名单为空时恒 0，不进 unread 也不算被挑中）；thinOnly=1 时 gaps 只含 thinDescription 为真的条目，\
                    totals.gaps、totals.newcomers 与 totals.thinGaps 仍是全量计数\
                    （既不受分页影响，也不受 thinOnly 筛选影响）。0.86.0：gaps 可翻页——\
                    limit/offset 切的是同一份排好序的名单，matched 是该视图下的总条数、\
                    hasMore 表示后面还有，两者与 limit/offset 一起在每个成功响应里回显",
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "required": ["days", "thinOnly", "since", "items", "gaps", "totals", "matched", "hasMore", "limit", "offset"],
                            "properties": {
                                "days": { "type": "integer", "description": "实际生效的窗口天数（1–365）" },
                                "thinOnly": {
                                    "type": "boolean",
                                    "description": "本次响应是否只筛了薄缺口（回显入参，每个响应都带）。\
                                        true 时 gaps 只含 thinDescription 为真的条目；items 与 totals 不受影响"
                                },
                                "since": {
                                    "type": "string",
                                    "description": "窗口起点 UTC 日期 YYYY-MM-DD（含当天）"
                                },
                                "items": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["skill", "picked", "searched", "read", "blocked", "unread", "lastAt", "firstSeenAt"],
                                        "properties": {
                                            "skill": {
                                                "type": "string",
                                                "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$"
                                            },
                                            "picked": {
                                                "type": "integer",
                                                "description": "被提示词挑中（进 <runtime_state> 技能清单）的次数"
                                            },
                                            "searched": {
                                                "type": "integer",
                                                "description": "出现在 skill_search 检索结果里的次数"
                                            },
                                            "read": {
                                                "type": "integer",
                                                "description": "skill_read 成功读到正文的次数"
                                            },
                                            "blocked": {
                                                "type": "integer",
                                                "minimum": 0,
                                                "description": "被白名单挡掉的次数（迁移 v18）：本该凭话题进 12 个槽位、\
                                                    却因为会话/预设的白名单而不在候选清单里的次数。**白名单为空时恒 0**——\
                                                    没有白名单就挡不掉任何东西，不凭空记数。它不参与 unread，\
                                                    也不算被挑中：模型根本没看见那些名字"
                                            },
                                            "unread": {
                                                "type": "integer",
                                                "minimum": 0,
                                                "description": "派生列：max(picked - read, 0)，即被挑中却没读过多少次；\
                                                    不入库、每次读窗口现算（read 大于 picked 时取 0）"
                                            },
                                            "lastAt": {
                                                "type": "string",
                                                "description": "窗口内最后一次写入的 UTC RFC3339 毫秒时间戳"
                                            },
                                            "firstSeenAt": {
                                                "type": ["string", "null"],
                                                "description": "这个技能第一次被提示词装配看见的 UTC RFC3339 毫秒时间戳\
                                                    （skill_registry，迁移 v17）。只写一次、永不更新；null = 没有登记，\
                                                    即还没进过候选清单（老库升级上来的技能也在这里）"
                                            }
                                        }
                                    }
                                },
                                "gaps": {
                                    "type": "array",
                                    "description": "复盘名单的一页：gap>0 的技能，按 gap 降序、\
                                        同 gap 时描述薄的在前、再按 skill 升序；这一页是排序后\
                                        第 offset..offset+limit 条（越界时是空数组），最多 limit 条、\
                                        limit ≤ 200。想一次拿全就要翻页：总数看 matched\
                                        （不是 totals.gaps——thinOnly 时那份被筛过）",
                                    "maxItems": 200,
                                    "items": {
                                        "type": "object",
                                        "required": ["skill", "picked", "read", "gap", "kind", "thinDescription"],
                                        "properties": {
                                            "skill": {
                                                "type": "string",
                                                "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$"
                                            },
                                            "picked": { "type": "integer", "description": "窗口内被挑中的次数" },
                                            "read": { "type": "integer", "description": "窗口内读过正文的次数" },
                                            "gap": {
                                                "type": "integer",
                                                "minimum": 1,
                                                "description": "picked - read（恒 > 0，与对应行的 unread 一致）"
                                            },
                                            "kind": {
                                                "type": "string",
                                                "enum": ["newcomer", "stale"],
                                                "description": "newcomer = first_seen_at 的日期前缀 ≥ since（窗口内才出现），\
                                                    或根本没有登记——「还没轮到它」；stale = 首见在窗口之前——\
                                                    「一直在清单里、一直被跳过」"
                                            },
                                            "thinDescription": {
                                                "type": "boolean",
                                                "description": "描述是否短于 12 字符（trim 后按字符数，与\
                                                    SkillSummary.thinDescription 同口径）——这是这个缺口的\
                                                    已知原因：模型没有足够信息判断该不该用它。由\
                                                    SkillStore::list() 一次性算出；技能库里查不到（只有台账）\
                                                    时为 false，不伪造已知原因"
                                            }
                                        }
                                    }
                                },
                                "totals": {
                                    "type": "object",
                                    "required": ["picked", "searched", "read", "blocked", "skills", "gaps", "newcomers", "thinGaps"],
                                    "properties": {
                                        "picked": { "type": "integer" },
                                        "searched": { "type": "integer" },
                                        "read": { "type": "integer" },
                                        "blocked": {
                                            "type": "integer",
                                            "minimum": 0,
                                            "description": "被白名单挡掉的次数合计（各行 blocked 之和，与 items 来自同一次扫描）。\
                                                白名单为空的轮次不贡献任何数字"
                                        },
                                        "skills": {
                                            "type": "integer",
                                            "description": "窗口里出现过的不同技能数（items.length）"
                                        },
                                        "gaps": {
                                            "type": "integer",
                                            "description": "gap>0 的技能总数（不受 gaps 数组的页长/分页影响）"
                                        },
                                        "newcomers": {
                                            "type": "integer",
                                            "minimum": 0,
                                            "description": "gaps 里 kind == \"newcomer\" 的个数（同样是全量，\
                                                不受 gaps 数组的页长/分页影响；恒 ≤ gaps）"
                                        },
                                        "thinGaps": {
                                            "type": "integer",
                                            "minimum": 0,
                                            "description": "gap>0 的技能里描述薄的条数（同样是全量，\
                                                不受 gaps 数组的页长/分页影响；恒 ≤ gaps）。\
                                                这是「被挑中却没读过」里唯一能靠改说明解决的那部分"
                                        }
                                    }
                                },
                                "matched": {
                                    "type": "integer",
                                    "minimum": 0,
                                    "description": "该视图下 gaps 的总条数（thinOnly 为真时等于 totals.thinGaps）。\
                                        分页不改变它：客户端据此算总页数，而不是拿 totals 再推一遍"
                                },
                                "hasMore": {
                                    "type": "boolean",
                                    "description": "offset + gaps.length < matched：还有下一页。\
                                        最后一页恒为 false；数据在两次请求之间变少时也可能提前变 false"
                                },
                                "limit": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 200,
                                    "description": "本次生效的页长（回显）。缺省视 thinOnly 为 20 或 50"
                                },
                                "offset": {
                                    "type": "integer",
                                    "minimum": 0,
                                    "description": "本次生效的起点（回显，越界时也原样回显）"
                                }
                            }
                        }
                    }
                }
            });
            op["responses"]["400"] = json!({
                "description": "参数不认识，四条消息各自固定：days 不是 1–365 的整数（含 0 / 999 / abc / 小数 /\
                    空串）→「days 必须是 1–365 的整数」，不做 clamp；thinOnly 不是\
                    1/true/0/false；空串按缺省（不筛选）；其它值（yes / 2 / on）→「thinOnly 只能是 1 / 0 / true / false（空值视为不筛选）」，\
                    不做「非 0 即真」的宽松解析；limit 不是 1–200 的整数（含 0 / 201 / abc /\
                    小数 / 空串）→「limit 必须是 1–200 的整数」；offset 不是 ≥0 的整数（含 -1 /\
                    abc / 小数 / 空串）→「offset 必须是 ≥0 的整数」"
            });
        }
        // 路径占位符按 `{name}` 自动补成 path 参数，省得每条手写一遍；再拼上查询参数。
        let mut params = path_parameters(path);
        params.extend(query_parameters);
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
                "Schedule": schedule_schema(),
                "NewSchedule": new_schedule_schema(),
                "SchedulePatch": schedule_patch_schema(),
                "ScheduleRun": schedule_run_schema(),
                "SchedulePrompt": schedule_prompt_schema(),
                "RecoveryAttempt": recovery_attempt_schema(),
                "PromptVersion": prompt_version_schema(),
                "PromptDiffLine": prompt_diff_line_schema(),
                "RecoveryTrend": recovery_trend_schema(),
                "StopReasonBucket": stop_reason_bucket_schema(),
                "InsightTarget": insight_target_schema(),
                "ScheduleInsights": schedule_insights_schema(),
        "CapacityFollowup": capacity_followup_schema(),
                "AgentPreset": agent_preset_schema(),
                "SkillSummary": skill_summary_schema(),
                "DraftSummary": draft_summary_schema(),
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
