//! 不可变模板版本、发布别名与绑定。
use axum::{
    extract::{
        rejection::{JsonRejection, PathRejection, QueryRejection},
        Path, Query, State,
    },
    routing::{get, post, put},
    Json, Router,
};
use chrono::Utc;
use lumen_core::models::{PromptBinding, PromptRelease, PromptTemplate, PromptVariable};
use lumen_store::render_with_system;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use similar::{ChangeTag, TextDiff};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{body, path, query, ApiError, ApiResult, AppState, CostPage};

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/prompt-templates", get(list).post(create))
        .route("/prompt-templates/preview", post(preview))
        .route(
            "/prompt-templates/{name}/{version}",
            get(detail).patch(publish),
        )
        .route("/prompt-templates/{name}/release", put(release))
        .route("/prompt-templates/{name}/diff", get(diff))
        .route("/prompt-bindings", get(bindings))
        .route("/prompt-bindings/{scope}/{id}", put(bind).delete(unbind))
}

#[derive(Deserialize)]
struct TemplateQuery {
    name: Option<String>,
    limit: Option<i64>,
    offset: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TemplateMeta {
    name: String,
    version: i64,
    variables: Vec<PromptVariable>,
    enabled: bool,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
struct ReleaseView {
    name: String,
    #[serde(flatten)]
    release: PromptRelease,
}

#[derive(Serialize)]
struct TemplateList {
    versions: Vec<TemplateMeta>,
    releases: Vec<ReleaseView>,
}

async fn list(
    State(s): State<Arc<AppState>>,
    args: Result<Query<TemplateQuery>, QueryRejection>,
) -> ApiResult<Json<TemplateList>> {
    let args = query(args)?;
    let versions = CostPage {
        limit: args.limit,
        offset: args.offset,
    }
    .apply(s.store.list_templates(args.name.as_deref()).await?);
    let names = versions
        .iter()
        .map(|v| v.name.as_str())
        .collect::<BTreeSet<_>>();
    let mut releases = Vec::with_capacity(names.len());
    for name in names {
        releases.push(ReleaseView {
            name: name.to_owned(),
            release: s.store.release_of(name).await?,
        });
    }
    let versions = versions
        .into_iter()
        .map(|v| TemplateMeta {
            name: v.name,
            version: v.version,
            variables: v.variables,
            enabled: v.enabled,
            created_at: v.created_at,
            updated_at: v.updated_at,
        })
        .collect();
    Ok(Json(TemplateList { versions, releases }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTemplate {
    name: String,
    content: String,
    #[serde(default)]
    variables: Vec<PromptVariable>,
}

async fn create(
    State(s): State<Arc<AppState>>,
    args: Result<Json<NewTemplate>, JsonRejection>,
) -> ApiResult<Json<PromptTemplate>> {
    let args = body(args)?;
    Ok(Json(
        s.store
            .create_template(PromptTemplate {
                name: args.name,
                version: 0,
                content: args.content,
                variables: args.variables,
                enabled: false,
                created_at: String::new(),
                updated_at: String::new(),
            })
            .await?,
    ))
}

fn positive(version: i64) -> ApiResult<i64> {
    if version > 0 {
        Ok(version)
    } else {
        Err(ApiError::bad_request("模板版本须为正整数"))
    }
}

async fn detail(
    State(s): State<Arc<AppState>>,
    args: Result<Path<(String, i64)>, PathRejection>,
) -> ApiResult<Json<PromptTemplate>> {
    let (name, version) = path(args)?;
    Ok(Json(s.store.get_template(&name, positive(version)?).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishBody {
    enabled: bool,
}

async fn publish(
    State(s): State<Arc<AppState>>,
    args: Result<Path<(String, i64)>, PathRejection>,
    payload: Result<Json<PublishBody>, JsonRejection>,
) -> ApiResult<Json<PromptTemplate>> {
    let (name, version) = path(args)?;
    Ok(Json(
        s.store
            .publish_template(&name, positive(version)?, body(payload)?.enabled)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReleaseBody {
    stable_version: i64,
    canary_version: Option<i64>,
    #[serde(default)]
    canary_percent: i64,
    expected_revision: i64,
}

async fn release(
    State(s): State<Arc<AppState>>,
    name: Result<Path<String>, PathRejection>,
    payload: Result<Json<ReleaseBody>, JsonRejection>,
) -> ApiResult<Json<ReleaseView>> {
    let name = path(name)?;
    let args = body(payload)?;
    positive(args.stable_version)?;
    if let Some(version) = args.canary_version {
        positive(version)?;
    }
    if args.expected_revision < 0 {
        return Err(ApiError::bad_request("expectedRevision 须非负"));
    }
    let release = s
        .store
        .set_release(
            &name,
            PromptRelease {
                stable_version: args.stable_version,
                canary_version: args.canary_version,
                canary_percent: args.canary_percent,
                revision: 0,
            },
            args.expected_revision,
        )
        .await?;
    Ok(Json(ReleaseView { name, release }))
}

#[derive(Deserialize)]
struct DiffQuery {
    from: i64,
    to: i64,
}

#[derive(Serialize)]
struct DiffLine {
    kind: &'static str,
    text: String,
}
#[derive(Serialize)]
struct Hunk {
    header: String,
    lines: Vec<DiffLine>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TemplateDiff {
    hunks: Vec<Hunk>,
    variables_added: Vec<String>,
    variables_removed: Vec<String>,
    variables_changed: Vec<String>,
}

fn variables(template: &PromptTemplate) -> BTreeMap<&str, Option<&PromptVariable>> {
    let mut variables = BTreeMap::new();
    static PLACEHOLDER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*\}\}")
            .expect("valid placeholder regex")
    });
    for capture in PLACEHOLDER.captures_iter(&template.content) {
        if let Some(name) = capture.get(1) {
            variables.insert(name.as_str(), None);
        }
    }
    for item in &template.variables {
        variables.insert(&item.name, Some(item));
    }
    variables
}

async fn diff(
    State(s): State<Arc<AppState>>,
    name: Result<Path<String>, PathRejection>,
    args: Result<Query<DiffQuery>, QueryRejection>,
) -> ApiResult<Json<TemplateDiff>> {
    let name = path(name)?;
    let args = query(args)?;
    let old = s.store.get_template(&name, positive(args.from)?).await?;
    let new = s.store.get_template(&name, positive(args.to)?).await?;
    let diff = TextDiff::configure()
        .timeout(std::time::Duration::from_millis(100))
        .diff_lines(&old.content, &new.content);
    let hunks = diff
        .unified_diff()
        .iter_hunks()
        .map(|hunk| Hunk {
            header: hunk.header().to_string(),
            lines: hunk
                .iter_changes()
                .map(|change| DiffLine {
                    kind: match change.tag() {
                        ChangeTag::Insert => "added",
                        ChangeTag::Delete => "removed",
                        ChangeTag::Equal => "context",
                    },
                    text: change.value().to_owned(),
                })
                .collect(),
        })
        .collect();
    let old = variables(&old);
    let new = variables(&new);
    let variables_added = new
        .keys()
        .filter(|k| !old.contains_key(**k))
        .map(|k| (*k).to_owned())
        .collect();
    let variables_removed = old
        .keys()
        .filter(|k| !new.contains_key(**k))
        .map(|k| (*k).to_owned())
        .collect();
    let variables_changed = old
        .iter()
        .filter(|(k, v)| new.get(**k).is_some_and(|other| other != *v))
        .map(|(k, _)| (*k).to_owned())
        .collect();
    Ok(Json(TemplateDiff {
        hunks,
        variables_added,
        variables_removed,
        variables_changed,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum BindingScope {
    Sessions,
    Personas,
}

impl BindingScope {
    fn selectors<'a>(&self, id: &'a str) -> (Option<&'a str>, Option<&'a str>) {
        match self {
            Self::Sessions => (Some(id), None),
            Self::Personas => (None, Some(id)),
        }
    }
}

#[derive(Deserialize)]
struct BindingsQuery {
    scope: Option<BindingScope>,
    id: Option<String>,
    limit: Option<i64>,
    offset: Option<usize>,
}

async fn bindings(
    State(s): State<Arc<AppState>>,
    args: Result<Query<BindingsQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<PromptBinding>>> {
    let args = query(args)?;
    if args.scope.is_some() != args.id.is_some() {
        return Err(ApiError::bad_request("scope 与 id 须一起提供"));
    }
    let mut bindings = s.store.list_bindings().await?;
    if let Some((scope, id)) = args.scope.zip(args.id.as_deref()) {
        let (session, persona) = scope.selectors(id);
        bindings
            .retain(|b| b.session_id.as_deref() == session && b.persona_id.as_deref() == persona);
    }
    Ok(Json(
        CostPage {
            limit: args.limit,
            offset: args.offset,
        }
        .apply(bindings),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingBody {
    template_name: String,
    version: Option<i64>,
    #[serde(default)]
    vars: Map<String, Value>,
}

async fn bind(
    State(s): State<Arc<AppState>>,
    args: Result<Path<(BindingScope, String)>, PathRejection>,
    payload: Result<Json<BindingBody>, JsonRejection>,
) -> ApiResult<Json<PromptBinding>> {
    let (scope, id) = path(args)?;
    let (session, persona) = scope.selectors(&id);
    let data = body(payload)?;
    Ok(Json(
        s.store
            .bind(
                session,
                persona,
                &data.template_name,
                data.version,
                data.vars,
            )
            .await?,
    ))
}

async fn unbind(
    State(s): State<Arc<AppState>>,
    args: Result<Path<(BindingScope, String)>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let (scope, id) = path(args)?;
    let (session, persona) = scope.selectors(&id);
    let binding = s
        .store
        .get_binding(session, persona)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("未知的模板绑定：{id}")))?;
    s.store.unbind(&binding.id).await?;
    Ok(Json(json!({"ok": true, "deleted": binding.id})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviewBody {
    name: String,
    version: i64,
    session_id: Option<String>,
    #[serde(default)]
    vars: Map<String, Value>,
}

async fn preview(
    State(s): State<Arc<AppState>>,
    payload: Result<Json<PreviewBody>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let args = body(payload)?;
    let template = s
        .store
        .get_template(&args.name, positive(args.version)?)
        .await?;
    let mut system = Map::from_iter([
        ("session_id".to_owned(), json!("")),
        ("persona_name".to_owned(), json!("")),
        (
            "today".to_owned(),
            json!(Utc::now().date_naive().to_string()),
        ),
        ("timezone".to_owned(), json!("UTC")),
    ]);
    if let Some(id) = args.session_id {
        let session = s.store.get_session(&id).await?;
        system.insert("session_id".into(), json!(session.id));
        if let Some(pid) = session.persona_id {
            system.insert(
                "persona_name".into(),
                json!(s.store.get_persona(&pid).await?.name),
            );
        }
    }
    let rendered = render_with_system(&template, &args.vars, &system)?;
    // 同时给出 `content` 兼容前端既有命名。
    Ok(Json(json!({"rendered": rendered, "content": rendered})))
}
