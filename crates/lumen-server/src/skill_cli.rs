//! `lumen skill`：只读地看一眼磁盘上的技能库与候选技能。
//!
//! 为什么要有它：技能是**给人 review 的文本**，而 review 常常发生在终端里（改完提交前
//! 先 `git diff`，或者一台机器上根本没有浏览器）。HTTP 有 `/api/skills`，但让它把
//! 服务跑起来、再带上 token 才算能看到一份清单，是不必要的门槛。
//!
//! 三条边界，与 `plugin_cli` 一致：
//!
//! 1. **只读**：`list` / `show` / `search` / `drafts` / `usage` 一个字节都不写。建、改、删、采纳都留在 HTTP 与
//!    `/skills` 页——写入路径需要 review 与二次确认，不该在脚本里一行带过。
//! 2. **不建目录**：`SkillStore::ensure()` 只在写路径调用；这里根目录不存在就报「还没有
//!    技能库」，而不是顺手 `mkdir` 一个空库。
//! 3. **退出码只有三种**：`0` 正常（含「没有技能」）、`1` 运行期失败（目录读不了、
//!    JSON 序列化失败）、`2` 参数错误（`--json` 与人读表格没有冲突，这一条主要是
//!    `search` 的空查询）。
//!
//! `--json` 打的是与 HTTP 同一份字段名（camelCase），方便 `jq` 直接接。

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use lumen_core::config::AppConfig;
use lumen_store::{DraftBucket, SkillStore};

/// 输出格式开关：每个子命令都能带 `--json`，写在子命令之后（`lumen skill list --json`）。
#[derive(Debug, Default, Args)]
pub struct Output {
    /// 输出原始 JSON（字段名与 `GET /api/skills` 一致）
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum SkillAction {
    /// 列出技能库里的技能
    List {
        /// 只看名字或说明里含这个词的技能（大小写不敏感）
        #[arg(long, value_name = "TEXT")]
        query: Option<String>,
        /// 只列启用中的技能
        #[arg(long)]
        enabled_only: bool,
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
            out,
        } => list(&data_dir, out.json, query.as_deref(), enabled_only),
        SkillAction::Show { name, out } => show(&data_dir, out.json, &name),
        SkillAction::Drafts { bucket, out } => drafts(&data_dir, out.json, bucket.as_deref()),
        SkillAction::Search { query, limit, out } => search(&data_dir, out.json, &query, limit),
        SkillAction::Usage { days, out } => usage(&data_dir, out.json, days),
    }
}

fn store(data_dir: &Path) -> SkillStore {
    SkillStore::new(data_dir.join("skills"))
}

/// 使用台账：唯一会开库的只读命令。
///
/// 台账由程序写（提示词挑中 / 检索命中 / `skill_read`），所以这里没有写入口——
/// 手工补一条计数只会让「这个技能到底有没有被用上」这件事失去意义。
fn usage(data_dir: &Path, json: bool, days: i64) -> i32 {
    if !(1..=365).contains(&days) {
        eprintln!("--days 必须是 1–365 的整数（收到：{days}）");
        return 2;
    }
    // 库不存在时按「还没有台账」处理，不建库：新机器上 `lumen skill usage` 不该
    // 顺手创建一个空的 lumen.db。
    let db_path = data_dir.join("lumen.db");
    if !db_path.is_file() {
        if json {
            println!(
                "{{\"days\":{days},\"since\":\"\",\"items\":[],\"gaps\":[],\"totals\":{{\"picked\":0,\"searched\":0,\"read\":0,\"skills\":0,\"gaps\":0,\"newcomers\":0}}}}"
            );
        } else {
            println!(
                "还没有台账（{} 不存在；服务跑过一轮之后才会有）",
                db_path.display()
            );
        }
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
    let summary = match runtime.block_on(store.skill_usage(days)) {
        Ok(summary) => summary,
        Err(err) => return fail(&format!("读台账失败：{err}")),
    };
    if json {
        let items: Vec<String> = summary
            .items
            .iter()
            .map(|row| {
                // 没有首见登记就是 `null`（升级前的老库、或还没进过候选清单的技能）。
                let first_seen = row
                    .first_seen_at
                    .as_deref()
                    .map_or_else(|| "null".to_string(), json_str);
                format!(
                    "{{\"skill\":{},\"picked\":{},\"searched\":{},\"read\":{},\"unread\":{},\"lastAt\":{},\"firstSeenAt\":{}}}",
                    json_str(&row.skill),
                    row.picked,
                    row.searched,
                    row.read,
                    row.unread,
                    json_str(&row.last_at),
                    first_seen
                )
            })
            .collect();
        // 复盘名单与 HTTP 同形：{skill, picked, read, gap, kind}，最多 20 条。
        let gaps: Vec<String> = summary
            .gaps
            .iter()
            .map(|gap| {
                format!(
                    "{{\"skill\":{},\"picked\":{},\"read\":{},\"gap\":{},\"kind\":{}}}",
                    json_str(&gap.skill),
                    gap.picked,
                    gap.read,
                    gap.gap,
                    json_str(&gap.kind)
                )
            })
            .collect();
        println!(
            "{{\"days\":{},\"since\":{},\"items\":[{}],\"gaps\":[{}],\"totals\":{{\"picked\":{},\"searched\":{},\"read\":{},\"skills\":{},\"gaps\":{},\"newcomers\":{}}}}}",
            summary.days,
            json_str(&summary.since),
            items.join(","),
            gaps.join(","),
            summary.totals.picked,
            summary.totals.searched,
            summary.totals.read,
            summary.totals.skills,
            summary.totals.gaps,
            summary.totals.newcomers
        );
        return 0;
    }
    if summary.items.is_empty() {
        println!(
            "最近 {} 天（{} 起）没有任何技能被用上",
            summary.days, summary.since
        );
        return 0;
    }
    println!(
        "{:<28} {:>4} {:>6} {:>4} {:>4}  最近",
        "技能", "挑中", "检索", "读", "未读"
    );
    for row in &summary.items {
        println!(
            "{:<28} {:>4} {:>6} {:>4} {:>4}  {}",
            row.skill, row.picked, row.searched, row.read, row.unread, row.last_at
        );
    }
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

fn list(data_dir: &Path, json: bool, query: Option<&str>, enabled_only: bool) -> i32 {
    let store = store(data_dir);
    if !store.root().is_dir() {
        // 没有库不是错误：新装、或用 `--data-dir` 指错了地方，都要能一眼看出来。
        if json {
            println!(
                "{{\"count\":0,\"items\":[],\"root\":{}}}",
                json_str(&store.root().display().to_string())
            );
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
    if json {
        let body: Vec<String> = items.iter().map(summary_json).collect();
        println!(
            "{{\"count\":{},\"items\":[{}],\"root\":{}}}",
            items.len(),
            body.join(","),
            json_str(&store.root().display().to_string())
        );
        return 0;
    }
    if items.is_empty() {
        println!("没有匹配的技能（库里有 {} 个）", count_all(&store));
        return 0;
    }
    for item in &items {
        let flag = if item.enabled { " " } else { "停" };
        println!(
            "{flag} {:<28} {}  {}",
            item.name,
            human_bytes(item.bytes),
            item.description
        );
        for warning in &item.warnings {
            println!("    ! {warning}");
        }
    }
    println!("\n{} 个技能（{}）", items.len(), store.root().display());
    0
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
            println!(
                "{{\"count\":0,\"items\":[],\"root\":{}}}",
                json_str(&store.drafts_root().display().to_string())
            );
        } else {
            println!("还没有候选技能（{} 不存在）", store.drafts_root().display());
        }
        return 0;
    }
    let items = match store.list_drafts_in(filter) {
        Ok(items) => items,
        Err(err) => return fail(&format!("读候选技能失败：{err}")),
    };
    if json {
        let body: Vec<String> = items.iter().map(draft_json).collect();
        println!(
            "{{\"count\":{},\"items\":[{}],\"root\":{}}}",
            items.len(),
            body.join(","),
            json_str(&store.drafts_root().display().to_string())
        );
        return 0;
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
        let values: Vec<String> = skill
            .frontmatter
            .iter()
            .map(|(key, value)| format!("{}:{}", json_str(key), json_str(value)))
            .collect();
        println!(
            "{{\"summary\":{},\"frontmatter\":{{{}}},\"body\":{}}}",
            summary_json(&skill.summary),
            values.join(","),
            json_str(&skill.body)
        );
        return 0;
    }
    println!(
        "# {}  ·  {}",
        skill.summary.name,
        human_bytes(skill.summary.bytes)
    );
    println!("# {}", skill.summary.path.display());
    if !skill.frontmatter.is_empty() {
        println!("---");
        for (key, value) in &skill.frontmatter {
            println!("{key}: {value}");
        }
        println!("---");
    }
    print!("{}", skill.body);
    if !skill.body.ends_with('\n') {
        println!();
    }
    for warning in &skill.summary.warnings {
        eprintln!("warning: {warning}");
    }
    0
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
        let body: Vec<String> = outcome
            .hits
            .iter()
            .map(|hit| {
                let lines: Vec<String> = hit.lines.iter().map(|line| json_str(line)).collect();
                format!(
                    "{{\"name\":{},\"description\":{},\"enabled\":{},\"score\":{},\"lines\":[{}]}}",
                    json_str(&hit.name),
                    json_str(&hit.description),
                    hit.enabled,
                    hit.score,
                    lines.join(",")
                )
            })
            .collect();
        println!(
            "{{\"query\":{},\"total\":{},\"scanned\":{},\"refreshed\":{},\"partial\":{},\"count\":{},\"items\":[{}]}}",
            json_str(query),
            outcome.total,
            scanned,
            refreshed,
            partial,
            outcome.hits.len(),
            body.join(",")
        );
        return 0;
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

fn summary_json(item: &lumen_store::SkillSummary) -> String {
    let warnings: Vec<String> = item.warnings.iter().map(|text| json_str(text)).collect();
    format!(
        "{{\"name\":{},\"description\":{},\"enabled\":{},\"thinDescription\":{},\"path\":{},\"bytes\":{},\"updatedAt\":{},\"warnings\":[{}]}}",
        json_str(&item.name),
        json_str(&item.description),
        item.enabled,
        item.thin_description,
        json_str(&item.path.display().to_string()),
        item.bytes,
        json_str(&item.updated_at),
        warnings.join(",")
    )
}

fn draft_json(item: &lumen_store::DraftSummary) -> String {
    let warnings: Vec<String> = item.warnings.iter().map(|text| json_str(text)).collect();
    let session = match &item.source_session {
        Some(id) => json_str(id),
        None => "null".to_string(),
    };
    format!(
        "{{\"name\":{},\"description\":{},\"thinDescription\":{},\"proposedBy\":{},\"proposedAt\":{},\"sourceSession\":{},\"bytes\":{},\"updatedAt\":{},\"ageDays\":{},\"bucket\":{},\"warnings\":[{}]}}",
        json_str(&item.name),
        json_str(&item.description),
        item.thin_description,
        json_str(&item.proposed_by),
        json_str(&item.proposed_at),
        session,
        item.bytes,
        json_str(&item.updated_at),
        item.age_days,
        json_str(item.bucket.as_str()),
        warnings.join(",")
    )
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

/// 极简 JSON 字符串转义：本仓不引 `serde_json` 到这个只读命令里也够用。
fn json_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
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
    fn json_strings_escape_quotes_and_newlines() {
        assert_eq!(json_str("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_str("a\nb"), "\"a\\nb\"");
        assert_eq!(json_str("中文"), "\"中文\"");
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
}
