//! 撤销最近一次预设套用：`POST /api/sessions/{id}/preset/undo`。
//!
//! 五条契约：
//! 1. 套用成功时留底 `meta.presetUndo`，`before.modelId` 等于套用前的值；
//! 2. 撤销按 `before` 还原会话字段（`null` 的键真的被删掉，不是写 `[]`），
//!    再清掉 `presetId` / `presetAppliedAt` / `presetUndo` 三个书签；
//! 3. 冲突 409 只列「预设真正改过、之后又被改」的字段，预设没碰过的字段手改不拦撤销；
//! 4. 重复套用只留最近一步（`presetUndo` 被新快照覆盖）；
//! 5. 没有套用（含 `meta` 为 `null` 的新会话）→ 409「这个会话没有可撤销的预设套用」。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::AppConfig;
use lumen_core::ids;
use lumen_mcp::McpManager;
use lumen_store::Store;
use lumen_tools::ToolRegistry;

const TOKEN: &str = "preset-undo-fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lumen-preset-undo-{}", ids::new_id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn fixture() -> (TempDir, Router) {
    let dir = TempDir::new();
    let mut config = AppConfig::resolve(Some(dir.0.clone()), None).unwrap();
    config.token = Some(TOKEN.into());
    config.ensure_dirs().unwrap();
    let store = Store::open(config.db_path()).unwrap();
    let agent = AgentService::new(store.clone(), config.clone(), ToolRegistry::with_builtins());
    let plugins = lumen_api::plugins_bridge::new(&store, &config).unwrap();
    let (events, _) = tokio::sync::broadcast::channel(8);
    let mcp = McpManager::new(Arc::new(store.clone()), config.mcp_config_path(), events);
    let app = lumen_api::router(Arc::new(AppState::new(store, config, agent, plugins, mcp)));
    (dir, app)
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {TOKEN}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let raw = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

/// 建一条预设：`model` / `skills` 决定它会改动会话的哪几格。
async fn seed_preset(app: &Router, name: &str, model: &str, skills: Option<Value>) -> String {
    let mut body = json!({
        "name": name,
        "modelId": model,
        "allowedTools": ["read_file", "write_file"],
        "promptTemplate": "research-v3",
    });
    if let Some(skills) = skills {
        body["skills"] = skills;
    }
    let (status, created) = send(app, "POST", "/api/presets", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "建预设失败：{created}");
    created["preset"]["id"].as_str().unwrap().to_string()
}

async fn seed_session(app: &Router, title: &str) -> String {
    let (status, session) = send(
        app,
        "POST",
        "/api/sessions",
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建会话失败：{session}");
    session["id"].as_str().unwrap().to_string()
}

async fn apply(app: &Router, session_id: &str, preset_id: &str) -> Value {
    let (status, applied) = send(
        app,
        "POST",
        &format!("/api/sessions/{session_id}/preset"),
        Some(json!({ "presetId": preset_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "套用失败：{applied}");
    applied
}

async fn undo(app: &Router, session_id: &str) -> (StatusCode, Value) {
    send(
        app,
        "POST",
        &format!("/api/sessions/{session_id}/preset/undo"),
        None,
    )
    .await
}

async fn session_of(app: &Router, session_id: &str) -> Value {
    let (status, session) = send(app, "GET", &format!("/api/sessions/{session_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "读会话失败：{session}");
    session
}

/// `restored` / notice 里「值是 `null` 的字段」统一写「<项>（已清除）」。
fn model_item(before_model: &Value) -> String {
    match before_model.as_str() {
        Some(model) => format!("模型 {model}"),
        None => "模型（已清除）".to_string(),
    }
}

#[tokio::test]
async fn apply_then_undo_restores_fields_and_drops_bookkeeping() {
    let (_dir, app) = fixture().await;
    let preset_id = seed_preset(&app, "深度研究", "preset-demo-1", Some(json!(["note"]))).await;
    let session_id = seed_session(&app, "撤销还原").await;

    let before = session_of(&app, &session_id).await;
    let before_model = before["modelId"].clone();
    let before_persona = before["personaId"].clone();
    let before_meta = before["meta"].clone();

    let applied = apply(&app, &session_id, &preset_id).await;
    let undo_snapshot = applied["session"]["meta"]["presetUndo"].clone();

    // 留底：只存需要还原的字段，且 before / after 都是「当时的真实值」。
    assert_eq!(undo_snapshot["presetId"], json!(preset_id));
    assert_eq!(undo_snapshot["presetName"], json!("深度研究"));
    assert!(
        undo_snapshot["at"]
            .as_str()
            .map(|at| at.len() > 10 && at.contains('T'))
            .unwrap_or(false),
        "at 应是 RFC3339 时刻：{undo_snapshot}"
    );
    assert_eq!(
        undo_snapshot["before"]["modelId"], before_model,
        "before.modelId 必须与套用前一致"
    );
    assert_eq!(undo_snapshot["after"]["modelId"], json!("preset-demo-1"));
    assert_eq!(undo_snapshot["before"]["personaId"], before_persona);
    assert_eq!(
        undo_snapshot["after"]["personaId"],
        json!(format!("preset:{preset_id}"))
    );
    // 字段从无到有：套用前 meta 里没有 skills / promptTemplate 键 → null。
    assert_eq!(undo_snapshot["before"]["skills"], Value::Null);
    assert_eq!(undo_snapshot["after"]["skills"], json!(["note"]));
    assert_eq!(
        undo_snapshot["before"]["promptTemplate"],
        before_meta["promptTemplate"]
    );
    assert_eq!(
        undo_snapshot["after"]["promptTemplate"],
        json!("research-v3")
    );
    // 人格是这次套用新建的：没有「套用前的人格白名单」可记。
    assert_eq!(undo_snapshot["before"]["personaAllowedTools"], Value::Null);
    assert_eq!(
        undo_snapshot["after"]["personaAllowedTools"],
        json!(["read_file", "write_file"])
    );

    let (status, undone) = undo(&app, &session_id).await;
    assert_eq!(status, StatusCode::OK, "撤销失败：{undone}");
    let session = &undone["session"];
    assert_eq!(session["modelId"], before_model, "模型没回到套用前");
    assert_eq!(session["personaId"], before_persona, "人设没回到套用前");
    // 书签与预设写下的键一律清掉：撤销之后就是「没套过预设」的会话。
    for key in [
        "presetId",
        "presetAppliedAt",
        "presetUndo",
        "skills",
        "promptTemplate",
    ] {
        assert_eq!(
            session["meta"].get(key),
            None,
            "撤销后 meta.{key} 应当不存在：{session}"
        );
    }
    assert_eq!(
        undone["restored"],
        json!([
            "人设",
            model_item(&before_model),
            "提示词模板（已清除）",
            "技能白名单（已清除）",
        ])
    );
    let notice = undone["notice"].as_str().unwrap();
    assert_eq!(
        notice,
        format!(
            "已撤销「深度研究」：{}",
            undone["restored"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item.as_str().unwrap())
                .collect::<Vec<_>>()
                .join("、")
        ),
        "notice 冒号后必须与 restored 逐项一致"
    );

    // 撤销不删预设；孤儿人格不回收（人格行仍在，工具白名单保持套用后的样子）。
    let (status, _) = send(&app, "GET", &format!("/api/presets/{preset_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "撤销不该删预设");
    let (_, personas) = send(&app, "GET", "/api/personas", None).await;
    let orphan = personas
        .as_array()
        .unwrap()
        .iter()
        .find(|persona| persona["id"] == json!(format!("preset:{preset_id}")));
    assert!(orphan.is_some(), "孤儿人格不该被回收：{personas}");

    // 再撤一次：没有快照了 → 409。
    let (status, body) = undo(&app, &session_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "重复撤销应当 409：{body}");
    assert_eq!(
        body["error"],
        json!("这个会话没有可撤销的预设套用"),
        "409 文案必须钉住"
    );
}

#[tokio::test]
async fn undo_conflict_lists_the_fields_that_drifted() {
    let (_dir, app) = fixture().await;
    let preset_id = seed_preset(&app, "深度研究", "preset-demo-1", Some(json!(["note"]))).await;
    let session_id = seed_session(&app, "冲突").await;
    apply(&app, &session_id, &preset_id).await;

    // 套用之后手改模型与技能白名单（两项都被预设改过，所以两项都算冲突）。
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("/api/sessions/{session_id}"),
        Some(json!({ "modelId": "m-hand", "skills": ["x"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "手改失败：{patched}");

    let (status, body) = undo(&app, &session_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "应当冲突：{body}");
    assert_eq!(
        body["error"],
        json!("会话在套用之后又改过：模型、技能白名单，无法撤销（请先手动改回或重新套用）"),
        "冲突文案要逐字段列名（顺序即套用/还原顺序）"
    );

    // 冲突不写库：会话原样停在「套用过 + 手改过」的状态。
    let session = session_of(&app, &session_id).await;
    assert_eq!(session["modelId"], json!("m-hand"));
    assert_eq!(session["meta"]["presetId"], json!(preset_id));
    assert!(
        session["meta"].get("presetUndo").is_some(),
        "快照不该被吃掉"
    );
}

#[tokio::test]
async fn undo_ignores_fields_the_preset_never_touched() {
    let (_dir, app) = fixture().await;
    // 这条预设只换模型（allowedTools 仍是同一份，promptTemplate 会改），不碰工作区/技能。
    let preset_id = seed_preset(&app, "只换模型", "preset-demo-2", None).await;
    let session_id = seed_session(&app, "碰过与没碰过").await;
    let before_model = session_of(&app, &session_id).await["modelId"].clone();
    apply(&app, &session_id, &preset_id).await;

    let workspace = std::env::temp_dir()
        .join("lumen-undo-ws")
        .to_string_lossy()
        .to_string();
    let (status, patched) = send(
        &app,
        "PATCH",
        &format!("/api/sessions/{session_id}"),
        Some(json!({ "workspaceDir": workspace })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "改工作区失败：{patched}");

    // 预设没碰过 workspaceDir（before == after == null），手改它不该拦住撤销。
    let (status, undone) = undo(&app, &session_id).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "预设没碰过的字段不该算冲突：{undone}"
    );
    assert_eq!(undone["session"]["modelId"], before_model);
    assert_eq!(
        undone["session"]["workspaceDir"],
        json!(workspace),
        "手改的工作区应保留（撤销只回退预设改过的格子）"
    );
    assert!(
        !undone["restored"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().starts_with("工作区")),
        "restored 不该声称还原了工作区：{undone}"
    );
}

#[tokio::test]
async fn second_apply_overwrites_the_undo_snapshot() {
    let (_dir, app) = fixture().await;
    let first = seed_preset(&app, "第一套", "preset-a-1", None).await;
    let second = seed_preset(&app, "第二套", "preset-b-2", Some(json!(["note"]))).await;
    let session_id = seed_session(&app, "只回退一步").await;

    let origin = session_of(&app, &session_id).await["modelId"].clone();
    apply(&app, &session_id, &first).await;
    let applied = apply(&app, &session_id, &second).await;

    // 快照被第二次套用覆盖：before 是「套用第一套之后」的状态，不是会话最初的状态。
    let snapshot = applied["session"]["meta"]["presetUndo"].clone();
    assert_eq!(snapshot["presetId"], json!(second));
    assert_eq!(snapshot["presetName"], json!("第二套"));
    assert_eq!(snapshot["before"]["modelId"], json!("preset-a-1"));
    assert_eq!(snapshot["after"]["modelId"], json!("preset-b-2"));

    let (status, undone) = undo(&app, &session_id).await;
    assert_eq!(status, StatusCode::OK, "撤销失败：{undone}");
    // 只回退一步：回到第一套的状态，而不是会话最初的样子。
    assert_eq!(undone["session"]["modelId"], json!("preset-a-1"));
    assert_eq!(undone["session"]["meta"].get("skills"), None);
    // 也回不到「第一套的 presetId」：撤销只回到「无预设」。
    assert_eq!(undone["session"]["meta"].get("presetId"), None);
    assert_ne!(undone["session"]["modelId"], origin);

    // 第二步已经被覆盖掉了，不能再撤。
    let (status, body) = undo(&app, &session_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "只回退一步：{body}");
    assert_eq!(body["error"], json!("这个会话没有可撤销的预设套用"));
}

#[tokio::test]
async fn undo_without_any_apply_is_409() {
    let (_dir, app) = fixture().await;
    let session_id = seed_session(&app, "没套过").await;
    // 新会话的 meta 就是 null——正是「meta 为 null 的旧会话」那一档的形状。
    assert_eq!(session_of(&app, &session_id).await["meta"], Value::Null);

    let (status, body) = undo(&app, &session_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "没套用过应当 409：{body}");
    assert_eq!(body["error"], json!("这个会话没有可撤销的预设套用"));

    let (status, _) = send(&app, "POST", "/api/sessions/s_nope/preset/undo", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "会话不存在应当是 404");
}
