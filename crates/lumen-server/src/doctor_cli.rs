//! `lumen doctor` 子命令：把「这东西现在为什么不对劲」打成一张表（或一段 JSON）。
//!
//! 判定只有一份：直接调 [`lumen_api::routes::doctor::report`]，与服务端
//! `GET /api/doctor` 同源。否则「界面说 ok、命令行说 warn」这种事迟早会发生。
//!
//! 只读：除了 `data-dir` 写一个探针文件再删，不写任何东西；**不扫描插件目录**
//! （扫描会改 `plugins.status`，体检不该改被体检的东西），插件状态取库里现有的那份。
//! 出网配置在这里按设置摆一次——服务是启动时设的，CLI 没有那段，不摆的话
//! `network` 项看到的永远是默认直连。
//!
//! 退出码：`0` = 没有 fail（有 warn 也算过）；`1` = 至少一项 fail 或跑不起来。

use std::path::PathBuf;

use clap::Args;
use lumen_api::routes::doctor::{self, Check, Level, Report};
use lumen_core::config::AppConfig;
use lumen_store::Store;

/// `lumen doctor` 的参数（由 `main.rs` 的 `Command::Doctor` 传入）。
#[derive(Debug, Args)]
pub struct DoctorCli {
    /// 输出原始 JSON（给脚本用；人看的表走默认输出）
    #[arg(long)]
    pub json: bool,
}

/// 跑体检并打印，返回进程退出码。
pub fn run(args: DoctorCli, data_dir: Option<PathBuf>) -> i32 {
    match run_inner(&args, data_dir) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("✗ 体检没跑起来：{err}");
            1
        }
    }
}

fn run_inner(args: &DoctorCli, data_dir: Option<PathBuf>) -> lumen_core::Result<i32> {
    let config = AppConfig::resolve(data_dir, None)?;
    // 与启动路径一致：先开库（迁移在这里跑完），再按设置摆出网客户端。
    let store = Store::open(config.db_path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| lumen_core::Error::internal(format!("创建 tokio 运行时失败：{err}")))?;

    let report = runtime.block_on(async {
        let settings = store.app_settings().await?;
        lumen_llm::net::configure(&settings.network);
        let plugins = store.list_plugins().await?;
        Ok::<Report, lumen_core::Error>(doctor::report(&store, &config, &plugins).await)
    })?;

    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(err) => {
                eprintln!("✗ 序列化失败：{err}");
                return Ok(1);
            }
        }
    } else {
        print_text(&config, &report);
    }

    Ok(if report.summary.fail > 0 { 1 } else { 0 })
}

/// 人读的表：每项一行 `[level] 标题 — detail`，warn / fail 下面缩进打 hint。
fn print_text(config: &AppConfig, report: &Report) {
    println!(
        "Lumen {} 体检 · {} 项检查",
        report.version,
        report.checks.len()
    );
    println!("数据目录：{}", config.data_dir.display());
    println!();

    for check in &report.checks {
        print_check(check);
    }

    println!();
    println!(
        "合计：ok {} · warn {} · fail {}（{}）",
        report.summary.ok,
        report.summary.warn,
        report.summary.fail,
        verdict(report)
    );
}

fn print_check(check: &Check) {
    let tag = format!("[{}]", check.level.as_str());
    // `[ok]` 三个字符、`[warn]` 六个：补空格把标题对齐，标签本身保持原样。
    let pad = " ".repeat(6usize.saturating_sub(tag.chars().count()));
    println!("{tag}{pad} {} — {}", check.title, check.detail);
    if check.level != Level::Ok {
        println!("        → {}", check.hint);
    }
}

fn verdict(report: &Report) -> String {
    if report.summary.fail > 0 {
        format!("现在就坏了：{} 项要修", report.summary.fail)
    } else if report.summary.warn > 0 {
        format!("能用，{} 处要处理", report.summary.warn)
    } else {
        "一切正常".to_string()
    }
}
