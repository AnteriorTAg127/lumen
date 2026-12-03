//! 技能工具：把 `<data>/skills/<name>/SKILL.md` 这套「做法」暴露给模型。
//!
//! 读取侧（`skill_list` / `skill_read` / `skill_search`）是只读的：清单只回
//! name + description，正文按需取，`skill_search` 才在正文里找。写入侧
//! （`skill_write` / `skill_delete`）改的是 `<data>/skills` 下的 Markdown 文件，
//! 不执行代码、不越出数据目录，所以**都不走审批**：技能是用户自己攒的「做法」，
//! 模型读写它应当是日常行为而不是危险操作。删除仍要求 `confirm: true`，避免误删。
//!
//! 候选技能（`skill_draft`）是另一条通道：写进 `<data>/skill-drafts/<name>.md`，
//! 与技能库平级但**不在库内**，所以清单、注入、页面都看不见它。模型只能提，
//! 采纳（`POST /api/skills/drafts/{name}/promote` 或 /skills 页）只由人做——
//! 这是「确认权只属于宿主」的同一刀：模型没有 skill_promote / skill_discard。
//!
//! 真正的落盘规则全在 [`lumen_store::SkillStore`]：名字校验、原子写、路径约束。
//! 这里只做参数解析、文案与截断——校验只有一份，工具和 UI 的行为才不会分叉。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use lumen_store::{DraftOrigin, DraftSummary, Skill, SkillStore, SkillUsageKind};
use serde_json::{json, Value};

use crate::{
    arg_bool, arg_i64, arg_str, bool_prop, integer_prop, object_schema, require_str, string_prop,
    truncate_chars, Tool, ToolContext, ToolOutput, ToolRegistry,
};

/// 清单最多列出的条数：再多就该用 query 过滤了。
const MAX_LIST_LINES: usize = 50;
/// `skill_search` 默认返回条数与硬上限。
const DEFAULT_SEARCH_LIMIT: usize = 10;
const MAX_SEARCH_LIMIT: usize = 30;
// 命中行的条数与截断长度由索引层决定（`lumen_store::skill_index` 的
// `MAX_HIT_LINES` / `HIT_LINE_CHARS`）：工具层不再自己裁，两处各裁一次只会
// 让「工具看到的」和「页面看到的」不一样。
/// `skill_drafts` 一次最多列多少条候选。
const MAX_DRAFT_LINES: usize = 50;
/// 单次读取返回的正文上限（字符）。
const MAX_BODY_CHARS: usize = 8_000;

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(SkillList));
    reg.register(Arc::new(SkillSearch));
    reg.register(Arc::new(SkillRead));
    reg.register(Arc::new(SkillWrite));
    reg.register(Arc::new(SkillDelete));
    reg.register(Arc::new(SkillDraft));
    reg.register(Arc::new(SkillDrafts));
}

/// 技能库根目录与 agent 侧注入用的路径一致：`<data_dir>/skills`。
fn store(ctx: &ToolContext) -> SkillStore {
    SkillStore::new(ctx.config.data_dir.join("skills"))
}

/// 本会话的技能白名单：`session.meta["skills"]` 里的字符串数组。
///
/// 读不到会话、没有该键、不是数组或数组为空，都返回 `None`——表示**不限制**，
/// 与预设里 `skills: []` 的语义一致。白名单里可以写当前不存在的技能名，
/// 它只影响过滤与放行判断，不会让工具或会话失败。
async fn allowlist(ctx: &ToolContext) -> Option<Vec<String>> {
    let session = ctx.store.get_session(&ctx.session_id).await.ok()?;
    let items = session.meta.get("skills")?.as_array()?;
    let names: Vec<String> = items
        .iter()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect();
    (!names.is_empty()).then_some(names)
}

/// 白名单外的技能一律 400；没有白名单（`None`）= 不限。
async fn ensure_allowed(ctx: &ToolContext, name: &str) -> Result<()> {
    if let Some(allowed) = allowlist(ctx).await {
        if !allowed.iter().any(|item| item == name) {
            return Err(Error::bad_request(format!(
                "技能 {name} 不在本会话的技能白名单里"
            )));
        }
    }
    Ok(())
}

fn spec(
    name: &str,
    description: &str,
    parameters: Value,
    read_only: bool,
    dangerous: bool,
) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        read_only,
        dangerous,
        source: ToolSource::Builtin,
    }
}

/// 单行化：把换行与连续空白压成空格，frontmatter 的值必须是一行。
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// skill_list
// ---------------------------------------------------------------------------

struct SkillList;

#[async_trait]
impl Tool for SkillList {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_list",
            "列出技能库里的技能（name — description（字节数）），可按关键字与启用状态过滤。\n\
             什么时候用：不确定有哪些技能可用、或要确认某个技能是否存在时先列一遍。\n\
             只返回一行摘要；正文要用 skill_read 单独读取。",
            object_schema(
                json!({
                    "query": string_prop("可选。按技能 name 或 description 的子串过滤，大小写不敏感"),
                    "enabled_only": bool_prop("可选。为 true 时只列启用中的技能，默认 false"),
                }),
                &[],
            ),
            true,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let store = store(ctx);
        let allowed = allowlist(ctx).await;
        let all = store.list()?;
        if all.is_empty() {
            return Ok(ToolOutput::ok(format!(
                "还没有技能：`{}` 下每个技能是一个 `<name>/SKILL.md`",
                store.root().display()
            ))
            .with_display(
                json!({ "skills": [], "total": 0, "root": store.root().display().to_string() }),
            ));
        }

        let query = arg_str(&args, &["query"]).map(|raw| raw.to_lowercase());
        let enabled_only = arg_bool(&args, &["enabled_only", "enabledOnly"], false);
        let filtered: Vec<&lumen_store::SkillSummary> = all
            .iter()
            // 白名单先于关键字过滤：它决定“本会话能看见哪些技能”。
            .filter(|skill| {
                allowed
                    .as_ref()
                    .is_none_or(|names| names.iter().any(|name| name == &skill.name))
            })
            .filter(|skill| !enabled_only || skill.enabled)
            .filter(|skill| match &query {
                Some(needle) => {
                    skill.name.to_lowercase().contains(needle)
                        || skill.description.to_lowercase().contains(needle)
                }
                None => true,
            })
            .collect();

        if filtered.is_empty() {
            return Ok(ToolOutput::ok(format!(
                "没有匹配的技能（技能库共 {} 个）\n技能库：`{}`",
                all.len(),
                store.root().display()
            ))
            .with_display(json!({ "skills": [], "total": all.len(), "matched": 0 })));
        }

        let mut lines = Vec::new();
        for skill in filtered.iter().take(MAX_LIST_LINES) {
            let mark = if skill.enabled { "" } else { "（已停用）" };
            lines.push(format!(
                "{} — {}{}（{} B）",
                skill.name,
                one_line(&skill.description),
                mark,
                skill.bytes
            ));
        }
        let mut summary = format!("共 {} 个技能", filtered.len());
        if filtered.len() > MAX_LIST_LINES {
            summary.push_str(&format!("，仅列出前 {MAX_LIST_LINES} 条"));
        }
        lines.push(summary);
        let text = lines.join("\n");
        Ok(ToolOutput::ok(text).with_display(json!({
            // total 是技能库全量，matched 才是白名单 + query + enabled 过滤后的条数。
            "total": all.len(),
            "matched": filtered.len(),
            "skills": filtered
                .iter()
                .map(|skill| json!({
                    "name": skill.name,
                    "description": skill.description,
                    "enabled": skill.enabled,
                    "bytes": skill.bytes,
                }))
                .collect::<Vec<_>>(),
        })))
    }
}

// ---------------------------------------------------------------------------
// skill_read
// ---------------------------------------------------------------------------

struct SkillRead;

#[async_trait]
impl Tool for SkillRead {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_read",
            "按名字读取一个技能的全文（frontmatter 键值 + Markdown 正文，正文上限 8000 字符）。\n\
             什么时候用：清单里看到某个技能可能要用了，先取全文再照做，不要凭名字猜内容。",
            object_schema(
                json!({
                    "name": string_prop("技能名（目录名，小写字母/数字开头，只允许 a-z、0-9、_、-）"),
                }),
                &["name"],
            ),
            true,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let name = require_str(&args, &["name"])?.trim().to_string();
        ensure_allowed(ctx, &name).await?;
        let store = store(ctx);
        let skill = match store.read(&name) {
            Ok(skill) => skill,
            Err(Error::NotFound(_)) => {
                return Err(Error::not_found(format!(
                    "没有技能 `{name}`；用 skill_list 看看有哪些"
                )))
            }
            Err(err) => return Err(err),
        };
        // 台账：正文真的进了上下文才算「读」。顺序是「先读成功再记」，读失败不该计数。
        // 台账是旁路观测：写失败只 warn，不影响这次工具调用。
        if let Err(err) = ctx
            .store
            .bump_skill_usage(&[(&name, SkillUsageKind::Read)])
            .await
        {
            tracing::warn!(error = %err, skill = %name, "技能使用台账写入失败（read）");
        }
        Ok(ToolOutput::ok(render_skill(&skill)).with_display(render_display(&skill)))
    }
}

fn render_skill(skill: &Skill) -> String {
    let summary = &skill.summary;
    let mut out = format!(
        "技能 `{}`（{} B，更新于 {}{}）\n",
        summary.name,
        summary.bytes,
        summary.updated_at,
        if summary.enabled { "" } else { "，已停用" }
    );
    for warning in &summary.warnings {
        out.push_str(&format!("注意：{warning}\n"));
    }
    out.push_str("\nfrontmatter:\n");
    if skill.frontmatter.is_empty() {
        out.push_str("- （没有 frontmatter）\n");
    } else {
        for (key, value) in &skill.frontmatter {
            out.push_str(&format!("- {key}: {value}\n"));
        }
    }
    out.push_str("\n正文:\n");
    out.push_str(truncate_chars(&skill.body, MAX_BODY_CHARS).trim_end());
    let total = skill.body.chars().count();
    if total > MAX_BODY_CHARS {
        out.push_str(&format!("\n\n（正文已截断，共 {total} 字符）"));
    }
    out
}

fn render_display(skill: &Skill) -> Value {
    json!({
        "name": skill.summary.name,
        "enabled": skill.summary.enabled,
        "bytes": skill.summary.bytes,
        "updated_at": skill.summary.updated_at,
        "thin_description": skill.summary.thin_description,
        "frontmatter": skill.frontmatter,
        "body_chars": skill.body.chars().count(),
        "path": skill.summary.path.display().to_string(),
    })
}

// ---------------------------------------------------------------------------
// skill_write
// ---------------------------------------------------------------------------

struct SkillWrite;

#[async_trait]
impl Tool for SkillWrite {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_write",
            "新建或整体覆盖一个技能（写 `<data>/skills/<name>/SKILL.md`）。只改数据目录下的 Markdown，不执行代码、不需要审批。\n
             什么时候用：用户让你把某套流程固化成技能，或要求修改已有技能的正文。\n\
             写入是整体替换：先 skill_read 看一眼现状，改完再整篇写回；正文写清触发条件、步骤、判据、反例。",
            object_schema(
                json!({
                    "name": string_prop("技能名，也是目录名：1–64 字符，小写字母或数字开头，只允许 a-z、0-9、_、-"),
                    "description": string_prop("一行说明，会出现在技能清单里；写清「什么时候该用这个技能」，至少 12 个字（少于 12 字不会拦，但会进 doctor 的 skills.thin-description）。换行会被压成空格"),
                    "body": string_prop("Markdown 正文（不含 frontmatter），单文件上限 256 KiB"),
                    "enabled": bool_prop("可选。写入后是否启用，默认 true；false 表示只存不注入"),
                    "allowed_tools": string_prop("可选。建议可用的工具名，逗号分隔，写进 `allowed-tools` 键供人参考"),
                }),
                &["name", "description", "body"],
            ),
            false,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let name = require_str(&args, &["name"])?.trim().to_string();
        ensure_allowed(ctx, &name).await?;
        // 不用 require_str：它会把「全空白」报成「缺少必填参数: description」，
        // 而缺 description 和给了一串空格是同一个问题，都该拿到那句能照着改的提示。
        let description = one_line(&arg_str(&args, &["description"]).unwrap_or_default());
        // 空描述必拦：清单里只剩个名字，模型没法判断「什么时候该用它」，等于白建。
        // 短于 12 字**不拦**——只报进 doctor；拦了会把已有技能逼成不可写（改一行正文
        // 就得先编出一段描述），那是把启发式当校验用。
        if description.is_empty() {
            return Err(Error::bad_request(
                "技能描述不能为空：模型靠它判断什么时候该用这个技能",
            ));
        }
        let body = require_str(&args, &["body"])?;
        let enabled = arg_bool(&args, &["enabled"], true);
        let allowed_tools = normalize_tools(arg_str(&args, &["allowed_tools", "allowedTools"]));

        let document = render_document(
            &name,
            &description,
            enabled,
            allowed_tools.as_deref(),
            &body,
        );
        let skill = store(ctx).save(&name, &document)?;
        let summary = &skill.summary;
        Ok(ToolOutput::ok(format!(
            "已保存技能 `{}`（{} 字节，路径 {}）\n本轮起会出现在技能的清单里{}",
            summary.name,
            summary.bytes,
            summary.path.display(),
            if summary.enabled {
                ""
            } else {
                "；当前 enabled: false，不会注入，要看就 skill_read"
            }
        ))
        .with_display(render_display(&skill)))
    }
}

/// 逗号分隔的工具名统一成 `a, b` 形式；空列表就不写这个键。
fn normalize_tools(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let list: Vec<&str> = raw
        .split([',', '，'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect();
    (!list.is_empty()).then(|| list.join(", "))
}

/// 拼出完整 `SKILL.md`：frontmatter（三到四个键）+ 空行 + 正文。
fn render_document(
    name: &str,
    description: &str,
    enabled: bool,
    allowed_tools: Option<&str>,
    body: &str,
) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {name}\n"));
    out.push_str(&format!("description: {description}\n"));
    out.push_str(&format!(
        "enabled: {}\n",
        if enabled { "true" } else { "false" }
    ));
    if let Some(tools) = allowed_tools {
        out.push_str(&format!("allowed-tools: {tools}\n"));
    }
    out.push_str("---\n\n");
    out.push_str(body.trim_end());
    out.push('\n');
    out
}

// ---------------------------------------------------------------------------
// skill_delete
// ---------------------------------------------------------------------------

struct SkillDelete;

#[async_trait]
impl Tool for SkillDelete {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_delete",
            "删除一个技能（递归删除 `<data>/skills/<name>`）。不可恢复，必须显式传 confirm: true，但不需要审批。\n
             什么时候用：用户明确要求删掉某个技能时。只想暂时不用它，用 skill_write 把 enabled 写成 false。",
            object_schema(
                json!({
                    "name": string_prop("技能名（目录名）"),
                    "confirm": bool_prop("必须显式传 true 才会真的删除"),
                }),
                &["name"],
            ),
            false,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let name = require_str(&args, &["name"])?.trim().to_string();
        ensure_allowed(ctx, &name).await?;
        if !arg_bool(&args, &["confirm"], false) {
            return Ok(ToolOutput::err("删除技能要显式传 confirm: true"));
        }
        let store = store(ctx);
        store.delete(&name)?;
        Ok(ToolOutput::ok(format!(
            "已删除技能 `{name}`（目录 {}）",
            store.root().join(&name).display()
        ))
        .with_display(json!({ "deleted": name, "root": store.root().display().to_string() })))
    }
}

// ---------------------------------------------------------------------------
// skill_search
// ---------------------------------------------------------------------------

struct SkillSearch;

#[async_trait]
impl Tool for SkillSearch {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_search",
            "按内容搜索技能：在技能名、description 与**正文**里做大小写不敏感的子串匹配，\
             每个命中技能最多回 3 条命中行（每行截到 160 字符）。\n\
             什么时候用：技能多起来之后想知道「哪个技能讲过 X」，先用它缩小范围，再 skill_read 读全文。\n\
             代价：它会逐个读技能正文文件，所以是 O(n) 读盘；技能库很大时比 skill_list 慢，\
             但结果更准。只扫启用与停用的全部技能（停用的会标出来）。",
            object_schema(
                json!({
                    "query": string_prop("要搜索的子串，大小写不敏感；例如「提交历史」或「release」"),
                    "limit": integer_prop("可选。最多返回多少个命中技能，默认 10，上限 30"),
                }),
                &["query"],
            ),
            true,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let raw_query = require_str(&args, &["query"])?;
        let query = raw_query.trim().to_string();
        let limit = arg_i64(&args, &["limit"], DEFAULT_SEARCH_LIMIT as i64)
            .clamp(1, MAX_SEARCH_LIMIT as i64) as usize;
        let store = store(ctx);
        let allowed = allowlist(ctx).await;
        // 走进程内索引：目录没变时只比指纹、不重读正文；变了只重读变的那几篇。
        let index = lumen_store::shared_index(store.root());
        let outcome = {
            let mut guard = index.lock().unwrap_or_else(|poison| poison.into_inner());
            guard.search(&store, &query, MAX_SEARCH_LIMIT)?
        };
        let returned = outcome.hits.len();
        let truncated = outcome.total > returned;
        // 台账：只有**真的会进上下文**的命中才算「检索到」。索引里被 limit 截掉的不记，
        // 否则 `searched` 会变成「库里有几个技能提到这个词」，与「模型看到过」无关。
        let seen: Vec<(&str, SkillUsageKind)> = outcome
            .hits
            .iter()
            .take(limit)
            .filter(|hit| match &allowed {
                None => true,
                Some(names) => names.iter().any(|name| name == &hit.name),
            })
            .map(|hit| (hit.name.as_str(), SkillUsageKind::Searched))
            .collect();
        if let Err(err) = ctx.store.bump_skill_usage(&seen).await {
            tracing::warn!(error = %err, "技能使用台账写入失败（search）");
        }

        let mut hits: Vec<Value> = Vec::new();
        let mut total = 0usize;
        for hit in outcome.hits {
            if let Some(names) = &allowed {
                if !names.iter().any(|name| name == &hit.name) {
                    continue;
                }
            }
            total += 1;
            if hits.len() >= limit {
                continue;
            }
            hits.push(json!({
                "name": hit.name,
                "description": hit.description,
                "enabled": hit.enabled,
                "score": hit.score,
                "lines": hit.lines,
            }));
        }
        // 白名单可能滤掉一部分命中；`total` 只数白名单内的，`partial` 如实说明
        // 「索引里还有更多，只是没取出来」——不把库内总数灌进 total，那会让
        // 「本会话能用的技能有几个」变成一个假数。
        let scanned = outcome.scanned;

        if total == 0 {
            return Ok(ToolOutput::ok(format!(
                "没有匹配「{query}」的技能（扫描 {scanned} 个技能，索引重读 {} 篇）",
                outcome.refreshed
            ))
            .with_display(json!({
                "total": 0,
                "scanned": scanned,
                "refreshed": outcome.refreshed,
                "partial": false,
                "hits": [],
            })));
        }

        let mut text = String::new();
        for hit in &hits {
            let name = hit["name"].as_str().unwrap_or_default();
            let description = hit["description"].as_str().unwrap_or_default();
            let enabled = hit["enabled"].as_bool().unwrap_or(true);
            text.push_str(&format!(
                "{} — {}{}\n",
                name,
                one_line(description),
                if enabled { "" } else { "（已停用）" }
            ));
            for line in hit["lines"].as_array().into_iter().flatten() {
                text.push_str(&format!("  · {}\n", line.as_str().unwrap_or_default()));
            }
        }
        text.push_str(&format!(
            "共 {total} 个命中（扫描 {scanned} 个技能{}）",
            if truncated {
                format!("，仅显示前 {} 个", hits.len())
            } else {
                String::new()
            }
        ));
        Ok(ToolOutput::ok(text).with_display(json!({
            "total": total,
            "scanned": scanned,
            "refreshed": outcome.refreshed,
            "partial": truncated,
            "hits": hits,
        })))
    }
}

// ---------------------------------------------------------------------------
// skill_draft（候选：模型只能提，采纳权在人）
// ---------------------------------------------------------------------------

struct SkillDraft;

#[async_trait]
impl Tool for SkillDraft {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_draft",
            "把一条经验写成**候选技能**（`<data>/skill-drafts/<name>.md`），不会进入技能清单。\n\
             什么时候用：这轮摸索出一套可复用的做法，值得沉淀，但该不该进库应由人决定。\n\
             候选要由人在 /skills 页或 `POST /api/skills/drafts/{name}/promote` 采纳后才生效；\
             本工具没有采纳/丢弃能力。同名技能已经存在时会失败——要改真技能请用 skill_write。\n\
             description 写清「什么时候该用它」，至少 12 个字；草稿允许先空着（半成品也值得先落下来），\
             但空着/太短的草稿在列表里会标 thinDescription，采纳前记得补。",
            object_schema(
                json!({
                    "name": string_prop("候选技能名：1–64 字符，小写字母或数字开头，只允许 a-z、0-9、_、-"),
                    "description": string_prop("一行说明（会显示在候选列表里）；写清「什么时候该用它」，至少 12 个字；草稿允许先空着，换行会被压成空格"),
                    "body": string_prop("Markdown 正文（不含 frontmatter），单文件上限 256 KiB"),
                    "sourceSession": string_prop("可选。这条经验来自哪个会话；缺省记当前会话"),
                }),
                &["name", "description", "body"],
            ),
            false,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let name = require_str(&args, &["name"])?.trim().to_string();
        // 与其它读写工具同一道闸门：白名单外连提都不该提。
        ensure_allowed(ctx, &name).await?;
        // 草稿允许没有描述：它是半成品，先落下来比不落好；`thin_description`
        // 会在候选列表里标出来，采纳前再补。
        let description = one_line(&arg_str(&args, &["description"]).unwrap_or_default());
        let body = require_str(&args, &["body"])?;
        let source_session = arg_str(&args, &["sourceSession", "source_session"])
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| ctx.session_id.clone());
        let origin = DraftOrigin::new(format!("session:{}", ctx.session_id), Some(source_session));

        let store = store(ctx);
        let summary = store.save_draft(&name, &description, &body, &origin)?;
        // 描述短不拦（半成品先落地），但要把代价说清楚：采纳后它进的是**清单**，
        // 模型在清单里只看得到这一行字，看不到正文。12 字这个判据与 `/api/skills`
        // 的 `thinDescription`、`/skills` 行内提示、复盘条标记共用同一个常量。
        let chars = summary.description.chars().count();
        let hint = if summary.thin_description {
            format!(
                "\n注意：描述只有 {chars} 字（少于 {}）：采纳前最好补一句「什么时候该用、产出什么」，\
                 否则模型很难判断何时该读它。",
                lumen_store::THIN_DESCRIPTION_CHARS
            )
        } else {
            String::new()
        };
        Ok(ToolOutput::ok(format!(
            "已存为候选技能 `{}`，需要在 /skills 页（或 `POST /api/skills/drafts/{}/promote`）\
             由人采纳后才会进入清单。{hint}",
            summary.name, summary.name
        ))
        .with_display(json!({
            "name": summary.name,
            "description": summary.description,
            "description_chars": chars,
            "thin_description": summary.thin_description,
            "proposed_by": summary.proposed_by,
            "proposed_at": summary.proposed_at,
            "path": store
                .drafts_root()
                .join(format!("{}.md", summary.name))
                .display()
                .to_string(),
        })))
    }
}

// ---------------------------------------------------------------------------
// skill_drafts（列候选：只读）
// ---------------------------------------------------------------------------

struct SkillDrafts;

#[async_trait]
impl Tool for SkillDrafts {
    fn spec(&self) -> ToolSpec {
        spec(
            "skill_drafts",
            "列出候选技能（名字 — 说明 — 提议者 — 时间），最多 50 条，按提议时间倒序。\n\
             什么时候用：想确认自己提的候选还在不在、有没有被别人采纳。注意候选不会出现在 skill_list 里，\
             也不会注入提示词——它们只是等人裁决的草稿。",
            object_schema(json!({}), &[]),
            true,
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let _ = &args;
        let store = store(ctx);
        let allowed = allowlist(ctx).await;
        let mut items: Vec<DraftSummary> = store.list_drafts()?;
        if let Some(names) = &allowed {
            items.retain(|item| names.iter().any(|name| name == &item.name));
        }
        if items.is_empty() {
            return Ok(ToolOutput::ok(format!(
                "还没有候选技能（`{}`）",
                store.drafts_root().display()
            ))
            .with_display(json!({ "total": 0, "drafts": [] })));
        }
        let total = items.len();
        let mut text = String::new();
        for item in items.iter().take(MAX_DRAFT_LINES) {
            text.push_str(&format!(
                "{} — {}（{}，{}）\n",
                item.name,
                one_line(&item.description),
                item.proposed_by,
                item.proposed_at
            ));
        }
        text.push_str(&format!(
            "共 {total} 个候选{}",
            if total > MAX_DRAFT_LINES {
                format!("，仅列出前 {MAX_DRAFT_LINES} 条")
            } else {
                String::new()
            }
        ));
        Ok(ToolOutput::ok(text).with_display(json!({
            "total": total,
            "drafts": items
                .iter()
                .map(|item| json!({
                    "name": item.name,
                    "description": item.description,
                    "thin_description": item.thin_description,
                    "proposed_by": item.proposed_by,
                    "proposed_at": item.proposed_at,
                    "source_session": item.source_session,
                }))
                .collect::<Vec<_>>(),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::config::AppConfig;
    use lumen_store::Store;
    use std::path::{Path, PathBuf};

    /// 临时数据目录：`AppConfig::resolve` 需要它存在，测试结束递归删掉。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "lumen-skill-tools-{tag}-{}",
                lumen_core::ids::new_id()
            ));
            std::fs::create_dir_all(&dir).expect("建临时目录");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn context(dir: &Path) -> ToolContext {
        let config = AppConfig::resolve(Some(dir.to_path_buf()), None).expect("配置");
        let store = Store::open(config.db_path()).expect("内存外的临时库");
        ToolContext::new(store, config, "s_skill_tools")
    }

    /// 台账：`skill_read` 记 Read、`skill_search` 记 Searched，且都不影响工具结果。
    ///
    /// `picked` 由提示词侧（`lumen-agent`）记，这里只钉工具能记的两个信号。
    #[tokio::test]
    async fn read_and_search_record_usage_signals() {
        let dir = TempDir::new("usage");
        let ctx = context(dir.path());
        SkillWrite
            .call(
                &ctx,
                json!({
                    "name": "deploy-flow",
                    "description": "部署流程",
                    "body": "## 步骤\n1. 先跑构建流程。\n",
                }),
            )
            .await
            .expect("写成功");

        // 读之前台账是空的（写入技能不该计数）。
        let before = ctx.store.skill_usage(1).await.expect("读台账");
        assert!(before.items.is_empty(), "{:?}", before.items);

        SkillRead
            .call(&ctx, json!({ "name": "deploy-flow" }))
            .await
            .expect("读成功");
        let hit = SkillSearch
            .call(&ctx, json!({ "query": "构建流程" }))
            .await
            .expect("搜成功");
        assert!(!hit.is_error);

        // 同一行三个人共用 last_at，这里只钉三列计数。
        let after = ctx.store.skill_usage(1).await.expect("读台账");
        let row = after
            .items
            .iter()
            .find(|row| row.skill == "deploy-flow")
            .expect("台账里应该出现 deploy-flow");
        assert_eq!(row.read, 1, "skill_read 记一次");
        assert_eq!(row.searched, 1, "检索命中记一次");
        assert_eq!(row.picked, 0, "工具侧不记 picked");
        assert_eq!(after.totals.skills, 1);

        // 白名单外的技能不会被检索到，也就不会记 Searched。
        let off = SkillSearch
            .call(&ctx, json!({ "query": "构建流程" }))
            .await
            .expect("再搜一次");
        assert!(!off.is_error);
        let again = ctx.store.skill_usage(1).await.expect("读台账");
        let row = again
            .items
            .iter()
            .find(|row| row.skill == "deploy-flow")
            .expect("仍在台账里");
        assert_eq!(row.searched, 2, "再搜一次再记一次");
    }

    #[tokio::test]
    async fn empty_library_is_friendly_not_an_error() {
        let dir = TempDir::new("empty");
        let ctx = context(dir.path());
        let out = SkillList.call(&ctx, json!({})).await.expect("不是错误");
        assert!(!out.is_error);
        assert!(out.content.contains("还没有技能"), "{}", out.content);
        assert!(out.content.contains("<name>/SKILL.md"), "{}", out.content);
        // 目录不存在时也要给出根路径，方便用户自己动手放文件。
        let root = ctx.config.data_dir.join("skills");
        assert!(
            out.content.contains(&root.display().to_string()),
            "{}",
            out.content
        );
    }

    #[tokio::test]
    async fn write_then_list_and_read_roundtrip() {
        let dir = TempDir::new("write");
        let ctx = context(dir.path());

        let written = SkillWrite
            .call(
                &ctx,
                json!({
                    "name": "release-notes",
                    "description": "按提交历史整理发版说明\n第二行会被压掉",
                    "body": "## 步骤\n\n1. 看提交\n2. 写说明\n",
                    "allowed_tools": "shell, fs_read ，",
                }),
            )
            .await
            .expect("写成功");
        assert!(!written.is_error, "{}", written.content);
        assert!(written.content.contains("已保存技能 `release-notes`"));
        assert!(written.content.contains("本轮起会出现在技能的清单里"));

        let listed = SkillList.call(&ctx, json!({})).await.expect("列成功");
        assert!(listed
            .content
            .contains("release-notes — 按提交历史整理发版说明 第二行会被压掉"));
        assert!(listed.content.contains("共 1 个技能"), "{}", listed.content);

        let read = SkillRead
            .call(&ctx, json!({ "name": "release-notes" }))
            .await
            .expect("读成功");
        assert!(read
            .content
            .contains("- description: 按提交历史整理发版说明 第二行会被压掉"));
        assert!(read.content.contains("- enabled: true"));
        assert!(read.content.contains("- allowed-tools: shell, fs_read"));
        assert!(read.content.contains("1. 看提交"));
        assert!(!read.content.contains("正文已截断"));

        // 过滤：大小写不敏感，停用过滤生效。
        let missing = SkillList
            .call(&ctx, json!({ "query": "RELEASE" }))
            .await
            .expect("列成功");
        assert!(missing.content.contains("共 1 个技能"));
        let disabled_only = SkillList
            .call(&ctx, json!({ "enabled_only": true }))
            .await
            .expect("列成功");
        assert!(disabled_only.content.contains("release-notes"));

        // 再写一个停用技能，enabled_only 就应该只剩上面那个。
        SkillWrite
            .call(
                &ctx,
                json!({
                    "name": "parked",
                    "description": "暂时不用",
                    "body": "正文",
                    "enabled": false,
                }),
            )
            .await
            .expect("写成功");
        let only_enabled = SkillList
            .call(&ctx, json!({ "enabled_only": true }))
            .await
            .expect("列成功");
        assert!(
            !only_enabled.content.contains("parked"),
            "{}",
            only_enabled.content
        );
        let both = SkillList.call(&ctx, json!({})).await.expect("列成功");
        assert!(both.content.contains("parked — 暂时不用（已停用）"));
    }

    #[tokio::test]
    async fn allowlist_filters_list_and_guards_mutations() {
        let dir = TempDir::new("allowlist");
        let base = context(dir.path());
        for (name, description) in [("alpha-one", "白名单内"), ("beta-two", "白名单外")] {
            SkillWrite
                .call(
                    &base,
                    json!({ "name": name, "description": description, "body": "正文" }),
                )
                .await
                .expect("写成功");
        }

        // 会话 meta 里放白名单：只有 alpha-one 对本会话可见。
        let created = base
            .store
            .create_session(lumen_core::models::Session::new("白名单会话"))
            .await
            .expect("建会话");
        let mut session = created;
        session.meta = json!({ "skills": ["alpha-one"] });
        let session = base.store.update_session(session).await.expect("写 meta");
        let ctx = ToolContext::new(base.store.clone(), base.config.clone(), session.id.clone());

        let listed = SkillList.call(&ctx, json!({})).await.expect("列成功");
        assert!(listed.content.contains("alpha-one"), "{}", listed.content);
        assert!(!listed.content.contains("beta-two"), "{}", listed.content);
        let display = listed.display.expect("有结构化结果");
        assert_eq!(display["total"], 2, "total 仍是技能库全量");
        assert_eq!(display["matched"], 1, "matched 是白名单过滤后的条数");

        // 读 / 写 / 删：白名单外一律 400，且不动磁盘。
        let denied_read = SkillRead
            .call(&ctx, json!({ "name": "beta-two" }))
            .await
            .expect_err("白名单外拒绝读取");
        assert_eq!(denied_read.code(), "bad_request");
        assert!(
            denied_read
                .to_string()
                .contains("技能 beta-two 不在本会话的技能白名单里"),
            "{denied_read}"
        );

        let denied_write = SkillWrite
            .call(
                &ctx,
                json!({ "name": "beta-two", "description": "想覆盖", "body": "越权" }),
            )
            .await
            .expect_err("白名单外拒绝写入");
        assert_eq!(denied_write.code(), "bad_request");
        assert!(denied_write
            .to_string()
            .contains("不在本会话的技能白名单里"));

        let denied_delete = SkillDelete
            .call(&ctx, json!({ "name": "beta-two", "confirm": true }))
            .await
            .expect_err("白名单外拒绝删除");
        assert_eq!(denied_delete.code(), "bad_request");
        assert!(store(&ctx).read("beta-two").is_ok(), "拒绝时不该真的删掉");

        // 白名单内的技能照常可读。
        let allowed = SkillRead
            .call(&ctx, json!({ "name": "alpha-one" }))
            .await
            .expect("白名单内可读");
        assert!(allowed.content.contains("技能 `alpha-one`"));
    }

    #[tokio::test]
    async fn read_truncates_long_body_with_note() {
        let dir = TempDir::new("truncate");
        let ctx = context(dir.path());
        let skills = store(&ctx);
        let body = "字".repeat(MAX_BODY_CHARS + 500);
        let document = format!("---\nname: long\ndescription: 很长的正文\n---\n\n{body}\n");
        let saved = skills.save("long", &document).expect("落盘");
        let total = saved.body.chars().count();

        let out = SkillRead
            .call(&ctx, json!({ "name": "long" }))
            .await
            .expect("读成功");
        assert!(
            out.content
                .contains(&format!("（正文已截断，共 {total} 字符）")),
            "{}",
            out.content
        );
        assert!(out.content.chars().count() < total);
    }

    #[tokio::test]
    async fn delete_requires_confirm() {
        let dir = TempDir::new("delete");
        let ctx = context(dir.path());
        SkillWrite
            .call(
                &ctx,
                json!({ "name": "temp-skill", "description": "用完就删", "body": "正文" }),
            )
            .await
            .expect("写成功");

        let refused = SkillDelete
            .call(&ctx, json!({ "name": "temp-skill" }))
            .await
            .expect("返回可读错误而不是 panic");
        assert!(refused.is_error);
        assert!(
            refused.content.contains("确认") || refused.content.contains("confirm: true"),
            "{}",
            refused.content
        );
        assert!(store(&ctx).read("temp-skill").is_ok(), "没确认就不该删");

        let deleted = SkillDelete
            .call(&ctx, json!({ "name": "temp-skill", "confirm": true }))
            .await
            .expect("删成功");
        assert!(!deleted.is_error, "{}", deleted.content);
        assert!(deleted.content.contains("已删除技能 `temp-skill`"));
        let listed = SkillList.call(&ctx, json!({})).await.expect("列成功");
        assert!(listed.content.contains("还没有技能"));
    }

    #[tokio::test]
    async fn invalid_name_passes_store_error_through() {
        let dir = TempDir::new("badname");
        let ctx = context(dir.path());
        let err = SkillWrite
            .call(
                &ctx,
                json!({ "name": "../escape", "description": "越界", "body": "正文" }),
            )
            .await
            .expect_err("名字非法");
        assert_eq!(err.code(), "bad_request");
        assert!(err.to_string().contains("不合法"), "{err}");

        let missing = SkillRead
            .call(&ctx, json!({ "name": "nope" }))
            .await
            .expect_err("不存在");
        assert_eq!(missing.code(), "not_found");
        assert!(missing.to_string().contains("skill_list"), "{missing}");
    }

    #[tokio::test]
    async fn search_trims_hit_lines_and_clamps_limit() {
        let dir = TempDir::new("search");
        let ctx = context(dir.path());
        let long_line = format!("   前缀{}", "很".repeat(400));
        SkillWrite
            .call(
                &ctx,
                json!({
                    "name": "alpha-one",
                    "description": "含关键字 前缀",
                    "body": format!("## 步骤\n\n{long_line}\n收尾"),
                }),
            )
            .await
            .expect("写成功");
        SkillWrite
            .call(
                &ctx,
                json!({ "name": "beta-two", "description": "无关", "body": "没关系" }),
            )
            .await
            .expect("写成功");

        let out = SkillSearch
            .call(&ctx, json!({ "query": "前缀" }))
            .await
            .expect("搜索成功");
        let display = out.display.clone().expect("有结构化结果");
        assert_eq!(display["total"], 1, "{display}");
        assert_eq!(display["scanned"], 2, "两个技能都读过");
        let lines = display["hits"][0]["lines"].as_array().expect("命中行");
        assert_eq!(lines.len(), 1, "{display}");
        let line = lines[0].as_str().unwrap();
        // 行首空白被去掉，按字符截到 160 再加一个省略号。
        assert!(line.starts_with("前缀"), "{line}");
        // 161 = 索引层的 160 字截断 + 省略号；工具层没有二次截断。
        assert_eq!(line.chars().count(), 161, "{line}");

        // limit 夹取：0 → 1 条；超过上限按 30 算（这里只有 3 个命中，仍是 3）。
        for name in ["gamma", "delta", "epsilon"] {
            SkillWrite
                .call(
                    &ctx,
                    json!({ "name": name, "description": "关键词", "body": "关键词" }),
                )
                .await
                .expect("写成功");
        }
        let limited = SkillSearch
            .call(&ctx, json!({ "query": "关键词", "limit": 0 }))
            .await
            .expect("搜索成功");
        let display = limited.display.clone().expect("有结构化结果");
        assert_eq!(display["total"], 3, "total 是命中总数，不受 limit 影响");
        assert_eq!(
            display["hits"].as_array().unwrap().len(),
            1,
            "limit 被夹到 1"
        );

        // 大小写不敏感 + 无命中不是错误。
        let none = SkillSearch
            .call(&ctx, json!({ "query": "NOTHING-here" }))
            .await
            .expect("搜不到不是错误");
        assert!(none.content.contains("没有匹配"), "{}", none.content);
        assert!(none.content.contains("扫描 5 个技能"), "{}", none.content);
    }

    #[tokio::test]
    async fn draft_tool_never_touches_existing_skill() {
        let dir = TempDir::new("draft");
        let ctx = context(dir.path());
        SkillWrite
            .call(
                &ctx,
                json!({ "name": "already-there", "description": "真技能", "body": "正文" }),
            )
            .await
            .expect("写成功");

        let err = SkillDraft
            .call(
                &ctx,
                json!({ "name": "already-there", "description": "候选", "body": "候选正文" }),
            )
            .await
            .expect_err("同名真技能要报错");
        assert_eq!(err.code(), "conflict");
        assert!(err.to_string().contains("skill_write"), "{err}");
        // 冲突时不该在候选目录里留下东西，也不该改真技能。
        assert!(!store(&ctx).drafts_root().join("already-there.md").exists());
        assert_eq!(
            store(&ctx).read("already-there").unwrap().body.trim(),
            "正文"
        );

        // 成功路径：候选写入 + 可列出 + 不进技能清单。
        let ok = SkillDraft
            .call(
                &ctx,
                json!({
                    "name": "fresh-idea",
                    "description": "聊过的新做法",
                    "body": "先看现状\n再动手",
                }),
            )
            .await
            .expect("写成功");
        assert!(!ok.is_error, "{}", ok.content);
        assert!(
            ok.content.contains("已存为候选技能 `fresh-idea`"),
            "{}",
            ok.content
        );
        assert!(ok.content.contains("/skills 页"), "{}", ok.content);
        assert!(ok.content.contains("promote"), "{}", ok.content);
        let listed = SkillDrafts.call(&ctx, json!({})).await.expect("列成功");
        assert!(
            listed.content.contains("fresh-idea — 聊过的新做法"),
            "{}",
            listed.content
        );
        assert!(
            listed.content.contains("session:s_skill_tools"),
            "{}",
            listed.content
        );
        let skills = SkillList.call(&ctx, json!({})).await.expect("列技能");
        assert!(!skills.content.contains("fresh-idea"), "{}", skills.content);
        // 再提一次同名候选是覆盖，不是错误。
        SkillDraft
            .call(
                &ctx,
                json!({ "name": "fresh-idea", "description": "改过", "body": "改过" }),
            )
            .await
            .expect("覆盖候选");
        assert!(listed.display.is_some());
    }

    /// 描述短不拦（半成品先落地），但工具必须把代价说清楚，并且报出字数。
    #[tokio::test]
    async fn draft_tool_explains_short_description() {
        let dir = TempDir::new("draft-thin");
        let ctx = context(dir.path());
        let short = SkillDraft
            .call(
                &ctx,
                json!({ "name": "thin-one", "description": "起草", "body": "正文" }),
            )
            .await
            .expect("写成功");
        assert!(!short.is_error);
        assert!(short.content.contains("描述只有 2 字"), "{}", short.content);
        assert!(short.content.contains("少于 12"), "{}", short.content);
        assert!(short.content.contains("什么时候该用"), "{}", short.content);
        assert_eq!(
            short
                .display
                .as_ref()
                .and_then(|d| d["description_chars"].as_i64()),
            Some(2)
        );

        let fat = SkillDraft
            .call(
                &ctx,
                json!({
                    "name": "fat-one",
                    "description": "把崩溃转成可读的栈，先看帧再定位",
                    "body": "正文",
                }),
            )
            .await
            .expect("写成功");
        assert!(!fat.content.contains("注意：描述只有"), "{}", fat.content);
        assert_eq!(
            fat.display
                .as_ref()
                .and_then(|d| d["description_chars"].as_i64()),
            Some(16)
        );
    }

    #[tokio::test]
    async fn allowlist_guards_search_drafts_and_draft_creation() {
        let dir = TempDir::new("draft-allowlist");
        let base = context(dir.path());
        for name in ["alpha-one", "beta-two"] {
            SkillWrite
                .call(
                    &base,
                    json!({ "name": name, "description": "白名单测试", "body": "共同关键字" }),
                )
                .await
                .expect("写成功");
        }
        // 候选必须用还没进库的名字：和真技能同名会被 store 直接 409。
        for name in ["draft-alpha", "draft-beta"] {
            SkillDraft
                .call(
                    &base,
                    json!({ "name": name, "description": "候选说明", "body": "候选正文" }),
                )
                .await
                .expect("建候选");
        }

        let created = base
            .store
            .create_session(lumen_core::models::Session::new("候选白名单会话"))
            .await
            .expect("建会话");
        let mut session = created;
        session.meta = json!({ "skills": ["alpha-one", "draft-alpha"] });
        let session = base.store.update_session(session).await.expect("写 meta");
        let ctx = ToolContext::new(base.store.clone(), base.config.clone(), session.id.clone());

        // 搜索只看白名单内的技能。
        let hit = SkillSearch
            .call(&ctx, json!({ "query": "共同关键字" }))
            .await
            .expect("搜索成功");
        let display = hit.display.clone().expect("结构化结果");
        // `scanned` 是索引真正比对过的篇数（白名单是比对之后才过滤），如实是 2；
        // `total` 才只数白名单内的命中。
        assert_eq!(display["scanned"], 2, "{display}");
        assert_eq!(display["total"], 1, "{display}");
        assert_eq!(display["hits"][0]["name"], "alpha-one", "{display}");

        // 列候选同样过滤。
        let listed = SkillDrafts.call(&ctx, json!({})).await.expect("列成功");
        assert!(listed.content.contains("draft-alpha"), "{}", listed.content);
        assert!(!listed.content.contains("draft-beta"), "{}", listed.content);

        // 白名单外不许提候选。
        let denied = SkillDraft
            .call(
                &ctx,
                json!({ "name": "gamma-three", "description": "越权", "body": "正文" }),
            )
            .await
            .expect_err("白名单外拒绝");
        assert_eq!(denied.code(), "bad_request");
        assert!(
            denied.to_string().contains("不在本会话的技能白名单里"),
            "{denied}"
        );
    }

    #[test]
    fn specs_declare_read_only_and_approval_free() {
        let list = SkillList.spec();
        assert!(list.read_only && !list.dangerous);
        assert!(matches!(list.source, ToolSource::Builtin));
        assert_eq!(list.parameters["required"], json!([]));

        let read = SkillRead.spec();
        assert!(read.read_only && !read.dangerous);
        assert_eq!(read.parameters["required"], json!(["name"]));

        let write = SkillWrite.spec();
        assert!(!write.read_only && !write.dangerous, "写技能不走审批");
        assert_eq!(
            write.parameters["required"],
            json!(["name", "description", "body"])
        );

        let delete = SkillDelete.spec();
        assert!(
            !delete.read_only && !delete.dangerous,
            "删技能不走审批，但有 confirm 兜底"
        );
        assert_eq!(delete.parameters["required"], json!(["name"]));

        let search = SkillSearch.spec();
        assert!(search.read_only && !search.dangerous, "搜索只读");
        assert_eq!(search.parameters["required"], json!(["query"]));

        let draft = SkillDraft.spec();
        assert!(
            !draft.read_only && !draft.dangerous,
            "候选只写 skill-drafts，不碰真技能库，所以不走审批"
        );
        assert_eq!(
            draft.parameters["required"],
            json!(["name", "description", "body"])
        );

        let drafts = SkillDrafts.spec();
        assert!(drafts.read_only && !drafts.dangerous, "列候选只读");
        assert_eq!(drafts.parameters["required"], json!([]));
    }

    /// 0.83.0：description 只拦「空」，不拦「短」。
    ///
    /// 空描述必拦（清单里只剩个名字，模型没法判断什么时候该用）；短于 12 字放行、
    /// 只在 display 里标 `thin_description`，由 doctor 的 `skills.thin-description` 汇总。
    /// 拦短描述会把已有技能逼成不可写——改一行正文也得先编出一段够长的说明。
    #[tokio::test]
    async fn blank_description_is_rejected_but_thin_one_is_allowed_and_flagged() {
        let dir = TempDir::new("thin-desc");
        let ctx = context(dir.path());

        // 1) 全空白：`one_line` 压完是空串 → 400，且一个字节都不落盘。
        let blank = SkillWrite
            .call(
                &ctx,
                json!({ "name": "blank-skill", "description": "   \t  ", "body": "正文" }),
            )
            .await
            .unwrap_err();
        assert_eq!(blank.status_code(), 400, "{blank}");
        assert!(
            blank
                .to_string()
                .contains("技能描述不能为空：模型靠它判断什么时候该用这个技能"),
            "错误文案要说明白为什么拦：{blank}"
        );
        assert!(
            !ctx.config
                .data_dir
                .join("skills/blank-skill/SKILL.md")
                .exists(),
            "400 不该留下半个技能"
        );

        // 2) 11 个字符：放行，但 display 里 thin_description 是 true。
        let thin = SkillWrite
            .call(
                &ctx,
                json!({
                    "name": "short-skill",
                    "description": "一二三四五六七八九十一",
                    "body": "正文",
                }),
            )
            .await
            .expect("短描述允许写（只警告，不阻断）");
        let display = thin.display.expect("skill_write 带结构化结果");
        assert_eq!(display["thin_description"], json!(true), "{display}");
        assert_eq!(display["name"], "short-skill", "{display}");

        // 3) 12 个字符：同一个工具，布尔翻成 false（边界只差一个字）。
        let enough = SkillWrite
            .call(
                &ctx,
                json!({
                    "name": "ok-skill",
                    "description": "一二三四五六七八九十一二",
                    "body": "正文",
                }),
            )
            .await
            .expect("写成功");
        let display = enough.display.expect("skill_write 带结构化结果");
        assert_eq!(display["thin_description"], json!(false), "{display}");

        // 4) 草稿允许空描述（半成品也值得先落下来），但同样标出来。
        let draft = SkillDraft
            .call(
                &ctx,
                json!({ "name": "half-draft", "description": "", "body": "还没想好" }),
            )
            .await
            .expect("草稿允许空描述");
        let display = draft.display.expect("skill_draft 带结构化结果");
        assert_eq!(display["thin_description"], json!(true), "{display}");

        let listed = SkillDrafts.call(&ctx, json!({})).await.expect("列候选");
        let display = listed.display.expect("有结构化结果");
        assert_eq!(
            display["drafts"][0]["thin_description"],
            json!(true),
            "候选列表也要透出这个布尔：{display}"
        );
        // 空描述的草稿：store 会回落到正文首行，所以描述本身不是空串。
        assert_eq!(display["drafts"][0]["description"], "还没想好", "{display}");
    }
}
