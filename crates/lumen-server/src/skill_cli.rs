//! `lumen skill`：只读地看一眼磁盘上的技能库与候选技能。
//!
//! 为什么要有它：技能是**给人 review 的文本**，而 review 常常发生在终端里（改完提交前
//! 先 `git diff`，或者一台机器上根本没有浏览器）。HTTP 有 `/api/skills`，但让它把
//! 服务跑起来、再带上 token 才算能看到一份清单，是不必要的门槛。
//!
//! 三条边界，与 `plugin_cli` 一致：
//!
//! 1. **只读**：`list` / `show` / `search` / `drafts` / `usage` / `idle` 一个字节都不写。建、改、删、采纳都留在 HTTP 与
//!    `/skills` 页——写入路径需要 review 与二次确认，不该在脚本里一行带过。
//! 2. **不建目录**：`SkillStore::ensure()` 只在写路径调用；这里根目录不存在就报「还没有
//!    技能库」，而不是顺手 `mkdir` 一个空库。
//! 3. **退出码只有三种**：`0` 正常（含「没有技能」）、`1` 运行期失败（目录读不了、
//!    JSON 序列化失败）、`2` 参数错误（`--json` 与人读表格没有冲突，这一条主要是
//!    `search` 的空查询）。
//!
//! `--json` 打的是与 HTTP 同一份字段名（camelCase），方便 `jq` 直接接。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use lumen_core::config::AppConfig;
use lumen_store::{DraftBucket, SkillStore, SkillSummary};

/// `--json` 的输出形状：字段名与 HTTP 完全一致（camelCase）。
///
/// 这些结构体存在的唯一理由是**别再手写 JSON 串**。之前 `summary_json` /
/// `draft_json` 是 `format!` 拼出来的，加一个字段就得同时改格式串、参数列表和
/// 文档；0.83.0 加 `thinDescription` 时就漏过 CLI 一次（`skill_cli.rs` 不在那个
/// 子代理的清单里）。用 `serde_json` 之后，字段少写一个会直接编译不过。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillView {
    name: String,
    description: String,
    /// 描述字数（`trim` 后按字符数）：HTTP 同名 `descriptionChars`，服务端算好，
    /// CLI 只透传——`chars().count()` 在这里再写一遍就是第二套口径。
    description_chars: usize,
    enabled: bool,
    thin_description: bool,
    path: String,
    bytes: u64,
    updated_at: String,
    warnings: Vec<String>,
}

impl SkillView {
    fn of(item: &lumen_store::SkillSummary) -> Self {
        Self {
            name: item.name.clone(),
            description: item.description.clone(),
            description_chars: item.description_chars,
            enabled: item.enabled,
            thin_description: item.thin_description,
            path: item.path.display().to_string(),
            bytes: item.bytes,
            updated_at: item.updated_at.clone(),
            warnings: item.warnings.clone(),
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillListView {
    /// 本页条数（`--limit` / `--offset` 之后实际打出来的那几条）。
    count: usize,
    /// 本页里「描述太短」技能的个数。**只算这一页**：加了 `--limit` 就不是全库口径，
    /// 想知道全库有几个去 `lumen doctor`（`skills.thin-description` 永远看全库）。
    thin_count: usize,
    items: Vec<SkillView>,
    root: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillDetailView {
    summary: SkillView,
    frontmatter: std::collections::BTreeMap<String, String>,
    body: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchHitView {
    name: String,
    description: String,
    enabled: bool,
    score: u32,
    lines: Vec<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchView {
    query: String,
    total: usize,
    scanned: usize,
    refreshed: usize,
    partial: bool,
    count: usize,
    items: Vec<SearchHitView>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftView {
    name: String,
    description: String,
    /// 同 `SkillView::description_chars`：与 `thin_description` 同源的字符数。
    description_chars: usize,
    thin_description: bool,
    proposed_by: String,
    proposed_at: String,
    source_session: Option<String>,
    bytes: u64,
    updated_at: String,
    age_days: i64,
    bucket: String,
    warnings: Vec<String>,
}

impl DraftView {
    fn of(item: &lumen_store::DraftSummary) -> Self {
        Self {
            name: item.name.clone(),
            description: item.description.clone(),
            description_chars: item.description_chars,
            thin_description: item.thin_description,
            proposed_by: item.proposed_by.clone(),
            proposed_at: item.proposed_at.clone(),
            source_session: item.source_session.clone(),
            bytes: item.bytes,
            updated_at: item.updated_at.clone(),
            age_days: item.age_days,
            bucket: item.bucket.as_str().to_string(),
            warnings: item.warnings.clone(),
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftListView {
    count: usize,
    items: Vec<DraftView>,
    root: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageRowView {
    skill: String,
    picked: i64,
    searched: i64,
    read: i64,
    /// 被白名单挡掉的次数（0.89.0）。与 `unread` 无关：模型根本没看见这个名字。
    blocked: i64,
    unread: i64,
    last_at: String,
    first_seen_at: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageGapView {
    skill: String,
    picked: i64,
    read: i64,
    gap: i64,
    kind: String,
    thin_description: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageTotalsView {
    picked: i64,
    searched: i64,
    read: i64,
    blocked: i64,
    skills: i64,
    gaps: i64,
    newcomers: i64,
    thin_gaps: i64,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageView {
    days: i64,
    /// 回显：与 HTTP 的 `thinOnly` 一样，让调用方确认「服务端理解成了什么」。
    thin_only: bool,
    since: String,
    items: Vec<UsageRowView>,
    gaps: Vec<UsageGapView>,
    /// 该视图（含 thinOnly）下 gap 的总条数；分页只改 `gaps`。
    matched: usize,
    has_more: bool,
    /// 实际生效的每页条数（默认随视图：20 / 50）。
    limit: usize,
    offset: usize,
    totals: UsageTotalsView,
}

/// `skill idle --json` 的一项：名字 + 描述。
///
/// 描述缺失时给空串，**不**在这里画「（无描述）」：JSON 是给 `jq` 用的，中文占位符
/// 混进数据字段会让「这条到底有没有写描述」要靠字符串比较判断。占位符只出现在人读层。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct IdleEntryView {
    name: String,
    description: String,
}

/// `skill idle --json`：`days` / `since` 与台账同口径，`total` 是**全量**。
///
/// 体检的 `skills.idle` 只列前 5 个（那是给一屏十三项留的位置），这条命令存在的理由
/// 正是「一次看全」，所以这里不截断——`total` 与 `idle.len()` 恒相等，两个都留是
/// 为了让调用方能像其它视图一样直接读 `total`。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct IdleView {
    days: i64,
    since: String,
    idle: Vec<IdleEntryView>,
    total: usize,
}

/// 打印一份 JSON 并返回退出码：序列化失败按运行期失败（1）处理，不 panic。
fn emit<T: serde::Serialize>(value: &T) -> i32 {
    match serde_json::to_string(value) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(err) => fail(&format!("序列化 JSON 失败：{err}")),
    }
}

/// 输出格式开关：每个子命令都能带 `--json`，写在子命令之后（`lumen skill list --json`）。
#[derive(Debug, Default, Args)]
pub struct Output {
    /// 输出原始 JSON（字段名与 `GET /api/skills` 一致）
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum SkillAction {
    /// 列出技能库里的技能（名字后的 `~` 表示描述不到 12 个字，模型难判断何时该用）
    List {
        /// 只看名字或说明里含这个词的技能（大小写不敏感）
        #[arg(long, value_name = "TEXT")]
        query: Option<String>,
        /// 只列启用中的技能
        #[arg(long)]
        enabled_only: bool,
        /// 每页条数（1–200；缺省全量）。`thinCount` 与表格里的 `~` 都按这一页算
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// 跳过前几条（从 0 开始，用来翻页）
        #[arg(long, default_value_t = 0, value_name = "N")]
        offset: usize,
        #[command(flatten)]
        out: Output,
    },
    /// 打印一个技能的全文（含 frontmatter）
    Show {
        /// 技能名（目录名）
        name: String,
        #[command(flatten)]
        out: Output,
    },
    /// 列出候选技能（模型提的草稿，采纳权在人；这里也能按沉睡分档过滤）
    Drafts {
        /// 只看某一档：fresh（7 天内动过）/ stale（7–29 天）/ sleeping（≥30 天）
        #[arg(long, value_name = "BUCKET")]
        bucket: Option<String>,
        #[command(flatten)]
        out: Output,
    },
    /// 读技能使用台账（被提示词挑中 / 出现在检索结果 / 被真正读过）
    Usage {
        /// 看最近几天（UTC 天，1–365，默认 7）
        #[arg(long, default_value_t = 7, value_name = "N")]
        days: i64,
        /// 只看「描述太短」的缺口（与 HTTP 的 `?thinOnly=1` 同一份数据）
        #[arg(long)]
        thin_only: bool,
        /// 每页条数（1–200；缺省按视图：全量 20、只看薄 50）
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// 跳过前几条（从 0 开始，用来翻页）
        #[arg(long, default_value_t = 0, value_name = "N")]
        offset: usize,
        #[command(flatten)]
        out: Output,
    },
    /// 在名字、说明与正文里做子串搜索，命中行一并打出来
    Search {
        /// 要搜的词（大小写不敏感）
        query: String,
        /// 最多返回几个技能（1–30，默认 10）
        #[arg(long, default_value_t = 10, value_name = "N")]
        limit: usize,
        #[command(flatten)]
        out: Output,
    },
    /// 列出最近 N 天一次都没被看见的技能（与医生 `skills.idle` 同一判据，但不截断）
    Idle {
        /// 看最近几天（UTC 天，1–365，默认 7）
        #[arg(long, default_value_t = 7, value_name = "N")]
        days: i64,
        #[command(flatten)]
        out: Output,
    },
}

/// 跑完返回退出码：0 正常、1 运行期失败、2 参数错误。
pub fn run(action: SkillAction, data_dir: Option<PathBuf>) -> i32 {
    // 与其它子命令同一条解析规则（`--data-dir` → `LUMEN_DATA_DIR` → 平台默认目录）。
    let data_dir = match AppConfig::resolve(data_dir, None) {
        Ok(config) => config.data_dir,
        Err(err) => return fail(&format!("解析数据目录失败：{err}")),
    };
    match action {
        SkillAction::List {
            query,
            enabled_only,
            limit,
            offset,
            out,
        } => list(
            &data_dir,
            out.json,
            query.as_deref(),
            enabled_only,
            limit,
            offset,
        ),
        SkillAction::Show { name, out } => show(&data_dir, out.json, &name),
        SkillAction::Drafts { bucket, out } => drafts(&data_dir, out.json, bucket.as_deref()),
        SkillAction::Search { query, limit, out } => search(&data_dir, out.json, &query, limit),
        SkillAction::Usage {
            days,
            thin_only,
            limit,
            offset,
            out,
        } => usage(&data_dir, out.json, days, thin_only, limit, offset),
        SkillAction::Idle { days, out } => idle(&data_dir, out.json, days),
    }
}

fn store(data_dir: &Path) -> SkillStore {
    SkillStore::new(data_dir.join("skills"))
}

/// 使用台账：唯一会开库的只读命令。
///
/// 台账由程序写（提示词挑中 / 检索命中 / `skill_read`），所以这里没有写入口——
/// 手工补一条计数只会让「这个技能到底有没有被用上」这件事失去意义。
fn usage(
    data_dir: &Path,
    json: bool,
    days: i64,
    thin_only: bool,
    limit: Option<usize>,
    offset: usize,
) -> i32 {
    if !(1..=365).contains(&days) {
        eprintln!("--days 必须是 1–365 的整数（收到：{days}）");
        return 2;
    }
    // 上限口径与 HTTP 一致：1–200；缺省按视图（全量 20、只看薄 50）。
    if let Some(value) = limit {
        if !(1..=200).contains(&value) {
            eprintln!("--limit 必须是 1–200 的整数（收到：{value}）");
            return 2;
        }
    }
    let limit = limit.unwrap_or(if thin_only { 50 } else { 20 });
    // 库不存在时按「还没有台账」处理，不建库：新机器上 `lumen skill usage` 不该
    // 顺手创建一个空的 lumen.db。
    let db_path = data_dir.join("lumen.db");
    if !db_path.is_file() {
        if json {
            return emit(&UsageView {
                days,
                thin_only,
                since: String::new(),
                items: Vec::new(),
                gaps: Vec::new(),
                matched: 0,
                has_more: false,
                limit,
                offset,
                totals: UsageTotalsView {
                    picked: 0,
                    searched: 0,
                    read: 0,
                    blocked: 0,
                    skills: 0,
                    gaps: 0,
                    newcomers: 0,
                    thin_gaps: 0,
                },
            });
        }
        println!(
            "还没有台账（{} 不存在；服务跑过一轮之后才会有）",
            db_path.display()
        );
        return 0;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => return fail(&format!("创建运行时失败：{err}")),
    };
    let store = match lumen_store::Store::open(&db_path) {
        Ok(store) => store,
        Err(err) => return fail(&format!("打开数据库失败：{err}")),
    };
    // 一次扫描同时给出摘要（totals/items，永远是全量）与这一页名单：两个入口共用
    // 同一份排好序的 vec，别在这里再算一遍排序。
    let (summary, page) =
        match runtime.block_on(store.skill_usage_window(days, thin_only, limit, offset)) {
            Ok(pair) => pair,
            Err(err) => return fail(&format!("读台账失败：{err}")),
        };
    if json {
        return emit(&UsageView {
            days: summary.days,
            thin_only,
            since: summary.since.clone(),
            items: summary
                .items
                .iter()
                .map(|row| UsageRowView {
                    skill: row.skill.clone(),
                    picked: row.picked,
                    searched: row.searched,
                    read: row.read,
                    blocked: row.blocked,
                    unread: row.unread,
                    last_at: row.last_at.clone(),
                    first_seen_at: row.first_seen_at.clone(),
                })
                .collect(),
            matched: page.matched as usize,
            has_more: page.has_more,
            limit: page.limit,
            offset: page.offset,
            gaps: page
                .gaps
                .iter()
                .map(|gap| UsageGapView {
                    skill: gap.skill.clone(),
                    picked: gap.picked,
                    read: gap.read,
                    gap: gap.gap,
                    kind: gap.kind.clone(),
                    thin_description: gap.thin_description,
                })
                .collect(),
            totals: UsageTotalsView {
                picked: summary.totals.picked,
                searched: summary.totals.searched,
                read: summary.totals.read,
                blocked: summary.totals.blocked,
                skills: summary.totals.skills,
                gaps: summary.totals.gaps,
                newcomers: summary.totals.newcomers,
                thin_gaps: summary.totals.thin_gaps,
            },
        });
    }
    if summary.items.is_empty() {
        println!(
            "最近 {} 天（{} 起）没有任何技能被用上",
            summary.days, summary.since
        );
        return 0;
    }
    print!("{}", usage_table(&summary));
    println!(
        "\n{} 个技能 · 挑中 {} / 检索 {} / 读 {}（最近 {} 天，{} 起）",
        summary.totals.skills,
        summary.totals.picked,
        summary.totals.searched,
        summary.totals.read,
        summary.days,
        summary.since
    );
    // 复盘行：这一窗里「被挑中却没读过」的技能，最多列 3 个（全量要 --json）。
    println!("{}", gap_line(&summary));
    0
}

/// 人读版表格：一行表头 + 每行一个技能。
///
/// `挡掉` 是 0.89.0 加的第 5 列，放在**最右边**（`最近` 之前）：前四列的宽度与
/// 0.88.0 逐字节一致，既有读者的肌肉记忆和脚本里的列位置都不用改。它和 `未读`
/// 挨着是有意的——两者都是「没读」的不同原因，一眼能对比。
///
/// 抽成纯函数是为了能被测试直接断言列宽与列序：`println!` 出去的东西测不了。
fn usage_table(summary: &lumen_store::SkillUsageSummary) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<28} {:>4} {:>6} {:>4} {:>4} {:>4}  最近",
        "技能", "挑中", "检索", "读", "未读", "挡掉"
    );
    for row in &summary.items {
        let _ = writeln!(
            out,
            "{:<28} {:>4} {:>6} {:>4} {:>4} {:>4}  {}",
            row.skill, row.picked, row.searched, row.read, row.unread, row.blocked, row.last_at
        );
    }
    out
}

/// 复盘摘要：分两段回答「为什么没读」——新来的还没轮到，还是老技能一直被跳过。
///
/// 每段最多列 3 个名字（多了加省略号），全量计数看 `totals` / `--json`；两段都为空
/// （即没有缺口）时才回到原来那句。`totals.newcomers` 是全量，数组只到 20 条，
/// 所以「列出来的」和「数出来的」可以不一样，这里只报数、不假装名字齐全。
fn gap_line(summary: &lumen_store::SkillUsageSummary) -> String {
    if summary.totals.gaps == 0 {
        return "没有被挑中却没读过的技能".to_string();
    }
    let names = |kind: &str| -> String {
        let shown: Vec<String> = summary
            .gaps
            .iter()
            .filter(|gap| gap.kind == kind)
            .take(3)
            .map(|gap| format!("{}({})", gap.skill, gap.gap))
            .collect();
        let more = summary.gaps.iter().filter(|gap| gap.kind == kind).count() > shown.len();
        if more {
            format!("{}…", shown.join("、"))
        } else {
            shown.join("、")
        }
    };
    let newcomers = summary.totals.newcomers.clamp(0, summary.totals.gaps);
    let stale = summary.totals.gaps - newcomers;
    let mut lines: Vec<String> = Vec::new();
    if newcomers > 0 {
        lines.push(format!(
            "新来的 {} 个（窗口内才出现，还没轮到）：{}",
            newcomers,
            names(lumen_store::SKILL_USAGE_KIND_NEWCOMER)
        ));
    }
    if stale > 0 {
        lines.push(format!(
            "一直被跳过的 {} 个：{}",
            stale,
            names(lumen_store::SKILL_USAGE_KIND_STALE)
        ));
    }
    // gaps>0 时两段里必有一段非空；留个不 panic 的兜底。
    if lines.is_empty() {
        return "没有被挑中却没读过的技能（明细看 --json）".to_string();
    }
    lines.join("\n")
}

/// 冷技能：技能库里有、最近 N 天在台账里一次都没出现过。
///
/// 判据不在这个文件里：`lumen_store::idle_skills`（纯函数，吃「库」与「露过面的名字」
/// 两份现成数据），体检 `skills.idle` 调的是同一个函数——两条路径不可能给出两份名单。
/// 0.92.0 之前这段集合运算内联在 `doctor.rs` 里，CLI 再抄一遍就是第二套口径。
///
/// 唯一会开库的第二个只读命令（另一个是 `usage`）：取窗口台账；`lumen.db` 不存在时
/// 按「什么都没露过面」算，**不建库**。
fn idle(data_dir: &Path, json: bool, days: i64) -> i32 {
    // 与 `usage --days` 同一句文案、同一个退出码：两个命令对「N 天」的理解不许不一样。
    if !(1..=365).contains(&days) {
        eprintln!("--days 必须是 1–365 的整数（收到：{days}）");
        return 2;
    }
    let store = store(data_dir);
    let root = store.root();
    if !root.is_dir() {
        // 不建库：`SkillStore::ensure()` 只属于写路径。
        if json {
            return emit(&IdleView {
                days,
                since: lumen_store::since_day(days),
                idle: Vec::new(),
                total: 0,
            });
        }
        println!(
            "还没有技能库：{}（用 /skills 页或 skill_write 建第一个）",
            root.display()
        );
        return 0;
    }
    let items = match store.list() {
        Ok(items) => items,
        Err(err) => return fail(&format!("读技能库失败：{err}")),
    };
    if items.is_empty() {
        // 库在、但是空的：与「没有库」同一句话（冷技能无从谈起），同样退出 0。
        if json {
            return emit(&IdleView {
                days,
                since: lumen_store::since_day(days),
                idle: Vec::new(),
                total: 0,
            });
        }
        println!("还没有技能库：{}（库是空的）", root.display());
        return 0;
    }
    let db_path = data_dir.join("lumen.db");
    let (since, rows) = if db_path.is_file() {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => return fail(&format!("创建运行时失败：{err}")),
        };
        let db = match lumen_store::Store::open(&db_path) {
            Ok(db) => db,
            Err(err) => return fail(&format!("打开数据库失败：{err}")),
        };
        match runtime.block_on(db.skill_usage(days)) {
            // 摘要里的 `since` 是台账自己算的窗口起点：CLI 不另算一遍，免得两边
            // 对「7 天」的边界理解差一天（只有跨月才暴露）。
            Ok(summary) => (summary.since.clone(), summary.items),
            Err(err) => return fail(&format!("读台账失败：{err}")),
        }
    } else {
        (lumen_store::since_day(days), Vec::new())
    };
    // 「露过面」= 四列之和 > 0，与医生同一条过滤（坏库/手改出来的全 0 行不算看见过）。
    let seen: Vec<&str> = rows
        .iter()
        .filter(|row| row.picked + row.searched + row.read + row.blocked > 0)
        .map(|row| row.skill.as_str())
        .collect();
    let library: Vec<String> = items.iter().map(|item| item.name.clone()).collect();
    let idle = lumen_store::idle_skills(&library, &seen);
    let entries = idle_entries(&items, &idle);
    if json {
        return emit(&IdleView {
            days,
            since,
            total: entries.len(),
            idle: entries,
        });
    }
    print!("{}", render_idle(days, &entries));
    0
}

/// 给冷名字配上描述：名字来自库全量，描述查不到时留空（占位符由人读层画）。
///
/// 用 `BTreeMap` 而不是再扫一遍 `items`：冷名单可能有几十条，每个名字一次线性查找
/// 是 O(n·m)——虽然库很小，但这层查找没有任何必要。
fn idle_entries(items: &[SkillSummary], idle: &[String]) -> Vec<IdleEntryView> {
    let descriptions: BTreeMap<&str, &str> = items
        .iter()
        .map(|item| (item.name.as_str(), item.description.as_str()))
        .collect();
    idle.iter()
        .map(|name| IdleEntryView {
            name: name.clone(),
            description: descriptions
                .get(name.as_str())
                .copied()
                .unwrap_or_default()
                .to_string(),
        })
        .collect()
}

/// 人读的 `skill idle`：一句总数 + 每行 `名字  描述`，末尾一行「怎么办」。
///
/// 与 `render_table` 一样攒成整块再打，单测才能逐字断言；描述**不截断**——「一次看全」
/// 是这条命令的全部意义，截到 60 字就成了另一份摘要。
fn render_idle(days: i64, entries: &[IdleEntryView]) -> String {
    if entries.is_empty() {
        return format!("最近 {days} 天每个技能都被看见过\n");
    }
    let mut out = format!("最近 {days} 天没被看见的 {} 个技能\n", entries.len());
    for entry in entries {
        // 空描述在终端里画成「（无描述）」：它同时也是「该补的那句话还没写」的提示。
        let description = if entry.description.trim().is_empty() {
            "（无描述）"
        } else {
            entry.description.as_str()
        };
        out.push_str(&format!("{}  {description}\n", entry.name));
    }
    out.push_str("\n补一句「什么时候该用」并加进会话/预设白名单，或删掉它。\n");
    out
}

fn list(
    data_dir: &Path,
    json: bool,
    query: Option<&str>,
    enabled_only: bool,
    limit: Option<usize>,
    offset: usize,
) -> i32 {
    // 与 `usage` 同一套上限口径：1–200，越界是参数错误而不是静默夹取。
    if let Some(value) = limit {
        if !(1..=200).contains(&value) {
            eprintln!("--limit 必须是 1–200 的整数（收到：{value}）");
            return 2;
        }
    }
    let store = store(data_dir);
    if !store.root().is_dir() {
        // 没有库不是错误：新装、或用 `--data-dir` 指错了地方，都要能一眼看出来。
        if json {
            return emit(&SkillListView {
                count: 0,
                thin_count: 0,
                items: Vec::new(),
                root: store.root().display().to_string(),
            });
        } else {
            println!(
                "还没有技能库：{}（用 /skills 页或 skill_write 建第一个）",
                store.root().display()
            );
        }
        return 0;
    }
    let all = match store.list() {
        Ok(items) => items,
        Err(err) => return fail(&format!("读技能库失败：{err}")),
    };
    let needle = query.map(|text| text.to_lowercase());
    let items: Vec<_> = all
        .into_iter()
        .filter(|item| !enabled_only || item.enabled)
        .filter(|item| match &needle {
            None => true,
            Some(needle) => {
                item.name.to_lowercase().contains(needle)
                    || item.description.to_lowercase().contains(needle)
            }
        })
        .collect();
    // 分页只在这一处切：`--json` 的 `thinCount`、表格里的 `~` 与表尾提醒读的都是
    // `page`，三处不许各切一次——切法一旦不一致，「~」的个数和 `thinCount` 就会对不上。
    let page = page_of(&items, limit, offset);
    let thin_count = page.iter().filter(|item| item.thin_description).count();
    if json {
        return emit(&SkillListView {
            count: page.len(),
            thin_count,
            items: page.iter().map(SkillView::of).collect(),
            root: store.root().display().to_string(),
        });
    }
    if items.is_empty() {
        println!("没有匹配的技能（库里有 {} 个）", count_all(&store));
        return 0;
    }
    if page.is_empty() {
        println!(
            "这一页没有技能（共 {} 个；--offset {offset} 跳过头了）",
            items.len()
        );
        return 0;
    }
    print!(
        "{}",
        render_table(
            page,
            items.len(),
            store.root(),
            limit.is_some() || offset > 0
        )
    );
    0
}

/// 取一页：`--offset` 先跳、`--limit` 再截；两者都不给就是全量（过滤之后的全量）。
fn page_of(items: &[SkillSummary], limit: Option<usize>, offset: usize) -> &[SkillSummary] {
    let start = offset.min(items.len());
    let end = match limit {
        Some(limit) => (start + limit).min(items.len()),
        None => items.len(),
    };
    &items[start..end]
}

/// 表格里最多点名几个薄描述技能：再多也只是重复「去补描述」，全量看 `--json`。
const THIN_NAMES_SHOWN: usize = 5;

/// 名字单元格：薄描述技能的名字**紧跟**一个 `~`（`release-notes~`）。
///
/// 为什么不另起一列：`~` 是「这条说明太短」的附注，不是技能的一个属性列。单独一列
/// 会让每一行都多出一个几乎总为空的列，把 28 字宽的名字列和人读的说明列一起推歪；
/// 按列取字段的 `awk` / `cut` 脚本也得跟着改。跟在名字后面不占宽（技能名很少到
/// 27 字），而且一眼就能把它和名字对上——看不出是哪一条的标记等于没标。
fn name_cell(item: &SkillSummary) -> String {
    if item.thin_description {
        format!("{}~", item.name)
    } else {
        item.name.clone()
    }
}

/// 表尾的「描述太短」提醒；没有薄描述技能时返回 `None`——「一切正常」不值得占一行，
/// 打出来只会教人忽略这一行。
fn thin_line(page: &[SkillSummary]) -> Option<String> {
    let names: Vec<&str> = page
        .iter()
        .filter(|item| item.thin_description)
        .map(|item| item.name.as_str())
        .collect();
    if names.is_empty() {
        return None;
    }
    let shown = names
        .iter()
        .take(THIN_NAMES_SHOWN)
        .copied()
        .collect::<Vec<_>>()
        .join("、");
    // 句首与 `等 N 个` 用同一个数（这一页的总数），不写「还有几个没列」——
    // 两个数字并存会让人先做减法再看懂这句话。
    let more = if names.len() > THIN_NAMES_SHOWN {
        format!(" 等 {} 个", names.len())
    } else {
        String::new()
    };
    Some(format!(
        "⚠ {} 个技能的描述不到 {} 个字（model 难以判断何时该用）：{shown}{more}",
        names.len(),
        lumen_store::THIN_DESCRIPTION_CHARS
    ))
}

/// 人读表格：每行一个技能，末尾是先摘要行、再（有的话）一整行提醒。
fn render_table(page: &[SkillSummary], total: usize, root: &Path, paged: bool) -> String {
    let mut out = String::new();
    for item in page {
        let flag = if item.enabled { " " } else { "停" };
        out.push_str(&format!(
            "{flag} {:<28} {}  {}\n",
            name_cell(item),
            human_bytes(item.bytes),
            item.description
        ));
        for warning in &item.warnings {
            out.push_str(&format!("    ! {warning}\n"));
        }
    }
    // 分页时把「这一页」和「一共多少」都说清，别让 `--limit 2` 的输出看起来像库里只有两条。
    if paged {
        out.push_str(&format!(
            "\n本页 {} 个技能（共 {total} 个；{}）\n",
            page.len(),
            root.display()
        ));
    } else {
        out.push_str(&format!("\n{} 个技能（{}）\n", page.len(), root.display()));
    }
    if let Some(line) = thin_line(page) {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// 候选技能：**只读**一份清单，不做采纳也不做清理。
///
/// 采纳与清理留在 `/skills` 页（HTTP）：前者把草稿变成能力，后者删掉别人的草稿，
/// 两个动作都该由人点一下。这条命令存在的意义是「在终端里先看看有什么」。
fn drafts(data_dir: &Path, json: bool, bucket: Option<&str>) -> i32 {
    let filter = match bucket {
        None => None,
        Some(text) => match DraftBucket::parse(text) {
            Some(bucket) => Some(bucket),
            None => {
                eprintln!("bucket 只能是 fresh / stale / sleeping（收到：{text}）");
                return 2;
            }
        },
    };
    let store = store(data_dir);
    if !store.drafts_root().is_dir() {
        if json {
            return emit(&DraftListView {
                count: 0,
                items: Vec::new(),
                root: store.drafts_root().display().to_string(),
            });
        }
        println!("还没有候选技能（{} 不存在）", store.drafts_root().display());
        return 0;
    }
    let items = match store.list_drafts_in(filter) {
        Ok(items) => items,
        Err(err) => return fail(&format!("读候选技能失败：{err}")),
    };
    if json {
        return emit(&DraftListView {
            count: items.len(),
            items: items.iter().map(DraftView::of).collect(),
            root: store.drafts_root().display().to_string(),
        });
    }
    if items.is_empty() {
        match filter {
            Some(bucket) => println!("「{}」这一档没有候选技能", bucket.as_str()),
            None => println!("还没有候选技能——模型可以在任务里用 skill_draft 沉淀经验"),
        }
        return 0;
    }
    for item in &items {
        println!(
            "{:<28} {:>4} 天没动  {:<8} {}",
            item.name,
            item.age_days,
            item.bucket.as_str(),
            clip(&item.description, 60)
        );
        println!("    {} · {}", item.proposed_by, item.proposed_at);
    }
    println!(
        "\n{} 个候选（{}）",
        items.len(),
        store.drafts_root().display()
    );
    0
}

fn show(data_dir: &Path, json: bool, name: &str) -> i32 {
    let store = store(data_dir);
    if !SkillStore::is_valid_name(name) {
        eprintln!("技能名不合法：{name}（只允许小写字母、数字、连字符、下划线，1–64 字符）");
        return 2;
    }
    let skill = match store.read(name) {
        Ok(skill) => skill,
        Err(err) if err.code() == "not_found" => {
            eprintln!(
                "没有这个技能：{name}（在 {} 下找不到 {name}/SKILL.md）",
                store.root().display()
            );
            return 1;
        }
        Err(err) => return fail(&format!("读技能失败：{err}")),
    };
    if json {
        return emit(&SkillDetailView {
            summary: SkillView::of(&skill.summary),
            frontmatter: skill.frontmatter.clone().into_iter().collect(),
            body: skill.body.clone(),
        });
    }
    print!("{}", render_show(&skill));
    for warning in &skill.summary.warnings {
        eprintln!("warning: {warning}");
    }
    0
}

/// 人读的 `skill show`：头部两行 + 描述字数 + frontmatter + 正文。
///
/// 整块攒成一个 `String` 再打，是为了能像 `render_table` 一样在单测里逐字断言——
/// 字数那行是 0.88.0 新增的，它的两个分支（薄 / 不薄）都得钉住。
fn render_show(skill: &lumen_store::Skill) -> String {
    let mut out = format!(
        "# {}  ·  {}\n# {}\n",
        skill.summary.name,
        human_bytes(skill.summary.bytes),
        skill.summary.path.display()
    );
    out.push_str(&description_line(&skill.summary));
    out.push('\n');
    if !skill.frontmatter.is_empty() {
        out.push_str("---\n");
        for (key, value) in &skill.frontmatter {
            out.push_str(&format!("{key}: {value}\n"));
        }
        out.push_str("---\n");
    }
    out.push_str(&skill.body);
    if !skill.body.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// 描述那一行：`描述 11 字（不到 12 字，模型难判断何时该用）` / `描述 32 字`。
///
/// 数字**直接用** `SkillSummary::description_chars`，不在这里 `chars().count()`：
/// 这是「编辑器/CLI/接口不再各自数一遍」的那个约定在 CLI 侧的具体体现。薄不薄也用
/// store 算好的布尔，阈值文案里的 12 从常量取，改阈值时这句话跟着变。
fn description_line(item: &SkillSummary) -> String {
    if item.thin_description {
        format!(
            "描述 {} 字（不到 {} 字，模型难判断何时该用）",
            item.description_chars,
            lumen_store::THIN_DESCRIPTION_CHARS
        )
    } else {
        format!("描述 {} 字", item.description_chars)
    }
}

fn search(data_dir: &Path, json: bool, query: &str, limit: usize) -> i32 {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        eprintln!("要搜什么？给一个非空的词");
        return 2;
    }
    let store = store(data_dir);
    let limit = limit.clamp(1, 30);
    // 与页面、工具同一份索引：中文按字+双字切、AND 语义、目录没变就不重读正文。
    let index = lumen_store::shared_index(store.root());
    let outcome = {
        let mut guard = index.lock().unwrap_or_else(|poison| poison.into_inner());
        match guard.search(&store, query.trim(), limit) {
            Ok(outcome) => outcome,
            Err(err) => return fail(&format!("检索失败：{err}")),
        }
    };
    let scanned = outcome.scanned;
    let refreshed = outcome.refreshed;
    let partial = outcome.total > outcome.hits.len();
    if json {
        return emit(&SearchView {
            query: query.to_string(),
            total: outcome.total,
            scanned,
            refreshed,
            partial,
            count: outcome.hits.len(),
            items: outcome
                .hits
                .iter()
                .map(|hit| SearchHitView {
                    name: hit.name.clone(),
                    description: hit.description.clone(),
                    enabled: hit.enabled,
                    score: hit.score,
                    lines: hit.lines.clone(),
                })
                .collect(),
        });
    }
    if outcome.hits.is_empty() {
        println!("没有命中（扫了 {scanned} 个技能，索引重读 {refreshed} 篇）");
        return 0;
    }
    for hit in &outcome.hits {
        println!(
            "{} — {}{}",
            hit.name,
            hit.description,
            if hit.enabled { "" } else { "（已停用）" }
        );
        for line in &hit.lines {
            println!("    {line}");
        }
    }
    println!(
        "\n{} 个技能命中（扫了 {scanned} 个技能，索引重读 {refreshed} 篇{}）",
        outcome.hits.len(),
        if partial { "，只显示前几条" } else { "" }
    );
    0
}

fn count_all(store: &SkillStore) -> usize {
    store.list().map(|items| items.len()).unwrap_or(0)
}

/// 人读输出里的字节数：技能都很小，超过 1 KiB 才换算。
fn human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}

/// 按字符（不是字节）截断：中文技能文档按字节切会切出半个字。
fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn fail(message: &str) -> i32 {
    eprintln!("{message}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_counts_characters_not_bytes() {
        let text = "技能的名字必须是小写字母";
        let clipped = clip(text, 5);
        assert_eq!(clipped.chars().count(), 5);
        assert!(clipped.ends_with('…'));
        assert_eq!(clip("短", 10), "短");
    }

    #[test]
    fn draft_json_keeps_null_session_and_camel_case() {
        let item = lumen_store::DraftSummary {
            name: "demo".to_string(),
            description: "起草与润色文档，先给结构再给正文。".to_string(),
            description_chars: 17,
            thin_description: false,
            proposed_by: "session:s1".to_string(),
            proposed_at: "2026-12-03T00:00:00.000Z".to_string(),
            source_session: None,
            bytes: 512,
            updated_at: "2026-12-03T00:00:00.000Z".to_string(),
            age_days: 0,
            bucket: lumen_store::DraftBucket::Fresh,
            warnings: Vec::new(),
        };
        let text = serde_json::to_string(&DraftView::of(&item)).expect("serialize");
        // 键名与 HTTP 一致，且没有来源会话时是 `null` 而不是缺键。
        assert!(text.contains("\"thinDescription\":false"), "{text}");
        assert!(text.contains("\"sourceSession\":null"), "{text}");
        assert!(text.contains("\"bucket\":\"fresh\""), "{text}");
        assert!(text.contains("\"ageDays\":0"), "{text}");
    }

    #[test]
    fn human_bytes_switches_at_one_kib() {
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
    }

    fn gap(skill: &str, picked: i64, kind: &str) -> lumen_store::SkillUsageGap {
        lumen_store::SkillUsageGap {
            skill: skill.to_string(),
            picked,
            read: 0,
            gap: picked,
            kind: kind.to_string(),
            thin_description: false,
        }
    }

    fn summary_with(gaps: Vec<lumen_store::SkillUsageGap>) -> lumen_store::SkillUsageSummary {
        let newcomers = gaps
            .iter()
            .filter(|gap| gap.kind == lumen_store::SKILL_USAGE_KIND_NEWCOMER)
            .count() as i64;
        lumen_store::SkillUsageSummary {
            days: 7,
            since: "2026-03-01".to_string(),
            totals: lumen_store::SkillUsageTotals {
                gaps: gaps.len() as i64,
                newcomers,
                ..Default::default()
            },
            gaps,
            items: Vec::new(),
        }
    }

    /// 0.89.0：`挡掉` 是新加的最后一列——既有四列的宽度与顺序逐字节不变，
    /// `--json` 的每行与 `totals` 也带 `blocked`（camelCase，与 HTTP 同名）。
    #[test]
    fn usage_blocked_column() {
        let summary = lumen_store::SkillUsageSummary {
            days: 7,
            since: "2026-03-01".to_string(),
            items: vec![
                lumen_store::SkillUsageRow {
                    skill: "wall".to_string(),
                    picked: 1,
                    searched: 0,
                    read: 0,
                    blocked: 2,
                    unread: 1,
                    last_at: "2026-03-02T00:00:00.000Z".to_string(),
                    first_seen_at: None,
                },
                lumen_store::SkillUsageRow {
                    skill: "open".to_string(),
                    picked: 3,
                    searched: 1,
                    read: 2,
                    blocked: 0,
                    unread: 1,
                    last_at: "2026-03-02T01:00:00.000Z".to_string(),
                    first_seen_at: None,
                },
            ],
            gaps: Vec::new(),
            totals: lumen_store::SkillUsageTotals {
                picked: 4,
                searched: 1,
                read: 2,
                blocked: 2,
                skills: 2,
                ..Default::default()
            },
        };

        let table = usage_table(&summary);
        // 表头：`挡掉` 在 `未读` 之后、`最近` 之前。
        assert!(table.contains("技能"), "{table}");
        assert!(table.contains("未读"), "{table}");
        assert!(table.contains("挡掉"), "{table}");
        // 有 blocked 的那一行：技能名 / 挑中 / 检索 / 读 / 未读 / 挡掉 / 时间。
        let line = table
            .lines()
            .find(|line| line.starts_with("wall"))
            .expect("wall 该有一行");
        assert_eq!(
            line.split_whitespace().collect::<Vec<_>>(),
            vec!["wall", "1", "0", "0", "1", "2", "2026-03-02T00:00:00.000Z"],
            "挡掉是第 6 列（未读之后），数值来自 row.blocked：{line}"
        );
        // `blocked = 0` 的行照样有这一列，不能塌掉一格。
        let open = table
            .lines()
            .find(|line| line.starts_with("open"))
            .expect("open 该有一行");
        assert_eq!(
            open.split_whitespace().collect::<Vec<_>>(),
            vec!["open", "3", "1", "2", "1", "0", "2026-03-02T01:00:00.000Z"],
            "{open}"
        );

        // `--json`：每行与 totals 都带 `blocked`。
        let row = serde_json::to_value(UsageRowView {
            skill: "wall".to_string(),
            picked: 1,
            searched: 0,
            read: 0,
            blocked: 2,
            unread: 1,
            last_at: "2026-03-02T00:00:00.000Z".to_string(),
            first_seen_at: None,
        })
        .expect("序列化行");
        assert_eq!(row["blocked"], serde_json::json!(2), "{row}");
        let totals = serde_json::to_value(UsageTotalsView {
            picked: 4,
            searched: 1,
            read: 2,
            blocked: 2,
            skills: 2,
            gaps: 0,
            newcomers: 0,
            thin_gaps: 0,
        })
        .expect("序列化 totals");
        assert_eq!(totals["blocked"], serde_json::json!(2), "{totals}");
    }

    #[test]
    fn gap_line_splits_newcomers_from_stale() {
        let line = gap_line(&summary_with(vec![
            gap("gap-stale", 3, lumen_store::SKILL_USAGE_KIND_STALE),
            gap("gap-new", 1, lumen_store::SKILL_USAGE_KIND_NEWCOMER),
        ]));
        assert_eq!(
            line,
            "新来的 1 个（窗口内才出现，还没轮到）：gap-new(1)\n一直被跳过的 1 个：gap-stale(3)"
                .to_string()
        );
    }

    #[test]
    fn gap_line_lists_at_most_three_per_segment() {
        let gaps = (0..5)
            .map(|index| {
                gap(
                    &format!("s-{index}"),
                    1,
                    lumen_store::SKILL_USAGE_KIND_STALE,
                )
            })
            .collect();
        let line = gap_line(&summary_with(gaps));
        assert_eq!(line, "一直被跳过的 5 个：s-0(1)、s-1(1)、s-2(1)…");
    }

    #[test]
    fn gap_line_keeps_old_sentence_when_no_gaps() {
        assert_eq!(
            gap_line(&summary_with(Vec::new())),
            "没有被挑中却没读过的技能"
        );
    }

    /// 每个用例一个临时数据目录，`Drop` 时删掉。
    ///
    /// 与 `instance` 的测试同一个形状：本 crate 没有 `tempfile` 依赖，为一个夹具引
    /// 一个新依赖不值得；名字里带 pid + 纳秒，并行跑也不会撞。
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            let path = std::env::temp_dir().join(format!(
                "lumen-skill-cli-{}-{tag}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn store(&self) -> SkillStore {
            SkillStore::new(self.path.join("skills"))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// 真落一个 `SKILL.md`：走 `SkillStore::save`（与 HTTP / 工具同一条写路径），
    /// 这样 `thin_description` 是 store 算出来的，不在测试里手写那个布尔。
    fn seed(store: &SkillStore, name: &str, description: &str) -> SkillSummary {
        let text = format!(
            "---\nname: {name}\ndescription: \"{description}\"\nenabled: true\n---\n\n## 步骤\n1. 读一遍。\n"
        );
        store.save(name, &text).expect("save skill").summary
    }

    #[test]
    fn thin_skills_get_a_tilde_in_the_table() {
        let dir = TempDir::new("tilde");
        let store = dir.store();
        // 32 字（不薄）与 4 字（薄）：阈值是 12 个字符，中文按 1 算。
        seed(
            &store,
            "release-notes",
            "把一次发布整理成给人看的变更摘要，写清影响面、验证步骤与回滚方式",
        );
        seed(&store, "doc-draft", "起草文档");
        let items = store.list().expect("list");
        let table = render_table(&items, items.len(), store.root(), false);

        assert!(table.contains("doc-draft~"), "{table}");
        assert!(table.contains("release-notes "), "{table}");
        // 只有薄的那个带 `~`：不薄的后面是补白的空格，不能跟 `~`。
        assert!(!table.contains("release-notes~"), "{table}");
        assert!(
            table.contains("1 个技能的描述不到 12 个字（model 难以判断何时该用）：doc-draft"),
            "{table}"
        );
    }

    #[test]
    fn thin_count_only_counts_this_page() {
        // 名字升序就是分页顺序：前两条落在 `--limit 2` 的第一页。
        let dir = TempDir::new("page");
        let store = dir.store();
        for name in ["a-thin", "b-thin", "c-thin"] {
            seed(&store, name, "太短");
        }
        seed(
            &store,
            "d-long",
            "把季度目标拆成可交付的里程碑，标明负责人与验收口径",
        );
        let items = store.list().expect("list");

        // 「本页」口径：`--limit 2` 的第一页两条都是薄的 → thinCount == 2。
        let page = page_of(&items, Some(2), 0);
        assert_eq!(page.len(), 2);
        assert_eq!(
            page.iter().filter(|item| item.thin_description).count(),
            2,
            "本页两条都是薄描述"
        );
        // 全库 3 条薄的：thinCount 不按全库算——那是体检项 skills.thin-description 的口径。
        assert_eq!(items.iter().filter(|item| item.thin_description).count(), 3);
        // 第二页（跳 2 取 2）：1 薄 + 1 不薄，说明它确实是「本页」而不是「全库」。
        let second = page_of(&items, Some(2), 2);
        assert_eq!(second.len(), 2);
        assert_eq!(
            second.iter().filter(|item| item.thin_description).count(),
            1
        );
    }

    #[test]
    fn json_view_carries_thin_flag() {
        let dir = TempDir::new("json");
        let store = dir.store();
        seed(&store, "doc-draft", "起草文档");
        seed(
            &store,
            "release-notes",
            "把一次发布整理成给人看的变更摘要，写清影响面与回滚方式",
        );
        let items = store.list().expect("list");
        let page = page_of(&items, None, 0);
        let text = serde_json::to_string(&SkillListView {
            count: page.len(),
            thin_count: page.iter().filter(|item| item.thin_description).count(),
            items: page.iter().map(SkillView::of).collect(),
            root: store.root().display().to_string(),
        })
        .expect("serialize");

        // 字段名与 `GET /api/skills` 完全一致：顶层 `thinCount`、每项 `thinDescription`。
        assert!(text.contains("\"thinCount\":1"), "{text}");
        assert!(text.contains("\"thinDescription\":true"), "{text}");
        assert!(text.contains("\"thinDescription\":false"), "{text}");
        assert!(!text.contains("thin_description"), "{text}");
        // 0.88.0：字数与布尔成对出现，字段名同样是 camelCase。
        assert!(text.contains("\"descriptionChars\":4"), "{text}");
        assert!(text.contains("\"descriptionChars\":27"), "{text}");
    }

    /// 人读的 `skill show` 多一行描述字数：薄的一支带注解，不薄的一支只有数字。
    ///
    /// 断言的是渲染出来的**整块输出**（`render_show`），不是 helper 的返回值——
    /// 这一行必须真的出现在 `skill show` 打给人看的那份文本里。
    #[test]
    fn show_prints_description_length() {
        let dir = TempDir::new("show");
        let store = dir.store();
        // 11 字（薄）与 32 字（不薄）：阈值两侧各一条。
        seed(&store, "short-smoke", "一二三四五六七八九十一");
        seed(
            &store,
            "release-notes",
            "把一次发布整理成给人看的变更摘要，写清影响面、验证步骤与回滚方式",
        );

        let thin = render_show(&store.read("short-smoke").expect("read"));
        assert!(
            thin.contains("描述 11 字（不到 12 字，模型难判断何时该用）"),
            "{thin}"
        );

        let full = render_show(&store.read("release-notes").expect("read"));
        assert!(full.contains("描述 32 字\n"), "{full}");
        assert!(
            !full.contains("模型难判断"),
            "够长的那支不带注解，只有数字：{full}"
        );

        // `--json` 也带同一个字数（与 HTTP 同名字段），不在 CLI 里另数一遍。
        let text = serde_json::to_string(&SkillDetailView {
            summary: SkillView::of(&store.read("short-smoke").expect("read").summary),
            frontmatter: Default::default(),
            body: String::new(),
        })
        .expect("serialize");
        assert!(text.contains("\"descriptionChars\":11"), "{text}");
        assert!(text.contains("\"thinDescription\":true"), "{text}");
    }

    /// 造一个「连描述都没有」的技能：frontmatter 不写 `description`、正文也空，
    /// `assemble` 的兜底（拿首行当描述）同样得到空串——正是「该补那句话」的那种条目。
    fn seed_bare(store: &SkillStore, name: &str) {
        store
            .save(name, &format!("---\nname: {name}\nenabled: true\n---\n"))
            .expect("save bare skill");
    }

    /// 0.92.0 `skill idle`：一行总数、每行 `名字  描述`（空描述画「（无描述）」）、
    /// 末尾一句「怎么办」。断言的是渲染出来的整块文本——那才是终端里看见的东西。
    #[test]
    fn idle_prints_names_and_hint() {
        let dir = TempDir::new("idle-print");
        let store = dir.store();
        seed(
            &store,
            "release-notes",
            "把一次发布整理成给人看的变更摘要，写清影响面与回滚方式",
        );
        seed_bare(&store, "zz-bare");
        let items = store.list().expect("list");
        // 没有台账（新目录里没有 lumen.db）→ 一个都没露过面，两个都在名单里。
        let library: Vec<String> = items.iter().map(|item| item.name.clone()).collect();
        let idle = lumen_store::idle_skills(&library, &[]);
        assert_eq!(
            idle,
            vec!["release-notes".to_string(), "zz-bare".to_string()],
            "库全量 − 空集合 = 全量，且名字升序"
        );

        let text = render_idle(7, &idle_entries(&items, &idle));
        assert!(text.contains("最近 7 天没被看见的 2 个技能"), "{text}");
        assert!(
            text.contains("release-notes  把一次发布整理成给人看的变更摘要，写清影响面与回滚方式"),
            "描述原样给、不截断：{text}"
        );
        assert!(text.contains("zz-bare  （无描述）"), "{text}");
        assert!(
            text.contains("补一句「什么时候该用」并加进会话/预设白名单，或删掉它。"),
            "末尾要有「怎么办」：{text}"
        );

        // 一个都不冷时不再列名字：只留一句「都看过」。
        assert_eq!(
            render_idle(7, &[]),
            "最近 7 天每个技能都被看见过\n".to_string()
        );
    }

    /// `--json` 的形状：`{days, since, idle:[{name, description}], total}`。
    ///
    /// 键名与体检 facts / HTTP 同一套 camelCase；空描述是空串（不是 `null`，也不是
    /// 中文占位符——那会逼调用方按字符串判断「有没有写描述」）。
    #[test]
    fn idle_json_is_camel_case() {
        let view = IdleView {
            days: 7,
            since: "2026-03-01".to_string(),
            total: 2,
            idle: vec![
                IdleEntryView {
                    name: "doc-draft".to_string(),
                    description: "起草与润色文档，先给结构再给正文。".to_string(),
                },
                IdleEntryView {
                    name: "zz-bare".to_string(),
                    description: String::new(),
                },
            ],
        };
        let text = serde_json::to_string(&view).expect("serialize");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse");
        assert_eq!(value["days"], serde_json::json!(7), "{text}");
        assert_eq!(value["since"], serde_json::json!("2026-03-01"), "{text}");
        assert_eq!(value["total"], serde_json::json!(2), "{text}");
        assert_eq!(
            value["idle"][0]["name"],
            serde_json::json!("doc-draft"),
            "{text}"
        );
        assert_eq!(
            value["idle"][0]["description"],
            serde_json::json!("起草与润色文档，先给结构再给正文。"),
            "{text}"
        );
        assert_eq!(
            value["idle"][1]["description"],
            serde_json::json!(""),
            "{text}"
        );
        // 序列化出来的顺序就是文档里写的顺序：days / since / idle / total。
        assert!(
            text.starts_with("{\"days\":7,\"since\":\"2026-03-01\",\"idle\":["),
            "{text}"
        );
        assert!(text.ends_with("],\"total\":2}"), "{text}");
        // 顶层只有这四个键（`idle` 里只有 name / description），没有 snake_case 漏出来。
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["days", "idle", "since", "total"], "{text}");
        assert!(!text.contains("descriptionChars"), "{text}");
    }

    /// `--days` 的口径与 `usage --days` 完全一致：1–365，越界是参数错误（2），
    /// 且在碰文件系统之前就返回。
    #[test]
    fn idle_days_out_of_range_exits_2() {
        let dir = TempDir::new("idle-days");
        assert_eq!(idle(&dir.path, false, 0), 2, "0 天不是窗口");
        assert_eq!(idle(&dir.path, true, 366), 2, "366 超出上限");
        // 边界 365 合法；目录里还没有技能库，于是「还没有技能库」→ 0（且不 mkdir）。
        assert_eq!(idle(&dir.path, true, 365), 0);
        assert!(
            !dir.path.join("skills").exists(),
            "只读命令不该顺手建技能库：{}",
            dir.path.display()
        );
    }
}
