//! `lumen audit` 子命令：只读打印统一审批日志（`approval_events`）。
//!
//! 与 `GET /api/audit` 同源同字段：`--kind` 只接受 `tool` / `plugin`，
//! `--limit` 默认 50、上限 500，倒序（最新在前）。时间按库里的 ISO-8601 UTC 原样打印，
//! 不做本地时区换算——脚本里按字符串前缀筛日期更省事。
//!
//! 审计不可改：这个子命令没有写路径，服务端也没有删除/修改接口。

use std::path::PathBuf;

use lumen_core::config::AppConfig;
use lumen_core::models::ApprovalEvent;
use lumen_core::Result;
use lumen_store::{AuditFilter, Store};

/// `lumen audit` 的参数（由 `main.rs` 的 `Command::Audit` 传入）。
pub struct AuditArgs {
    pub kind: Option<String>,
    pub action: Option<String>,
    pub limit: i64,
    pub json: bool,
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

    let config = AppConfig::resolve(data_dir, None)?;
    let store = Store::open(config.db_path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| lumen_core::Error::internal(format!("创建运行时失败：{err}")))?;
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
