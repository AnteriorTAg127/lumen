//! Immutable prompt versions, transactional bindings/releases, and shared rendering.

use std::collections::{HashMap, HashSet};

use lumen_core::models::cost::{
    PromptBinding, PromptRelease, PromptTemplate, PromptVariable, VarType,
};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::db::{bool_to_i64, db_err, i64_to_bool, Store};
use crate::teams::{all, encode, read_json};

const MAX_PROMPT: usize = 64 * 1024;
const MAX_VALUE: usize = 4 * 1024;
const SYSTEM_KEYS: [&str; 4] = ["session_id", "persona_name", "today", "timezone"];

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::bad_request(format!("prompt_invalid: {message}"))
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(invalid(
            "模板名应为 1–128 字节，以字母或数字开头，仅含 ASCII 字母、数字、点、下划线和连字符",
        ));
    }
    Ok(())
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 32
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn reserved(name: &str) -> bool {
    SYSTEM_KEYS.contains(&name)
}

/// A single pass over the original text. Inserted values are never reparsed.
fn walk(content: &str, mut visit: impl FnMut(&str, bool) -> Result<()>) -> Result<()> {
    let mut rest = content;
    while let Some(pos) = rest.find(['{', '}']) {
        // Single braces are ordinary text; doubled braces always denote grammar.
        let delimiter = &rest[pos..];
        if let Some(place) = delimiter.strip_prefix("{{") {
            let (name, tail) = place
                .split_once("}}")
                .ok_or_else(|| invalid("占位符未闭合"))?;
            if !identifier(name) {
                return Err(invalid("占位符必须为 {{identifier}}"));
            }
            visit(&rest[..pos], false)?;
            visit(name, true)?;
            rest = tail;
        } else if delimiter.starts_with("}}") {
            return Err(invalid("多余的 }}"));
        } else {
            visit(&rest[..pos + 1], false)?;
            rest = &rest[pos + 1..];
        }
    }
    visit(rest, false)
}

fn checked_string(value: &str) -> Result<&str> {
    if value.len() > MAX_VALUE {
        return Err(invalid("字符串值超过 4 KiB"));
    }
    Ok(value)
}

fn validate_default(variable: &PromptVariable) -> Result<()> {
    if let Some(value) = variable.default.as_deref() {
        match variable.kind {
            VarType::String => {
                checked_string(value)?;
            }
            VarType::Integer if value.parse::<i64>().is_ok() || value.parse::<u64>().is_ok() => {}
            VarType::Boolean if matches!(value, "true" | "false") => {}
            _ => {
                return Err(invalid(format!(
                    "变量 {} 的默认值类型不匹配",
                    variable.name
                )))
            }
        }
    }
    Ok(())
}

fn schema(template: &PromptTemplate) -> Result<HashMap<&str, &PromptVariable>> {
    if template.content.len() > MAX_PROMPT || template.variables.len() > MAX_PROMPT / 5 {
        return Err(invalid("模板正文和变量声明分别不得超过 64 KiB"));
    }
    let mut declarations = HashMap::new();
    for variable in &template.variables {
        let name = variable.name.as_str();
        if !identifier(name) || declarations.insert(name, variable).is_some() {
            return Err(invalid(format!("变量名无效或重复: {name}")));
        }
        if reserved(name) && (variable.kind != VarType::String || variable.default.is_some()) {
            return Err(invalid(format!(
                "系统变量 {name} 仅接收服务端字符串，不设默认值"
            )));
        }
        validate_default(variable)?;
    }
    if encode(&template.variables)?.len() > MAX_PROMPT {
        return Err(invalid("变量声明超过 64 KiB"));
    }
    let mut used = HashSet::new();
    walk(&template.content, |text, placeholder| {
        if placeholder {
            let (&name, _) = declarations
                .get_key_value(text)
                .ok_or_else(|| invalid(format!("未声明的变量: {text}")))?;
            used.insert(name);
        }
        Ok(())
    })?;
    if used.len() != declarations.len() {
        return Err(invalid("存在未使用的变量声明"));
    }
    Ok(declarations)
}

fn value_text(variable: &PromptVariable, value: &Value) -> Result<String> {
    match (variable.kind, value) {
        (VarType::String, Value::String(text)) => Ok(checked_string(text)?.to_owned()),
        (VarType::Integer, Value::Number(number)) if number.is_i64() || number.is_u64() => {
            Ok(number.to_string())
        }
        (VarType::Boolean, Value::Bool(value)) => Ok(value.to_string()),
        _ => Err(invalid(format!("变量 {} 的值类型不匹配", variable.name))),
    }
}

/// Validate and render using user variables only; reserved keys are rejected.
pub fn render(template: &PromptTemplate, vars: &Map<String, Value>) -> Result<String> {
    render_with_system(template, vars, &Map::new())
}

/// The trusted map accepts `session_id`, `persona_name`, `today`, and `timezone`.
/// Known system keys need not be declared when the template does not reference them.
pub fn render_with_system(
    template: &PromptTemplate,
    vars: &Map<String, Value>,
    system: &Map<String, Value>,
) -> Result<String> {
    let declarations = schema(template)?;
    for key in vars.keys() {
        if reserved(key) || !declarations.contains_key(key.as_str()) {
            return Err(invalid(format!("额外变量或系统变量: {key}")));
        }
    }
    for (key, value) in system {
        if !reserved(key) {
            return Err(invalid(format!("未知系统变量: {key}")));
        }
        checked_string(
            value
                .as_str()
                .ok_or_else(|| invalid(format!("系统变量 {key} 应为字符串")))?,
        )?;
    }
    let mut values = HashMap::new();
    for (&name, variable) in &declarations {
        let supplied = if reserved(name) {
            system.get(name)
        } else {
            vars.get(name)
        };
        let text = match supplied {
            Some(value) => value_text(variable, value)?,
            None if variable.required => return Err(invalid(format!("缺少必填变量: {name}"))),
            None => variable.default.clone().unwrap_or_default(),
        };
        values.insert(name, text);
    }
    let mut output = String::new();
    walk(&template.content, |text, placeholder| {
        let fragment = if placeholder {
            values[text].as_str()
        } else {
            text
        };
        if output.len() + fragment.len() > MAX_PROMPT {
            return Err(invalid("渲染结果超过 64 KiB"));
        }
        output.push_str(fragment);
        Ok(())
    })?;
    Ok(output)
}

/// Stable bucket in `0..10_000`, independent of the current release versions.
pub fn prompt_bucket(name: &str, session_id: &str) -> u64 {
    let mut digest = Sha256::new();
    digest.update(b"lumen-prompt-v1\0");
    digest.update(name.as_bytes());
    digest.update(b"\0");
    digest.update(session_id.as_bytes());
    let hash = digest.finalize();
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&hash[..8]);
    u64::from_be_bytes(bytes) % 10_000
}

pub fn release_version(name: &str, session_id: &str, release: &PromptRelease) -> i64 {
    if let Some(canary) = release.canary_version {
        let cutoff = release.canary_percent.clamp(0, 100) as u64 * 100;
        if prompt_bucket(name, session_id) < cutoff {
            return canary;
        }
    }
    release.stable_version
}

fn row_template(row: &Row<'_>) -> rusqlite::Result<PromptTemplate> {
    Ok(PromptTemplate {
        name: row.get("name")?,
        version: row.get("version")?,
        content: row.get("content")?,
        variables: read_json(row, "variables_json")?,
        enabled: i64_to_bool(row.get("enabled")?),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_binding(row: &Row<'_>) -> rusqlite::Result<PromptBinding> {
    Ok(PromptBinding {
        id: row.get("id")?,
        session_id: row.get("session_id")?,
        persona_id: row.get("persona_id")?,
        template_name: row.get("template_name")?,
        version: row.get("version")?,
        vars: read_json(row, "vars_json")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn load_template(conn: &Connection, name: &str, version: i64) -> Result<PromptTemplate> {
    conn.query_row(
        "SELECT * FROM prompt_templates WHERE name=?1 AND version=?2",
        params![name, version],
        row_template,
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("模板 {name} 版本 {version} 不存在")))
}

fn enabled_template(conn: &Connection, name: &str, version: i64) -> Result<PromptTemplate> {
    let template = load_template(conn, name, version)?;
    if !template.enabled {
        return Err(invalid(format!("模板 {name}/{version} 尚未启用")));
    }
    Ok(template)
}

fn release_key(name: &str) -> String {
    format!("prompt_release:{name}")
}

fn setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
        r.get(0)
    })
    .optional()
    .map_err(db_err)
}

fn save_setting(conn: &Connection, key: &str, value: &str, now: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings(key,value,updated_at) VALUES (?1,?2,?3)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
        params![key, value, now],
    )
    .map_err(db_err)?;
    Ok(())
}

fn load_release(conn: &Connection, name: &str) -> Result<Option<PromptRelease>> {
    setting(conn, &release_key(name))?
        .map(|raw| {
            serde_json::from_str(&raw)
                .map_err(|e| Error::internal(format!("模板发布配置损坏: {e}")))
        })
        .transpose()
}

fn require_template_name(conn: &Connection, name: &str) -> Result<()> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM prompt_templates WHERE name=?1)",
            [name],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if !exists {
        return Err(Error::not_found(format!("模板 {name}")));
    }
    Ok(())
}

fn follow_release(conn: &Connection, name: &str) -> Result<PromptRelease> {
    match load_release(conn, name)? {
        Some(release) => {
            validate_release(&release)?;
            Ok(release)
        }
        None => {
            require_template_name(conn, name)?;
            Err(invalid(format!("模板 {name} 尚无发布配置")))
        }
    }
}

fn validate_release(release: &PromptRelease) -> Result<()> {
    if release.stable_version <= 0
        || !(0..=100).contains(&release.canary_percent)
        || match release.canary_version {
            Some(v) => v <= 0 || v == release.stable_version,
            None => release.canary_percent != 0,
        }
    {
        return Err(invalid("发布模板的稳定版、灰度版或灰度百分比无效"));
    }
    Ok(())
}

fn release_templates(
    conn: &Connection,
    name: &str,
    release: &PromptRelease,
) -> Result<Vec<PromptTemplate>> {
    validate_release(release)?;
    [Some(release.stable_version), release.canary_version]
        .into_iter()
        .flatten()
        .map(|v| enabled_template(conn, name, v))
        .collect()
}

fn ensure_unused(conn: &Connection, name: &str, version: i64) -> Result<()> {
    let pinned: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM prompt_bindings WHERE template_name=?1 AND version=?2)",
            params![name, version],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    let released = load_release(conn, name)?
        .is_some_and(|r| r.stable_version == version || r.canary_version == Some(version));
    if pinned || released {
        return Err(Error::conflict(format!(
            "模板 {name}/{version} 仍被绑定或发布配置引用"
        )));
    }
    Ok(())
}

fn scope_binding(
    conn: &Connection,
    session_id: Option<&str>,
    persona_id: Option<&str>,
) -> Result<Option<PromptBinding>> {
    conn.query_row(
        "SELECT * FROM prompt_bindings WHERE session_id=?1 OR persona_id=?2
         ORDER BY (session_id IS NOT NULL) DESC LIMIT 1",
        params![session_id, persona_id],
        row_binding,
    )
    .optional()
    .map_err(db_err)
}

fn validate_binding_vars(template: &PromptTemplate, vars: &Map<String, Value>) -> Result<()> {
    // Real system values are injected at render time. Empty placeholders let us
    // enforce user-variable compatibility without requiring a concrete session.
    let system = SYSTEM_KEYS
        .into_iter()
        .map(|key| (key.to_owned(), Value::String(String::new())))
        .collect();
    render_with_system(template, vars, &system)?;
    Ok(())
}

impl Store {
    pub async fn list_templates(&self, name: Option<&str>) -> Result<Vec<PromptTemplate>> {
        let name = name.map(str::to_owned);
        self.call(move |conn| match name {
            Some(name) => all(
                conn,
                "SELECT * FROM prompt_templates WHERE name=?1 ORDER BY version DESC",
                [name],
                row_template,
            ),
            None => all(
                conn,
                "SELECT * FROM prompt_templates ORDER BY name,version DESC",
                [],
                row_template,
            ),
        })
        .await
    }

    pub async fn get_template(&self, name: &str, version: i64) -> Result<PromptTemplate> {
        let name = name.to_owned();
        self.call(move |conn| load_template(conn, &name, version))
            .await
    }

    /// Version 0 allocates the next per-name version; explicit versions must
    /// advance the high-water mark, even after deletion.
    pub async fn create_template(&self, mut template: PromptTemplate) -> Result<PromptTemplate> {
        validate_name(&template.name)?;
        if template.version < 0 {
            return Err(invalid("模板版本必须为正整数，0 表示自动分配"));
        }
        schema(&template)?;
        let variables = encode(&template.variables)?;
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let water_key = format!("prompt_version_max:{}", template.name);
            let previous: i64 = match setting(&tx, &water_key)? {
                Some(raw) => raw.parse().map_err(|_| Error::internal("模板版本计数损坏"))?,
                None => tx.query_row("SELECT COALESCE(MAX(version),0) FROM prompt_templates WHERE name=?1", [&template.name], |r| r.get(0)).map_err(db_err)?,
            };
            if template.version == 0 {
                template.version = previous.checked_add(1).ok_or_else(|| Error::conflict("模板版本号已达上限"))?;
            } else if template.version <= previous {
                return Err(Error::conflict("显式模板版本须大于历史最大版本号"));
            }
            let now = time::now_iso();
            template.created_at = now.clone();
            template.updated_at = now;
            let inserted = tx.execute(
                "INSERT INTO prompt_templates (name,version,content,variables_json,enabled,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?6) ON CONFLICT(name,version) DO NOTHING",
                params![template.name, template.version, template.content, variables, bool_to_i64(template.enabled), template.created_at],
            ).map_err(db_err)?;
            if inserted == 0 {
                return Err(Error::conflict("同名模板版本已存在"));
            }
            save_setting(&tx, &water_key, &template.version.to_string(), &template.updated_at)?;
            tx.commit().map_err(db_err)?;
            Ok(template)
        }).await
    }

    pub async fn publish_template(
        &self,
        name: &str,
        version: i64,
        enabled: bool,
    ) -> Result<PromptTemplate> {
        let name = name.to_owned();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let mut template = load_template(&tx, &name, version)?;
            if !enabled {
                ensure_unused(&tx, &name, version)?;
            }
            if template.enabled != enabled {
                template.enabled = enabled;
                template.updated_at = time::now_iso();
                tx.execute("UPDATE prompt_templates SET enabled=?3,updated_at=?4 WHERE name=?1 AND version=?2",
                    params![name, version, bool_to_i64(enabled), template.updated_at]).map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
            Ok(template)
        }).await
    }

    pub async fn delete_template(&self, name: &str, version: i64) -> Result<()> {
        let name = name.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            ensure_unused(&tx, &name, version)?;
            if tx
                .execute(
                    "DELETE FROM prompt_templates WHERE name=?1 AND version=?2",
                    params![name, version],
                )
                .map_err(db_err)?
                == 0
            {
                return Err(Error::not_found(format!("模板 {name}/{version}")));
            }
            let now = time::now_iso();
            // Capture the high-water mark even for rows created before it existed.
            let water_key = format!("prompt_version_max:{name}");
            if setting(&tx, &water_key)?.is_none() {
                let maximum: i64 = tx
                    .query_row(
                        "SELECT COALESCE(MAX(version),0) FROM prompt_templates WHERE name=?1",
                        [&name],
                        |r| r.get(0),
                    )
                    .map_err(db_err)?;
                save_setting(&tx, &water_key, &maximum.max(version).to_string(), &now)?;
            }
            tx.commit().map_err(db_err)
        })
        .await
    }

    /// Return the persisted release, even if its target versions are missing.
    /// An existing template name with no release has revision 0 and stable_version 0.
    pub async fn release_of(&self, name: &str) -> Result<PromptRelease> {
        let name = name.to_owned();
        self.call(move |conn| {
            let tx = conn.unchecked_transaction().map_err(db_err)?;
            let release = match load_release(&tx, &name)? {
                Some(release) => release,
                None => {
                    require_template_name(&tx, &name)?;
                    PromptRelease::default()
                }
            };
            tx.commit().map_err(db_err)?;
            Ok(release)
        })
        .await
    }

    /// Set both aliases atomically, ignoring the input revision. Use expected revision
    /// 0 for the initial release, then the latest returned revision for updates.
    pub async fn set_release(
        &self,
        name: &str,
        mut release: PromptRelease,
        expected_revision: i64,
    ) -> Result<PromptRelease> {
        let name = name.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let current = load_release(&tx, &name)?.map_or(0, |r| r.revision);
            if expected_revision != current {
                return Err(Error::conflict("模板发布 revision 不匹配"));
            }
            let templates = release_templates(&tx, &name, &release)?;
            let mut stmt = tx
                .prepare("SELECT * FROM prompt_bindings WHERE template_name=?1 AND version IS NULL")
                .map_err(db_err)?;
            let bindings = stmt.query_map([&name], row_binding).map_err(db_err)?;
            for binding in bindings {
                let binding = binding.map_err(db_err)?;
                for template in &templates {
                    validate_binding_vars(template, &binding.vars)?;
                }
            }
            drop(stmt);
            release.revision = current
                .checked_add(1)
                .ok_or_else(|| Error::conflict("模板发布 revision 已达上限"))?;
            save_setting(
                &tx,
                &release_key(&name),
                &encode(&release)?,
                &time::now_iso(),
            )?;
            tx.commit().map_err(db_err)?;
            Ok(release)
        })
        .await
    }

    pub async fn list_bindings(&self) -> Result<Vec<PromptBinding>> {
        self.call(|conn| {
            all(
                conn,
                "SELECT * FROM prompt_bindings ORDER BY created_at,id",
                [],
                row_binding,
            )
        })
        .await
    }

    /// Look up the configured binding without resolving its release or template.
    /// A session binding takes precedence over a persona binding when both are supplied.
    pub async fn get_binding(
        &self,
        session_id: Option<&str>,
        persona_id: Option<&str>,
    ) -> Result<Option<PromptBinding>> {
        let session_id = session_id.map(str::to_owned);
        let persona_id = persona_id.map(str::to_owned);
        self.call(move |conn| scope_binding(conn, session_id.as_deref(), persona_id.as_deref()))
            .await
    }

    /// Upsert one scope, retaining its binding ID and creation timestamp. Following
    /// (version=None) requires an explicit release; enabling a draft is not a release.
    pub async fn bind(
        &self,
        session_id: Option<&str>,
        persona_id: Option<&str>,
        template_name: &str,
        version: Option<i64>,
        vars: Map<String, Value>,
    ) -> Result<PromptBinding> {
        if session_id.is_some() == persona_id.is_some() || version.is_some_and(|v| v <= 0) {
            return Err(invalid("须指定一个绑定目标，固定版本须为正整数"));
        }
        let session_id = session_id.map(str::to_owned);
        let persona_id = persona_id.map(str::to_owned);
        let template_name = template_name.to_owned();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            if let Some(version) = version {
                validate_binding_vars(&enabled_template(&tx, &template_name, version)?, &vars)?;
            } else {
                let release = follow_release(&tx, &template_name)?;
                for template in release_templates(&tx, &template_name, &release)? {
                    validate_binding_vars(&template, &vars)?;
                }
            }
            let previous = scope_binding(&tx, session_id.as_deref(), persona_id.as_deref())?;
            let now = time::now_iso();
            let binding = PromptBinding {
                id: previous.as_ref().map_or_else(|| ids::prefixed("pbind"), |b| b.id.clone()),
                session_id, persona_id, template_name, version, vars,
                created_at: previous.map_or_else(|| now.clone(), |b| b.created_at),
                updated_at: now,
            };
            tx.execute(
                "INSERT INTO prompt_bindings (id,session_id,persona_id,template_name,version,vars_json,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(id) DO UPDATE SET template_name=excluded.template_name,version=excluded.version,
                    vars_json=excluded.vars_json,updated_at=excluded.updated_at",
                params![binding.id, binding.session_id, binding.persona_id, binding.template_name,
                    binding.version, encode(&binding.vars)?, binding.created_at, binding.updated_at],
            ).map_err(|e| match e.sqlite_error().map(|v| v.extended_code) {
                Some(rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY) => Error::not_found("绑定目标会话或人设"),
                _ => db_err(e),
            })?;
            tx.commit().map_err(db_err)?;
            Ok(binding)
        }).await
    }

    pub async fn unbind(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            if tx
                .execute("DELETE FROM prompt_bindings WHERE id=?1", [&id])
                .map_err(db_err)?
                == 0
            {
                return Err(Error::not_found(format!("模板绑定 {id}")));
            }
            tx.commit().map_err(db_err)
        })
        .await
    }

    pub async fn resolve_binding(
        &self,
        session_id: &str,
        persona_id: Option<&str>,
    ) -> Result<Option<(PromptBinding, PromptTemplate)>> {
        let session_id = session_id.to_owned();
        let persona_id = persona_id.map(str::to_owned);
        self.call(move |conn| {
            // Use a single read snapshot even when another Store connection writes.
            let tx = conn.unchecked_transaction().map_err(db_err)?;
            let Some(binding) = scope_binding(&tx, Some(&session_id), persona_id.as_deref())?
            else {
                return Ok(None);
            };
            let version = match binding.version {
                Some(version) => version,
                None => release_version(
                    &binding.template_name,
                    &session_id,
                    &follow_release(&tx, &binding.template_name)?,
                ),
            };
            let template = enabled_template(&tx, &binding.template_name, version)?;
            tx.commit().map_err(db_err)?;
            Ok(Some((binding, template)))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn template(content: &str) -> PromptTemplate {
        PromptTemplate {
            name: "example".into(),
            version: 1,
            content: content.into(),
            variables: ["text", "session_id"]
                .into_iter()
                .map(|name| PromptVariable {
                    name: name.into(),
                    kind: VarType::String,
                    required: true,
                    default: None,
                })
                .collect(),
            enabled: true,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn render_is_single_pass_and_system_values_are_trusted_only() {
        let mut template = template("{literal} {{text}} {{session_id}}");
        let mut vars = Map::from_iter([("text".into(), json!("{{session_id}}"))]);
        let system = Map::from_iter([("session_id".into(), json!("sess_123"))]);
        assert!(render(&template, &vars).is_err());
        assert_eq!(
            render_with_system(&template, &vars, &system).unwrap(),
            "{literal} {{session_id}} sess_123"
        );
        vars.insert("session_id".into(), json!("untrusted"));
        assert!(render_with_system(&template, &vars, &system).is_err());
        vars.remove("session_id");
        template.content.push_str(" {{text");
        assert!(render_with_system(&template, &vars, &system).is_err());
    }

    fn date_template() -> PromptTemplate {
        let mut template = template("{{today}} {{timezone}}");
        template.variables[0].name = "today".into();
        template.variables[1].name = "timezone".into();
        template
    }

    #[test]
    fn render_accepts_trusted_today_and_timezone() {
        let system = Map::from_iter([
            ("today".into(), json!("2026-11-28")),
            ("timezone".into(), json!("Asia/Shanghai")),
        ]);
        assert_eq!(
            render_with_system(&date_template(), &Map::new(), &system).unwrap(),
            "2026-11-28 Asia/Shanghai"
        );
    }

    #[test]
    fn render_rejects_untrusted_today_even_when_declared() {
        let vars = Map::from_iter([("today".into(), json!("2000-01-01"))]);
        let system = Map::from_iter([
            ("today".into(), json!("2026-11-28")),
            ("timezone".into(), json!("Asia/Shanghai")),
        ]);
        assert_eq!(
            render(&date_template(), &vars).unwrap_err().status_code(),
            400
        );
        assert_eq!(
            render_with_system(&date_template(), &vars, &system)
                .unwrap_err()
                .status_code(),
            400
        );
    }

    #[test]
    fn render_checks_utf8_byte_limits_and_expansion() {
        let mut template = template("{{session_id}} {{text}}");
        let system = Map::from_iter([("session_id".into(), json!("sess_123"))]);
        let mut vars = Map::from_iter([("text".into(), json!("é".repeat(2049)))]);
        assert!(render_with_system(&template, &vars, &system).is_err());
        vars.insert("text".into(), json!("é".repeat(2048)));
        assert!(render_with_system(&template, &vars, &system).is_ok());
        template.content.push_str(&"{{text}}".repeat(16));
        assert!(render_with_system(&template, &vars, &system).is_err());
    }

    #[test]
    fn canary_uses_documented_sha256_vector_and_threshold() {
        let mut release = PromptRelease {
            stable_version: 7,
            canary_version: Some(8),
            canary_percent: 0,
            revision: 1,
        };
        assert_eq!(prompt_bucket("example", "sess_123"), 236);
        for (percent, version) in [(0, 7), (2, 7), (3, 8), (100, 8)] {
            release.canary_percent = percent;
            assert_eq!(release_version("example", "sess_123", &release), version);
        }
    }
}
