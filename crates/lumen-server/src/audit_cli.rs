//! `lumen audit` 子命令：只读打印统一审批日志（`approval_events`）。
//!
//! 与 `GET /api/audit` 同源同字段：`--kind` 只接受 `tool` / `plugin`，
//! `--limit` 默认 50、上限 500，倒序（最新在前）。时间按库里的 ISO-8601 UTC 原样打印，
//! 不做本地时区换算——脚本里按字符串前缀筛日期更省事。
//!
//! `--summary` 改打聚合视图（按对象 / 按天 / 合计），与
//! `GET /api/audit/summary` 同源；`--days` 只缩按天窗口（默认 14、上限 90）。
//!
//! 审计不可改：这个子命令没有写路径，服务端也没有删除/修改接口。

use std::path::PathBuf;

use lumen_core::config::AppConfig;
use lumen_core::models::ApprovalEvent;
use lumen_core::Result;
use lumen_store::{AuditFilter, AuditRollup, Store, AUDIT_ROLLUP_DAYS, AUDIT_ROLLUP_DAYS_MAX};

/// `lumen audit` 的参数（由 `main.rs` 的 `Command::Audit` 传入）。
pub struct AuditArgs {
    pub kind: Option<String>,
    pub action: Option<String>,
    pub limit: i64,
    pub json: bool,
    pub summary: bool,
    pub days: i64,
}

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;

pub fn run(args: AuditArgs, data_dir: Option<PathBuf>) -> i32 {
    match run_inner(args, data_dir) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("✗ 读取审批日志失败：{err}");
            1
        }
    }
}

fn run_inner(args: AuditArgs, data_dir: Option<PathBuf>) -> Result<()> {
    let kind = args
        .kind
        .map(|kind| kind.trim().to_string())
        .filter(|kind| !kind.is_empty());
    if let Some(kind) = kind.as_deref() {
        if kind != "tool" && kind != "plugin" {
            return Err(lumen_core::Error::bad_request(
                "--kind 只能是 tool 或 plugin",
            ));
        }
    }
    let action = args
        .action
        .map(|action| action.trim().to_string())
        .filter(|action| !action.is_empty());
    if let Some(value) = action.as_deref() {
        if !matches!(
            value,
            "allow" | "deny" | "always" | "grant" | "revoke" | "auto"
        ) {
            return Err(lumen_core::Error::bad_request(
                "--action 只能是 allow / deny / always / grant / revoke / auto",
            ));
        }
    }
    let limit = if args.limit <= 0 {
        DEFAULT_LIMIT
    } else {
        args.limit.min(MAX_LIMIT)
    };
    let days = if args.days <= 0 {
        AUDIT_ROLLUP_DAYS
    } else {
        args.days.min(AUDIT_ROLLUP_DAYS_MAX)
    };

    let config = AppConfig::resolve(data_dir, None)?;
    let store = Store::open(config.db_path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| lumen_core::Error::internal(format!("创建运行时失败：{err}")))?;
    if args.summary {
        let mut filter = AuditFilter::new(limit);
        filter.kind = kind;
        filter.action = action;
        filter.days = days;
        let rollup = runtime.block_on(store.audit_rollup(filter))?;
        if args.json {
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

    let mut filter = AuditFilter::new(limit);
    filter.kind = kind;
    filter.action = action;
    let events = runtime.block_on(store.list_audit(filter))?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&events)
                .map_err(|err| lumen_core::Error::internal(format!("序列化失败：{err}")))?
        );
        return Ok(());
    }
    if events.is_empty() {
        println!("还没有记录：工具审批与插件授权会出现在这里。");
        return Ok(());
    }
    for event in &events {
        println!("{}", human_line(event));
    }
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

/// 人读格式：`时间 · 类型 · 对象 · 动作 · 备注`。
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
        "{} · {} · {} · {} · {}",
        event.at, kind, event.subject, action, note
    )
}
