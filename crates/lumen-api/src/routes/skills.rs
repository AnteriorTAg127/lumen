//! 技能库（Skills）：列出、读写、启停、删除。
//!
//! 技能是磁盘上的 `<data_dir>/skills/<name>/SKILL.md`，所以这一组接口本质是
//! 「带校验与原子写的文件操作」：不落库、不做迁移，用户拿编辑器改也一样生效。
//! 提示词侧只注入「名称 + 一行描述」，全文靠 `skill_read` 按需取——增删技能
//! 不会改动 system 前缀，缓存照旧命中。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_store::{Skill, SkillStore, SkillSummary};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/skills", get(list_skills)).route(
        "/skills/{name}",
        get(read_skill)
            .put(save_skill)
            .patch(toggle_skill)
            .delete(delete_skill),
    )
}

fn store(state: &AppState) -> SkillStore {
    SkillStore::new(state.config.data_dir.join("skills"))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillQuery {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub enabled_only: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInput {
    /// 一行描述；缺省时由正文首行回落。
    #[serde(default)]
    pub description: Option<String>,
    /// 正文（不含 frontmatter）。
    pub body: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// 逗号分隔的工具白名单，写进 frontmatter 的 `allowed-tools`。
    #[serde(default)]
    pub allowed_tools: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToggleInput {
    pub enabled: bool,
}

/// 把一条摘要摊平成 JSON：前端表格直接用。
fn summary_json(summary: &SkillSummary) -> Value {
    json!({
        "name": summary.name,
        "description": summary.description,
        "enabled": summary.enabled,
        "bytes": summary.bytes,
        "updatedAt": summary.updated_at,
        "path": summary.path.display().to_string(),
        "warnings": summary.warnings,
    })
}

fn skill_json(skill: &Skill) -> Value {
    let frontmatter: BTreeMap<&str, &str> = skill
        .frontmatter
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    json!({
        "summary": summary_json(&skill.summary),
        "frontmatter": frontmatter,
        "body": skill.body,
    })
}

async fn list_skills(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SkillQuery>,
) -> ApiResult<Json<Value>> {
    let store = store(&state);
    // 首次访问时目录可能还不存在：这里顺手建出来，省得用户先去手搓目录。
    store.ensure().api()?;
    let mut items = store.list().api()?;
    if query.enabled_only.unwrap_or(false) {
        items.retain(|item| item.enabled);
    }
    if let Some(needle) = query
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        let needle = needle.to_lowercase();
        items.retain(|item| {
            item.name.to_lowercase().contains(&needle)
                || item.description.to_lowercase().contains(&needle)
        });
    }
    Ok(Json(json!({
        "items": items.iter().map(summary_json).collect::<Vec<_>>(),
        "root": store.root().display().to_string(),
    })))
}

async fn read_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    let skill = store(&state).read(&name).api()?;
    Ok(Json(skill_json(&skill)))
}

async fn save_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(input): Json<SkillInput>,
) -> ApiResult<Json<Value>> {
    let description = input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let frontmatter = frontmatter_for(
        &name,
        description.as_deref(),
        input.enabled.unwrap_or(true),
        input.allowed_tools.as_deref(),
    );
    let content = format!("{frontmatter}\n{}", input.body.trim_start_matches('\n'));
    let skill = store(&state).save(&name, &content).api()?;
    Ok(Json(json!({
        "skill": skill_json(&skill),
        "notice": format!("已保存技能「{}」，下一轮起出现在技能的清单里。", skill.summary.name),
    })))
}

async fn toggle_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(input): Json<ToggleInput>,
) -> ApiResult<Json<Value>> {
    let store = store(&state);
    let current = store.read(&name).api()?;
    // 只改 enabled 这一行，正文和别的 frontmatter 键原样保留：用户手写的
    // `allowed-tools`、`license` 之类不该被一次启停冲掉。
    let frontmatter = frontmatter_for(
        &name,
        Some(&current.summary.description),
        input.enabled,
        current.frontmatter.get("allowed-tools").map(String::as_str),
    );
    let content = format!("{frontmatter}\n{}", current.body);
    let skill = store.save(&name, &content).api()?;
    Ok(Json(json!({
        "skill": skill_json(&skill),
        "notice": if input.enabled { "已启用" } else { "已停用" },
    })))
}

async fn delete_skill(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    store(&state).delete(&name).api()?;
    Ok(Json(json!({ "deleted": name })))
}

/// 生成 frontmatter 块（含首尾 `---`）。
///
/// 值统一用双引号包住并转义：描述里常带冒号、中文引号，裸写会让下一次
/// 解析把冒号当分隔符。
fn frontmatter_for(
    name: &str,
    description: Option<&str>,
    enabled: bool,
    allowed: Option<&str>,
) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {}\n", quote(name)));
    if let Some(description) = description {
        out.push_str(&format!("description: {}\n", quote(description)));
    }
    out.push_str(&format!("enabled: {enabled}\n"));
    if let Some(allowed) = allowed.map(str::trim).filter(|text| !text.is_empty()) {
        out.push_str(&format!("allowed-tools: {}\n", quote(allowed)));
    }
    out.push_str("---");
    out
}

fn quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_quotes_values_with_colons() {
        let text = frontmatter_for(
            "demo",
            Some("整理发版说明：按提交历史"),
            true,
            Some("fs_read"),
        );
        assert!(text.starts_with("---\n"));
        assert!(text.contains("description: \"整理发版说明：按提交历史\""));
        assert!(text.contains("allowed-tools: \"fs_read\""));
        assert!(text.ends_with("---"));
    }

    #[test]
    fn quote_escapes_backslash_and_quote() {
        assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
