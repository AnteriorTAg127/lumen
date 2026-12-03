//! 技能库（Skills）：列出、读写、启停、删除。
//!
//! 技能是磁盘上的 `<data_dir>/skills/<name>/SKILL.md`，所以这一组接口本质是
//! 「带校验与原子写的文件操作」：不落库、不做迁移，用户拿编辑器改也一样生效。
//! 提示词侧只注入「名称 + 一行描述」，全文靠 `skill_read` 按需取——增删技能
//! 不会改动 system 前缀，缓存照旧命中。
//!
//! 候选技能（draft）落在 `<data_dir>/skill-drafts/<name>.md`，与技能库平级：
//! 模型只能「提」（`skill_draft` 工具），**采纳与丢弃只在这里发生**——写接口
//! 把人保留为唯一裁决者。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use lumen_store::{
    gap_limit, shared_index, Draft, DraftBucket, DraftOrigin, Skill, SkillStore, SkillSummary,
    SKILL_USAGE_DAYS_MAX, SKILL_USAGE_DAYS_MIN, SKILL_USAGE_PAGE_LIMIT_MAX,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult, IntoApi};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    // 路由顺序有意为之：`/skills/drafts` 必须排在 `/skills/{name}` 之前。
    // matchit 会把静态段优先匹配，但显式排序让「drafts 不是技能名」这件事在
    // 代码里一眼可见；以后再加静态子路径也照这个位置往上插。
    Router::new()
        .route("/skills/drafts", get(list_drafts).post(create_draft))
        // `/skills/drafts/purge` 同样是静态段：必须排在 `/skills/drafts/{name}` 之前。
        .route("/skills/drafts/purge", post(purge_drafts))
        .route(
            "/skills/drafts/{name}",
            get(read_draft).delete(delete_draft),
        )
        .route("/skills/drafts/{name}/promote", post(promote_draft))
        .route("/skills", get(list_skills))
        // 检索与索引体检都是静态段，必须排在 `/skills/{name}` 之前：否则
        // `search` / `index` 会被当成技能名。matchit 本身会让静态段优先，
        // 这里仍显式写在上方，和 drafts 的理由一样——顺序即契约。
        .route("/skills/search", get(search_skills))
        .route("/skills/index", get(skill_index_stats))
        // 使用台账同样是静态段：`usage` 不是技能名，必须排在 `/skills/{name}` 之前。
        .route("/skills/usage", get(skill_usage))
        .route(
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

/// `GET /api/skills/search` 的查询参数：`q` 必填（trim 后为空 400），`limit` 缺省 10。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSearchQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/skills/usage` 的查询参数。
///
/// `days`、`thinOnly`、`limit`、`offset` 都故意收成字符串而不是 `i64` / `bool` /
/// `usize`：交给 axum 的 Query 反序列化时，`?days=abc` 会被框架拒成一段英文的提取
/// 失败，`?thinOnly=yes` 也一样，文案与本接口的 400 对不上。这里自己 parse，
/// 非法值走**同一句**中文。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageQuery {
    #[serde(default)]
    pub days: Option<String>,
    #[serde(default)]
    pub thin_only: Option<String>,
    /// 页长。缺省跟着视图走（`thinOnly` 为真 50、否则 20，见 [`gap_limit`]），
    /// 显式值必须是 1–200 的整数。
    #[serde(default)]
    pub limit: Option<String>,
    /// 起点。缺省 0；显式值必须是 ≥0 的整数。**空串是 400，不是 0**：
    /// 分页参数静默当 0 会让人以为翻页成功，其实一直在第一页。
    #[serde(default)]
    pub offset: Option<String>,
}

/// `thinOnly` 的四个合法字面量（大小写不敏感）：`1`/`true` 为真，`0`/`false` 为假。
///
/// 不接受「非 0 即真」那种宽松解析：布尔开关最典型的 bug 就是页面传了 `yes`、
/// 服务端当成 `true`，于是「筛选了」和「没筛选」的响应长得一模一样，谁也没发现。
/// 缺省由调用方补成 `false`（不带参数 = 看全量名单，和 0.84.0 的行为一致）。
fn parse_thin_only(text: &str) -> ApiResult<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Ok(true),
        // 空值当「没勾选」而不是 400：页面把未勾选的开关拼成 `?thinOnly=` 是常见写法，
        // 为这个回 400 只会让调用方以为接口坏了。
        "" | "0" | "false" => Ok(false),
        _ => Err(ApiError::bad_request(
            "thinOnly 只能是 1 / 0 / true / false（空值视为不筛选）",
        )),
    }
}

/// `limit` 的解析：缺省跟着视图走，显式值只接受 1–200（0.86.0）。
///
/// 缺省值随 `thinOnly` 变不是顺手抄的：0.85.0 之前 `gaps[]` 本身就是「全量最多 20 条 /
/// 薄视图最多 50 条」，`limit` 只是把那个上限换了个名字（[`gap_limit`]）。所以不带分页
/// 参数的请求一个字节都不变；显式给了值就永远按调用方的页长切，不再看视图缺省。
///
/// 空串、非数字、小数、`0`、`201` 一律 400：分页参数必须响亮地错，静默 clamp 到 200
/// 会让客户端按下发的 `limit` 算页数、却拿到更少的条数，`hasMore` 与页码当场对不上。
fn parse_limit(text: Option<&str>, thin_only: bool) -> ApiResult<usize> {
    match text {
        None => Ok(gap_limit(thin_only)),
        Some(text) => text
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|limit| (1..=SKILL_USAGE_PAGE_LIMIT_MAX).contains(limit))
            .ok_or_else(|| ApiError::bad_request("limit 必须是 1–200 的整数")),
    }
}

/// `offset` 的解析：缺省 0，显式值只接受 ≥0 的整数（**空串也算非法**）。
///
/// 空串在这里不当缺省——它是分页参数，静默当 0 会让「翻到第 2 页」的请求悄悄变成第 1
/// 页，用户以为翻页成功、却一直在看同一屏。`thinOnly=` 能当缺省是因为它是开关（空 =
/// 没勾选，语义完整）；`offset=` 没有任何自然的「没填」含义。
///
/// 不设上限：`offset` 超过 `matched` 是正常的翻页结果（窗口滑动、库被清），回空数组 +
/// `hasMore = false` + 回显 `matched` 比 400 友好——数据变少不是调用方的错。
fn parse_offset(text: Option<&str>) -> ApiResult<usize> {
    match text {
        None => Ok(0),
        Some(text) => text
            .trim()
            .parse::<usize>()
            .ok()
            .ok_or_else(|| ApiError::bad_request("offset 必须是 ≥0 的整数")),
    }
}

/// `days` 缺省值：一周正好覆盖「昨天有没有用」到「上个工作日的习惯」。
const SKILL_USAGE_DEFAULT_DAYS: i64 = 7;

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

/// 写候选技能的 body。`proposedBy` 缺省记成 `api`，由 API 侧补。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftInput {
    pub name: String,
    /// 一行说明；缺省时由正文首行回落。
    #[serde(default)]
    pub description: Option<String>,
    /// 正文（不含 frontmatter）。
    pub body: String,
    #[serde(default)]
    pub source_session: Option<String>,
    /// 谁提的：`session:s_xxx` / `agent` / `api`。
    #[serde(default)]
    pub proposed_by: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteInput {
    /// 同名技能已存在时是否覆盖；默认 `false`（409 + 让人自己决定）。
    #[serde(default)]
    pub overwrite: Option<bool>,
}

/// `GET /api/skills/drafts` 的查询参数：按沉睡分档过滤。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftListQuery {
    /// `fresh` / `stale` / `sleeping`（大小写不敏感）；缺省等于全部。
    #[serde(default)]
    pub bucket: Option<String>,
}

/// 把一条摘要摊平成 JSON：前端表格直接用。
fn summary_json(summary: &SkillSummary) -> Value {
    json!({
        "name": summary.name,
        "description": summary.description,
        // 0.88.0：字数是服务端算好的（`lumen_store::description_chars`），与
        // `thinDescription` 同一次 trim 的结果——这里只是透传，不再数一遍。
        "descriptionChars": summary.description_chars,
        "thinDescription": summary.thin_description,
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

/// `GET /api/skills/search?q=<text>&limit=<1..50>`：走倒排索引的按内容检索。
///
/// 与 `skill_search` 工具共用 `lumen_store::shared_index`（同一份进程内缓存、
/// 同一套中文切词与打分）。差别只在「搜谁」：HTTP 没有会话上下文，**不套**
/// 会话/预设的技能白名单，搜的是整个库——白名单是「这一轮给模型看什么」的
/// 策略，不是检索边界。
async fn search_skills(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SkillSearchQuery>,
) -> ApiResult<Json<Value>> {
    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if q.is_empty() {
        return Err(ApiError::bad_request("q 不能为空"));
    }
    // 缺省 10；越界夹到 1–50，与工具侧的硬上限同一口径。
    let limit = query.limit.unwrap_or(10).clamp(1, 50);
    let store = store(&state);
    let index = shared_index(store.root());
    let mut guard = index.lock().unwrap_or_else(|poison| poison.into_inner());
    // `search` 内部先按 (name, bytes, updatedAt) 指纹刷新：目录没变就是纯查表。
    let outcome = guard.search(&store, &q, limit).api()?;
    let hits: Vec<Value> = outcome
        .hits
        .iter()
        .map(|hit| {
            json!({
                "name": hit.name,
                "description": hit.description,
                "enabled": hit.enabled,
                "score": hit.score,
                "lines": hit.lines,
            })
        })
        .collect();
    Ok(Json(json!({
        "query": q,
        "total": outcome.total,
        "scanned": outcome.scanned,
        "refreshed": outcome.refreshed,
        // 有命中没放进 hits（被 limit 截掉）时置 true，前端据此提示「还有更多」。
        "partial": outcome.total > hits.len(),
        "hits": hits,
    })))
}

/// `GET /api/skills/index`：索引规模与上次刷新重读的篇数。
///
/// 先 `refresh` 再取 `stats`：`stats` 只是把当前表摊平，自己不会去对比目录，
/// 直接读会看到上一次搜索留下的旧数字（甚至进程刚起时的全 0）。
async fn skill_index_stats(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let store = store(&state);
    let index = shared_index(store.root());
    let mut guard = index.lock().unwrap_or_else(|poison| poison.into_inner());
    guard.refresh(&store).api()?;
    Ok(Json(json!(guard.stats())))
}

/// `GET /api/skills/usage?days=7&thinOnly=1`：按天累加的技能使用台账。
///
/// **只读**：没有写入口是刻意的——台账由程序写（提示词挑中 / 检索命中 / `skill_read`
/// 成功），不是用户写。`days` 缺省 7；非整数或越界一律 400，不静默 clamp
/// （store 侧的 clamp 只是兜底，接口层要把用户的笔误说出来）。
///
/// `thinOnly=1` 只把 `gaps[]` 换成「薄缺口」名单，`totals` 与 `items` 全量不变——
/// 理由见 `lumen_store::skill_usage` 模块文档：分母不能跟着视图走，否则「一共 N 个缺口」
/// 会随着开关跳变，看起来像数据丢了。
///
/// `limit` / `offset`（0.86.0）只切 `gaps[]`：50 条仍是天花板，薄缺口真到 120 个时
/// 客户端得能翻完。两者都回显，`matched`（该视图总数）与 `hasMore` 让客户端算得清
/// 总页数、也知道什么时候到底——不用自己拿 `totals` 反推。
async fn skill_usage(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SkillUsageQuery>,
) -> ApiResult<Json<Value>> {
    let days = match query.days.as_deref() {
        None => SKILL_USAGE_DEFAULT_DAYS,
        Some(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|days| (SKILL_USAGE_DAYS_MIN..=SKILL_USAGE_DAYS_MAX).contains(days))
            .ok_or_else(|| ApiError::bad_request("days 必须是 1–365 的整数"))?,
    };
    let thin_only = match query.thin_only.as_deref() {
        None => false,
        Some(text) => parse_thin_only(text)?,
    };
    // `limit` 的缺省要看 `thinOnly`，所以必须在它解析之后再定页长。
    let limit = parse_limit(query.limit.as_deref(), thin_only)?;
    let offset = parse_offset(query.offset.as_deref())?;
    // 摘要与这一页来自同一次窗口扫描：分两次读的话，`totals` 和 `gaps[]` 会被中间
    // 别人的写入拆散（「一共 23 个」配一份 25 条的名单）。
    let (summary, page) = state
        .store
        .skill_usage_window(days, thin_only, limit, offset)
        .await
        .api()?;
    // 回显入参而不是信任调用方记住自己传了什么：同一份台账，筛与不筛的 `totals`
    // 一模一样，只看 `gaps[]` 很难分辨「没有薄缺口」和「参数被忽略了」。
    let mut body = json!(summary);
    // 摘要里的 `gaps` 是旧口径（截到 20/50），分页请求要的是这一页。
    body["gaps"] = json!(page.gaps);
    body["thinOnly"] = json!(thin_only);
    body["matched"] = json!(page.matched);
    body["hasMore"] = json!(page.has_more);
    body["limit"] = json!(page.limit);
    body["offset"] = json!(page.offset);
    Ok(Json(body))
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

async fn list_drafts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DraftListQuery>,
) -> ApiResult<Json<Value>> {
    let bucket = match query
        .bucket
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(text) => Some(
            DraftBucket::parse(text)
                .ok_or_else(|| ApiError::bad_request("bucket 只能是 fresh / stale / sleeping"))?,
        ),
        None => None,
    };
    let items = store(&state).list_drafts_in(bucket).api()?;
    Ok(Json(json!({
        "count": items.len(),
        "items": items,
    })))
}

/// `POST /api/skills/drafts/purge`：人触发的批量清理。
///
/// 不做「传了就用默认值」：`olderThanDays` 缺失或不是 `1–3650` 的整数一律 400，
/// 免得多打一个字就把一批候选按意料之外的天数清掉。
async fn purge_drafts(
    State(state): State<Arc<AppState>>,
    Json(input): Json<Value>,
) -> ApiResult<Json<Value>> {
    let older_than_days = input
        .get("olderThanDays")
        .and_then(Value::as_f64)
        .filter(|days| days.fract() == 0.0 && *days >= 1.0 && *days <= 3650.0)
        .map(|days| days as i64)
        .ok_or_else(|| ApiError::bad_request("olderThanDays 需要 1–3650 的整数"))?;
    let dry_run = input
        .get("dryRun")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let report = store(&state).purge_drafts(older_than_days, dry_run).api()?;
    Ok(Json(json!(report)))
}

async fn create_draft(
    State(state): State<Arc<AppState>>,
    Json(input): Json<DraftInput>,
) -> ApiResult<Json<Value>> {
    let proposed_by = input
        .proposed_by
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("api");
    let origin = DraftOrigin::new(proposed_by, input.source_session.clone());
    let summary = store(&state)
        .save_draft(
            &input.name,
            input.description.as_deref().unwrap_or(""),
            &input.body,
            &origin,
        )
        .api()?;
    Ok(Json(json!(summary)))
}

async fn read_draft(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    let draft = store(&state).read_draft(&name).api()?;
    let mut value = draft_json(&draft);
    // 形状是 `{...summary, body}`：前端拿一个对象就能渲染详情。
    if let Value::Object(map) = &mut value {
        map.insert("body".to_string(), json!(draft.body));
    }
    Ok(Json(value))
}

async fn promote_draft(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(input): Json<PromoteInput>,
) -> ApiResult<Json<Value>> {
    let skill = store(&state)
        .promote_draft(&name, input.overwrite.unwrap_or(false))
        .api()?;
    Ok(Json(json!({
        "skill": skill_json(&skill),
        "promoted": true,
    })))
}

async fn delete_draft(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    store(&state).delete_draft(&name).api()?;
    Ok(Json(json!({ "deleted": true, "name": name })))
}

/// 候选详情的 JSON：`DraftSummary` 已经是 camelCase 序列化，这里只补一个 `body`。
fn draft_json(draft: &Draft) -> Value {
    json!(draft.summary)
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
