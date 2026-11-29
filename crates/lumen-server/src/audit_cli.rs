//! `lumen audit` 子命令：只读打印统一审批日志（`approval_events`）。
//!
//! 与 `GET /api/audit/page` 同源同字段：`--kind` 只接受 `tool` / `plugin`，
//! `--limit` 默认 50、上限 500，倒序（最新在前）。时间按库里的 ISO-8601 UTC 原样打印，
//! 不做本地时区换算——脚本里按字符串前缀筛日期更省事。
//!
//! 0.37.0 起接口有游标分页，CLI 也补齐三件事：
//!
//! - `--cursor <id>`：从上一页最后一条之后继续；
//! - `--all`：按 100 条一页自动翻到底（与 `--limit` 互斥，退出码 2）；
//! - `--total`：只数条数，不打明细。
//!
//! 列表走 `Store::list_audit_page`，所以 CLI 与服务端共用一套游标语义
//! （`id < cursor`、`total` 不随游标缩小），不需要在这里拼 SQL。
//!
//! `--summary` 改打聚合视图（按对象 / 按天 / 合计），与
//! `GET /api/audit/summary` 同源；`--days` 只缩按天窗口（默认 14、上限 90）。
//!
//! 审计不可改：这个子命令没有写路径，服务端也没有删除/修改接口。

use std::path::PathBuf;

use clap::Args;
use lumen_core::config::AppConfig;
use lumen_core::models::ApprovalEvent;
use lumen_store::audit::{normalize_since, AuditMetaView};
use lumen_store::{
    AuditFilter, AuditRollup, Store, AUDIT_RETAIN, AUDIT_ROLLUP_DAYS, AUDIT_ROLLUP_DAYS_MAX,
};

/// `lumen audit` 的参数（由 `main.rs` 的 `Command::Audit` 传入）。
///
/// 解析规则写在这里而不是 `main.rs`：子命令的帮助文本、默认值与校验都集中一处，
/// 单元测试也不必先拼一条完整的 `lumen` 命令行。
#[derive(Debug, Args)]
pub struct AuditCli {
    /// 只看某一类：tool / plugin
    #[arg(long, value_name = "KIND")]
    pub kind: Option<String>,
    /// 只看某个动作：allow / deny / always / grant / revoke / auto
    #[arg(long, value_name = "ACTION")]
    pub action: Option<String>,
    /// 只看某个对象：工具名，或 <pluginId>:<capability>
    #[arg(long, value_name = "SUBJECT")]
    pub subject: Option<String>,
    /// 时间下界：RFC3339 或 YYYY-MM-DD（按 UTC 字符串比较）
    #[arg(long, value_name = "SINCE")]
    pub since: Option<String>,
    /// 最多显示多少条（默认 50，上限 500；与 --all 互斥）
    #[arg(long, value_name = "N")]
    pub limit: Option<i64>,
    /// 从这一页继续：上一页最后一条的 id（取自 nextCursor）
    #[arg(long, value_name = "ID")]
    pub cursor: Option<i64>,
    /// 自动按 100 条一页翻到底（与 --limit 互斥）
    #[arg(long)]
    pub all: bool,
    /// 只打印总数，不打印明细
    #[arg(long)]
    pub total: bool,
    /// 输出 JSON（每项含 metaView 与 sessionTitle）
    #[arg(long)]
    pub json: bool,
    /// 聚合视图：按对象 / 按天 / 合计（对应 GET /api/audit/summary）
    #[arg(long)]
    pub summary: bool,
    /// 聚合视图的按天窗口（默认 14，上限 90）
    #[arg(long, default_value_t = 14)]
    pub days: i64,
}

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;
/// `--all` 每页取多少条：与 `GET /api/audit/page` 的默认 `limit` 一致。
const ALL_PAGE_SIZE: i64 = 100;
/// 用法错误的退出码：与 clap 自己的参数错误一致（2 = 命令行用错了）。
const EXIT_USAGE: i32 = 2;
/// 会话标题最多显示多少字符（与 `/audit` 页面的表格列一致）。
const SESSION_TITLE_CHARS: usize = 24;
/// 没有标题时回落 `sessionId` 的前多少位。
const SESSION_ID_CHARS: usize = 12;

/// 校验并收敛后的参数：类型比 [`AuditCli`] 更窄（`since` 已归一化、`limit` 已夹好）。
#[derive(Debug)]
struct Resolved {
    kind: Option<String>,
    action: Option<String>,
    subject: Option<String>,
    since: Option<String>,
    limit: i64,
    cursor: Option<i64>,
    all: bool,
    total: bool,
    json: bool,
    summary: bool,
    days: i64,
}

pub fn run(args: AuditCli, data_dir: Option<PathBuf>) -> i32 {
    let resolved = match resolve(&args) {
        Ok(resolved) => resolved,
        Err(message) => {
            // 用法错误只打一行说明：退出码 2，脚本据此区分「参数写错」与「读库失败」。
            eprintln!("✗ {message}");
            return EXIT_USAGE;
        }
    };
    match run_inner(&resolved, data_dir) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("✗ 读取审批日志失败：{err}");
            1
        }
    }
}

fn run_inner(resolved: &Resolved, data_dir: Option<PathBuf>) -> lumen_core::Result<()> {
    let config = AppConfig::resolve(data_dir, None)?;
    let store = Store::open(config.db_path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| lumen_core::Error::internal(format!("创建运行时失败：{err}")))?;

    if resolved.summary {
        let filter = filter_of(resolved);
        let rollup = runtime.block_on(store.audit_rollup(filter))?;
        if resolved.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&rollup)
                    .map_err(|err| lumen_core::Error::internal(format!("序列化失败：{err}")))?
            );
        } else {
            print_rollup(&rollup);
        }
        return Ok(());
    }

    if resolved.total {
        // 只要总数：`total` 不随 limit / cursor 缩小，取一页就够。
        let mut filter = filter_of(resolved);
        filter.limit = 1;
        filter.cursor = None;
        let page = runtime.block_on(store.list_audit_page(filter))?;
        if resolved.json {
            println!("{}", serde_json::json!({ "total": page.total }));
        } else {
            println!("共 {} 条", page.total);
        }
        return Ok(());
    }

    if resolved.all {
        return print_all(&runtime, &store, resolved);
    }
    print_page(&runtime, &store, resolved)
}

/// 把 CLI 过滤条件映射到 [`AuditFilter`]：`kind` / `action` / `subject` / `since`
/// 一个都不能漏，否则「翻页之后过滤条件丢了」会比没有分页更难查。
fn filter_of(resolved: &Resolved) -> AuditFilter {
    let mut filter = AuditFilter::new(resolved.limit);
    filter.kind = resolved.kind.clone();
    filter.action = resolved.action.clone();
    filter.subject = resolved.subject.clone();
    filter.since = resolved.since.clone();
    filter.cursor = resolved.cursor;
    filter.days = resolved.days;
    filter
}

/// 单页：打明细 + 「本页 N 条 · 共 M 条」+ 下一页提示。
fn print_page(
    runtime: &tokio::runtime::Runtime,
    store: &Store,
    resolved: &Resolved,
) -> lumen_core::Result<()> {
    let page = runtime.block_on(store.list_audit_page(filter_of(resolved)))?;

    if resolved.json {
        let mut items = Vec::with_capacity(page.items.len());
        for event in &page.items {
            items.push(item_json(event)?);
        }
        print_json(&items)?;
    } else {
        for event in &page.items {
            println!("{}", human_line(event));
        }
    }

    if page.total == 0 && page.items.is_empty() {
        emit(resolved, "还没有记录：工具审批与插件授权会出现在这里。");
        return Ok(());
    }
    emit(
        resolved,
        &format!("本页 {} 条 · 共 {} 条", page.items.len(), page.total),
    );
    match page.next_cursor {
        Some(next) => emit(
            resolved,
            &format!("下一页：{}", next_page_command(next, resolved)),
        ),
        None => emit(resolved, "已经是最后一页"),
    }
    Ok(())
}

/// `--all`：按 [`ALL_PAGE_SIZE`] 一页页翻到底，边翻边打，最后报「共 N 条（M 页）」。
///
/// 翻页只认 `next_cursor`，不自己算 id；`AUDIT_RETAIN` 是账本上限，
/// 拿它当循环兜底，游标实现万一不前进也不会卡死。
fn print_all(
    runtime: &tokio::runtime::Runtime,
    store: &Store,
    resolved: &Resolved,
) -> lumen_core::Result<()> {
    let mut cursor = resolved.cursor;
    let mut pages = 0usize;
    let mut printed = 0usize;
    let mut json_items = Vec::new();

    // 翻到底的条件：没有 `nextCursor`，或者已经拿到账本上限 `AUDIT_RETAIN` 条
    // （后者同时兜住「游标实现万一不前进」的死循环）。
    let total = loop {
        let mut filter = filter_of(resolved);
        filter.limit = ALL_PAGE_SIZE;
        filter.cursor = cursor;
        let page = runtime.block_on(store.list_audit_page(filter))?;
        pages += 1;
        printed += page.items.len();
        if resolved.json {
            for event in &page.items {
                json_items.push(item_json(event)?);
            }
        } else {
            for event in &page.items {
                println!("{}", human_line(event));
            }
        }
        match page.next_cursor {
            Some(next) if (printed as i64) < AUDIT_RETAIN => cursor = Some(next),
            _ => break page.total,
        }
    };

    if resolved.json {
        print_json(&json_items)?;
    }
    let pages = if total == 0 { 0 } else { pages };
    emit(resolved, &format!("共 {total} 条（{pages} 页）"));
    Ok(())
}

/// 汇总行 / 提示行走哪条流：人读走 stdout，`--json` 走 stderr，
/// 否则一行中文会把 `lumen audit --json | jq` 打坏。
fn emit(resolved: &Resolved, line: &str) {
    if resolved.json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// 下一页的完整命令：带上本次的过滤条件（`--limit` 只在非默认时才带），
/// 复制粘贴即可看到同一视角的下一页。
fn next_page_command(next: i64, resolved: &Resolved) -> String {
    let mut command = format!("lumen audit --cursor {next}");
    if resolved.limit != DEFAULT_LIMIT {
        command.push_str(&format!(" --limit {}", resolved.limit));
    }
    if let Some(kind) = resolved.kind.as_deref() {
        command.push_str(&format!(" --kind {kind}"));
    }
    if let Some(action) = resolved.action.as_deref() {
        command.push_str(&format!(" --action {action}"));
    }
    if let Some(subject) = resolved.subject.as_deref() {
        command.push_str(&format!(" --subject {}", shell_arg(subject)));
    }
    if let Some(since) = resolved.since.as_deref() {
        command.push_str(&format!(" --since {since}"));
    }
    command
}

/// 只给带空格的参数加引号：`hello:kv` 原样，`a b` 变成 `'a b'`。
fn shell_arg(value: &str) -> String {
    if value.chars().any(char::is_whitespace) {
        format!("'{value}'")
    } else {
        value.to_string()
    }
}

/// 派生 JSON 项：`ApprovalEvent` 原样平铺，再加只读的 `metaView`
/// （与 `GET /api/audit` 的 `AuditItem` 同形），不挑字段。
fn item_json(event: &ApprovalEvent) -> lumen_core::Result<serde_json::Value> {
    let mut value = serde_json::to_value(event)
        .map_err(|err| lumen_core::Error::internal(format!("序列化失败：{err}")))?;
    let meta_view = AuditMetaView::from_meta(event.meta.as_deref());
    let meta_view = serde_json::to_value(&meta_view)
        .map_err(|err| lumen_core::Error::internal(format!("序列化失败：{err}")))?;
    if let Some(object) = value.as_object_mut() {
        object.insert("metaView".to_string(), meta_view);
    }
    Ok(value)
}

fn print_json(items: &[serde_json::Value]) -> lumen_core::Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(items)
            .map_err(|err| lumen_core::Error::internal(format!("序列化失败：{err}")))?
    );
    Ok(())
}

/// 聚合视图的人读格式：三行合计，然后按对象（最多 10 条）。
fn print_rollup(rollup: &AuditRollup) {
    let totals = &rollup.totals;
    println!(
        "合计 {} 条 · 允许 {} / 拒绝 {} / 总是允许 {} / 授权 {} / 撤销 {} / 默认授予 {}",
        totals.total,
        totals.allow,
        totals.deny,
        totals.always,
        totals.grant,
        totals.revoke,
        totals.auto,
    );
    println!(
        "时间 {} → {}",
        totals.first_at.as_deref().unwrap_or("-"),
        totals.last_at.as_deref().unwrap_or("-"),
    );
    let window: i64 = rollup.by_day.iter().map(|day| day.count).sum();
    let denied: i64 = rollup.by_day.iter().map(|day| day.deny).sum();
    println!(
        "最近 {} 天 {} 条 · 拒绝 {}",
        rollup.by_day.len(),
        window,
        denied,
    );
    if rollup.by_subject.is_empty() {
        return;
    }
    println!();
    for bucket in rollup.by_subject.iter().take(10) {
        let total =
            bucket.allow + bucket.deny + bucket.always + bucket.grant + bucket.revoke + bucket.auto;
        println!(
            "{} ×{}  允许 {} / 拒绝 {} / 总是允许 {} / 授权 {} / 撤销 {} / 默认授予 {} · 最后 {}",
            bucket.subject,
            total,
            bucket.allow,
            bucket.deny,
            bucket.always,
            bucket.grant,
            bucket.revoke,
            bucket.auto,
            bucket.last_at,
        );
    }
    if rollup.by_subject.len() > 10 {
        println!(
            "… 另有 {} 个对象，用 --json 看全部（最多 100 个）",
            rollup.by_subject.len() - 10,
        );
    }
}

/// 人读格式：`时间 · 类型 · 对象 · 动作 · 会话 … · 摘要 … · 备注 …`。
fn human_line(event: &ApprovalEvent) -> String {
    let kind = match event.kind.as_str() {
        "tool" => "工具",
        "plugin" => "插件",
        other => other,
    };
    let action = match event.action.as_str() {
        "allow" => "允许一次",
        "deny" => "拒绝",
        "always" => "总是允许",
        "grant" => "授权",
        "revoke" => "撤销",
        "auto" => "默认授予",
        other => other,
    };
    let note = event.note.as_deref().unwrap_or("-");
    format!(
        "{} · {} · {} · {} · 会话 {} · 摘要 {} · 备注 {}",
        event.at,
        kind,
        event.subject,
        action,
        session_label(event),
        meta_summary(event),
        note,
    )
}

/// 摘要列：直接读 `metaView` 的字段，不重新解析 `meta`。
///
/// - `tool`：`工具 shell · {"command":"echo hi"}`；
/// - `plugin`：`能力 http · netdemo · 页面授权`（来源说明取自 `source`）。
fn meta_summary(event: &ApprovalEvent) -> String {
    let view = AuditMetaView::from_meta(event.meta.as_deref());
    match event.kind.as_str() {
        "tool" => {
            let tool = view.tool.as_deref().unwrap_or(event.subject.as_str());
            let arguments = view.arguments_preview.as_deref().unwrap_or("{…}");
            format!("工具 {tool} · {arguments}")
        }
        "plugin" => {
            let capability = view.capability.as_deref().unwrap_or("-");
            let mut line = format!("能力 {capability}");
            if let Some(plugin) = view.plugin_id.as_deref() {
                line.push_str(" · ");
                line.push_str(plugin);
            }
            if let Some(source) = view.granted_at_note.as_deref() {
                line.push_str(" · ");
                line.push_str(source);
            }
            line
        }
        _ => "-".to_string(),
    }
}

/// 会话列：有标题显示标题（截断 [`SESSION_TITLE_CHARS`] 字符），
/// 没有标题回落 `sessionId` 前 [`SESSION_ID_CHARS`] 位，都没有就是 `-`。
fn session_label(event: &ApprovalEvent) -> String {
    if let Some(title) = event
        .session_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        return clip(title, SESSION_TITLE_CHARS);
    }
    match event
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => id.chars().take(SESSION_ID_CHARS).collect(),
        None => "-".to_string(),
    }
}

/// 按字符（不是字节）截断，避免把中文切成半个。
fn clip(value: &str, max: usize) -> String {
    let mut out: String = value.chars().take(max).collect();
    if value.chars().count() > max {
        out.push('…');
    }
    out
}

/// 参数校验：返回一行中文说明，由 `run` 打成 `✗ …` 并退出 2。
///
/// 互斥规则只有三条，都是「两个开关的效果会互相抵消」的情况：
/// `--all`/`--limit`、`--summary`/列表开关、`--total`/翻页开关。
fn resolve(args: &AuditCli) -> Result<Resolved, String> {
    let kind = trimmed(args.kind.as_deref());
    if let Some(kind) = kind.as_deref() {
        if kind != "tool" && kind != "plugin" {
            return Err("--kind 只能是 tool 或 plugin".to_string());
        }
    }
    let action = trimmed(args.action.as_deref());
    if let Some(value) = action.as_deref() {
        if !matches!(
            value,
            "allow" | "deny" | "always" | "grant" | "revoke" | "auto"
        ) {
            return Err(
                "--action 只能是 allow / deny / always / grant / revoke / auto".to_string(),
            );
        }
    }
    let subject = trimmed(args.subject.as_deref());
    let since = match trimmed(args.since.as_deref()) {
        Some(raw) => Some(
            normalize_since(&raw)
                .ok_or_else(|| "--since 需要 RFC3339 或 YYYY-MM-DD".to_string())?,
        ),
        None => None,
    };
    if matches!(args.cursor, Some(cursor) if cursor <= 0) {
        return Err("--cursor 需要正整数（上一页最后一条的 id）".to_string());
    }
    if args.all && args.limit.is_some() {
        return Err("--all 与 --limit 不能同时用".to_string());
    }
    if args.summary && (args.all || args.total || args.cursor.is_some()) {
        return Err("--summary 不能与 --cursor / --all / --total 同时用".to_string());
    }
    if args.total && (args.all || args.cursor.is_some()) {
        return Err("--total 只打印总数，不能与 --cursor / --all 同时用".to_string());
    }

    let limit = match args.limit {
        Some(limit) if limit > 0 => limit.min(MAX_LIMIT),
        _ => DEFAULT_LIMIT,
    };
    let days = if args.days <= 0 {
        AUDIT_ROLLUP_DAYS
    } else {
        args.days.min(AUDIT_ROLLUP_DAYS_MAX)
    };
    Ok(Resolved {
        kind,
        action,
        subject,
        since,
        limit,
        cursor: args.cursor,
        all: args.all,
        total: args.total,
        json: args.json,
        summary: args.summary,
        days,
    })
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;

    /// 把一串参数当成独立的 `lumen audit` 命令行解析（不经过整个 `lumen`）。
    fn parse(argv: &[&str]) -> Result<AuditCli, clap::Error> {
        let command =
            <AuditCli as Args>::augment_args(clap::Command::new("audit")).no_binary_name(true);
        let matches = command.try_get_matches_from(argv)?;
        AuditCli::from_arg_matches(&matches)
    }

    fn event(kind: &str, subject: &str, meta: Option<&str>) -> ApprovalEvent {
        ApprovalEvent {
            id: 7,
            kind: kind.to_string(),
            subject: subject.to_string(),
            action: "grant".to_string(),
            actor: "user".to_string(),
            at: "2026-11-30T06:00:00.000Z".to_string(),
            session_id: None,
            session_title: None,
            note: None,
            meta: meta.map(str::to_string),
        }
    }

    #[test]
    fn all_and_limit_are_mutually_exclusive() {
        let cli = parse(&["--all", "--limit", "2"]).unwrap();
        assert_eq!(
            resolve(&cli).unwrap_err(),
            "--all 与 --limit 不能同时用",
            "--all 自己按 100 条一页翻，再给 --limit 两个开关互相打架"
        );

        let cli = parse(&["--all"]).unwrap();
        let resolved = resolve(&cli).unwrap();
        assert!(resolved.all);
        assert_eq!(resolved.limit, DEFAULT_LIMIT, "互斥检查不改变单页默认值");
    }

    #[test]
    fn cursor_parses_as_i64() {
        let cli = parse(&["--cursor", "42"]).unwrap();
        assert_eq!(cli.cursor, Some(42i64));
        assert_eq!(resolve(&cli).unwrap().cursor, Some(42i64));
    }

    #[test]
    fn invalid_cursor_is_rejected() {
        let err = parse(&["--cursor", "abc"]).expect_err("非数字游标应解析失败");
        assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation);

        let cli = parse(&["--cursor", "0"]).unwrap();
        assert_eq!(
            resolve(&cli).unwrap_err(),
            "--cursor 需要正整数（上一页最后一条的 id）"
        );
        assert!(
            parse(&["--cursor", "-3"]).is_err(),
            "负数游标在解析阶段就被 clap 当成未知开关挡掉"
        );
    }

    #[test]
    fn filters_map_into_audit_filter() {
        let cli = parse(&[
            "--kind",
            "plugin",
            "--action",
            "grant",
            "--subject",
            "hello:kv",
            "--since",
            "2026-11-01",
            "--limit",
            "7",
            "--cursor",
            "9",
        ])
        .unwrap();
        let filter = filter_of(&resolve(&cli).unwrap());
        assert_eq!(filter.kind.as_deref(), Some("plugin"));
        assert_eq!(filter.action.as_deref(), Some("grant"));
        assert_eq!(filter.subject.as_deref(), Some("hello:kv"));
        assert_eq!(filter.since.as_deref(), Some("2026-11-01"));
        assert_eq!(filter.limit, 7);
        assert_eq!(filter.cursor, Some(9));
    }

    #[test]
    fn since_is_normalized_or_rejected() {
        let cli = parse(&["--since", "2026-11-30T05:06:07+08:00"]).unwrap();
        assert_eq!(
            filter_of(&resolve(&cli).unwrap()).since.as_deref(),
            Some("2026-11-29T21:06:07.000Z"),
            "RFC3339 统一成 UTC 毫秒精度，和落库格式一致"
        );

        let cli = parse(&["--since", "昨天"]).unwrap();
        assert_eq!(
            resolve(&cli).unwrap_err(),
            "--since 需要 RFC3339 或 YYYY-MM-DD"
        );
    }

    #[test]
    fn summary_and_total_reject_list_switches() {
        for argv in [
            &["--summary", "--all"][..],
            &["--summary", "--total"][..],
            &["--summary", "--cursor", "3"][..],
            &["--total", "--all"][..],
            &["--total", "--cursor", "3"][..],
        ] {
            let cli = parse(argv).unwrap();
            assert!(
                resolve(&cli).is_err(),
                "{argv:?} 应当被拒绝：两个开关的效果会互相抵消"
            );
        }

        let cli = parse(&["--total", "--kind", "plugin"]).unwrap();
        let resolved = resolve(&cli).unwrap();
        assert!(resolved.total);
        assert_eq!(resolved.kind.as_deref(), Some("plugin"));
    }

    #[test]
    fn limit_is_clamped_like_the_api() {
        assert_eq!(
            resolve(&parse(&["--limit", "0"]).unwrap()).unwrap().limit,
            50
        );
        assert_eq!(
            resolve(&parse(&["--limit", "999"]).unwrap()).unwrap().limit,
            MAX_LIMIT
        );
        assert_eq!(
            resolve(&parse(&[]).unwrap()).unwrap().limit,
            DEFAULT_LIMIT,
            "不给 --limit 时默认 50"
        );
    }

    #[test]
    fn json_item_carries_meta_view_and_session_title() {
        let value = item_json(&event(
            "plugin",
            "hello:kv",
            Some(r#"{"pluginId":"hello","capability":"kv","source":"api"}"#),
        ))
        .unwrap();
        assert_eq!(value["id"], 7);
        assert_eq!(value["metaView"]["capability"], "kv");
        assert_eq!(value["metaView"]["grantedAtNote"], "页面授权");
        assert_eq!(
            value["sessionTitle"],
            serde_json::Value::Null,
            "没有会话时是 null，不是缺字段"
        );
        assert_eq!(
            value["meta"],
            r#"{"pluginId":"hello","capability":"kv","source":"api"}"#
        );
    }

    #[test]
    fn summary_column_follows_meta_view() {
        let tool = event(
            "tool",
            "shell",
            Some(r#"{"tool":"shell","arguments":{"command":"echo hi"}}"#),
        );
        assert_eq!(meta_summary(&tool), r#"工具 shell · {"command":"echo hi"}"#);

        let plugin = event(
            "plugin",
            "netdemo:http",
            Some(r#"{"pluginId":"netdemo","capability":"http","source":"api"}"#),
        );
        assert_eq!(meta_summary(&plugin), "能力 http · netdemo · 页面授权");

        let bare = event("tool", "fs_write", None);
        assert_eq!(
            meta_summary(&bare),
            "工具 fs_write · {…}",
            "没有 meta 时回落到对象名与占位参数"
        );
    }

    #[test]
    fn session_column_prefers_title_then_id_prefix() {
        let mut with_title = event("tool", "shell", None);
        with_title.session_title =
            Some("审批日志联调会话标题要足够长才能验证列宽截断逻辑是否生效".to_string());
        with_title.session_id = Some("sess-abcdefghijklmnop".to_string());
        let label = session_label(&with_title);
        assert_eq!(label.chars().count(), SESSION_TITLE_CHARS + 1);
        assert!(label.ends_with('…'), "超过 24 字符时截断并加省略号");

        let mut with_id = event("tool", "shell", None);
        with_id.session_id = Some("sess-abcdefghijklmnop".to_string());
        assert_eq!(session_label(&with_id), "sess-abcdefg");

        assert_eq!(session_label(&event("tool", "shell", None)), "-");
    }

    #[test]
    fn next_page_command_keeps_the_filters() {
        let cli = parse(&[
            "--limit",
            "2",
            "--kind",
            "tool",
            "--action",
            "deny",
            "--since",
            "2026-11-30",
        ])
        .unwrap();
        let resolved = resolve(&cli).unwrap();
        assert_eq!(
            next_page_command(41, &resolved),
            "lumen audit --cursor 41 --limit 2 --kind tool --action deny --since 2026-11-30",
            "复制这一行就能看到同一视角的下一页"
        );

        let cli = parse(&[]).unwrap();
        assert_eq!(
            next_page_command(41, &resolve(&cli).unwrap()),
            "lumen audit --cursor 41",
            "默认 limit 不写进提示，保持可读"
        );
    }
}
