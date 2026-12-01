//! `lumen doctor` 子命令：把「这东西现在为什么不对劲」打成一张表（或一段 JSON）。
//!
//! 判定只有一份：直接调 [`lumen_api::routes::doctor::report`]，与服务端
//! `GET /api/doctor` 同源。否则「界面说 ok、命令行说 warn」这种事迟早会发生。
//!
//! 默认只读：除了 `data-dir` 写一个探针文件再删，不写任何东西；**不扫描插件目录**
//! （扫描会改 `plugins.status`，体检不该改被体检的东西），插件状态取库里现有的那份。
//! 出网配置在这里按设置摆一次——服务是启动时设的，CLI 没有那段，不摆的话
//! `network` 项看到的永远是默认直连。
//!
//! `--fix` 打开 [`lumen_api::routes::doctor::report_with_fixes`]：**只做三件安全动作**
//! （建 `<data>/exports/`、清超龄 `.tmp`、修剪 90 天前的按天台账），做完**不重跑检查**
//! ——报告里的十项仍是修复前那一刻的状态。`--dry-run` 只打印计划，一个字节都不改。
//!
//! # 两种读法：本机库 / 远程宿主
//!
//! - 默认（`[--json] [--fix [--dry-run]]`）：按数据目录开库，在本进程里跑检查。
//! - `--remote <url> [--token <t>]`：`GET <url>/api/doctor`，**不碰本机数据目录**。
//!
//! 远程模式存在的理由只有一条：`upgrade` 项的「上次定期检查」是 **serve 进程内存里的
//! 快照**（`/api/plugins/market/upgrade-plan/last`），另起一个进程开同一个库永远看不到它，
//! 于是命令行里那一项总是空的。远程读的是正在跑的那个宿主，所以能看见。
//!
//! 两条路**共用同一个渲染函数**（[`render`] / [`render_json`]），本地表与远程表逐字一致，
//! 只多一行 `来源：`：本机打数据目录，远程打宿主地址与远端版本。远程**不支持** `--fix`
//! ——修必须落在本机的那份数据上（而且需要独占它的写），远程读只是读。
//!
//! 退出码：`0` = 没有 fail 且没有 failed 的修复（有 warn / skipped 也算过）；
//! `1` = 至少一项 fail、至少一条修复 failed，或跑不起来（含远程四种失败）；
//! `2` = 参数本身冲突（`--remote`/`--fix`、`--fix`/`--watch`、`--watch`/`--json`、
//! `--interval` 越界，或 `--watch-count`/`--interval` 单独出现）。
//!
//! # 监视模式：`--watch`
//!
//! `--watch` 每 `--interval <秒>`（默认 30，范围 5–3600）采集一次同一份报告，**只打印变化**：
//!
//! - 首轮：整表（[`render`]）+ 一行「之后只打印变化（每 N 秒…）」；
//! - 之后无变化：`… 12:30:05 无变化（ok 9 · warn 1）`；
//! - 有变化：逐项 `↑/↓/± 标题：旧 → 新`（`↑` 变好、`↓` 变差、`±` 同级别但说明变了），
//!   新增/消失项用 `+`/`-`，最后一行合计（见 [`diff_reports`] / [`Line`]）。
//!
//! 出现 `fail` **不会**打断循环：退出码在最后一轮按 [`exit_code`] 取最坏值，循环继续到
//! `--watch-count <n>` 用完（默认 0 = 无限）或用户 Ctrl-C。全程只用一次性打印行：
//! 不做光标移动、不清屏、不加颜色，终端里和管道里读到的是同一份字节（每轮结束 flush
//! 一次，`| tee` 也能立刻看见）。

use std::path::PathBuf;
use std::time::Duration;

use clap::Args;
use lumen_api::routes::doctor::{self, Check, Fix, FixLevel, Level, Report, Summary};
use lumen_core::config::AppConfig;
use lumen_store::Store;
use serde_json::Value;

/// 远程连接超时：doctor 是「随叫随到」的那一层，不该卡在半路。
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// 远程整体超时（含读响应体）。
const REMOTE_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
/// 非 200 时贴进错误里的响应体最多这么多字符（多了也没人看）。
const BODY_CLIP_CHARS: usize = 160;

/// `lumen doctor` 的参数（由 `main.rs` 的 `Command::Doctor` 传入）。
#[derive(Debug, Args)]
pub struct DoctorCli {
    /// 输出原始 JSON（给脚本用；人看的表走默认输出）
    #[arg(long)]
    pub json: bool,

    /// 顺手修掉三类安全动作：建 <data>/exports/、清超龄 .tmp、修剪 90 天前的台账
    ///
    /// 三个动作互相独立，一个失败不影响另外两个；做完**不重跑检查**。
    #[arg(long)]
    pub fix: bool,

    /// 与 --fix 一起用：只说明会做什么，一个字节都不改
    #[arg(long)]
    pub dry_run: bool,

    /// 读一个正在运行的宿主：GET <URL>/api/doctor（不碰本机数据目录；与 --fix 互斥）
    #[arg(long, value_name = "URL")]
    pub remote: Option<String>,

    /// 远程模式的访问令牌（也可用 LUMEN_TOKEN；只对 --remote 有意义）
    #[arg(long, value_name = "TOKEN")]
    pub token: Option<String>,

    /// 周期性体检：每 --interval 秒重跑一次，只打印与上一轮的变化（与 --json / --fix 互斥）
    #[arg(long)]
    pub watch: bool,

    /// 监视间隔（秒，5–3600；只在 --watch 时有意义）
    #[arg(long, value_name = "SECS", default_value_t = DEFAULT_INTERVAL_SECS)]
    pub interval: u64,

    /// 跑满 N 轮就退出（0 = 一直跑；只在 --watch 时有意义，给测试与 CI 用）
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub watch_count: u64,
}

/// 默认监视间隔（秒）。
const DEFAULT_INTERVAL_SECS: u64 = 30;
/// 监视间隔下限（秒）：再短就是在打宿主，而不是体检。
const MIN_INTERVAL_SECS: u64 = 5;
/// 监视间隔上限（秒）：一小时。
const MAX_INTERVAL_SECS: u64 = 3600;
/// 差异行里 `旧 → 新` 每边最多这么多字符。
const DIFF_CLIP_CHARS: usize = 160;

/// 这一次是读本机库，还是读一个远程宿主。
#[derive(Debug)]
enum Mode {
    /// 开本机库跑检查；`fix` / `dry_run` 只有这条路有。
    Local { fix: bool, dry_run: bool },
    /// `GET <base>/api/doctor`。
    Remote(RemoteTarget),
}

/// 远程目标：基地址（已补 scheme、已去尾部 `/`）+ 可选令牌。
#[derive(Debug)]
struct RemoteTarget {
    base: String,
    token: Option<String>,
}

/// 一次体检的产物：要打印的文本与人读/脚本共用的退出码。
struct Outcome {
    text: String,
    code: i32,
}

/// 跑体检并打印，返回进程退出码。
pub fn run(args: DoctorCli, data_dir: Option<PathBuf>) -> i32 {
    let mode = match resolve(&args) {
        Ok(mode) => mode,
        Err(message) => {
            eprintln!("✗ {message}");
            return 2;
        }
    };
    let watch = match watch_settings(&args) {
        Ok(watch) => watch,
        Err(message) => {
            eprintln!("✗ {message}");
            return 2;
        }
    };

    if let Some(watch) = watch {
        return run_watch(&mode, data_dir, watch);
    }

    let result = match mode {
        Mode::Local { fix, dry_run } => run_local(&args, data_dir, fix, dry_run),
        Mode::Remote(target) => run_remote(&target, args.json),
    };

    match result {
        Ok(outcome) => {
            print!("{}", outcome.text);
            outcome.code
        }
        Err(message) => {
            eprintln!("✗ {message}");
            1
        }
    }
}

/// 参数校验：只定一件事——这一趟走哪条路。互斥只有一条：`--remote` 与 `--fix`。
fn resolve(args: &DoctorCli) -> Result<Mode, String> {
    let Some(raw) = trimmed(args.remote.as_deref()) else {
        return Ok(Mode::Local {
            fix: args.fix,
            dry_run: args.dry_run,
        });
    };
    if args.fix {
        // 远程读的是别人的进程与别人的库：`--fix` 会在**本机**那个数据目录上动手，
        // 而报告来自远程——两件事凑在一起只会让人以为「远程被我修好了」。
        return Err("--fix 只支持本地数据目录：诊断包可以远程读，修必须在本机".to_string());
    }
    Ok(Mode::Remote(RemoteTarget {
        base: normalize_base(&raw),
        token: token_of(args),
    }))
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// `127.0.0.1:7787` 补成 `http://127.0.0.1:7787`；末尾 `/` 去掉（拼 `/api/doctor` 用）。
fn normalize_base(raw: &str) -> String {
    let base = raw.trim().trim_end_matches('/');
    if base.contains("://") {
        base.to_string()
    } else {
        format!("http://{base}")
    }
}

/// 令牌来源：`--token` > `LUMEN_TOKEN`（与 serve 那边同一个变量名）。
fn token_of(args: &DoctorCli) -> Option<String> {
    trimmed(args.token.as_deref()).or_else(|| trimmed(std::env::var("LUMEN_TOKEN").ok().as_deref()))
}

// ---------------------------------------------------------------------------
// 监视：--watch / --interval / --watch-count
// ---------------------------------------------------------------------------

/// 监视参数：间隔 + 轮数（`rounds = None` 表示无限，直到 Ctrl-C）。
#[derive(Debug, Clone, Copy)]
struct Watch {
    /// 两轮之间睡多久。
    interval: Duration,
    /// 跑满这么多轮就退出；`None` = 一直跑。
    rounds: Option<u64>,
}

/// 只决定「要不要看、怎么看法」。互斥与范围都在碰数据目录之前判掉（退出码 2）。
fn watch_settings(args: &DoctorCli) -> Result<Option<Watch>, String> {
    if !args.watch {
        // 这两个参数单独出现时没有任何作用：与其静默忽略，不如说清它们属于 --watch。
        if args.watch_count > 0 {
            return Err("--watch-count 只配 --watch 用：没有 --watch 就只跑一轮".to_string());
        }
        if args.interval != DEFAULT_INTERVAL_SECS {
            return Err("--interval 只配 --watch 用：没有 --watch 就只跑一轮".to_string());
        }
        return Ok(None);
    }
    if args.json {
        return Err(
            "--watch 与 --json 互斥：watch 只支持人读输出（一行一行打差异，给管道看的）——\
             脚本要结构化数据就自己轮询 `lumen doctor --json`"
                .to_string(),
        );
    }
    if args.fix {
        return Err(
            "--fix 与 --watch 互斥：watch 是只读的周期性体检，不能每一轮都修一遍".to_string(),
        );
    }
    if args.dry_run {
        return Err("--dry-run 只配 --fix 用：watch 是只读的周期性体检".to_string());
    }
    if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&args.interval) {
        return Err(format!(
            "--interval 只在 {MIN_INTERVAL_SECS}–{MAX_INTERVAL_SECS} 秒之间（给的是 {}）：\
             再短就是在打宿主，再长不如自己开个终端重跑",
            args.interval
        ));
    }
    Ok(Some(Watch {
        interval: Duration::from_secs(args.interval),
        rounds: (args.watch_count > 0).then_some(args.watch_count),
    }))
}

/// 一轮的产物：报告 + 人读表 `来源：` 后面那半句。
fn collect(mode: &Mode, data_dir: &Option<PathBuf>) -> Result<(Report, String), String> {
    match mode {
        Mode::Local { fix, dry_run } => {
            let (report, config) = local_report(data_dir.clone(), *fix, *dry_run)
                .map_err(|err| format!("体检没跑起来：{err}"))?;
            Ok((report, format!("{}（本机）", config.data_dir.display())))
        }
        Mode::Remote(target) => {
            let report = remote_report(target)?;
            let source = format!("{}（远程宿主） · 远端版本 {}", target.base, report.version);
            Ok((report, source))
        }
    }
}

/// 监视循环：首轮整表，之后只打差异。返回期间见过的最坏退出码。
///
/// 单轮失败（库打不开、远程连不上）**不中止**：打一行错误，下一轮接着看。
/// 同一句错误连续出现只打一行，免得管道里每 30 秒刷一遍同样的三行。
fn run_watch(mode: &Mode, data_dir: Option<PathBuf>, watch: Watch) -> i32 {
    let mut previous: Option<Report> = None;
    let mut previous_error: Option<String> = None;
    let mut code = 0;
    let mut round: u64 = 0;

    loop {
        round += 1;
        match collect(mode, &data_dir) {
            Ok((report, source)) => {
                previous_error = None;
                let text = match &previous {
                    // 首轮：整表 + 一句「之后只打印变化」——后面每一轮都只有一两行。
                    None => {
                        let mut text = render(&report, &source);
                        text.push_str(&format!(
                            "之后只打印变化（每 {} 秒；Ctrl-C 停）\n",
                            watch.interval.as_secs()
                        ));
                        text
                    }
                    Some(old) => round_text(old, &report),
                };
                emit(&text);
                code = code.max(exit_code(&report));
                previous = Some(report);
            }
            Err(message) => {
                // 第一轮就失败时没有「变化」可比；只打一次，重复的压成一行。
                if previous_error.as_deref() == Some(message.as_str()) {
                    println!("… {} 仍然失败（同一原因）", clock());
                } else {
                    eprintln!("✗ {message}");
                }
                previous_error = Some(message);
                code = code.max(1);
            }
        }

        if watch.rounds.is_some_and(|rounds| round >= rounds) {
            return code;
        }
        // 用 sleep 而不是定时器：Ctrl-C 走默认的 SIGINT，进程当场退出，不需要信号处理。
        std::thread::sleep(watch.interval);
    }
}

/// 打一段文本并立刻 flush：管道里的 `tail -f` 也要马上看见这一轮。
fn emit(text: &str) {
    print!("{text}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

/// 之后每一轮的人读文本：无变化一行，有变化逐项 + 合计。
fn round_text(previous: &Report, next: &Report) -> String {
    let time = clock();
    let lines = diff_reports(previous, next);
    let mut out = String::new();
    if lines.is_empty() {
        out.push_str(&format!("… {} 无变化（{}）\n", time, counts(&next.summary)));
        return out;
    }
    for line in &lines {
        out.push_str(&line.render());
        out.push('\n');
    }
    out.push_str(&format!(
        "合计：{}（{}）\n",
        counts(&next.summary),
        verdict(next)
    ));
    out
}

/// 「ok 9 · warn 1」（fail 为 0 时省掉那一段，与屏幕上一致）。
fn counts(summary: &Summary) -> String {
    let mut out = format!("ok {} · warn {}", summary.ok, summary.warn);
    if summary.fail > 0 {
        out.push_str(&format!(" · fail {}", summary.fail));
    }
    out
}

/// 一轮的墙上时间 `HH:MM:SS`（系统本地时区）。
///
/// 不为这一行把 chrono 拖进 CLI：`lumen_core::time::time_info` 已经按本地时区算好
/// `YYYY-MM-DD HH:MM:SS`，切掉日期即可（与 `plugin_cli::short_time` 同一思路）。
fn clock() -> String {
    let local = lumen_core::time::time_info("").local;
    match local.split_once(' ') {
        Some((_, time)) => time.to_string(),
        None => local,
    }
}

// ---------------------------------------------------------------------------
// 逐项比较：watch 只打「变化」
// ---------------------------------------------------------------------------

/// 一条差异。等级变好/变差/同级别换说明各一种，新增与消失各一种。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    /// `↑` 变好（fail → warn → ok 的方向）。
    Better(Change),
    /// `↓` 变差（ok → warn → fail 的方向）。
    Worse(Change),
    /// `±` 等级没变，但说明（或标题）变了。
    Changed(Change),
    /// `+` 这一轮新出现的检查项。
    Added {
        level: Level,
        title: String,
        detail: String,
    },
    /// `-` 上一轮有、这一轮没有了的检查项。
    Removed {
        level: Level,
        title: String,
        detail: String,
    },
}

/// 一项检查的前后对照（标题用新的；标题本身变了就把旧标题带上）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    title: String,
    before_title: Option<String>,
    before: String,
    after: String,
}

impl Line {
    /// 一行文本（不含换行）。管道里也读得懂：标记 + 标题 + `旧 → 新`。
    fn render(&self) -> String {
        match self {
            Line::Better(change) => format!("↑ {}", change.render()),
            Line::Worse(change) => format!("↓ {}", change.render()),
            Line::Changed(change) => format!("± {}", change.render()),
            Line::Added {
                level,
                title,
                detail,
            } => format!(
                "+ [{}] {}：{}",
                level.as_str(),
                title,
                clip(detail, DIFF_CLIP_CHARS)
            ),
            Line::Removed {
                level,
                title,
                detail,
            } => format!(
                "- [{}] {}：没有了（上一轮：{}）",
                level.as_str(),
                title,
                clip(detail, DIFF_CLIP_CHARS)
            ),
        }
    }
}

impl Change {
    fn render(&self) -> String {
        let title = match &self.before_title {
            Some(before) => format!("{before} → {}", self.title),
            None => self.title.clone(),
        };
        format!(
            "{title}：{} → {}",
            clip(&self.before, DIFF_CLIP_CHARS),
            clip(&self.after, DIFF_CLIP_CHARS)
        )
    }
}

/// 等级的序：ok < warn < fail。比大小只用它，不改变 `Level` 自己的语义。
fn rank(level: Level) -> u8 {
    match level {
        Level::Ok => 0,
        Level::Warn => 1,
        Level::Fail => 2,
    }
}

/// 两轮报告逐项比较：按 `id` 配对（`id` 是契约），比 `(level, title, detail)`。
///
/// 顺序：先按这一轮的顺序列变化/新增，再把消失的项按上一轮顺序追加在后面。
fn diff_reports(previous: &Report, next: &Report) -> Vec<Line> {
    let mut lines = Vec::new();
    for check in &next.checks {
        let Some(old) = previous.checks.iter().find(|item| item.id == check.id) else {
            lines.push(Line::Added {
                level: check.level,
                title: check.title.to_string(),
                detail: check.detail.clone(),
            });
            continue;
        };
        if old.level == check.level && old.title == check.title && old.detail == check.detail {
            continue;
        }
        let mut change = Change {
            title: check.title.to_string(),
            before_title: (old.title != check.title).then(|| old.title.to_string()),
            before: old.detail.clone(),
            after: check.detail.clone(),
        };
        let line = match rank(check.level).cmp(&rank(old.level)) {
            std::cmp::Ordering::Less => Line::Better(change),
            std::cmp::Ordering::Greater => Line::Worse(change),
            std::cmp::Ordering::Equal => {
                // 同级别但说明变了：`±`。标题变了而说明没变时，把标题当前后值。
                if change.before == change.after {
                    change.before = old.title.to_string();
                    change.after = check.title.to_string();
                    change.before_title = None;
                }
                Line::Changed(change)
            }
        };
        lines.push(line);
    }
    for old in &previous.checks {
        if !next.checks.iter().any(|item| item.id == old.id) {
            lines.push(Line::Removed {
                level: old.level,
                title: old.title.to_string(),
                detail: old.detail.clone(),
            });
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// 本地：开库跑检查（原样保留）
// ---------------------------------------------------------------------------

fn run_local(
    args: &DoctorCli,
    data_dir: Option<PathBuf>,
    fix: bool,
    dry_run: bool,
) -> Result<Outcome, String> {
    // `--dry-run` 单独出现没有任何可预演的：说一声，然后按原样做只读体检。
    if dry_run && !fix {
        eprintln!("· --dry-run 只配 --fix 用：这次没有 --fix，什么都没改");
    }
    let (report, config) =
        local_report(data_dir, fix, dry_run).map_err(|err| format!("体检没跑起来：{err}"))?;
    let text = if args.json {
        render_json(&report).map_err(|err| format!("序列化失败：{err}"))?
    } else {
        // 本地跑的这份报告不知道「我在哪个目录上跑的」，数据目录从 `AppConfig` 拿。
        render(&report, &format!("{}（本机）", config.data_dir.display()))
    };
    Ok(Outcome {
        text,
        code: exit_code(&report),
    })
}

/// 开本机库跑一遍，连同一份 `AppConfig` 交回去（渲染 `来源：` 要用数据目录）。
fn local_report(
    data_dir: Option<PathBuf>,
    fix: bool,
    dry_run: bool,
) -> lumen_core::Result<(Report, AppConfig)> {
    let config = AppConfig::resolve(data_dir, None)?;
    // 与启动路径一致：先开库（迁移在这里跑完），再按设置摆出出网客户端。
    let store = Store::open(config.db_path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| lumen_core::Error::internal(format!("创建 tokio 运行时失败：{err}")))?;

    runtime.block_on(async {
        let settings = store.app_settings().await?;
        lumen_llm::net::configure(&settings.network);
        let plugins = store.list_plugins().await?;
        // `--fix` 走「先检查、再修」那条：顺序不能反，否则报告会像是「已经修好了」。
        let report = if fix {
            doctor::report_with_fixes(&store, &config, &plugins, dry_run).await
        } else {
            doctor::report(&store, &config, &plugins).await
        };
        Ok::<(Report, AppConfig), lumen_core::Error>((report, config))
    })
}

// ---------------------------------------------------------------------------
// 远程：GET <base>/api/doctor
// ---------------------------------------------------------------------------

/// 远程取一份报告：监视每轮都走这里（`run_remote` 只是它加一层渲染）。
fn remote_report(target: &RemoteTarget) -> Result<Report, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("创建 tokio 运行时失败：{err}"))?;
    runtime.block_on(fetch(target)).map_err(|err| err.message())
}

fn run_remote(target: &RemoteTarget, json: bool) -> Result<Outcome, String> {
    let report = remote_report(target)?;
    let text = if json {
        render_json(&report).map_err(|err| format!("序列化失败：{err}"))?
    } else {
        render(
            &report,
            &format!("{}（远程宿主） · 远端版本 {}", target.base, report.version),
        )
    };
    Ok(Outcome {
        text,
        code: exit_code(&report),
    })
}

/// 远程失败的四种，文案各一条，退出码都是 1。分开写是因为「怎么办」完全不同：
/// 连不上要看宿主在不在跑，401 要给令牌，非 200 是对方坏了，解析失败多半是版本不配对。
enum RemoteError {
    /// 连不上：DNS/连接/超时/TLS。
    Unreachable { base: String, detail: String },
    /// 401：令牌缺失或不对。
    Unauthorized { base: String },
    /// 其它非 2xx。
    Status {
        base: String,
        status: u16,
        body: String,
    },
    /// 200 但响应体不是一份体检报告。
    Parse { base: String, detail: String },
}

impl RemoteError {
    fn message(&self) -> String {
        match self {
            RemoteError::Unreachable { base, detail } => format!(
                "连不上 {base}：{detail}——先确认那边的宿主在跑（curl {base}/api/health）"
            ),
            RemoteError::Unauthorized { base } => format!(
                "401：{base}/api/doctor 拒绝了这次访问（令牌缺失或不对）——用 --token 或 LUMEN_TOKEN 给一个"
            ),
            RemoteError::Status {
                base,
                status,
                body,
            } => {
                if body.is_empty() {
                    format!("{base}/api/doctor 返回 HTTP {status}（不是 200）：远程体检没跑起来")
                } else {
                    format!(
                        "{base}/api/doctor 返回 HTTP {status}（不是 200）：{}",
                        clip(&squash(body), BODY_CLIP_CHARS)
                    )
                }
            }
            RemoteError::Parse { base, detail } => format!(
                "{base}/api/doctor 返回 200，但内容不是体检报告：{detail}——本机版本 {}，要是那边更新过就一起升级",
                env!("CARGO_PKG_VERSION")
            ),
        }
    }
}

async fn fetch(target: &RemoteTarget) -> Result<Report, RemoteError> {
    let base = target.base.clone();
    let url = format!("{base}/api/doctor");
    let client = reqwest::Client::builder()
        .connect_timeout(REMOTE_CONNECT_TIMEOUT)
        .timeout(REMOTE_TOTAL_TIMEOUT)
        .build()
        .map_err(|err| RemoteError::Unreachable {
            base: base.clone(),
            detail: describe_error(&err),
        })?;

    let mut request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(token) = &target.token {
        request = request.bearer_auth(token);
    }

    let response = request
        .send()
        .await
        .map_err(|err| RemoteError::Unreachable {
            base: base.clone(),
            detail: describe_error(&err),
        })?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(RemoteError::Unauthorized { base });
    }
    let body = response
        .text()
        .await
        .map_err(|err| RemoteError::Unreachable {
            base: base.clone(),
            detail: describe_error(&err),
        })?;
    if !status.is_success() {
        return Err(RemoteError::Status {
            base,
            status: status.as_u16(),
            body: body.trim().to_string(),
        });
    }
    parse_report(&body).map_err(|detail| RemoteError::Parse { base, detail })
}

/// 远程 JSON → 本机 [`Report`]。
///
/// `Report` 的 `version` 与 `Check::id` / `Check::title` 是 `&'static str`（本地是编译期
/// 常量），远程来的是别人的字符串，这里 [`leak`] 换一个 `'static`：CLI 进程跑一次就退出，
/// 泄漏量是十条检查的标题。换来的是**本地与远程共用同一个渲染函数**——两套渲染迟早会分叉。
///
/// `summary` 不信远端那份，从 `checks` 现算（见 [`summarize`]）；`fixes` 恒为 `None`
/// ——`GET /api/doctor` 永远只读，远程没有修复。
fn parse_report(body: &str) -> Result<Report, String> {
    let value: Value = serde_json::from_str(body).map_err(|err| format!("不是合法 JSON：{err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "顶层不是对象".to_string())?;

    let version = require_str(object, "version", "")?;
    let generated_at = require_str(object, "generatedAt", "")?;
    let raw = object
        .get("checks")
        .and_then(Value::as_array)
        .ok_or_else(|| "缺少 `checks` 数组".to_string())?;

    let mut checks = Vec::with_capacity(raw.len());
    for (index, item) in raw.iter().enumerate() {
        let item = item
            .as_object()
            .ok_or_else(|| format!("checks[{index}] 不是对象"))?;
        let level = require_str(item, "level", &format!("checks[{index}].level"))?;
        let level = parse_level(&level).ok_or_else(|| {
            format!("checks[{index}].level 不认识：{level}（只认 ok / warn / fail）")
        })?;
        checks.push(Check {
            id: leak(require_str(item, "id", &format!("checks[{index}].id"))?),
            level,
            title: leak(require_str(
                item,
                "title",
                &format!("checks[{index}].title"),
            )?),
            detail: require_str(item, "detail", &format!("checks[{index}].detail"))?,
            hint: require_str(item, "hint", &format!("checks[{index}].hint"))?,
            facts: item.get("facts").cloned().unwrap_or(Value::Null),
        });
    }

    Ok(Report {
        summary: summarize(&checks),
        checks,
        generated_at,
        version: leak(version),
        fixes: None,
        fixes_note: None,
    })
}

fn require_str(
    object: &serde_json::Map<String, Value>,
    key: &str,
    where_: &str,
) -> Result<String, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            if where_.is_empty() {
                format!("缺少字符串字段 `{key}`")
            } else {
                format!("缺少字符串字段 `{key}`（{where_}）")
            }
        })
}

fn parse_level(text: &str) -> Option<Level> {
    match text {
        "ok" => Some(Level::Ok),
        "warn" => Some(Level::Warn),
        "fail" => Some(Level::Fail),
        _ => None,
    }
}

/// 汇总从 `checks` 现算：跨进程读的时候，远端那份 `summary` 可能是另一个瞬间算的，
/// 至少让「合计」与「逐项」自洽。
fn summarize(checks: &[Check]) -> Summary {
    let mut summary = Summary::default();
    for check in checks {
        match check.level {
            Level::Ok => summary.ok += 1,
            Level::Warn => summary.warn += 1,
            Level::Fail => summary.fail += 1,
        }
    }
    summary
}

/// 把远程字符串换成 `'static`（见 [`parse_report`] 的说明）。
fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn clip(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// 把响应体压成一行（错误文案必须是一行：多行会跟后面的提示串在一起）。
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `reqwest::Error` 的 `Display` 只有一句「error sending request」，真正的原因在 `source`
/// 链上（`connection refused` / `dns error` / 证书过期）。一层层取出来拼成一句话。
fn describe_error(err: &reqwest::Error) -> String {
    let mut detail = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        detail.push_str(&format!("（{cause}）"));
        source = cause.source();
    }
    squash(&detail)
}

// ---------------------------------------------------------------------------
// 渲染：本地与远程共用
// ---------------------------------------------------------------------------

/// 人读表。`source` 是第二行 `来源：` 后面那半句——本机是数据目录，远程是宿主地址。
///
/// 两行头 + 十项 + 合计（+ `--fix` 那段），与 0.58 的版式逐字一致，只多了 `来源：`。
fn render(report: &Report, source: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Lumen {} 体检 · {} 项检查\n",
        report.version,
        report.checks.len()
    ));
    out.push_str(&format!("来源：{source}\n"));
    out.push('\n');

    for check in &report.checks {
        push_check(&mut out, check);
    }

    out.push('\n');
    out.push_str(&format!(
        "合计：ok {} · warn {} · fail {}（{}）\n",
        report.summary.ok,
        report.summary.warn,
        report.summary.fail,
        verdict(report)
    ));

    if let Some(fixes) = &report.fixes {
        push_fixes(&mut out, fixes, report.fixes_note);
    }
    out
}

/// JSON 输出（本地与远程共用）。远程就是服务端那份再打一遍，字段与 `GET /api/doctor` 一致；
/// 只多一个行尾换行，省得 shell 里 `$(...)` 吃掉最后一行。
fn render_json(report: &Report) -> serde_json::Result<String> {
    serde_json::to_string_pretty(report).map(|mut text| {
        text.push('\n');
        text
    })
}

/// 「修复」小节：`[done] 标题 — detail`，标签补到 `[skipped]` 的宽度对齐。
fn push_fixes(out: &mut String, fixes: &[Fix], note: Option<&'static str>) {
    out.push('\n');
    out.push_str(&format!("修复（--fix）：{} 项\n", fixes.len()));
    if let Some(note) = note {
        out.push_str(&format!("  注：{note}\n"));
    }
    for item in fixes {
        let tag = format!("[{}]", item.level.as_str());
        out.push_str(&format!("{tag:<10}{} — {}\n", item.title, item.detail));
    }
}

fn push_check(out: &mut String, check: &Check) {
    let tag = format!("[{}]", check.level.as_str());
    // `[ok]` 三个字符、`[warn]` 六个：补空格把标题对齐，标签本身保持原样。
    let pad = " ".repeat(6usize.saturating_sub(tag.chars().count()));
    out.push_str(&format!("{tag}{pad} {} — {}\n", check.title, check.detail));
    if check.level != Level::Ok {
        out.push_str(&format!("        → {}\n", check.hint));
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

/// 退出码只加不换：没有 fail 检查，且没有 failed 的修复，才算 0。
fn exit_code(report: &Report) -> i32 {
    let failed_fixes = report
        .fixes
        .as_deref()
        .is_some_and(|items| items.iter().any(|item| item.level == FixLevel::Failed));
    if report.summary.fail > 0 || failed_fixes {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// 把一串参数当成独立的 `lumen doctor` 命令行解析（不经过整个 `lumen`）。
    fn parse(argv: &[&str]) -> DoctorCli {
        let command =
            <DoctorCli as Args>::augment_args(clap::Command::new("doctor")).no_binary_name(true);
        let matches = command.try_get_matches_from(argv).expect("参数应当能解析");
        DoctorCli::from_arg_matches(&matches).expect("参数应当能落到结构体")
    }

    /// 起一个只回一次响应的假服务器：测试里不起真进程，端口优先用 7895，占了就换随机的。
    fn serve_once(
        status_line: &str,
        content_type: &str,
        body: &str,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:7895")
            .or_else(|_| TcpListener::bind("127.0.0.1:0"))
            .expect("假服务器应当能绑上端口");
        let addr = listener.local_addr().expect("能取到本地地址");
        let response = format!(
            "HTTP/1.1 {status_line}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("应当有连接进来");
            drain_request(&mut socket);
            socket.write_all(response.as_bytes()).expect("能写回响应");
            let _ = socket.flush();
        });
        (format!("http://{addr}"), handle)
    }

    /// 读到请求头结束就够（POST/GET 都没有体，不读也不会把连接读坏）。
    fn drain_request(socket: &mut TcpStream) {
        let mut buffer = [0u8; 2048];
        let _ = socket.read(&mut buffer);
    }

    /// 造一份报告：`checks` 连着 `summary` 一起现算（与 [`summarize`] 同口径）。
    fn report_of(checks: Vec<Check>) -> Report {
        Report {
            summary: summarize(&checks),
            checks,
            generated_at: "2026-12-01T09:00:00Z".to_string(),
            version: "9.9.9",
            fixes: None,
            fixes_note: None,
        }
    }

    fn check(id: &'static str, title: &'static str, level: Level, detail: &str) -> Check {
        Check {
            id,
            level,
            title,
            detail: detail.to_string(),
            hint: "看一眼".to_string(),
            facts: serde_json::Value::Null,
        }
    }

    #[test]
    fn diff_marks_improvement() {
        let previous = report_of(vec![check("backup", "备份", Level::Warn, "没做过备份")]);
        let next = report_of(vec![check("backup", "备份", Level::Ok, "3 小时前的备份")]);
        let lines = diff_reports(&previous, &next);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].render(), "↑ 备份：没做过备份 → 3 小时前的备份");
    }

    #[test]
    fn diff_marks_regression() {
        let previous = report_of(vec![check(
            "database",
            "数据库",
            Level::Ok,
            "quick_check 通过",
        )]);
        let next = report_of(vec![check(
            "database",
            "数据库",
            Level::Fail,
            "quick_check 报错",
        )]);
        let lines = diff_reports(&previous, &next);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(
            lines[0].render(),
            "↓ 数据库：quick_check 通过 → quick_check 报错"
        );
    }

    #[test]
    fn diff_marks_detail_change_at_same_level() {
        let previous = report_of(vec![check(
            "instance-lock",
            "实例锁",
            Level::Ok,
            "心跳 3 秒前",
        )]);
        let next = report_of(vec![check(
            "instance-lock",
            "实例锁",
            Level::Ok,
            "心跳 8 秒前",
        )]);
        let lines = diff_reports(&previous, &next);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].render(), "± 实例锁：心跳 3 秒前 → 心跳 8 秒前");
    }

    #[test]
    fn diff_marks_added_and_removed_checks() {
        let previous = report_of(vec![check("disk", "磁盘", Level::Ok, "1 GiB")]);
        let next = report_of(vec![check("backup", "备份", Level::Warn, "7 天前的")]);
        let lines = diff_reports(&previous, &next);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0].render(), "+ [warn] 备份：7 天前的");
        assert_eq!(lines[1].render(), "- [ok] 磁盘：没有了（上一轮：1 GiB）");
    }

    #[test]
    fn watch_defaults_and_interval_bounds() {
        // 默认 30 秒、0 轮（无限）。
        let args = parse(&["--watch"]);
        let watch = watch_settings(&args)
            .expect("默认参数应当成立")
            .expect("应当进入监视");
        assert_eq!(watch.interval, Duration::from_secs(30));
        assert_eq!(watch.rounds, None);

        // 边界：5 与 3600 收，4 与 3601 退 2（参数冲突在碰数据目录之前就返回）。
        for (value, ok) in [("5", true), ("3600", true), ("4", false), ("3601", false)] {
            let args = parse(&["--watch", "--interval", value]);
            let result = watch_settings(&args);
            assert_eq!(
                result.is_ok(),
                ok,
                "--interval {value} 的判定不对：{result:?}"
            );
            if !ok {
                assert_eq!(run(args, None), 2, "--interval {value} 应当退出码 2");
            }
        }
    }

    #[test]
    fn watch_is_exclusive_with_json_and_fix() {
        let args = parse(&["--watch", "--json"]);
        let message = watch_settings(&args).unwrap_err();
        assert!(
            message.contains("watch 只支持人读输出"),
            "文案要说清 watch 只支持人读输出：{message}"
        );
        assert_eq!(run(args, None), 2);

        let args = parse(&["--watch", "--fix"]);
        assert!(watch_settings(&args)
            .unwrap_err()
            .contains("--fix 与 --watch 互斥"));
        assert_eq!(run(args, None), 2);
    }

    #[test]
    fn remote_and_fix_are_mutually_exclusive() {
        let args = parse(&["--remote", "http://127.0.0.1:7895", "--fix"]);
        assert_eq!(
            resolve(&args).unwrap_err(),
            "--fix 只支持本地数据目录：诊断包可以远程读，修必须在本机"
        );
        // 参数冲突在碰数据目录与网络之前就返回：退出码 2，不用等任何 IO。
        assert_eq!(run(args, None), 2);

        // 分开给就各自成立：`--fix` 仍走本地，`--remote` 走远程。
        assert!(matches!(
            resolve(&parse(&["--fix"])).unwrap(),
            Mode::Local { fix: true, .. }
        ));
        assert!(matches!(
            resolve(&parse(&["--remote", "127.0.0.1:7895"])).unwrap(),
            Mode::Remote(RemoteTarget { .. })
        ));
    }

    #[test]
    fn remote_401_points_at_token_flag() {
        let (base, handle) = serve_once(
            "401 Unauthorized",
            "application/json",
            r#"{"error":"缺少访问令牌：请带上 Authorization: Bearer <token>（SSE 可用 ?token=）","code":"unauthorized","detail":null}"#,
        );
        let target = RemoteTarget { base, token: None };
        let message = match run_remote(&target, false) {
            Ok(outcome) => panic!("401 应当失败，却拿到了：{}", outcome.text),
            Err(message) => message,
        };
        assert!(
            message.contains("401") && message.contains("/api/doctor"),
            "文案要点明 401 与地址：{message}"
        );
        assert!(
            message.contains("--token 或 LUMEN_TOKEN"),
            "文案要指路：{message}"
        );
        handle.join().expect("假服务器线程正常结束");
    }

    #[test]
    fn remote_report_renders_with_source_line() {
        let body = r#"{"checks":[{"id":"data-dir","level":"ok","title":"数据目录可写","detail":"写入并删除探针文件成功","hint":"不用做什么。","facts":{"dir":"/tmp/x","exists":true,"removed":true}},{"id":"upgrade","level":"warn","title":"自动升级","detail":"每 6 小时自动检查（上次 2026-12-01T08:00:00Z）","hint":"看一眼","facts":{}}],"summary":{"ok":2,"warn":0,"fail":0},"generatedAt":"2026-12-01T09:00:00Z","version":"9.9.9"}"#;
        let (base, handle) = serve_once("200 OK", "application/json", body);
        let target = RemoteTarget {
            base: base.clone(),
            token: Some("sk-test".to_string()),
        };
        let outcome = run_remote(&target, false).expect("200 应当成功");
        let lines: Vec<&str> = outcome.text.lines().collect();
        assert_eq!(lines[0], "Lumen 9.9.9 体检 · 2 项检查", "{}", outcome.text);
        assert_eq!(
            lines[1],
            format!("来源：{base}（远程宿主） · 远端版本 9.9.9"),
            "远程头两行要标明来源与远端版本"
        );
        // 汇总从 checks 现算（远端那份 `summary` 说 ok:2，这里应当如实数出 ok 1 / warn 1）。
        assert!(
            outcome.text.contains("合计：ok 1 · warn 1 · fail 0"),
            "{}",
            outcome.text
        );
        assert_eq!(outcome.code, 0, "只有 warn 也算过");
        handle.join().expect("假服务器线程正常结束");
    }
}
