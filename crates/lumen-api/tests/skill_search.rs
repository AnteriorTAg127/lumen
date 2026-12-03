//! 技能检索的两条 HTTP 路由：`GET /api/skills/search` 与 `GET /api/skills/index`。
//!
//! 契约重点：`q` 必填（trim 后为空 400，且必须比 `/skills/{name}` 先匹配上）、
//! `limit` 缺省 10 并夹到 1–50、中文按「单字 + 相邻双字」命中（「构建流程」不能
//! 命中「构建脚本」）、名字/说明里的命中排在只有正文命中的前面、指纹刷新（新增
//! 或改动 → `refreshed > 0`，目录没变 → 0；删除 → 不再命中）。
//!
//! 索引本身的切词/上限/指纹语义由 `crates/lumen-store/src/skill_index.rs` 的单测
//! 兜住；这里只验证 HTTP 把它暴露得对不对。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::{SkillStore, Store};
use lumen_tools::ToolRegistry;

const TOKEN: &str = "skill-search-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-skill-search-api-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `(临时数据目录, router, 技能库根目录)`。
async fn fixture() -> (TempDir, Router, PathBuf) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let skills = config.data_dir.join("skills");
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app, skills)
}

async fn send(app: &Router, method: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    send(app, "GET", uri).await
}

/// 查询串里只有 ASCII 之外才需要转义，手写一个够用的百分号编码。
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `/api/skills/search?q=...&limit=...`。
fn search_uri(q: &str, limit: Option<usize>) -> String {
    match limit {
        Some(limit) => format!("/api/skills/search?q={}&limit={limit}", encode(q)),
        None => format!("/api/skills/search?q={}", encode(q)),
    }
}

/// 直接落盘一个技能，和 API 的 `PUT /api/skills/{name}` 写出同样的结构。
fn write_skill(skills: &Path, name: &str, description: &str, body: &str) {
    let content =
        format!("---\nname: {name}\ndescription: {description}\nenabled: true\n---\n\n{body}\n");
    SkillStore::new(skills.to_path_buf())
        .save(name, &content)
        .unwrap();
}

/// 空 `q` 不是「返回全部」，而是 400；`/skills/search` 也必须先于 `/skills/{name}`
/// 匹配，否则 `search` 会被当成技能名（晚到 404）。
#[tokio::test]
async fn empty_query_is_rejected() {
    let (_dir, app, _skills) = fixture().await;

    for uri in [
        "/api/skills/search",
        "/api/skills/search?q=",
        "/api/skills/search?q=%20%20",
        "/api/skills/search?q=%09%0A",
        "/api/skills/search?q=&limit=5",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} → {body}");
        assert_eq!(body["error"], "q 不能为空", "{uri} → {body}");
        assert_eq!(body["code"], "bad_request", "{uri} → {body}");
        assert!(body["detail"].is_null(), "{uri} → {body}");
    }
}

/// `limit` 缺省 10，越界夹到 1–50；`partial` 只在 `total` 没全塞进 `hits` 时为 true。
#[tokio::test]
async fn limit_is_clamped() {
    let (_dir, app, skills) = fixture().await;
    for i in 0..60 {
        write_skill(
            &skills,
            &format!("bulk-{i:02}"),
            "批量作业",
            "批量 任务 批量处理",
        );
    }

    let (status, default) = get(&app, &search_uri("批量", None)).await;
    assert_eq!(status, StatusCode::OK, "{default}");
    assert_eq!(default["total"], 60, "{default}");
    assert_eq!(default["query"], "批量", "{default}");
    assert_eq!(default["hits"].as_array().unwrap().len(), 10, "{default}");
    assert_eq!(default["partial"], true, "{default}");

    // 0 往上夹到 1：还是 200，不是空结果也不是 400。
    let (status, low) = get(&app, &search_uri("批量", Some(0))).await;
    assert_eq!(status, StatusCode::OK, "{low}");
    assert_eq!(low["hits"].as_array().unwrap().len(), 1, "{low}");
    assert_eq!(low["total"], 60, "{low}");
    assert_eq!(low["partial"], true, "{low}");

    // 999 往下夹到 50。
    let (status, high) = get(&app, &search_uri("批量", Some(999))).await;
    assert_eq!(status, StatusCode::OK, "{high}");
    assert_eq!(high["hits"].as_array().unwrap().len(), 50, "{high}");
    assert_eq!(high["total"], 60, "{high}");

    // 正常范围原样生效，且 partial 跟着 total 走。
    let (_, three) = get(&app, &search_uri("批量", Some(3))).await;
    assert_eq!(three["hits"].as_array().unwrap().len(), 3, "{three}");
    assert_eq!(three["partial"], true, "{three}");

    let (_, one) = get(&app, "/api/skills/search?q=bulk-01").await;
    assert_eq!(one["total"], 1, "{one}");
    assert_eq!(one["partial"], false, "{one}");
    assert_eq!(one["refreshed"], 0, "{one}");
}

/// 中文按「单字 + 相邻双字」切词、查询侧 AND：双字组合缺一个就不命中。
#[tokio::test]
async fn chinese_bigrams_require_every_token() {
    let (_dir, app, skills) = fixture().await;
    write_skill(&skills, "build-flow", "构建流程", "先跑构建流程，再发版。");
    write_skill(&skills, "build-noise", "杂项说明", "构建相关的杂项记录。");

    let (status, hit) = get(&app, &search_uri("构建流程", None)).await;
    assert_eq!(status, StatusCode::OK, "{hit}");
    assert_eq!(hit["total"], 1, "{hit}");
    assert_eq!(hit["scanned"], 2, "{hit}");
    assert_eq!(hit["hits"][0]["name"], "build-flow", "{hit}");
    assert_eq!(hit["hits"][0]["enabled"], true, "{hit}");
    let lines = hit["hits"][0]["lines"].as_array().unwrap();
    assert!(
        lines
            .iter()
            .any(|line| line.as_str().unwrap().contains("构建流程")),
        "命中行里应该有原文：{hit}"
    );

    // 「构建」在库里存在，但「建脚」「脚本」拼不成：AND 语义下 0 命中。
    let (status, miss) = get(&app, &search_uri("构建脚本", None)).await;
    assert_eq!(status, StatusCode::OK, "{miss}");
    assert_eq!(miss["total"], 0, "{miss}");
    assert_eq!(miss["hits"].as_array().unwrap().len(), 0, "{miss}");
    assert_eq!(miss["partial"], false, "{miss}");
    assert_eq!(miss["scanned"], 2, "{miss}");
}

/// 名字/说明里的命中权重更高（`FIELD_WEIGHT`），要排在只有正文命中的前面。
#[tokio::test]
async fn field_hits_rank_before_body_hits() {
    let (_dir, app, skills) = fixture().await;
    // 名字命中：正文里绝不出现 deploy，只能靠名字进索引。
    write_skill(&skills, "deploy", "发布说明", "流程记录一份。");
    // 正文命中：名字和说明都不含 deploy。
    write_skill(
        &skills,
        "run-alpha",
        "跑测试",
        "运行 deploy 任务之前先备份。",
    );
    write_skill(&skills, "unrelated", "杂项", "无关内容。");

    let (status, out) = get(&app, &search_uri("deploy", None)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["total"], 2, "{out}");
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(hits[0]["name"], "deploy", "{out}");
    assert_eq!(hits[1]["name"], "run-alpha", "{out}");
    assert!(
        hits[0]["score"].as_u64().unwrap() > hits[1]["score"].as_u64().unwrap(),
        "字段命中应该加分：{out}"
    );
    // 字段命中没有正文行可引，lines 允许为空数组。
    assert_eq!(hits[0]["lines"].as_array().unwrap().len(), 0, "{out}");
    assert_eq!(hits[1]["lines"].as_array().unwrap().len(), 1, "{out}");
}

/// 说明也进索引：词只在 description 里时照样搜得到。
#[tokio::test]
async fn description_only_word_is_searchable() {
    let (_dir, app, skills) = fixture().await;
    write_skill(&skills, "release-note", "发版说明", "正文没有关键词。");
    write_skill(&skills, "other", "杂项", "也无关。");

    let (status, out) = get(&app, &search_uri("发版说明", None)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["total"], 1, "{out}");
    assert_eq!(out["hits"][0]["name"], "release-note", "{out}");
    assert_eq!(out["hits"][0]["description"], "发版说明", "{out}");
    assert_eq!(
        out["hits"][0]["lines"].as_array().unwrap().len(),
        0,
        "{out}"
    );
}

/// 指纹刷新：第一次搜要重读（`refreshed > 0`），目录没变就纯查表（0）；
/// 改正文会再重读一次，并且新内容立刻可搜。
#[tokio::test]
async fn new_skill_shows_up_and_cache_settles() {
    let (_dir, app, skills) = fixture().await;
    write_skill(&skills, "alpha", "流程说明", "先跑构建流程。");

    let (status, first) = get(&app, &search_uri("构建流程", None)).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 1, "{first}");
    assert!(
        first["refreshed"].as_u64().unwrap() > 0,
        "首次搜索应重读：{first}"
    );

    let (_, second) = get(&app, &search_uri("构建流程", None)).await;
    assert_eq!(second["refreshed"], 0, "缓存应生效：{second}");
    assert_eq!(second["total"], 1, "{second}");

    // 新增一篇：只重读新增的那篇。
    write_skill(&skills, "beta", "回归说明", "补齐回归流程。");
    let (_, third) = get(&app, &search_uri("回归", None)).await;
    assert_eq!(third["refreshed"], 1, "只该重读新增的一篇：{third}");
    assert_eq!(third["total"], 1, "{third}");
    assert_eq!(third["hits"][0]["name"], "beta", "{third}");

    let (_, fourth) = get(&app, &search_uri("回归", None)).await;
    assert_eq!(fourth["refreshed"], 0, "{fourth}");

    // 改正文（字节数也变）：再搜要重读，且新词可搜、旧词按新内容算。
    write_skill(&skills, "beta", "回归说明", "补齐回归流程，外加冒烟检查。");
    let (_, edited) = get(&app, &search_uri("冒烟检查", None)).await;
    assert_eq!(edited["refreshed"], 1, "{edited}");
    assert_eq!(edited["total"], 1, "{edited}");
    assert_eq!(edited["hits"][0]["name"], "beta", "{edited}");

    let (_, settled) = get(&app, &search_uri("冒烟检查", None)).await;
    assert_eq!(settled["refreshed"], 0, "{settled}");
}

/// 删技能后指纹刷新要把它从索引里摘掉，不能靠旧缓存继续命中。
#[tokio::test]
async fn deleted_skill_stops_matching() {
    let (_dir, app, skills) = fixture().await;
    write_skill(&skills, "beta", "部署清单", "部署检查清单一份。");
    write_skill(&skills, "keep", "杂项", "无关内容。");

    let (_, before) = get(&app, &search_uri("部署检查", None)).await;
    assert_eq!(before["total"], 1, "{before}");
    assert_eq!(before["hits"][0]["name"], "beta", "{before}");

    SkillStore::new(skills.clone()).delete("beta").unwrap();

    let (status, after) = get(&app, &search_uri("部署检查", None)).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["total"], 0, "{after}");
    assert_eq!(after["hits"].as_array().unwrap().len(), 0, "{after}");
    assert_eq!(after["scanned"], 1, "索引里只剩 keep 一篇：{after}");
}

/// `/api/skills/index`：先 refresh 再取 stats，字段 camelCase 且数字是当前的。
#[tokio::test]
async fn index_endpoint_reports_current_stats() {
    let (_dir, app, skills) = fixture().await;

    let (status, empty) = get(&app, "/api/skills/index").await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    for key in [
        "docs",
        "tokens",
        "postings",
        "droppedDocs",
        "droppedTokens",
        "refreshed",
    ] {
        assert!(empty.get(key).is_some(), "缺字段 {key}：{empty}");
        assert!(empty[key].is_u64(), "{key} 应是整数：{empty}");
    }
    assert_eq!(empty["docs"], 0, "{empty}");
    assert_eq!(empty["droppedDocs"], 0, "{empty}");
    assert_eq!(empty["droppedTokens"], 0, "{empty}");

    write_skill(&skills, "alpha", "流程说明", "先跑构建流程。");
    write_skill(&skills, "beta", "回归说明", "补齐回归流程。");

    // 一次请求内先 refresh 再看数字，所以第一次就能看到 2 篇。
    let (_, fresh) = get(&app, "/api/skills/index").await;
    assert_eq!(fresh["docs"], 2, "{fresh}");
    assert!(fresh["tokens"].as_u64().unwrap() > 0, "{fresh}");
    assert!(fresh["postings"].as_u64().unwrap() > 0, "{fresh}");
    assert_eq!(fresh["refreshed"], 2, "{fresh}");

    let (_, settled) = get(&app, "/api/skills/index").await;
    assert_eq!(settled["docs"], 2, "{settled}");
    assert_eq!(settled["refreshed"], 0, "目录没变不该重读：{settled}");
    assert_eq!(settled["tokens"], fresh["tokens"], "{settled}");

    // 删一篇后 docs 跟着降，且 `refreshed` 不会把删除算成重读。
    SkillStore::new(skills.clone()).delete("beta").unwrap();
    let (_, shrunk) = get(&app, "/api/skills/index").await;
    assert_eq!(shrunk["docs"], 1, "{shrunk}");
    assert_eq!(shrunk["refreshed"], 0, "删除不算重读：{shrunk}");
}
