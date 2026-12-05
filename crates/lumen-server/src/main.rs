//! `lumen` 可执行程序：解析启动参数、初始化日志与数据库、装配插件/工具/agent，
//! 最后交给 `lumen-api` 提供 HTTP 服务。
//!
//! 优先级：命令行参数 > `LUMEN_*` 环境变量 > 内置默认值。

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use lumen_agent::AgentService;
use lumen_api::AppState;
use lumen_core::config::{resolve_workspace_path, AppConfig};
use lumen_core::Result;
use lumen_mcp::McpManager;
use lumen_plugins::PluginHost;
use lumen_store::plugin_stats::utc_today;
use lumen_store::{DailyStats, Store};
use lumen_tools::ToolRegistry;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tracing_subscriber::EnvFilter;

mod audit_cli;
mod doctor_cli;
mod instance;
mod pair_cli;
mod plugin_cli;
mod schedule_cli;
mod skill_cli;

use instance::{AcquireError, InstanceLock};

const DEFAULT_LOG: &str = "lumen=info,tower_http=warn";

#[derive(Debug, Parser)]
#[command(
    name = "lumen",
    version,
    about = "Lumen — 本地优先的 AI 对话 / 工作服务",
    long_about = None
)]
struct Cli {
    /// 监听地址（默认 127.0.0.1，只给本机用）
    #[arg(long, value_name = "HOST")]
    host: Option<String>,

    /// 监听端口（默认 7787）
    #[arg(long, value_name = "PORT")]
    port: Option<u16>,

    /// 数据目录（默认系统用户数据目录下的 lumen）
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// 工作区根目录（文件工具的沙箱边界，默认 <data-dir>/workspace）
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,

    /// 插件目录（默认 <data-dir>/plugins）
    #[arg(long, global = true, value_name = "DIR")]
    plugins_dir: Option<PathBuf>,

    /// 启动后自动用浏览器打开界面（也可用 LUMEN_OPEN=1）
    #[arg(long)]
    open: bool,

    /// 访问令牌：设置后除 /api/health 外都需要 Bearer 认证
    #[arg(long, value_name = "TOKEN")]
    token: Option<String>,

    /// 日志过滤规则（等价于 RUST_LOG，例如 "lumen=debug,tower_http=warn"）
    #[arg(long, value_name = "FILTER")]
    log: Option<String>,

    /// 前端静态目录（默认用编译期内嵌的 web/dist；开发时指向 web/dist 可免重编）
    #[arg(long, value_name = "DIR")]
    web_dir: Option<PathBuf>,

    /// 子命令；不给则启动服务
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 显式启动 HTTP 服务（与不带子命令等价）
    Serve,
    /// 插件管理：列表、详情、安装、卸载、启停、校验、仓库索引
    Plugin {
        #[command(subcommand)]
        action: plugin_cli::PluginAction,
    },
    /// 设备配对：生成配对码、用配对码加入另一台机器
    Pair {
        #[command(subcommand)]
        action: pair_cli::PairAction,
    },
    /// 设备管理：列出已知设备、撤销某台设备
    Device {
        #[command(subcommand)]
        action: pair_cli::DeviceAction,
    },
    /// 审批日志：工具审批与插件授权合在一起的只读账本
    Audit(audit_cli::AuditCli),
    /// 体检：十五项固定检查 + 七项按需出现的检查（挂载类型、定时任务失败/空产出、会话引用、技能描述与冷技能，各自只在相关数据存在时出现）一次问清「现在为什么不对劲」（默认只读，不启服务；`--fix` 多做三件安全动作，并落一份缺失技能清单）
    Doctor(doctor_cli::DoctorCli),
    /// 技能库：只读地列出、查看、搜索磁盘上的技能（列表里名字后的 `~` 表示描述太短，<12 字；写与采纳留在 /skills 页）
    Skill {
        #[command(subcommand)]
        action: skill_cli::SkillAction,
    },
    /// 会话定时任务：到点把一段提示词喂给某个会话（`run` 只置到期，真正执行交给服务端调度器；`runs` 看最近几轮运行历史）
    Schedule(schedule_cli::ScheduleCli),
}

fn main() -> ExitCode {
    let mut cli = Cli::parse();

    // 插件子命令不启动服务，直接做完即退出；`take` 保住 cli 的完整性，
    // 下面的启动路径继续按原样读参数。
    match cli.command.take() {
        Some(Command::Plugin { action }) => {
            let data_dir = cli.data_dir.clone();
            return ExitCode::from(plugin_cli::run(action, data_dir) as u8);
        }
        Some(Command::Pair { action }) => {
            let data_dir = cli.data_dir.clone();
            return ExitCode::from(pair_cli::run_pair(action, data_dir) as u8);
        }
        Some(Command::Device { action }) => {
            let data_dir = cli.data_dir.clone();
            return ExitCode::from(pair_cli::run_device(action, data_dir) as u8);
        }
        Some(Command::Audit(args)) => {
            let data_dir = cli.data_dir.clone();
            return ExitCode::from(audit_cli::run(args, data_dir) as u8);
        }
        Some(Command::Skill { action }) => {
            let data_dir = cli.data_dir.clone();
            return ExitCode::from(skill_cli::run(action, data_dir) as u8);
        }
        Some(Command::Schedule(args)) => {
            let data_dir = cli.data_dir.clone();
            return ExitCode::from(schedule_cli::run(args, data_dir) as u8);
        }
        Some(Command::Doctor(mut args)) => {
            let data_dir = cli.data_dir.clone();
            // 顶层 `--token` 本来是给 serve 的；`lumen --token X doctor --remote …` 也按它走
            // （子命令自己的 `--token` 优先，其次才是这个，最后是 LUMEN_TOKEN）。
            if args.token.is_none() {
                args.token = cli.token.clone();
            }
            return ExitCode::from(doctor_cli::run(args, data_dir) as u8);
        }
        Some(Command::Serve) | None => {}
    }

    // 单独的运行时，方便在出错时干净地打印并返回退出码。
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("启动失败：创建 tokio 运行时出错：{err}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(run(cli)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("启动失败：{err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode> {
    let config = build_config(&cli)?;
    init_tracing(&config.log_level);
    config.ensure_dirs()?;

    // 0) 数据目录独占：台账与页面动作令牌都在进程内存，两个宿主指同一个目录会双计、
    //    互相覆盖插件目录索引。必须在 `Store::open` 之前把锁拿到手。
    let lock = match InstanceLock::acquire(&config.data_dir) {
        Ok(lock) => lock,
        Err(AcquireError::Busy(busy)) => {
            instance::report_busy(&busy, &config.data_dir);
            return Ok(ExitCode::from(instance::EXIT_DATA_DIR_BUSY));
        }
        Err(err) => return Err(lumen_core::Error::config(err.to_string())),
    };

    let addr = listen_addr(&config)?;
    tracing::debug!(
        host = %config.host,
        port = config.port,
        data_dir = %config.data_dir.display(),
        "配置已解析"
    );

    // 1) 存储
    let store = Store::open(config.db_path())?;

    // 1.5) 出网代理：先按设置里存的配置建客户端，再开始任何远程调用（插件扫描、
    // MCP 启动、模型发现都会出网）。环境变量只在设置为「跟随环境」时才用。
    let network_note = match store.app_settings().await {
        Ok(settings) => lumen_llm::net::configure(&settings.network),
        Err(err) => {
            tracing::warn!(error = %err, "读取设置失败，出网按直连处理");
            lumen_llm::net::configure(&Default::default())
        }
    };
    tracing::info!(network = %network_note, "出网配置");

    // 2) 插件宿主 + 扫描
    // 能力授权落在加载期：宿主通过 StoreGrants 查 `plugin_grants`（见 docs/features/plugin-capability-grants.md）。
    let plugins = lumen_api::plugins_bridge::new(&store, &config)?;
    let plugin_infos = match plugins.scan().await {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, "插件扫描失败，继续使用已入库的插件");
            plugins.list().await.unwrap_or_default()
        }
    };

    let (global_events, _) = tokio::sync::broadcast::channel(64);
    let mcp = McpManager::new(
        Arc::new(store.clone()),
        config.mcp_config_path(),
        global_events,
    );
    mcp.start_all();

    // 3) 工具注册表：内置 + 插件 + MCP
    let mut registry = ToolRegistry::with_builtins();
    // 插件工具走动态源：安装/启用/卸载插件后立刻生效，无需重启。
    registry.add_dynamic(Arc::clone(&plugins) as Arc<dyn lumen_tools::DynamicTools>);
    registry.add_dynamic(mcp.clone());
    // 远程工具：把已配对设备的只读工具挂成 remote__{deviceId}__{tool}。
    let remote =
        lumen_agent::remote::RemoteTools::new(Arc::new(store.clone()), Arc::new(config.clone()));
    registry.add_dynamic(remote);
    let tool_count = registry.len();
    let plugin_count = plugin_infos.len();

    // 4) agent
    let agent = AgentService::new(store.clone(), config.clone(), registry);
    let state = Arc::new(AppState::new(
        store,
        config.clone(),
        agent,
        plugins.clone(),
        mcp,
    ));

    // 4.5) 台账按天留存：后台把内存增量写进 `plugin_stats_daily`（不阻塞启动）。
    // 顺手复用这个 60 秒循环刷新 `<data-dir>/lumen.lock` 的心跳，不另起定时器。
    match spawn_stats_flush(state.store.clone(), state.plugins.clone(), lock.heartbeat()) {
        Some(_handle) => {}
        None => tracing::info!("插件台账按天留存已关闭（LUMEN_STATS_FLUSH_SECS=0）"),
    }

    // 4.6) 插件市场的「定期只出建议」检查（默认关闭，设置里 checkEveryHours 打开）。
    // 循环本身常驻：间隔是运行时可改的设置，改了不该要求重启；关着的时候每分钟只是
    // 读一次设置再 `continue`，代价可以忽略。
    spawn_scheduled_upgrade_checks(state.store.clone(), state.plugins.clone());

    // 4.7) 会话定时任务：15 秒一轮 tick，把到期的任务真的跑成一轮对话。
    // 执行逻辑全在 `lumen_agent::scheduler`，这里只把 `AppState` 接成它的宿主。
    lumen_agent::scheduler::spawn(ScheduleHost::new(state.clone()));

    print_banner(&config, &addr, plugin_count, tool_count);

    if config.open_browser {
        open_browser(&format!("http://{}", display_addr(&addr)));
    }

    lumen_api::serve(state, addr).await?;
    tracing::info!("已退出");
    // `lock` 在这里落到作用域末尾，`Drop` 删掉自己的锁文件；SIGINT/SIGTERM 走
    // `serve` 的优雅关闭也会回到这里。kill -9 只能靠下一次启动的陈旧检测。
    drop(lock);
    Ok(ExitCode::SUCCESS)
}

/// 台账落库周期：默认 60 秒把内存里的增量写进 `plugin_stats_daily`。
///
/// 环境变量 `LUMEN_STATS_FLUSH_SECS` 可覆盖；显式设为 `0` 表示**关闭**按天留存
/// （退回纯内存台账，重启清零）。非整数按默认处理并留一条 warning。
const STATS_FLUSH_DEFAULT_SECS: u64 = 60;
/// 修剪周期：一天扫一次过期行，别每 60 秒都做全表 DELETE。
const STATS_PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// 按天台账保留窗口（与 `lumen_store` 的默认一致）。
const STATS_RETAIN_DAYS: i64 = lumen_store::PLUGIN_STATS_RETAIN_DAYS;

/// 读 `LUMEN_STATS_FLUSH_SECS`：`None` 表示按天留存被关掉。
fn stats_flush_secs() -> Option<u64> {
    let raw = match std::env::var("LUMEN_STATS_FLUSH_SECS") {
        Ok(raw) => raw,
        Err(_) => return Some(STATS_FLUSH_DEFAULT_SECS),
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Some(STATS_FLUSH_DEFAULT_SECS);
    }
    match raw.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(secs),
        Err(_) => {
            tracing::warn!(
                value = raw,
                "LUMEN_STATS_FLUSH_SECS 不是整数，按默认 {} 秒处理",
                STATS_FLUSH_DEFAULT_SECS
            );
            Some(STATS_FLUSH_DEFAULT_SECS)
        }
    }
}

/// 起后台任务：每个周期 `stats_delta_batch()` 一次，写库成功才 `commit_stats_delta`；
/// 每 24 小时修剪一次 90 天以前的行。
///
/// 同一个 tick 顺带刷新数据目录锁的心跳（`heartbeat`），所以锁的活性与台账落库同频，
/// 不额外起定时器。任务随运行时退出，句柄不需要保留。写库/修剪失败只 `warn!`，
/// 不影响 HTTP 服务。
fn spawn_stats_flush(
    store: Store,
    plugins: Arc<PluginHost>,
    heartbeat: instance::Heartbeat,
) -> Option<JoinHandle<()>> {
    let period = Duration::from_secs(stats_flush_secs()?);
    tracing::info!(
        secs = period.as_secs(),
        retain_days = STATS_RETAIN_DAYS,
        "插件台账按天留存已启用"
    );
    let handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(period);
        // 落库是增量语义，错过几个 tick 不会丢数据；按 Delay 排，避免补 tick 打满 CPU。
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut prune_at = Instant::now() + STATS_PRUNE_EVERY;
        loop {
            ticker.tick().await;
            // 先续心跳：即使下面的落库卡住，别的进程也能看出这个宿主还活着。
            heartbeat.touch();
            flush_plugin_stats(&store, &plugins).await;
            if Instant::now() >= prune_at {
                prune_at = Instant::now() + STATS_PRUNE_EVERY;
                match store.prune_plugin_stats_daily(STATS_RETAIN_DAYS).await {
                    Ok(0) => {}
                    Ok(removed) => tracing::debug!(removed, "修剪过期插件台账"),
                    Err(err) => tracing::warn!(error = %err, "修剪插件台账失败"),
                }
            }
        }
    });
    Some(handle)
}

/// 定期检查的醒着节奏：60 秒看一眼「到点没有」，到点才真算。
///
/// 与台账循环的区别有两处：**不写库**（结果只留在 `routes::plugins` 的进程内快照，
/// 重启清零），**不装东西**（只算 `upgrade_plan`，安装器那条路一个字都不碰）。
/// 判据与计算都在 `lumen_api::routes::plugins` 里，这里只负责「每 60 秒问一次」。
fn spawn_scheduled_upgrade_checks(store: Store, plugins: Arc<PluginHost>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(
            lumen_api::routes::plugins::SCHEDULED_CHECK_TICK_SECS,
        ));
        // 错过就往后排：检查是「过期即补一次」，补一串 tick 只会白算。
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let settings = match store.app_settings().await {
                Ok(settings) => settings,
                Err(err) => {
                    tracing::warn!(error = %err, "读设置失败，跳过这一轮插件市场定期检查");
                    continue;
                }
            };
            match lumen_api::routes::plugins::scheduled_check_tick(&plugins, &settings.plugins)
                .await
            {
                lumen_api::routes::plugins::ScheduledTick::Off => {}
                lumen_api::routes::plugins::ScheduledTick::NotDue => {}
                lumen_api::routes::plugins::ScheduledTick::Done(report) => tracing::info!(
                    hours = report.every_hours,
                    sources = report.summary.sources,
                    upgradable = report.summary.upgradable,
                    blocked = report.summary.blocked,
                    checked_at = %report.checked_at,
                    next_check_at = %report.next_check_at,
                    "插件市场定期检查完成（只出建议，没有安装任何东西）"
                ),
            }
        }
    })
}

/// 把当前增量写进 `plugin_stats_daily`：**两段式**——先取批次，写库成功才提交水位。
///
/// - `stats_delta_batch` 取的时候不推进水位，所以某一轮写库失败不再等于「丢掉这一分钟」；
/// - 提交推进的是批次自己那份差，批次取走之后新记的调用不会被一起标成已提交；
/// - 任意一条写失败就整批不提交，下一轮连同新流量重写一遍。代价是同一轮里已经写成功的
///   那几条会再累加一次（最多偏大一个周期的量），换来的是失败条目一条不丢。
async fn flush_plugin_stats(store: &Store, plugins: &PluginHost) {
    let batch = plugins.stats_delta_batch();
    if batch.is_empty() {
        return;
    }
    let day = utc_today();
    let now = lumen_core::time::now_iso();
    let mut written = 0usize;
    let mut failed = 0usize;
    for (plugin_id, delta) in &batch.entries {
        let row = DailyStats {
            plugin_id: plugin_id.clone(),
            day: day.clone(),
            calls: i64::try_from(delta.calls).unwrap_or(i64::MAX),
            failures: i64::try_from(delta.failures).unwrap_or(i64::MAX),
            hook_runs: i64::try_from(delta.hook_runs).unwrap_or(i64::MAX),
            hook_denials: i64::try_from(delta.hook_denials).unwrap_or(i64::MAX),
            timeouts: i64::try_from(delta.timeouts).unwrap_or(i64::MAX),
            total_micros: i64::try_from(delta.total_micros).unwrap_or(i64::MAX),
            max_micros: i64::try_from(delta.max_micros).unwrap_or(i64::MAX),
            last_error: delta.last_error.clone(),
            updated_at: now.clone(),
        };
        let mut attempt = 0u32;
        let result = loop {
            match store.upsert_plugin_stats_daily(&row).await {
                // busy/IO 抖动多半 200ms 内自愈，重试两次能少很多「整批重写」。
                Err(err) if attempt < 2 => {
                    attempt += 1;
                    tracing::debug!(
                        plugin = %plugin_id,
                        attempt,
                        error = %err,
                        "插件台账落库失败，稍后重试"
                    );
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                other => break other,
            }
        };
        match result {
            Ok(()) => written += 1,
            Err(err) => {
                failed += 1;
                tracing::warn!(
                    plugin = %plugin_id,
                    generation = batch.generation,
                    error = %err,
                    "插件台账落库失败（这批不提交，下一轮重来）"
                );
            }
        }
    }
    if failed == 0 {
        // 全部写成功才推进水位：下一轮只报新流量。
        debug_assert!(plugins.commit_stats_delta(batch.generation));
        if written > 0 {
            tracing::debug!(plugins = written, day = %day, "插件台账已落库");
        }
    } else {
        tracing::warn!(
            failed,
            total = batch.len(),
            generation = batch.generation,
            "插件台账本轮未提交，下一轮重试"
        );
    }
}

/// 合并 CLI / 环境变量 / 默认值，得到最终运行配置。
fn build_config(cli: &Cli) -> Result<AppConfig> {
    // None 时 AppConfig::resolve 会读 LUMEN_DATA_DIR 或回落到默认目录。
    let data_dir = cli.data_dir.clone().map(absolute);

    let web_dir = cli
        .web_dir
        .clone()
        .or_else(|| env_non_empty("LUMEN_WEB_DIR").map(PathBuf::from));
    let mut config = AppConfig::resolve(data_dir, web_dir.map(absolute))?;

    if let Some(host) = cli.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        config.host = host.to_string();
    } else if let Some(host) = env_non_empty("LUMEN_HOST") {
        config.host = host;
    }

    if let Some(port) = cli.port {
        config.port = port;
    }

    if let Some(token) = cli.token.as_deref() {
        let token = token.trim();
        config.token = if token.is_empty() {
            None
        } else {
            Some(token.to_string())
        };
    }

    // 工作区：CLI > LUMEN_WORKSPACE > <data-dir>/workspace
    let workspace = cli
        .workspace
        .clone()
        .or_else(|| env_non_empty("LUMEN_WORKSPACE").map(PathBuf::from));
    if let Some(workspace) = workspace {
        let workspace = absolute(workspace);
        std::fs::create_dir_all(&workspace).map_err(|err| {
            lumen_core::Error::config(format!(
                "创建工作区目录 {} 失败：{err}",
                workspace.display()
            ))
        })?;
        config.workspace_root = workspace;
    }
    // 相对路径拒绝：工作区必须是绝对路径，避免“文件工具跑在奇怪目录”。
    if !config.workspace_root.is_absolute() {
        config.workspace_root =
            resolve_workspace_path(&config.data_dir, &config.workspace_root.to_string_lossy())?;
    }

    // 插件目录：CLI > LUMEN_PLUGINS_DIR > <data-dir>/plugins
    let plugins_dir = cli
        .plugins_dir
        .clone()
        .or_else(|| env_non_empty("LUMEN_PLUGINS_DIR").map(PathBuf::from));
    if let Some(dir) = plugins_dir {
        config.plugins_dir = absolute(dir);
    }

    // 打开浏览器是 opt-in：CLI 或 LUMEN_OPEN 真值才开（覆盖 AppConfig 的默认 true）。
    config.open_browser = cli.open || env_truthy("LUMEN_OPEN");

    // 日志：CLI --log > LUMEN_LOG > 默认
    config.log_level = cli
        .log
        .as_deref()
        .map(str::trim)
        .filter(|filter| !filter.is_empty())
        .map(str::to_string)
        .or_else(|| env_non_empty("LUMEN_LOG"))
        .unwrap_or_else(|| DEFAULT_LOG.to_string());

    Ok(config)
}

fn init_tracing(filter: &str) {
    let env_filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(filter))
        .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(false)
        .compact()
        .try_init();
}

fn listen_addr(config: &AppConfig) -> Result<SocketAddr> {
    let host = config.host.trim();
    let target = (host, config.port);
    target
        .to_socket_addrs()
        .map_err(|err| {
            lumen_core::Error::config(format!(
                "无法解析监听地址 {host}:{}：{err}（检查 --host 是否写对）",
                config.port
            ))
        })?
        .next()
        .ok_or_else(|| {
            lumen_core::Error::config(format!("监听地址 {host}:{} 没有任何可用的 IP", config.port))
        })
}

fn display_addr(addr: &SocketAddr) -> String {
    // IPv6 需要方括号
    if addr.is_ipv6() {
        format!("[{}]:{}", addr.ip(), addr.port())
    } else {
        addr.to_string()
    }
}

/// `AppState` 到 [`lumen_agent::scheduler::ScheduleHost`] 的适配器。
///
/// 为什么要这一层：`lumen-api` 依赖 `lumen-agent`，反向引用 `AppState` 会成环。
/// 调度器因此只认一个五方法的 trait，由这里把 `/cancel` 共用的「回合登记」转进去——
/// 定时回合会占住 `cancels` 表，HTTP 那边 `is_running` 看得见它，两个回合不会同时写
/// 同一个会话。
struct ScheduleHost {
    state: Arc<AppState>,
}

impl ScheduleHost {
    fn new(state: Arc<AppState>) -> Arc<Self> {
        Arc::new(Self { state })
    }
}

impl lumen_agent::scheduler::ScheduleHost for ScheduleHost {
    fn store(&self) -> &Store {
        &self.state.store
    }

    fn agent(&self) -> &AgentService {
        &self.state.agent
    }

    fn begin_turn(&self, session_id: &str) -> Arc<std::sync::atomic::AtomicBool> {
        self.state.begin_turn(session_id)
    }

    fn finish_turn(&self, session_id: &str) {
        self.state.finish_turn(session_id);
    }

    fn is_running(&self, session_id: &str) -> bool {
        self.state.is_running(session_id)
    }
}

fn print_banner(config: &AppConfig, addr: &SocketAddr, plugins: usize, tools: usize) {
    let url = format!("http://{}", display_addr(addr));
    println!("Lumen {}", lumen_api::VERSION);
    println!("  监听地址 : {url}");
    println!("  数据目录 : {}", config.data_dir.display());
    println!("  工作区   : {}", config.workspace_root.display());
    println!("  插件目录 : {}", config.plugins_dir.display());
    println!("  插件     : {plugins} 个");
    println!("  工具     : {tools} 个");
    if config.token.is_some() {
        println!("  认证     : 已开启（Authorization: Bearer <token>）");
    } else {
        println!("  认证     : 未设置 token（仅建议本机使用）");
    }
    println!("  Ctrl-C   : 优雅退出");
}

fn open_browser(url: &str) {
    let url = url.to_string();
    tokio::spawn(async move {
        let result = open_command(&url).await;
        if let Err(err) = result {
            tracing::warn!(%url, error = %err, "自动打开浏览器失败，请手动访问");
        }
    });
}

async fn open_command(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        tokio::process::Command::new("open")
            .arg(url)
            .status()
            .await?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        tokio::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .status()
            .await?;
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        tokio::process::Command::new("xdg-open")
            .arg(url)
            .status()
            .await?;
        Ok(())
    }
}

fn absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::path::absolute(&path).unwrap_or(path)
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_truthy(key: &str) -> bool {
    match env_non_empty(key) {
        Some(value) => matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => false,
    }
}

/// 让 `Path` 的导入在非 Unix 平台上也被使用（避免 cfg 差异导致告警）。
#[allow(dead_code)]
fn _assert_path_type(path: &Path) -> &Path {
    path
}
