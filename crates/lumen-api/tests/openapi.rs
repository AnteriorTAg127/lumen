//! `GET /api/openapi.json` 的对账测试：手工维护的清单必须盖住真实路由。
//!
//! 这里只钉关键路径与总数；逐条比对靠 `docs/features/README.md` 说的审计脚本
//! （临时脚本，从 `routes/*.rs` 的 `.route(...)` 里抓）。

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::{config::AppConfig, ids};
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::Store;
use lumen_tools::ToolRegistry;
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "openapi-fixture";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 起一个最小实例，取回 `/api/openapi.json`。
async fn fetch_document() -> Value {
    let dir = TempDir(std::env::temp_dir().join(format!("lumen-openapi-{}", ids::new_id())));
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = PluginHost::new(store.clone(), config.clone()).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));

    let request = Request::builder()
        .method("GET")
        .uri("/api/openapi.json")
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    serde_json::from_slice(&raw).unwrap()
}

fn paths(document: &Value) -> &serde_json::Map<String, Value> {
    document["paths"]
        .as_object()
        .expect("openapi.json 必须有 paths 对象")
}

/// `paths` 按路径分组，一个路径下挂多个方法；这里数的是 method×path 条数。
fn operation_count(paths: &serde_json::Map<String, Value>) -> usize {
    const METHODS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];
    paths
        .values()
        .map(|entry| {
            METHODS
                .iter()
                .filter(|method| entry.get(**method).is_some())
                .count()
        })
        .sum()
}

#[tokio::test]
async fn openapi_lists_every_route() {
    let document = fetch_document().await;
    let paths = paths(&document);

    // 手工清单与 `routes/*.rs` 里注册的 method×path 一一对应：
    // 路由有、这里没有 → 前端/调试工具看不到；这里多一条 → 记的是不存在的端点。
    // `paths.len()` 是路径条数（一个路径可挂多个方法），对账看的是后者。
    assert_eq!(
        operation_count(paths),
        253,
        "openapi 的 method×path 条数与实际路由不一致（新增/删除端点后同步改这个数字）"
    );
    assert_eq!(paths.len(), 205, "路径条数与实际路由去重后的路径数不一致");

    // 0.20.0 补登记的几条：插件页桥、冲突裁决、插件状态、出网探针。
    let documented = [
        // 0.66.0：会话预设（预设 CRUD + 套用到会话）。
        ("/api/presets", "get"),
        ("/api/presets", "post"),
        ("/api/presets/{id}", "get"),
        ("/api/presets/{id}", "patch"),
        ("/api/presets/{id}", "delete"),
        ("/api/sessions/{id}/preset", "post"),
        // 0.95.0：会话定时任务（挂在 `/api/session-schedules`——`/api/schedules`
        // 是 0.94.0 编排计划的 collection，同一路径同一方法挂两个 handler 会让
        // axum 的 matchit 直接 panic）。
        ("/api/session-schedules", "get"),
        ("/api/session-schedules", "post"),
        ("/api/session-schedules/{id}", "get"),
        ("/api/session-schedules/{id}", "patch"),
        ("/api/session-schedules/{id}", "delete"),
        ("/api/session-schedules/{id}/run", "post"),
        // 0.102.0：恢复自动暂停的任务（没有 POST /pause：暂停是调度器的判断）。
        ("/api/session-schedules/{id}/resume", "post"),
        // 0.99.0：运行历史（每任务留最新 50 轮；limit 1–200，越界 400）。
        ("/api/session-schedules/{id}/runs", "get"),
        // 0.103.0：抢救建议（只读：为什么被暂停 / 下一步改什么 / 草稿提示词）。
        ("/api/session-schedules/{id}/rescue", "get"),
        // 0.105.0：恢复尝试时间线（带 verdict 的那几轮 + 纯算出来的趋势建议）。
        ("/api/session-schedules/{id}/attempts", "get"),
        // 0.70.0：套用前预览（只读，不落库）。
        ("/api/sessions/{id}/preset/{preset_id}/preview", "get"),
        // 0.72.0：撤销最近一次套用（只回退一步）。
        ("/api/sessions/{id}/preset/undo", "post"),
        // 0.68.0：预设生命周期（复制 / 导出 / 导入 + 建会话时直接套用）。
        ("/api/presets/{id}/duplicate", "post"),
        ("/api/presets/{id}/export", "get"),
        ("/api/presets/import", "post"),
        // 0.35.0：审批日志导出（CSV 带 BOM，超 5000 条置 x-lumen-truncated）。
        ("/api/audit/export", "get"),
        // 0.58.0：市场定期检查的上次结论（只读快照）。
        ("/api/plugins/market/upgrade-plan/last", "get"),
        // 0.59.0：跨插件日志聚合。
        ("/api/plugins/logs", "get"),
        // 0.36.0：审批日志游标分页（nextCursor + total，含 metaView）。
        ("/api/audit/page", "get"),
        // 0.28.0：插件斜杠指令（`/hello` 不进模型的快捷方式）。
        ("/api/commands", "get"),
        // 0.47.0：钩子运行时证据（只存键名与字节数）与按天台账。
        ("/api/plugins/{id}/hook-log", "get"),
        ("/api/plugins/{id}/hook-log", "delete"),
        ("/api/plugins/stats/history", "get"),
        // 0.23.0：插件清单体检（只读目录，不安装）。
        ("/api/plugins/validate", "post"),
        // 0.35.0：试跑取样的工具调用清单（静态路径必须排在 `{id}` 之前）。
        ("/api/plugins/hook-calls", "get"),
        ("/api/plugins/{id}/pages", "get"),
        ("/api/plugins/{id}/pages/{name}", "get"),
        ("/api/sync/conflicts", "get"),
        // 0.21.0：冲突计数与历史清理（静态路径必须排在 `{id}` 之前）。
        ("/api/sync/conflicts/stats", "get"),
        ("/api/sync/conflicts/prune", "post"),
        ("/api/sync/conflicts/{id}/resolve", "post"),
        ("/api/sync/conflicts/{id}/apply", "post"),
        ("/api/sync/plugin-state/export", "post"),
        ("/api/sync/plugin-state/import", "post"),
        ("/api/sync/plugin-state/push", "post"),
        // 0.46.0：运行时台账与页面动作待确认（都在宿主机内存里，重启清零）。
        ("/api/plugins/stats", "get"),
        ("/api/plugins/{id}/stats", "get"),
        ("/api/plugins/{id}/stats/reset", "post"),
        ("/api/plugins/page-actions/pending", "get"),
        ("/api/plugins/page-actions/{id}/cancel", "post"),
        ("/api/network", "get"),
        ("/api/network/test", "post"),
        // 0.28.0：插件配置的历史与回滚（改错了能退回去）。
        ("/api/plugins/{id}/config/history", "get"),
        ("/api/plugins/{id}/config/history/{file}", "get"),
        ("/api/plugins/{id}/config/rollback", "post"),
        // 0.78.0：技能检索索引（静态路径必须排在 `/skills/{name}` 之前）。
        ("/api/skills/search", "get"),
        ("/api/skills/index", "get"),
        // 0.80.0：技能使用台账（只读；台账由程序写，没有写入口）。
        ("/api/skills/usage", "get"),
    ];
    for (path, method) in documented {
        let entry = paths
            .get(path)
            .unwrap_or_else(|| panic!("openapi.json 缺少路径 {path}"));
        assert!(
            entry.get(method).is_some(),
            "openapi.json 缺少 {method} {path}"
        );
    }

    // 冲突池只有「列表 + 裁决」三条，没有创建接口。
    assert!(paths["/api/sync/conflicts"].get("post").is_none());

    // 路径占位符自动补成 path 参数，名字与 axum 的 Path 绑定一致。
    let params = paths["/api/sync/conflicts/{id}/apply"]["post"]["parameters"]
        .as_array()
        .expect("带 {id} 的路径应有 parameters");
    assert_eq!(params[0]["name"], "id");
    assert_eq!(params[0]["in"], "path");
    assert_eq!(
        paths["/api/blocks/{block_id}"]["get"]["parameters"][0]["name"],
        "block_id"
    );
}

#[tokio::test]
async fn openapi_documents_schedule_run_shape() {
    let document = fetch_document().await;
    let schema = &document["components"]["schemas"]["ScheduleRun"];
    let properties = schema["properties"]
        .as_object()
        .expect("ScheduleRun 必须有 properties");

    // 0.100.0：跑了几步（整数、必填）与停在哪（可空标签）。
    assert_eq!(
        properties["steps"]["type"], "integer",
        "steps 应是 JSON number"
    );
    let required = schema["required"]
        .as_array()
        .expect("ScheduleRun 必须有 required");
    assert!(
        required.iter().any(|key| key == "steps"),
        "steps 必填：所有运行都有步数"
    );
    assert_eq!(properties["stopReason"]["type"][0], "string");
    assert_eq!(
        properties["stopReason"]["type"][1], "null",
        "stopReason 可空（旧行 / 老调用方）"
    );
    assert_eq!(
        properties["stopReason"]["type"].as_array().unwrap().len(),
        2
    );

    // 0.104.0：恢复后第一轮的对比结论与它凭以对比的基线，三列都是「可空但键恒在」。
    for key in ["verdict", "baselineRuns", "baselineOk"] {
        let types = properties[key]["type"]
            .as_array()
            .unwrap_or_else(|| panic!("{key} 应是 [t, null]：{schema}"));
        assert_eq!(types.len(), 2, "{key} 必须同时允许 null：{schema}");
        assert_eq!(types[1], "null", "{key} 的可空一半是 null");
        assert!(
            required.iter().any(|item| item == key),
            "{key} 必填（值可为 null）：只有恢复后第一轮才有值，但这不等于「键可能不在」"
        );
    }
}

/// 0.102.0：`pausedReason` 是 Schedule 的可空字段，恢复端点声明 404。
///
/// 0.104.0：`recoveredAt` 是同一种形状（可空 + 必填键），恢复端点必须说明它写下了
/// 「恢复的时刻」——不写这一条，前端会以为恢复只改了 enabled。
#[tokio::test]
async fn openapi_documents_paused_reason_and_resume() {
    let document = fetch_document().await;
    let paths = paths(&document);
    let schema = &document["components"]["schemas"]["Schedule"];
    let properties = schema["properties"]
        .as_object()
        .expect("Schedule 必须有 properties");

    let kind = properties["pausedReason"]["type"]
        .as_array()
        .expect("pausedReason 应是 [string, null]");
    assert_eq!(kind[0], "string");
    assert_eq!(kind[1], "null", "pausedReason 可空（没被自动暂停过）");
    let required = schema["required"]
        .as_array()
        .expect("Schedule 必须有 required");
    assert!(
        required.iter().any(|key| key == "pausedReason"),
        "pausedReason 必填（值可为 null）：缺键会让客户端分叉"
    );

    let recovered = properties["recoveredAt"]["type"]
        .as_array()
        .expect("recoveredAt 应是 [string, null]");
    assert_eq!(recovered[0], "string");
    assert_eq!(
        recovered[1], "null",
        "recoveredAt 可空（还没恢复过 / 对比已经做完了）"
    );
    assert!(
        required.iter().any(|key| key == "recoveredAt"),
        "recoveredAt 必填（值可为 null）：缺键会让客户端分叉"
    );

    let resume = &paths["/api/session-schedules/{id}/resume"]["post"];
    assert!(
        resume["responses"]["404"].is_object(),
        "resume 要声明 404（未知 id 不是幂等成功）"
    );
    assert!(
        resume["responses"]["200"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("recoveredAt"),
        "resume 的 200 说明里要提到 recoveredAt（0.104.0 的行为变化）"
    );
    assert!(
        paths.get("/api/session-schedules/{id}/pause").is_none(),
        "不应有 /pause 路由：暂停是调度器的判断"
    );
}

#[tokio::test]
async fn openapi_documents_conflict_verdicts() {
    let document = fetch_document().await;
    let paths = paths(&document);

    // `/apply` 重复处理会 409，`/resolve` 同理——两条都要在文档里写清。
    for path in [
        "/api/sync/conflicts/{id}/resolve",
        "/api/sync/conflicts/{id}/apply",
    ] {
        assert!(
            paths[path]["post"]["responses"]["409"].is_object(),
            "{path} 应声明 409"
        );
    }
}

#[tokio::test]
async fn openapi_documents_presets() {
    let document = fetch_document().await;
    let paths = paths(&document);

    // 预设名唯一：新建与改名都可能 409，文档里必须声明。
    for (path, method) in [("/api/presets", "post"), ("/api/presets/{id}", "patch")] {
        assert!(
            paths[path][method]["responses"]["409"].is_object(),
            "{method} {path} 应声明 409"
        );
    }

    // 套用接口的必要入参与响应三段式（session / persona / notice）。
    let apply = &paths["/api/sessions/{id}/preset"]["post"];
    assert_eq!(
        apply["requestBody"]["content"]["application/json"]["schema"]["required"][0],
        "presetId"
    );
    assert!(
        apply["responses"]["200"]["content"]["application/json"]["schema"]["required"]
            .as_array()
            .is_some_and(|required| required.iter().any(|value| value == "notice"))
    );

    // 预设列表的顺序契约写在描述里：名字升序，不随用量重排（管理表要稳）。
    assert!(paths["/api/presets"]["get"]["summary"].is_string());
    let list = &paths["/api/presets"]["get"]["responses"]["200"];
    assert!(
        list["description"]
            .as_str()
            .is_some_and(|text| text.contains("name ASC") && text.contains("不随使用计数变化")),
        "列表描述要写明顺序：{list}"
    );
    assert_eq!(
        list["content"]["application/json"]["schema"]["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/AgentPreset"
    );
    // 响应侧的 AgentPreset 带两个服务端字段，且请求体 schema 里没有它们。
    let preset = &document["components"]["schemas"]["AgentPreset"]["properties"];
    assert_eq!(preset["useCount"]["type"], "integer");
    assert_eq!(preset["useCount"]["default"], 0);
    assert!(
        preset["useCount"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("撤销不回退")),
        "useCount 要写明口径：{}",
        preset["useCount"]
    );
    assert_eq!(
        preset["lastUsedAt"]["type"],
        serde_json::json!(["string", "null"])
    );
    let request_body = &paths["/api/presets"]["post"]["requestBody"]["content"]["application/json"];
    assert!(
        request_body["schema"]["properties"]["useCount"].is_null(),
        "请求体不该有 useCount（客户端传了也忽略）"
    );

    // 预览：只读端点，changes 的字段枚举与 persona 形状都要写清。
    let preview = &paths["/api/sessions/{id}/preset/{preset_id}/preview"]["get"];
    let required: Vec<_> = preview["responses"]["200"]["content"]["application/json"]["schema"]
        ["required"]
        .as_array()
        .expect("preview 200 应声明 required")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(required, vec!["notice", "applied", "changes", "persona"]);
    let change_fields = preview["responses"]["200"]["content"]["application/json"]["schema"]
        ["properties"]["changes"]["items"]["properties"]["field"]["enum"]
        .as_array()
        .expect("changes.items.field 应有 enum");
    assert!(change_fields.iter().any(|value| value == "personaId"));
    assert!(change_fields.iter().any(|value| value == "skills"));
    assert!(
        preview["responses"]["200"]["content"]["application/json"]["schema"]["properties"]
            ["personaCreated"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("预览不会"))
    );
}

/// 0.68.0 的预设生命周期：复制 / 导出 / 导入，以及建会话时直接套用。
#[test]
fn openapi_documents_preset_lifecycle() {
    let document = lumen_api::openapi::document();
    let paths = &document["paths"];

    // 建会话带 presetId：显式字段优先、不存在 404、响应仍是裸 Session。
    let create = &paths["/api/sessions"]["post"];
    let preset_id =
        &create["requestBody"]["content"]["application/json"]["schema"]["properties"]["presetId"];
    assert_eq!(preset_id["type"], "string");
    assert!(
        preset_id["description"]
            .as_str()
            .is_some_and(|text| text.contains("404") && text.contains("meta.presetId")),
        "presetId 的描述要写明 404 与 meta 落库：{preset_id}"
    );
    assert!(create["responses"]["404"].is_object());

    // 复制：409 覆盖「副本」编号试满 20 个的情况。
    let duplicate = &paths["/api/presets/{id}/duplicate"]["post"];
    let duplicate_required: Vec<_> = duplicate["responses"]["200"]["content"]["application/json"]
        ["schema"]["required"]
        .as_array()
        .expect("duplicate 200 应声明 required")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(duplicate_required, vec!["preset", "notice"]);
    assert!(duplicate["responses"]["409"].is_object());

    // 导出：format 是两种配方格式之一（默认 /1，withSkills=1 时 /2）、带 content-disposition、
    // preset 是配方而非实例。
    let export = &paths["/api/presets/{id}/export"]["get"];
    let export_formats: Vec<_> = export["responses"]["200"]["content"]["application/json"]
        ["schema"]["properties"]["format"]["enum"]
        .as_array()
        .expect("export 200 应声明 format enum")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(export_formats, vec!["lumen-preset/1", "lumen-preset/2"]);
    // withSkills 是这条路由上唯一的查询参数，和路径参数 {id} 一起进 parameters。
    let export_params = export["parameters"].as_array().expect("export 应声明参数");
    assert!(
        export_params
            .iter()
            .any(|param| param["name"] == "withSkills" && param["in"] == "query"),
        "export 要声明 withSkills 查询参数：{export_params:?}"
    );
    assert!(export_params
        .iter()
        .any(|param| param["name"] == "id" && param["in"] == "path"));
    assert!(export["responses"]["200"]["headers"]["content-disposition"].is_object());
    let export_schema =
        &export["responses"]["200"]["content"]["application/json"]["schema"]["properties"];
    assert!(export_schema["preset"]["description"]
        .as_str()
        .is_some_and(|text| text.contains("id")));

    // 导入：format 必填且固定，preset 至少要 name，重名 409 与非法字段 400 都声明。
    let import = &paths["/api/presets/import"]["post"];
    let import_schema = &import["requestBody"]["content"]["application/json"]["schema"];
    assert_eq!(
        import_schema["required"],
        serde_json::json!(["format", "preset"])
    );
    let import_formats: Vec<_> = import_schema["properties"]["format"]["enum"]
        .as_array()
        .expect("import 请求体应声明 format enum")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(import_formats, vec!["lumen-preset/1", "lumen-preset/2"]);
    // 0.73.0：/2 的技能正文与同名冲突策略。
    let bundle_skills = &import_schema["properties"]["skills"];
    assert_eq!(
        bundle_skills["items"]["required"],
        serde_json::json!(["name", "content"])
    );
    let skill_conflict = &import_schema["properties"]["skillConflict"];
    assert_eq!(
        skill_conflict["enum"],
        serde_json::json!(["rename", "skip", "overwrite"])
    );
    assert_eq!(skill_conflict["default"], "rename");
    assert_eq!(
        import_schema["properties"]["preset"]["required"],
        serde_json::json!(["name"])
    );
    let imported_temperature = &import_schema["properties"]["preset"]["properties"]["temperature"];
    assert_eq!(imported_temperature["minimum"], 0);
    assert_eq!(imported_temperature["maximum"], 2);
    assert_eq!(
        import_schema["properties"]["preset"]["properties"]["allowedTools"]["maxItems"],
        64
    );
    // 0.69.0：技能白名单 ≤ 32 项，名字规则与技能库一致。
    let imported_skills = &import_schema["properties"]["preset"]["properties"]["skills"];
    assert_eq!(imported_skills["maxItems"], 32);
    assert_eq!(
        imported_skills["items"]["pattern"],
        "^[a-z0-9][a-z0-9_-]{0,63}$"
    );
    let import_required: Vec<_> = import["responses"]["200"]["content"]["application/json"]
        ["schema"]["required"]
        .as_array()
        .expect("import 200 应声明 required")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        import_required,
        vec!["preset", "notice", "renamed", "skills"]
    );
    // 导入结果里的技能统计对 /1、/2 都给，前端不必分叉。
    let import_skill_stats = import["responses"]["200"]["content"]["application/json"]["schema"]
        ["properties"]["skills"]["required"]
        .as_array()
        .expect("import 200 应声明 skills.required")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        import_skill_stats,
        vec![
            "imported",
            "renamed",
            "skipped",
            "overwritten",
            "ignored",
            "names"
        ]
    );
    assert!(import["responses"]["400"].is_object());
    assert!(import["responses"]["409"].is_object());
}

/// 0.78.0 的技能检索索引：两条只读路由的参数、响应字段与错误码。
#[test]
fn openapi_documents_skill_search() {
    let document = lumen_api::openapi::document();
    let paths = &document["paths"];

    // 静态路径必须排在 `/api/skills/{name}` 之前，否则 `search` 会被当成技能名；
    // 文档里也就能看到这两条独立的操作，而不是 `{name}` 的一个取值。
    let search = &paths["/api/skills/search"]["get"];
    let params = search["parameters"].as_array().expect("search 应声明参数");
    let q = params
        .iter()
        .find(|param| param["name"] == "q")
        .expect("search 缺 q 参数");
    assert_eq!(q["in"], "query");
    assert_eq!(q["required"], true);
    let limit = params
        .iter()
        .find(|param| param["name"] == "limit")
        .expect("search 缺 limit 参数");
    assert_eq!(limit["in"], "query");
    assert_eq!(limit["required"], false);
    assert_eq!(limit["schema"]["default"], 10);
    assert_eq!(limit["schema"]["minimum"], 1);
    assert_eq!(limit["schema"]["maximum"], 50);
    assert!(
        params.iter().all(|param| param["in"] != "path"),
        "search 是静态路径，不该有 path 参数"
    );

    let ok = &search["responses"]["200"]["content"]["application/json"]["schema"];
    let required: Vec<_> = ok["required"]
        .as_array()
        .expect("search 200 应声明 required")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        required,
        vec!["query", "total", "scanned", "refreshed", "partial", "hits"]
    );
    assert_eq!(ok["properties"]["partial"]["type"], "boolean");
    assert_eq!(
        ok["properties"]["hits"]["items"]["required"],
        serde_json::json!(["name", "description", "enabled", "score", "lines"])
    );
    assert!(search["responses"]["400"].is_object());
    assert!(
        search["responses"]["400"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("q 不能为空")),
        "400 文案要写进文档"
    );
    // HTTP 没有会话上下文，不套技能白名单——理由写在 200 的描述里。
    assert!(
        search["responses"]["200"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("不套") && text.contains("整个库")),
        "要写明为什么不套白名单：{}",
        search["responses"]["200"]["description"]
    );

    // index：六个 camelCase 字段，先 refresh 再取，所以数字是当前的。
    let index = &paths["/api/skills/index"]["get"];
    assert!(
        index.get("parameters").is_none()
            || index["parameters"].as_array().is_some_and(Vec::is_empty),
        "index 没有查询参数"
    );
    let stats = &index["responses"]["200"]["content"]["application/json"]["schema"];
    let stats_required: Vec<_> = stats["required"]
        .as_array()
        .expect("index 200 应声明 required")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        stats_required,
        vec![
            "docs",
            "tokens",
            "postings",
            "droppedDocs",
            "droppedTokens",
            "refreshed"
        ]
    );
    assert_eq!(stats["properties"]["docs"]["type"], "integer");
}

/// 0.81.0 的技能使用台账：派生列 `unread`、复盘名单 `gaps` 与 `totals.gaps`；
/// 0.82.0 再补 `firstSeenAt`（可空）、`gaps[].kind`（newcomer/stale）、`totals.newcomers`；
/// 0.84.0 补 `gaps[].thinDescription`（布尔）与 `totals.thinGaps`（全量计数）；
/// 0.85.0 补查询参数 `thinOnly`（只筛名单）与响应里的 `thinOnly` 回显（布尔，required）；
/// 0.86.0 补 `limit` / `offset` 两个翻页参数，以及每个成功响应都带的 `matched` /
/// `hasMore` / `limit` / `offset`（四个都 required——分页状态不能靠猜）。
///
/// 这一片只加字段、不加路由，所以 ops/paths 计数不变（由 `openapi_lists_every_route` 守）。
#[test]
fn openapi_documents_skill_usage() {
    let document = lumen_api::openapi::document();
    let usage = &document["paths"]["/api/skills/usage"]["get"];

    let days = usage["parameters"]
        .as_array()
        .expect("usage 应声明参数")
        .iter()
        .find(|param| param["name"] == "days")
        .expect("usage 缺 days 参数");
    assert_eq!(days["in"], "query");
    assert_eq!(days["schema"]["default"], 7);
    assert_eq!(days["schema"]["minimum"], 1);
    assert_eq!(days["schema"]["maximum"], 365);

    // 0.85.0：只看薄缺口的开关。声明成 boolean + default false——客户端按 `true`/`false`
    // 发即可，`1`/`0` 只是服务端额外接受的写法（写在 description 里）。
    let thin = usage["parameters"]
        .as_array()
        .expect("usage 应声明参数")
        .iter()
        .find(|param| param["name"] == "thinOnly")
        .expect("usage 缺 thinOnly 参数");
    assert_eq!(thin["in"], "query");
    assert_eq!(thin["required"], false);
    assert_eq!(thin["schema"]["type"], "boolean");
    assert_eq!(thin["schema"]["default"], false);
    assert!(
        thin["description"]
            .as_str()
            .is_some_and(|text| text.contains("thinOnly 只能是 1 / 0 / true / false")),
        "要写清非法值的 400 文案：{}",
        thin["description"]
    );

    // 0.86.0：翻页。`limit` 缺省跟着视图走（20 / 50），显式值 1–200；`offset` 缺省 0、
    // 下界 0、不设上限（越界回空数组而不是 400）。两段 description 必须写出 400 文案，
    // 否则客户端只能靠试。
    let limit = usage["parameters"]
        .as_array()
        .expect("usage 应声明参数")
        .iter()
        .find(|param| param["name"] == "limit")
        .expect("usage 缺 limit 参数");
    assert_eq!(limit["in"], "query");
    assert_eq!(limit["required"], false);
    assert_eq!(limit["schema"]["type"], "integer");
    assert_eq!(limit["schema"]["minimum"], 1);
    assert_eq!(limit["schema"]["maximum"], 200);
    // 缺省值只能是 20（全量视图那档）；薄视图 50 写在 description 里——schema 的 default
    // 不能是「看情况」，所以这里钉 20，并强制描述把 50 说清楚。
    assert_eq!(limit["schema"]["default"], 20);
    assert!(
        limit["description"]
            .as_str()
            .is_some_and(|text| text.contains("limit 必须是 1–200 的整数") && text.contains("50")),
        "要写清缺省随视图变（20/50）与 400 文案：{}",
        limit["description"]
    );

    let offset = usage["parameters"]
        .as_array()
        .expect("usage 应声明参数")
        .iter()
        .find(|param| param["name"] == "offset")
        .expect("usage 缺 offset 参数");
    assert_eq!(offset["in"], "query");
    assert_eq!(offset["required"], false);
    assert_eq!(offset["schema"]["type"], "integer");
    assert_eq!(offset["schema"]["minimum"], 0);
    assert_eq!(offset["schema"]["default"], 0);
    assert!(
        offset["schema"].get("maximum").is_none(),
        "offset 不设上限：超过 matched 是正常翻页结果，不是非法参数"
    );
    assert!(
        offset["description"]
            .as_str()
            .is_some_and(|text| text.contains("offset 必须是 ≥0 的整数")),
        "要写清 400 文案：{}",
        offset["description"]
    );

    let ok = &usage["responses"]["200"]["content"]["application/json"]["schema"];
    // thinOnly 每个响应都带（回显服务端理解到的值），所以必须 required、且是布尔。
    // 分页状态每个成功响应都带（不回显就没法知道服务端到底按多大页切、翻到第几条）。
    assert_eq!(
        ok["required"],
        serde_json::json!([
            "days", "thinOnly", "since", "items", "gaps", "totals", "matched", "hasMore", "limit",
            "offset"
        ])
    );
    assert_eq!(ok["properties"]["matched"]["type"], "integer");
    assert_eq!(ok["properties"]["matched"]["minimum"], 0);
    assert_eq!(ok["properties"]["hasMore"]["type"], "boolean");
    assert_eq!(ok["properties"]["limit"]["type"], "integer");
    assert_eq!(ok["properties"]["limit"]["minimum"], 1);
    assert_eq!(ok["properties"]["limit"]["maximum"], 200);
    assert_eq!(ok["properties"]["offset"]["type"], "integer");
    assert_eq!(ok["properties"]["offset"]["minimum"], 0);
    assert_eq!(ok["properties"]["thinOnly"]["type"], "boolean");
    let row = &ok["properties"]["items"]["items"];
    assert_eq!(
        row["required"],
        serde_json::json!([
            "skill",
            "picked",
            "searched",
            "read",
            "blocked",
            "unread",
            "lastAt",
            "firstSeenAt"
        ])
    );
    // 0.89.0：被白名单挡掉的次数。整数、minimum 0，且 required——服务端永远下发，
    // 客户端不用按「缺字段 = 老服务端」分叉。
    assert_eq!(row["properties"]["blocked"]["type"], "integer");
    assert_eq!(row["properties"]["blocked"]["minimum"], 0);
    assert_eq!(row["properties"]["unread"]["type"], "integer");
    assert_eq!(row["properties"]["unread"]["minimum"], 0);
    // 首见是「字符串或 null」：老库升级上来的技能没有登记，必须允许 null。
    assert_eq!(
        row["properties"]["firstSeenAt"]["type"],
        serde_json::json!(["string", "null"])
    );

    let gaps = &ok["properties"]["gaps"];
    assert_eq!(gaps["type"], "array");
    // 上限写进文档：现在由 `limit` 决定（≤ 200），所以 maxItems 是 200 而不是 20；
    // 计数看 `matched`（该视图总数），不是 `totals.gaps`（thinOnly 时被筛过）。
    assert_eq!(gaps["maxItems"], 200);
    assert_eq!(
        gaps["items"]["required"],
        serde_json::json!(["skill", "picked", "read", "gap", "kind", "thinDescription"])
    );
    assert_eq!(gaps["items"]["properties"]["gap"]["minimum"], 1);
    // 新旧判定是闭集：客户端可以按枚举分支，不用猜未知值。
    assert_eq!(gaps["items"]["properties"]["kind"]["type"], "string");
    assert_eq!(
        gaps["items"]["properties"]["kind"]["enum"],
        serde_json::json!(["newcomer", "stale"])
    );
    // 0.84.0：描述太短是「被挑中却没读过」的已知原因。布尔且 required——服务端永远下发，
    // 客户端不用按「缺字段 = 未知」分叉。
    assert_eq!(
        gaps["items"]["properties"]["thinDescription"]["type"],
        "boolean"
    );

    let totals = &ok["properties"]["totals"];
    assert_eq!(
        totals["required"],
        serde_json::json!([
            "picked",
            "searched",
            "read",
            "blocked",
            "skills",
            "gaps",
            "newcomers",
            "thinGaps"
        ])
    );
    assert_eq!(totals["properties"]["blocked"]["type"], "integer");
    assert_eq!(totals["properties"]["blocked"]["minimum"], 0);
    assert_eq!(totals["properties"]["gaps"]["type"], "integer");
    // 全量计数：可以大于 gaps 数组条数（数组最多 20 条）。
    assert_eq!(totals["properties"]["newcomers"]["type"], "integer");
    assert_eq!(totals["properties"]["newcomers"]["minimum"], 0);
    // thinGaps 同样全量（不受 20 条截断），所以也声明 minimum 0 的整数。
    assert_eq!(totals["properties"]["thinGaps"]["type"], "integer");
    assert_eq!(totals["properties"]["thinGaps"]["minimum"], 0);
    let bad = &usage["responses"]["400"]["description"];
    assert!(
        bad.as_str()
            .is_some_and(|text| text.contains("limit 必须是 1–200 的整数")
                && text.contains("offset 必须是 ≥0 的整数")),
        "400 说明要含两条新文案：{bad}"
    );
}

/// 0.83.0：技能描述体检的字段与 schema。
///
/// `thinDescription` 是服务端算好的派生布尔，不是客户端猜的，所以两份 schema 都把它
/// 列进 `required`——真实响应里它永远在（`SkillSummary` 与 `DraftSummary` 都由
/// `assemble`/`assemble_draft` 填）。schema 一旦跟响应漂了，页面与脚本的 if 判断就会
/// 静默走另一支。
#[test]
fn openapi_documents_thin_description() {
    let document = lumen_api::openapi::document();
    let paths = &document["paths"];
    let schemas = &document["components"]["schemas"];

    let skill = &schemas["SkillSummary"];
    assert!(
        skill["required"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|field| field == "thinDescription")),
        "SkillSummary.thinDescription 必须 required（服务端永远下发）：{skill}"
    );
    assert_eq!(skill["properties"]["thinDescription"]["type"], "boolean");
    assert!(
        skill["properties"]["thinDescription"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("< 12") && text.contains("skills.thin-description")),
        "要写清口径与它和 doctor 那一项的关系：{}",
        skill["properties"]["thinDescription"]
    );

    // 列表响应真的指向这份 schema，而不是只写句描述。
    let list = &paths["/api/skills"]["get"]["responses"]["200"]["content"]["application/json"];
    assert_eq!(
        list["schema"]["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/SkillSummary"
    );
    assert_eq!(
        list["schema"]["required"],
        serde_json::json!(["items", "root"]),
        "列表恒有 items 与 root：{list}"
    );

    let draft = &schemas["DraftSummary"];
    assert!(
        draft["required"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|field| field == "thinDescription")),
        "DraftSummary.thinDescription 必须 required：{draft}"
    );
    assert_eq!(draft["properties"]["thinDescription"]["type"], "boolean");
    assert!(
        draft["properties"]["thinDescription"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("空描述")),
        "草稿允许空描述，schema 里要说明白：{}",
        draft["properties"]["thinDescription"]
    );
    let drafts =
        &paths["/api/skills/drafts"]["get"]["responses"]["200"]["content"]["application/json"];
    assert_eq!(
        drafts["schema"]["properties"]["items"]["items"]["$ref"],
        "#/components/schemas/DraftSummary"
    );
}

/// 0.105.0：`/attempts` 与 `previousPrompts` 都要在文档里说清楚。
///
/// 这里的断言针对两个最容易漏掉的点：`limit` 的上限从 200 降到 50（照抄 `/runs`
/// 的数字会写出一个永远 400 的参数），以及 `previousPrompts` 是**必填**的数组
/// （缺键会让客户端分叉成「没有历史」与「字段没实现」两种空）。
#[tokio::test]
async fn openapi_documents_recovery_attempts() {
    let document = fetch_document().await;
    let paths = paths(&document);

    let attempts = &paths["/api/session-schedules/{id}/attempts"]["get"];
    let properties = attempts["responses"]["200"]["content"]["application/json"]["schema"]
        ["properties"]
        .as_object()
        .expect("200 响应要声明 properties");
    assert!(properties.contains_key("items"), "200 要给出 items");
    assert!(properties.contains_key("trend"), "200 要给出 trend");

    let limit = attempts["parameters"]
        .as_array()
        .expect("attempts 要声明参数")
        .iter()
        .find(|parameter| parameter["name"] == "limit")
        .expect("limit 参数");
    assert_eq!(
        limit["schema"]["maximum"], 50,
        "attempts 的 limit 上限是 50（不是 /runs 的 200）"
    );
    assert!(
        attempts["responses"]["400"].is_object(),
        "越界 limit 要声明 400"
    );
    assert!(
        attempts["responses"]["404"].is_object(),
        "未知 id 要声明 404（空数组只表示「没恢复过」）"
    );

    let rescue_schema = &paths["/api/session-schedules/{id}/rescue"]["get"]["responses"]["200"]
        ["content"]["application/json"]["schema"];
    let rescue_properties = rescue_schema["properties"]
        .as_object()
        .expect("rescue 200 要声明 properties");
    let previous = rescue_properties
        .get("previousPrompts")
        .expect("rescue 200 要有 previousPrompts");
    assert_eq!(previous["type"], "array");
    assert_eq!(previous["maxItems"], 5, "抢救面板最多 5 条");
    let required = rescue_schema["required"]
        .as_array()
        .expect("rescue 200 的 required");
    assert!(
        required.iter().any(|key| key == "previousPrompts"),
        "previousPrompts 必填（值可为空数组）"
    );

    let trend = &document["components"]["schemas"]["RecoveryTrend"];
    let trend_properties = trend["properties"]
        .as_object()
        .expect("RecoveryTrend 要有 properties");
    for key in [
        "attempts",
        "improving",
        "regressing",
        "stuck",
        "latest",
        "advice",
    ] {
        assert!(
            trend_properties.contains_key(key),
            "RecoveryTrend 缺字段 {key}"
        );
    }
    assert!(
        document["components"]["schemas"]["SchedulePrompt"].is_object(),
        "SchedulePrompt 要登记成组件（previousPrompts 的条目形状）"
    );
}

/// 0.106.0：`versions[]` 与 `items[].promptIndex` 都要进文档。
///
/// 三处容易漏：`versions` 没进 `required`（客户端会以为它是可选扩展）、
/// `promptIndex` 没进 `RecoveryAttempt.required`（值可空不等于键可缺）、
/// `PromptVersion.since/replacedAt` 写成必填字符串（最早一版没有 since，当前那版
/// 没有 replacedAt——必须声明成可空，但键恒在）。
#[tokio::test]
async fn openapi_documents_prompt_versions() {
    let document = fetch_document().await;
    let paths = paths(&document);

    let attempts = &paths["/api/session-schedules/{id}/attempts"]["get"];
    let schema = &attempts["responses"]["200"]["content"]["application/json"]["schema"];
    let properties = schema["properties"]
        .as_object()
        .expect("200 响应要声明 properties");
    assert!(properties.contains_key("items"), "200 要给出 items");
    assert!(properties.contains_key("trend"), "200 要给出 trend");
    let versions = properties.get("versions").expect("200 要给出 versions");
    assert_eq!(versions["type"], "array");
    assert_eq!(
        versions["items"]["$ref"], "#/components/schemas/PromptVersion",
        "versions 的条目形状要有名字可引用"
    );
    let required = schema["required"].as_array().expect("200 的 required");
    for key in ["items", "trend", "versions"] {
        assert!(
            required.iter().any(|entry| entry == key),
            "200.required 缺 {key}"
        );
    }

    let attempt = &document["components"]["schemas"]["RecoveryAttempt"];
    let attempt_properties = attempt["properties"]
        .as_object()
        .expect("RecoveryAttempt 要有 properties");
    assert!(
        attempt_properties.contains_key("promptIndex"),
        "RecoveryAttempt 缺 promptIndex"
    );
    assert_eq!(
        attempt_properties["promptIndex"]["type"],
        serde_json::json!(["integer", "null"]),
        "promptIndex 可空（退化路径），但类型要写清"
    );
    let attempt_required = attempt["required"]
        .as_array()
        .expect("RecoveryAttempt.required");
    assert!(
        attempt_required.iter().any(|entry| entry == "promptIndex"),
        "promptIndex 必填：值可空不等于键可缺"
    );

    let version = &document["components"]["schemas"]["PromptVersion"];
    let version_properties = version["properties"]
        .as_object()
        .expect("PromptVersion 要有 properties");
    let version_required = version["required"]
        .as_array()
        .expect("PromptVersion.required");
    for key in [
        "index",
        "preview",
        "prompt",
        "since",
        "replacedAt",
        "attempts",
        "better",
        "same",
        "worse",
        "diff",
        "diffTruncated",
    ] {
        assert!(
            version_properties.contains_key(key),
            "PromptVersion 缺字段 {key}"
        );
        assert!(
            version_required.iter().any(|entry| entry == key),
            "PromptVersion.required 缺 {key}（since/replacedAt 可空但键恒在）"
        );
    }
    assert_eq!(
        version_properties["since"]["type"],
        serde_json::json!(["string", "null"]),
        "最早那一版没有 since"
    );
    assert_eq!(
        version_properties["replacedAt"]["type"],
        serde_json::json!(["string", "null"]),
        "当前那一版没有 replacedAt"
    );

    // 0.107.0：`diff` 是「相对上一版」的行级差异，`diffTruncated` 说明它是否被截断。
    assert_eq!(
        version_properties["diff"]["type"], "array",
        "diff 是变化行数组"
    );
    assert_eq!(
        version_properties["diff"]["maxItems"], 40,
        "diff 上限 40 条（PROMPT_DIFF_LINES_MAX），超了由 diffTruncated 说明"
    );
    assert_eq!(
        version_properties["diff"]["items"]["$ref"], "#/components/schemas/PromptDiffLine",
        "diff 的元素要有名字可引用"
    );
    assert_eq!(
        version_properties["diffTruncated"]["type"], "boolean",
        "diffTruncated 恒为布尔（不是可空）"
    );

    let line = &document["components"]["schemas"]["PromptDiffLine"];
    let line_properties = line["properties"]
        .as_object()
        .expect("PromptDiffLine 要有 properties");
    let line_required = line["required"]
        .as_array()
        .expect("PromptDiffLine.required");
    for key in ["kind", "text"] {
        assert!(
            line_properties.contains_key(key),
            "PromptDiffLine 缺字段 {key}"
        );
        assert!(
            line_required.iter().any(|entry| entry == key),
            "PromptDiffLine.required 缺 {key}"
        );
    }
    assert_eq!(
        line_properties["kind"]["enum"],
        serde_json::json!(["added", "removed"]),
        "kind 只有两个取值：added / removed"
    );
    assert_eq!(
        line_properties["text"]["type"], "string",
        "text 是那一行的原文"
    );
}

/// 0.108.0 的跨任务透视：路径存在、`days` 是唯一的查询参数、200/400 都在。
///
/// 这条端点特别容易被 `{id}` 吃掉（`insights` 长得就像个 id），所以除了计数，还要钉住
/// 它自己的参数与响应引用——`$ref` 指错的时候计数照样对。
#[tokio::test]
async fn openapi_documents_schedule_insights() {
    let document = fetch_document().await;
    let paths = paths(&document);
    let get = &paths["/api/session-schedules/insights"]["get"];
    assert_eq!(get["summary"], "跨任务停因透视", "{get}");
    let names: Vec<&str> = get["parameters"]
        .as_array()
        .expect("insights 至少有一个查询参数")
        .iter()
        .filter(|param| param["in"] == "query")
        .map(|param| param["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        vec!["days"],
        "本版只开 days，不开放 limit：{names:?}"
    );
    let days = &get["parameters"][0]["schema"];
    assert_eq!(days["default"], 30);
    assert_eq!(days["minimum"], 1);
    assert_eq!(days["maximum"], 365);
    assert_eq!(
        get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ScheduleInsights"
    );
    assert!(get["responses"]["400"].is_object(), "{get}");
    assert_eq!(get["responses"]["404"], Value::Null, "没有 id 就没有 404");

    // 引用到的两个 schema 必须真的在 components 里，否则前端生成器会拿到空对象。
    let schemas = &document["components"]["schemas"];
    let insights = &schemas["ScheduleInsights"];
    for field in [
        "days",
        "since",
        "runs",
        "tasks",
        "byStopReason",
        "targets",
        "advice",
    ] {
        assert!(
            insights["properties"][field].is_object(),
            "ScheduleInsights 缺字段 {field}：{insights}"
        );
    }
    assert!(
        insights["required"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|field| field.as_str() == Some("targets"))),
        "targets 必须是 required：{insights}"
    );
    assert_eq!(
        insights["properties"]["byStopReason"]["items"]["$ref"],
        "#/components/schemas/StopReasonBucket"
    );
    // 0.109.0：targets 引用 InsightTarget，字段全必填、enabled 是 boolean。
    assert_eq!(
        insights["properties"]["targets"]["items"]["$ref"],
        "#/components/schemas/InsightTarget"
    );
    let target = &schemas["InsightTarget"];
    for field in [
        "scheduleId",
        "name",
        "runs",
        "failed",
        "empty",
        "lastLabel",
        "enabled",
        "lastMessageId",
    ] {
        assert!(
            target["properties"][field].is_object(),
            "InsightTarget 缺字段 {field}：{target}"
        );
        assert!(
            target["required"].as_array().is_some_and(|fields| fields
                .iter()
                .any(|required| required.as_str() == Some(field))),
            "InsightTarget.{field} 必须必填：{target}"
        );
    }
    assert_eq!(
        target["properties"]["enabled"]["type"], "boolean",
        "enabled 是布尔，不是 0/1：{target}"
    );
    // 0.111.0：`lastMessageId` 必填但可为 null —— 旧数据里那几轮没记 id 是正常的，
    // 声明成纯 `string` 会让生成器在前端拿到 null 时崩，或者逼后端编一个假 id。
    assert!(
        target["properties"]["lastMessageId"]["type"]
            .as_array()
            .is_some_and(|types| {
                types.iter().any(|kind| kind == "string") && types.iter().any(|kind| kind == "null")
            }),
        "lastMessageId 是 [string, null]：{target}"
    );
    let bucket = &schemas["StopReasonBucket"];
    for field in [
        "reason", "label", "runs", "ok", "empty", "failed", "better", "same", "worse", "advice",
    ] {
        assert!(
            bucket["properties"][field].is_object(),
            "StopReasonBucket 缺字段 {field}：{bucket}"
        );
    }
    // `reason` 可为 null —— NULL 桶是本版的核心证据。类型只写 `"string"` 的话，生成器会
    // 把它当必填字符串，前端拿 `null` 时要么崩要么自己撒谎。
    let reason_type = &bucket["properties"]["reason"]["type"];
    assert!(
        reason_type
            .as_array()
            .is_some_and(|types| types.iter().any(|t| t == "null")),
        "reason 必须声明 null：{reason_type}"
    );
    assert!(
        bucket["properties"]["reason"]["enum"]
            .as_array()
            .is_some_and(|values| values.contains(&Value::Null)),
        "enum 里没有 null 的话，NULL 桶在生成的类型里就没有位置"
    );

    // 0.110.0：`capacity` —— 键必填、值可为 null、verdict 是三值枚举。
    //
    // 「必填 + 可为 null」是这一版最关键的一点：没有变更记录时**键要在**、值是
    // null。生成器若把它当可选字段，前端就分不清「没记录」与「旧服务端」。
    assert!(
        insights["required"].as_array().is_some_and(|fields| fields
            .iter()
            .any(|field| field.as_str() == Some("capacity"))),
        "capacity 必须在 required 里：{insights}"
    );
    let capacity = &insights["properties"]["capacity"];
    assert!(
        capacity["type"]
            .as_array()
            .is_some_and(|types| types.iter().any(|kind| kind == "null")),
        "capacity 必须声明 null：{capacity}"
    );
    for field in [
        "changedAt",
        "field",
        "fromValue",
        "toValue",
        "runs",
        "stillMaxSteps",
        "verdict",
        "noEffectStreak",
        "advice",
    ] {
        assert!(
            capacity["properties"][field].is_object(),
            "capacity 缺字段 {field}：{capacity}"
        );
        assert!(
            capacity["required"].as_array().is_some_and(|fields| fields
                .iter()
                .any(|required| required.as_str() == Some(field))),
            "capacity.{field} 必须必填：{capacity}"
        );
    }
    let verdict_enum: Vec<&str> = capacity["properties"]["verdict"]["enum"]
        .as_array()
        .expect("verdict 必须有 enum")
        .iter()
        .map(|value| value.as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        verdict_enum,
        vec!["pending", "worked", "no-effect"],
        "三态缺一不可（顺序即文档顺序）：{verdict_enum:?}"
    );
    // 独立组件：前端生成器按名字引用它，缺了就拿到空对象。
    let followup = &schemas["CapacityFollowup"];
    assert_eq!(
        followup["properties"]["verdict"]["enum"], capacity["properties"]["verdict"]["enum"],
        "组件与内联 schema 的枚举必须一致：{followup}"
    );
    assert!(
        followup["properties"]["fromValue"]["type"]
            .as_array()
            .is_some_and(|types| types.iter().any(|kind| kind == "null")),
        "fromValue 可为 null（首次设置没有旧值）：{followup}"
    );
    // 0.111.0：组件区也要有这两个字段——生成器按 `CapacityFollowup` 名字取 schema，
    // 只补内联那份会让前端拿到缺字段的类型，界面就读不到 advice。
    for field in ["noEffectStreak", "advice"] {
        assert!(
            followup["properties"][field].is_object(),
            "CapacityFollowup 缺字段 {field}：{followup}"
        );
        assert!(
            followup["required"].as_array().is_some_and(|fields| fields
                .iter()
                .any(|required| required.as_str() == Some(field))),
            "CapacityFollowup.{field} 必须必填：{followup}"
        );
    }
    assert_eq!(
        followup["properties"]["noEffectStreak"]["type"], "integer",
        "noEffectStreak 是整数：{followup}"
    );
    assert!(
        followup["properties"]["advice"]["type"]
            .as_array()
            .is_some_and(|types| {
                types.iter().any(|kind| kind == "string") && types.iter().any(|kind| kind == "null")
            }),
        "advice 是 [string, null]：{followup}"
    );
}
