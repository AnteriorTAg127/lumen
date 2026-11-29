//! `GET /api/audit` 的过滤与只读语义，以及 `GET /api/audit/summary` 的聚合字段。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::{NewAuditEvent, Store};
use lumen_tools::ToolRegistry;

const TOKEN: &str = "audit-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-audit-api-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn fixture() -> (TempDir, Router, Store) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.path().clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(
        store.clone(),
        config,
        agent,
        plugins,
        mcp,
    )));
    (dir, app, store)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, serde_json::from_slice(&raw).unwrap_or(Value::Null))
}

async fn get_raw(app: &Router, uri: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let raw = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    (status, headers, raw.to_vec())
}

fn rows(value: &Value) -> &Vec<Value> {
    value.as_array().expect("audit 返回数组")
}

#[tokio::test]
async fn audit_endpoint_filters_and_is_read_only() {
    let (_dir, app, store) = fixture().await;
    store
        .record_audit(
            NewAuditEvent::new("tool", "fs_write", "allow")
                .session("sess-a")
                .note("允许一次"),
        )
        .await
        .unwrap();
    store
        .record_audit(
            NewAuditEvent::new("tool", "shell", "deny")
                .session("sess-a")
                .note("拒绝"),
        )
        .await
        .unwrap();
    store
        .record_audit(
            NewAuditEvent::new("plugin", "demo:http", "grant")
                .note("页面授权")
                .meta(r#"{"pluginId":"demo","capability":"http","source":"api"}"#),
        )
        .await
        .unwrap();

    let (status, all) = get(&app, "/api/audit").await;
    assert_eq!(status, StatusCode::OK);
    let all = rows(&all);
    assert_eq!(all.len(), 3, "默认最多 100 条，三条全在");
    assert_eq!(all[0]["kind"], "plugin", "按 id 倒序，最新的 grant 在最前");
    assert_eq!(all[0]["subject"], "demo:http");
    assert!(all[0]["sessionId"].is_null());
    assert_eq!(all[0]["note"], "页面授权");

    let (status, tools) = get(&app, "/api/audit?kind=tool").await;
    assert_eq!(status, StatusCode::OK);
    let tools = rows(&tools);
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().all(|row| row["kind"] == "tool"));

    let (status, plugins) = get(&app, "/api/audit?kind=plugin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&plugins).len(), 1);

    let (status, session) = get(&app, "/api/audit?sessionId=sess-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&session).len(), 2, "按会话过滤");
    assert!(rows(&session)
        .iter()
        .all(|row| row["sessionId"] == "sess-a"));

    let (status, limited) = get(&app, "/api/audit?limit=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&limited).len(), 1);
    assert_eq!(rows(&limited)[0]["kind"], "plugin");

    let (status, _) = get(&app, "/api/audit?kind=user").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "kind 只接受 tool/plugin");

    // 只读：没有删除/修改端点（路由不存在，405 而不是 200）。
    let request = Request::builder()
        .method("DELETE")
        .uri("/api/audit")
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn audit_summary_exposes_rollup_fields() {
    let (_dir, app, store) = fixture().await;
    store
        .record_audit(
            NewAuditEvent::new("tool", "fs_write", "allow")
                .session("sess-a")
                .note("允许一次"),
        )
        .await
        .unwrap();
    store
        .record_audit(
            NewAuditEvent::new("tool", "shell", "deny")
                .session("sess-a")
                .note("拒绝"),
        )
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("plugin", "demo:http", "grant").note("页面授权"))
        .await
        .unwrap();

    let (status, summary) = get(&app, "/api/audit/summary?days=7").await;
    assert_eq!(status, StatusCode::OK);
    assert!(summary["bySubject"].is_array());
    assert!(summary["byDay"].is_array());
    assert!(summary["totals"].is_object());

    let buckets = summary["bySubject"].as_array().unwrap();
    assert_eq!(buckets.len(), 3);
    let subjects: Vec<&str> = buckets
        .iter()
        .map(|bucket| bucket["subject"].as_str().unwrap())
        .collect();
    assert_eq!(
        subjects,
        ["demo:http", "fs_write", "shell"],
        "同数按 subject 升序"
    );
    for bucket in buckets {
        for field in [
            "subject", "kind", "allow", "deny", "always", "grant", "revoke", "auto", "lastAt",
        ] {
            assert!(
                bucket.get(field).is_some(),
                "bySubject 缺少字段 {field}：{bucket}"
            );
        }
        assert!(bucket["lastAt"].as_str().unwrap().ends_with('Z'));
    }
    assert_eq!(buckets[0]["kind"], "plugin");
    assert_eq!(buckets[0]["grant"], 1);
    assert_eq!(buckets[2]["deny"], 1);

    let days = summary["byDay"].as_array().unwrap();
    assert_eq!(days.len(), 7, "窗口内每天一条，缺的补 0");
    let mut count = 0;
    let mut deny = 0;
    for day in days {
        for field in ["day", "count", "deny"] {
            assert!(day.get(field).is_some(), "byDay 缺少字段 {field}：{day}");
        }
        assert_eq!(day["day"].as_str().unwrap().len(), 10);
        count += day["count"].as_i64().unwrap();
        deny += day["deny"].as_i64().unwrap();
    }
    assert_eq!(count, 3);
    assert_eq!(deny, 1);

    let totals = &summary["totals"];
    assert_eq!(totals["total"], 3);
    assert_eq!(totals["allow"], 1);
    assert_eq!(totals["deny"], 1);
    assert_eq!(totals["always"], 0);
    assert_eq!(totals["grant"], 1);
    assert_eq!(totals["revoke"], 0);
    assert_eq!(totals["auto"], 0);
    assert!(totals["firstAt"].as_str().unwrap().ends_with('Z'));
    assert!(totals["lastAt"].as_str().unwrap().ends_with('Z'));

    // 过滤条件沿用 /api/audit 的语义：kind、subject、sessionId 都是 AND。
    let (status, plugins) = get(&app, "/api/audit/summary?kind=plugin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(plugins["bySubject"].as_array().unwrap().len(), 1);
    assert_eq!(plugins["bySubject"][0]["subject"], "demo:http");
    assert_eq!(plugins["totals"]["total"], 1);
    assert_eq!(
        plugins["byDay"]
            .as_array()
            .unwrap()
            .iter()
            .map(|day| day["count"].as_i64().unwrap())
            .sum::<i64>(),
        1,
        "action/kind 过滤后 by_day 也只剩过滤后的集合"
    );

    let (status, shell) = get(&app, "/api/audit/summary?subject=shell&sessionId=sess-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shell["totals"]["total"], 1);
    assert_eq!(shell["bySubject"][0]["subject"], "shell");

    // days 夹到 1–90：999 天按 90 天返回。
    let (status, capped) = get(&app, "/api/audit/summary?days=999").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(capped["byDay"].as_array().unwrap().len(), 90);

    let (status, _) = get(&app, "/api/audit/summary?kind=user").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "kind 只接受 tool/plugin");
}

#[tokio::test]
async fn audit_since_bounds_list_and_summary() {
    let (_dir, app, store) = fixture().await;
    for (kind, subject, action) in [
        ("tool", "fs_write", "allow"),
        ("tool", "shell", "deny"),
        ("plugin", "demo:http", "grant"),
    ] {
        store
            .record_audit(NewAuditEvent::new(kind, subject, action))
            .await
            .unwrap();
    }

    // 未来时间：没有记录；日期与 RFC3339 都认。
    let (status, empty) = get(&app, "/api/audit?since=2999-01-01T00:00:00Z").await;
    assert_eq!(status, StatusCode::OK);
    assert!(rows(&empty).is_empty());

    let (status, all) = get(&app, "/api/audit?since=2000-01-01").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&all).len(), 3);

    let (status, all) = get(&app, "/api/audit?since=2000-01-01T00:00:00%2B08:00").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&all).len(), 3, "带时区的 RFC3339 归一成 UTC 后比较");

    let (status, _) = get(&app, "/api/audit?since=2026-02-30").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "不存在的日期不静默忽略");
    let (status, _) = get(&app, "/api/audit?since=昨天").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // since 与 days 同时给：按天窗口从 since 起算，并从 1–90 天夹紧。
    let (status, rollup) = get(&app, "/api/audit/summary?since=2000-01-01&days=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rollup["totals"]["total"], 3);
    assert_eq!(
        rollup["byDay"].as_array().unwrap().len(),
        90,
        "since 优先于 days，2000 年起的窗口被夹到 90 天"
    );

    let (status, future) = get(&app, "/api/audit/summary?since=2999-01-01T00:00:00Z").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(future["totals"]["total"], 0);
    assert_eq!(
        future["byDay"].as_array().unwrap().len(),
        1,
        "未来只画今天一根 0 柱"
    );
}

#[tokio::test]
async fn audit_export_json_and_csv_keep_filter_and_bom() {
    let (_dir, app, store) = fixture().await;
    let mut event = NewAuditEvent::new("plugin", "demo:http", "grant").note("页面授权,\"含逗号\"");
    event = event.meta(r#"{"pluginId":"demo","capability":"http","source":"api"}"#);
    store.record_audit(event).await.unwrap();
    store
        .record_audit(
            NewAuditEvent::new("tool", "shell", "deny")
                .session("sess-a")
                .note("拒绝"),
        )
        .await
        .unwrap();

    let (status, headers, raw) = get_raw(&app, "/api/audit/export?format=json").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/json"));
    assert!(
        headers.get("x-lumen-truncated").is_none(),
        "未超 5000 条不带截断头"
    );
    let payload: Value = serde_json::from_slice(&raw).unwrap();
    assert!(payload["generatedAt"].as_str().unwrap().ends_with('Z'));
    assert!(payload["filter"]["since"].is_null());
    assert_eq!(payload["items"].as_array().unwrap().len(), 2);
    assert_eq!(payload["items"][0]["subject"], "shell", "导出沿用倒序");

    let uri = "/api/audit/export?format=json&since=2999-01-01&kind=plugin";
    let (status, _headers, raw) = get_raw(&app, uri).await;
    assert_eq!(status, StatusCode::OK);
    let payload: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(payload["filter"]["since"], "2999-01-01");
    assert_eq!(payload["filter"]["kind"], "plugin");
    assert!(payload["items"].as_array().unwrap().is_empty());

    let uri = "/api/audit/export?format=csv&kind=plugin&subject=demo%3Ahttp";
    let (status, headers, raw) = get_raw(&app, uri).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    assert!(headers.get("x-lumen-truncated").is_none());
    assert!(
        raw.starts_with(b"\xEF\xBB\xBFat,kind,subject,action,actor,sessionId,note\r\n"),
        "CSV 首行必须是 BOM + 表头"
    );
    let body = String::from_utf8(raw).unwrap();
    let mut lines = body.split("\r\n");
    assert_eq!(
        lines.next().unwrap(),
        "\u{feff}at,kind,subject,action,actor,sessionId,note"
    );
    let row = lines.next().unwrap();
    assert!(
        row.starts_with("2026-") || row.starts_with("20"),
        "第一列是 at：{row}"
    );
    assert!(row.contains("plugin,demo:http,grant,user,,\"页面授权,\"\"含逗号\"\"\""));
    assert_eq!(lines.next(), Some(""), "正文以 CRLF 收尾");

    let (status, headers, raw) =
        get_raw(&app, "/api/audit/export?format=csv&since=2999-01-01").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("x-lumen-truncated").is_none());
    assert_eq!(
        String::from_utf8(raw).unwrap(),
        "\u{feff}at,kind,subject,action,actor,sessionId,note\r\n",
        "没有记录时仍给表头，Excel 打开不是空文件"
    );

    let (status, _headers, _raw) = get_raw(&app, "/api/audit/export?format=xml").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _headers, _raw) = get_raw(&app, "/api/audit/export?format=csv&kind=user").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "导出和列表共用 kind 校验");
}

/// `/api/audit/page` 的游标与总数；同时确认老接口 `/api/audit` 仍是数组，
/// 以及 `metaView` 不替换原始 `meta`。
#[tokio::test]
async fn audit_page_cursor_and_meta_view() {
    let (_dir, app, store) = fixture().await;
    let session = store
        .create_session(lumen_core::models::Session::new("审批详情联调"))
        .await
        .unwrap();

    for index in 0..3 {
        store
            .record_audit(
                NewAuditEvent::new("tool", "shell", if index == 1 { "deny" } else { "allow" })
                    .session(&session.id)
                    .meta(format!(
                        r#"{{"tool":"shell","callId":"call-{index}","approvalId":"apr-{index}","mode":"ask","argumentsBytes":42,"arguments":{{"cmd":"echo {index}"}}}}"#
                    )),
            )
            .await
            .unwrap();
    }
    store
        .record_audit(
            NewAuditEvent::new("plugin", "demo:http", "grant")
                .meta(r#"{"pluginId":"demo","capability":"http","source":"api"}"#),
        )
        .await
        .unwrap();
    store
        .record_audit(NewAuditEvent::new("tool", "fs_write", "allow").session(&session.id))
        .await
        .unwrap();

    let (status, first) = get(&app, "/api/audit/page?limit=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["total"], 5, "total 是过滤后的总条数");
    let items = first["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let cursor = first["nextCursor"].as_i64().expect("还有下一页时给游标");
    assert_eq!(cursor, items[1]["id"].as_i64().unwrap());
    assert_eq!(items[0]["sessionTitle"], "审批详情联调");
    assert!(
        items
            .iter()
            .any(|item| item["metaView"]["capability"] == "http"
                && item["metaView"]["pluginId"] == "demo"
                && item["metaView"]["grantedAtNote"] == "页面授权"),
        "插件行的 metaView 能读出能力、插件与授权来源"
    );

    let (status, second) = get(&app, &format!("/api/audit/page?limit=2&cursor={cursor}")).await;
    assert_eq!(status, StatusCode::OK);
    let second_items = second["items"].as_array().unwrap();
    assert_eq!(second_items.len(), 2);
    assert_eq!(second["total"], 5, "翻页不缩小 total");
    let first_ids: Vec<i64> = items
        .iter()
        .map(|item| item["id"].as_i64().unwrap())
        .collect();
    let second_ids: Vec<i64> = second_items
        .iter()
        .map(|item| item["id"].as_i64().unwrap())
        .collect();
    assert!(
        second_ids.iter().all(|id| !first_ids.contains(id)),
        "第二页与第一页不重叠"
    );
    assert!(
        second_ids.iter().all(|id| *id < cursor),
        "游标是上一页最后一条的 id，下一页严格更小"
    );
    let shell = second_items
        .iter()
        .find(|item| item["subject"] == "shell")
        .expect("第二页里有 shell 工具审批");
    assert_eq!(shell["metaView"]["tool"], "shell");
    assert_eq!(shell["metaView"]["callId"], "call-2");
    assert_eq!(shell["metaView"]["mode"], "ask");
    assert_eq!(shell["metaView"]["argumentsPreview"], r#"{"cmd":"echo 2"}"#);
    assert!(shell["meta"].as_str().is_some(), "原始 meta 原样保留");
    assert!(shell["metaView"]["rawKeys"].as_array().unwrap().is_empty());
    let next = second["nextCursor"].as_i64().unwrap();
    let (status, third) = get(&app, &format!("/api/audit/page?limit=2&cursor={next}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(third["items"].as_array().unwrap().len(), 1);
    assert!(third["nextCursor"].is_null(), "最后一页没有游标");
    assert_eq!(third["total"], 5);

    // 过滤条件同样生效；deny 只有一条。
    let (status, denied) = get(&app, "/api/audit/page?limit=10&action=deny").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(denied["total"], 1);
    assert_eq!(denied["items"][0]["action"], "deny");

    // 0.36.0 的老形状：仍然是数组，只是每项多了 sessionTitle / metaView。
    let (status, legacy) = get(&app, "/api/audit?limit=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&legacy).len(), 2);
    assert!(legacy[0].get("metaView").is_some());
    // 老接口不认 cursor，保持参数集不变（400 比静默忽略更安全）。
    let (status, _) = get(&app, "/api/audit?limit=2&cursor=1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
