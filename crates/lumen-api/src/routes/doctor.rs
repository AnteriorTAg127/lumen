//! 体检：`GET /api/doctor` 与 `lumen doctor [--json]` 共用的十项检查。
//!
//! 与诊断包（[`super::diagnostics`]）的分工：诊断包是「一大坨状态」，给人贴工单；
//! 体检是**一组检查项**，每项一句结论 + 一句该怎么办。两者都不写数据目录。
//!
//! 三条硬规则（`tests/doctor.rs` 逐条钉住）：
//!
//! 1. **形状固定**：`id` / `level` / `title` / `detail` / `hint` / `facts`。
//!    `id` 是稳定契约（[`CHECK_IDS`]），改名等于破坏脚本与截图。
//! 2. **等级语义写死**：`fail` = 现在就坏了（数据写不进、库版本对不上、插件崩过）；
//!    `warn` = 能用但有坑；`ok` = 没事。`warn` 不升级成 `fail` 来吓人，
//!    也不为了好看把该报的坑吞成 `ok`。
//! 3. **每项都有 `hint`**：一句话说清点哪、跑哪条命令。没有可操作建议的检查项不要加。
//!
//! 只读：唯一一次写是 `data-dir` 的探针文件（写完立刻删）。不做出网探测
//! （`network` 只报配置，真探测在 `POST /api/network/test`），不遍历 `target/`
//! （那是构建目录，不是运行数据）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use lumen_core::config::AppConfig;
use lumen_core::models::{AppSettings, PluginInfo, Provider, ProviderKind};
use lumen_plugins::grants::declared_of;
use lumen_plugins::registry::dependency_graph;
use lumen_store::Store;
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::IntoApi;
use crate::{plugins_bridge, ApiResult, AppState, VERSION};

/// 检查项 id，顺序即输出顺序。**这是对外契约**，改名 = 破坏兼容。
pub const CHECK_IDS: [&str; 10] = [
    "data-dir",
    "instance-lock",
    "database",
    "plugins",
    "plugin-grants",
    "providers",
    "network",
    "disk",
    "backup",
    "upgrade",
];

/// 实例锁文件名（与 `crates/lumen-server/src/instance.rs` 的 `LOCK_FILE` 同一个）。
///
/// 这里只读不建：`lumen-api` 不能反过来依赖 `lumen-server`（依赖方向是 server → api），
/// 所以锁文件的解析在体检这边重写一遍，字段名与那边保持一字不差。
const LOCK_FILE: &str = "lumen.lock";
/// 心跳多久算不新鲜：与 `instance.rs` 的 `HEARTBEAT_STALE_MS` 对齐（5 分钟）。
const HEARTBEAT_STALE_SECS: i64 = 5 * 60;
/// 各「列」最多列几个 id：多了贴到工单里也没人看。
const TOP_N: usize = 5;
/// `detail` / `reason` 截断长度（按字符，不按字节）。
const CLIP_CHARS: usize = 160;
/// `workspace/` 超过这个大小给 warn（2 GiB）。
const WORKSPACE_WARN_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// WAL 超过这个大小给 warn（256 MiB）：说明 checkpoint 一直没跟上。
const WAL_WARN_BYTES: u64 = 256 * 1024 * 1024;
/// 备份最多允许这么多天前（7 天）。
const BACKUP_MAX_AGE_DAYS: i64 = 7;
/// 导出目录名：dataDir 下的 `exports/`。
const EXPORTS_DIR: &str = "exports";

/// 检查项的等级。序列化成 `ok` / `warn` / `fail`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// 没事。
    Ok,
    /// 能用，但有坑。
    Warn,
    /// 现在就坏了。
    Fail,
}

impl Level {
    /// 小写名字（CLI 的 `[ok]` 与 JSON 里的 `level` 同一串字符）。
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Fail => "fail",
        }
    }
}

/// 一项检查。字段名就是 JSON 里的名字（`camelCase` 在这几个键上本来就一样）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// 稳定 id，见 [`CHECK_IDS`]。
    pub id: &'static str,
    /// 等级。
    pub level: Level,
    /// 一句话标题（人话，不带具体值）。
    pub title: &'static str,
    /// 这一项现在到底怎么样（带真实值）。
    pub detail: String,
    /// 该点哪 / 跑哪条命令。
    pub hint: String,
    /// 机器可读的补充事实（计数、字节数、id 列表，最多 [`TOP_N`] 条）。
    pub facts: Value,
}

/// 汇总：三项相加一定等于 `checks.len()`。
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    /// 没事的项数。
    pub ok: usize,
    /// 有坑的项数。
    pub warn: usize,
    /// 坏了的项数。
    pub fail: usize,
}

/// `GET /api/doctor` 的整个响应体；CLI 的 `--json` 原样打它。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// 十项检查，顺序同 [`CHECK_IDS`]。
    pub checks: Vec<Check>,
    /// 按等级计数。
    pub summary: Summary,
    /// 生成时刻（UTC，秒级）。
    pub generated_at: String,
    /// 程序版本。
    pub version: &'static str,
}

/// 受保护路由：`/doctor` 需要令牌，且只读。
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new().route("/doctor", get(doctor))
}

async fn doctor(State(state): State<Arc<AppState>>) -> ApiResult<Json<Report>> {
    // 走宿主而不是直接读表：宿主手里的 `status` 才是「现在」加载出来的那份。
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    Ok(Json(report(&state.store, &state.config, &plugins).await))
}

/// 跑一遍十项检查。路由与 `lumen doctor` 都走这里，判定只有一份。
pub async fn report(store: &Store, config: &AppConfig, plugins: &[PluginInfo]) -> Report {
    let settings = store.app_settings().await.map_err(|err| err.to_string());
    let providers = store.list_providers().await.map_err(|err| err.to_string());
    let http = http_grants(store, plugins).await;

    let checks = vec![
        data_dir_check(config),
        instance_lock_check(config),
        database_check(store, config).await,
        plugins_check(plugins),
        plugin_grants_check(plugins, &http),
        providers_check(&settings, &providers),
        network_check(&settings),
        disk_check(config),
        backup_check(config),
        upgrade_check(&settings),
    ];
    debug_assert!(
        checks.iter().map(|item| item.id).eq(CHECK_IDS),
        "检查项顺序与 CHECK_IDS 不一致"
    );

    let mut summary = Summary::default();
    for check in &checks {
        match check.level {
            Level::Ok => summary.ok += 1,
            Level::Warn => summary.warn += 1,
            Level::Fail => summary.fail += 1,
        }
    }

    Report {
        checks,
        summary,
        generated_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        version: VERSION,
    }
}

// ---------------------------------------------------------------------------
// 1) data-dir：真的写一个文件再删
// ---------------------------------------------------------------------------

fn data_dir_check(config: &AppConfig) -> Check {
    const ID: &str = "data-dir";
    const TITLE: &str = "数据目录可写";
    let dir = &config.data_dir;
    let probe_name = format!(".doctor-{}-{}.tmp", std::process::id(), nanos());
    let probe = dir.join(&probe_name);

    if !dir.is_dir() {
        return check(
            ID,
            Level::Fail,
            TITLE,
            format!("数据目录不存在：{}", dir.display()),
            "用 --data-dir 指到一个已存在、且当前用户可写的目录，或先启动一次服务让它自己建。",
            json!({ "dir": tail(&dir.to_string_lossy()), "exists": false }),
        );
    }

    match std::fs::write(&probe, b"lumen doctor probe\n") {
        Ok(()) => {
            let removed = std::fs::remove_file(&probe).is_ok();
            if removed {
                check(
                    ID,
                    Level::Ok,
                    TITLE,
                    "写入并删除探针文件成功".to_string(),
                    "数据目录可写，不用做什么。",
                    json!({ "dir": tail(&dir.to_string_lossy()), "exists": true, "removed": true }),
                )
            } else {
                check(
                    ID,
                    Level::Warn,
                    TITLE,
                    format!("写进去了，但删不掉探针文件：{probe_name}"),
                    "手动删掉 <dataDir> 下的 .doctor-*.tmp；删不掉说明目录权限或挂载有问题。",
                    json!({ "dir": tail(&dir.to_string_lossy()), "exists": true, "removed": false }),
                )
            }
        }
        Err(err) => check(
            ID,
            Level::Fail,
            TITLE,
            format!("写不进 {}：{err}", dir.display()),
            "确认目录属主与权限（chmod u+rwx），或把 --data-dir 指到可写位置（磁盘满了也报这个错）。",
            json!({ "dir": tail(&dir.to_string_lossy()), "exists": true, "error": clip(&err.to_string()) }),
        ),
    }
}

// ---------------------------------------------------------------------------
// 2) instance-lock：锁文件 / 心跳 / 本进程是否持锁
// ---------------------------------------------------------------------------

/// 锁文件里我们关心的那几个字段。
struct LockRecord {
    pid: u32,
    heartbeat_at: String,
}

fn instance_lock_check(config: &AppConfig) -> Check {
    const ID: &str = "instance-lock";
    const TITLE: &str = "实例锁";
    let path = config.data_dir.join(LOCK_FILE);
    let self_pid = std::process::id();

    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return check(
                ID,
                Level::Ok,
                TITLE,
                "没有锁文件：这个数据目录当前没有宿主独占（服务没起，或锁被删了）".to_string(),
                "启动 lumen serve 会重新写 lumen.lock；服务正开着却看不到锁文件，重启一次让它重新落盘。",
                json!({ "lockFile": LOCK_FILE, "present": false, "heldByThisProcess": false }),
            );
        }
        Err(err) => {
            return check(
                ID,
                Level::Warn,
                TITLE,
                format!("锁文件读不出来：{err}"),
                "确认 <dataDir>/lumen.lock 的权限；读不了就删掉它再启动（下次启动会按陈旧锁接管）。",
                json!({ "lockFile": LOCK_FILE, "present": true, "error": clip(&err.to_string()) }),
            );
        }
    };

    let Some(record) = parse_lock(&text) else {
        return check(
            ID,
            Level::Warn,
            TITLE,
            "锁文件内容解析不了（可能是上次写到一半被打断）".to_string(),
            "删掉 <dataDir>/lumen.lock 后重启服务；下次启动本来也会按陈旧锁接管。",
            json!({ "lockFile": LOCK_FILE, "present": true, "parseable": false }),
        );
    };

    let age = heartbeat_age(&record.heartbeat_at);
    let held_by_self = record.pid == self_pid;
    let alive = process_alive(record.pid);
    let facts = json!({
        "lockFile": LOCK_FILE,
        "present": true,
        "holderPid": record.pid,
        "heldByThisProcess": held_by_self,
        "heartbeatAt": record.heartbeat_at,
        "heartbeatAgeSecs": age,
        "holderAlive": alive,
    });

    if held_by_self {
        return match age {
            Some(secs) if secs > HEARTBEAT_STALE_SECS => check(
                ID,
                Level::Warn,
                TITLE,
                format!("本进程持锁（pid {}），但心跳 {} 秒没刷新", record.pid, secs),
                "心跳由 60 秒的台账循环刷新；停太久说明那个循环卡住了，看日志里的 stats flush 报错。",
                facts,
            ),
            _ => check(
                ID,
                Level::Ok,
                TITLE,
                format!("本进程持锁（pid {}），{}", record.pid, age_text(age)),
                "锁与心跳都正常，不用做什么。",
                facts,
            ),
        };
    }

    match alive {
        Some(false) => check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "锁文件指向已退出的 pid {}（上次可能被强杀），本进程未持锁",
                record.pid
            ),
            "不用手动删：下次启动会接管陈旧锁；若启动报「数据目录被占用」，再删 <dataDir>/lumen.lock。",
            facts,
        ),
        Some(true) => {
            let is_lumen = process_is_lumen(record.pid);
            if is_lumen == Some(false) {
                check(
                    ID,
                    Level::Warn,
                    TITLE,
                    format!("锁文件指向 pid {}，但那个进程不是 lumen（pid 被复用过）", record.pid),
                    "删掉 <dataDir>/lumen.lock 后重启服务；除此之外不用做什么。",
                    facts,
                )
            } else if matches!(age, Some(secs) if secs > HEARTBEAT_STALE_SECS) {
                check(
                    ID,
                    Level::Warn,
                    TITLE,
                    format!(
                        "数据目录由 pid {} 持有，但心跳 {} 秒没刷新（进程可能被挂起）",
                        record.pid, age.unwrap_or_default()
                    ),
                    "看那个进程是不是被 SIGSTOP / 调试器停住了（ps -o stat= -p <pid>）；恢复后心跳会自己回来。",
                    facts,
                )
            } else {
                check(
                    ID,
                    Level::Ok,
                    TITLE,
                    format!(
                        "数据目录由另一个宿主持有（pid {}，{}），本进程未持锁",
                        record.pid,
                        age_text(age)
                    ),
                    "正常：一个数据目录只给一个宿主用。要在同一份数据上再起一个进程，请换 --data-dir。",
                    facts,
                )
            }
        }
        None => check(
            ID,
            Level::Ok,
            TITLE,
            format!(
                "数据目录由 pid {} 持有（本进程未持锁），{}",
                record.pid,
                age_text(age)
            ),
            "这个平台查不了进程存活，只能看心跳；心跳不新鲜时重启服务即可。",
            facts,
        ),
    }
}

fn parse_lock(text: &str) -> Option<LockRecord> {
    let value: Value = serde_json::from_str(text).ok()?;
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
    if pid == 0 {
        return None;
    }
    Some(LockRecord {
        pid,
        heartbeat_at: value.get("heartbeatAt")?.as_str()?.trim().to_string(),
    })
}

fn heartbeat_age(iso: &str) -> Option<i64> {
    let at = DateTime::parse_from_rfc3339(iso).ok()?;
    Some(
        Utc::now()
            .signed_duration_since(at.with_timezone(&Utc))
            .num_seconds(),
    )
}

fn age_text(age: Option<i64>) -> String {
    match age {
        Some(secs) if secs < 0 => "心跳时间在未来（时钟不同步）".to_string(),
        Some(secs) if secs < 120 => format!("心跳 {secs} 秒前"),
        Some(secs) => format!("心跳 {} 分钟前", secs / 60),
        None => "心跳时间读不出来".to_string(),
    }
}

/// `Some(false)` 只在能确定进程不存在时返回；平台不支持就 `None`（不冤枉人）。
fn process_alive(pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        Some(Path::new(&format!("/proc/{pid}")).exists())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// 进程名里有没有 `lumen`（pid 复用检测）。
fn process_is_lumen(pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(comm.trim().contains("lumen"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

// ---------------------------------------------------------------------------
// 3) database：版本 / quick_check / WAL
// ---------------------------------------------------------------------------

async fn database_check(store: &Store, config: &AppConfig) -> Check {
    const ID: &str = "database";
    const TITLE: &str = "数据库";
    let expected = lumen_store::schema::SCHEMA_VERSION;
    let db = config.db_path();
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    let db_bytes = file_size(&db);
    let wal_bytes = file_size(&wal);

    let probe = store
        .call(|conn| {
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .map_err(|err| {
                    lumen_core::Error::internal(format!("读 user_version 失败：{err}"))
                })?;
            // `quick_check` 只做结构校验，比 `integrity_check` 快得多，适合随叫随到。
            let quick: String = conn
                .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
                .unwrap_or_else(|err| format!("失败：{err}"));
            Ok((version, quick))
        })
        .await;

    let facts = |version: Option<i64>, quick: &str| {
        json!({
            "schemaVersion": version,
            "expectedSchemaVersion": expected,
            "quickCheck": clip(quick),
            "databaseBytes": db_bytes,
            "walBytes": wal_bytes,
        })
    };

    let (version, quick) = match probe {
        Ok(value) => value,
        Err(err) => {
            return check(
                ID,
                Level::Fail,
                TITLE,
                format!("查不了库：{err}"),
                "备份 <dataDir>/lumen.db 后重启服务；一直读不出来就用最近一次导出恢复。",
                facts(None, "未执行"),
            );
        }
    };

    let quick_ok = quick.trim() == "ok";
    let mut problems = Vec::new();
    if version != expected {
        let direction = if version > expected {
            "库比程序新（程序降级过？）"
        } else {
            "库比程序旧（程序升级过但迁移没跑？）"
        };
        problems.push(format!(
            "user_version {version} ≠ 程序 {expected}，{direction}"
        ));
    }
    if !quick_ok {
        problems.push(format!("quick_check 不通过：{}", clip(&quick)));
    }

    if !problems.is_empty() {
        return check(
            ID,
            Level::Fail,
            TITLE,
            problems.join("；"),
            "先备份 <dataDir>/lumen.db；库比程序新就升级 Lumen，旧就重启让它迁移；quick_check 不过就用最近一次导出恢复。",
            facts(Some(version), &quick),
        );
    }

    if wal_bytes > WAL_WARN_BYTES {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "user_version {version} 与程序一致、quick_check 通过，但 WAL 有 {}（checkpoint 跟不上）",
                human_bytes(wal_bytes)
            ),
            "重启服务会做一次 checkpoint；也可以 `sqlite3 <dataDir>/lumen.db 'PRAGMA wal_checkpoint(TRUNCATE)'`。",
            facts(Some(version), &quick),
        );
    }

    check(
        ID,
        Level::Ok,
        TITLE,
        format!(
            "user_version {version} 与程序一致；quick_check 通过；库 {}，WAL {}",
            human_bytes(db_bytes),
            human_bytes(wal_bytes)
        ),
        "库结构与版本都对得上，不用做什么。",
        facts(Some(version), &quick),
    )
}

// ---------------------------------------------------------------------------
// 4) plugins：装了多少、谁没加载
// ---------------------------------------------------------------------------

fn plugins_check(plugins: &[PluginInfo]) -> Check {
    const ID: &str = "plugins";
    const TITLE: &str = "插件加载";
    let installed = plugins.len();
    let loaded = plugins
        .iter()
        .filter(|item| item.status == "loaded")
        .count();
    let disabled: Vec<&PluginInfo> = plugins
        .iter()
        .filter(|item| item.status == "disabled")
        .collect();
    let blocked: Vec<&PluginInfo> = plugins
        .iter()
        .filter(|item| item.status == "blocked")
        .collect();
    let errored: Vec<&PluginInfo> = plugins
        .iter()
        .filter(|item| item.status == "error")
        .collect();
    let crashed: Vec<&PluginInfo> = plugins
        .iter()
        .filter(|item| item.last_crash.is_some())
        .collect();
    let graph = dependency_graph(plugins);

    let facts = json!({
        "installed": installed,
        "loaded": loaded,
        "disabled": ids(&disabled),
        "blocked": rows(&blocked),
        "error": rows(&errored),
        "crashes": ids(&crashed),
        "missingDependencies": graph
            .missing
            .iter()
            .take(TOP_N)
            .map(|(plugin, need)| json!({ "plugin": plugin, "need": need }))
            .collect::<Vec<_>>(),
    });

    if let Some(plugin) = crashed.first() {
        let crash = plugin.last_crash.as_ref();
        let detail = crash
            .map(|item| {
                format!(
                    "{} 上次崩溃：{} @ {}（{}）",
                    plugin.id,
                    item.kind,
                    item.op,
                    clip(&item.detail)
                )
            })
            .unwrap_or_else(|| format!("{} 上次崩溃过", plugin.id));
        return check(
            ID,
            Level::Fail,
            TITLE,
            detail,
            "看 `lumen plugin logs <id>` 定位；同一个插件反复崩就先 `lumen plugin disable <id>`，别让它继续拖回合。",
            facts,
        );
    }

    if !errored.is_empty() {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "{} 个已装，{} 个加载失败（error）：{}",
                installed,
                errored.len(),
                reason_list(&errored)
            ),
            "`lumen plugin info <id>` 看 lastError；缺依赖用 `lumen plugin deps <id>` 查，装依赖或卸载该插件。",
            facts,
        );
    }

    if !blocked.is_empty() {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "{} 个已装，{} 个被能力闸门挡住（blocked）：{}",
                installed,
                blocked.len(),
                ids(&blocked).join("、")
            ),
            "在「插件」页勾选它申请的能力，或 `lumen plugin grant <id> <capability>`；不用的插件直接停用。",
            facts,
        );
    }

    let detail = if disabled.is_empty() {
        format!("{installed} 个已装，全部加载")
    } else {
        format!(
            "{installed} 个已装，{loaded} 个加载，{} 个停用（你自己关的）",
            disabled.len()
        )
    };
    check(
        ID,
        Level::Ok,
        TITLE,
        detail,
        "插件都装好了；要加新的用 `lumen plugin install <id>`。",
        facts,
    )
}

// ---------------------------------------------------------------------------
// 5) plugin-grants：申请了 http 却没授权
// ---------------------------------------------------------------------------

/// 每个声明了 `http` 的插件：是否已授权。第二个值只在读授权表失败时是 `Some`。
type HttpGrants = (Vec<(String, bool)>, Option<String>);

async fn http_grants(store: &Store, plugins: &[PluginInfo]) -> HttpGrants {
    let mut out = Vec::new();
    for plugin in plugins {
        if !declared_of(plugin).iter().any(|cap| cap == "http") {
            continue;
        }
        // 直接读表而不是 `grant_view`：后者会顺手补 `auto` 授权（写库），
        // 体检不该改被体检的东西。`http` 从来不是默认能力，读表就够判断。
        match store.list_grants(&plugin.id).await {
            Ok(granted) => out.push((plugin.id.clone(), granted.iter().any(|cap| cap == "http"))),
            Err(err) => return (out, Some(err.to_string())),
        }
    }
    (out, None)
}

fn plugin_grants_check(plugins: &[PluginInfo], http: &HttpGrants) -> Check {
    const ID: &str = "plugin-grants";
    const TITLE: &str = "插件高风险能力授权";
    let (entries, error) = http;
    let pending: Vec<&str> = entries
        .iter()
        .filter(|(_, granted)| !granted)
        .map(|(id, _)| id.as_str())
        .collect();
    let granted: Vec<&str> = entries
        .iter()
        .filter(|(_, granted)| *granted)
        .map(|(id, _)| id.as_str())
        .collect();
    let declared_http = plugins
        .iter()
        .filter(|plugin| declared_of(plugin).iter().any(|cap| cap == "http"))
        .count();

    let facts = json!({
        "httpRequested": declared_http,
        "httpPending": pending.iter().take(TOP_N).collect::<Vec<_>>(),
        "httpGranted": granted.iter().take(TOP_N).collect::<Vec<_>>(),
    });

    if let Some(err) = error {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!("读不出授权表，没法判断 http 有没有被授权：{err}"),
            "先看 `database` 项；库读不出来时这一项也判不了。",
            facts,
        );
    }

    if !pending.is_empty() {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "{declared_http} 个插件申请了 http，其中 {} 个没授权（现在被挡在 blocked）：{}",
                pending.len(),
                pending.iter().take(TOP_N).copied().collect::<Vec<_>>().join("、")
            ),
            "确实要联网就在「插件」页勾选 http，或 `lumen plugin grant <id> http`；不需要就卸载/停用该插件——默认不给是对的。",
            facts,
        );
    }

    let detail = if declared_http == 0 {
        "没有插件申请 http".to_string()
    } else {
        format!("{declared_http} 个插件申请了 http，都已授权")
    };
    check(
        ID,
        Level::Ok,
        TITLE,
        detail,
        "高风险能力没有悬空的；新增插件后记得回来确认一次。",
        facts,
    )
}

// ---------------------------------------------------------------------------
// 6) providers：有没有能用的对话提供商
// ---------------------------------------------------------------------------

fn providers_check(
    settings: &Result<AppSettings, String>,
    providers: &Result<Vec<Provider>, String>,
) -> Check {
    const ID: &str = "providers";
    const TITLE: &str = "对话提供商";
    let settings = match settings {
        Ok(settings) => settings,
        Err(err) => return read_fail(ID, TITLE, "应用设置", err),
    };
    let providers = match providers {
        Ok(providers) => providers,
        Err(err) => return read_fail(ID, TITLE, "提供商表", err),
    };

    // `Jev` 只做决策、不产出对话流，不能算「能聊天」。
    let chat: Vec<&Provider> = providers
        .iter()
        .filter(|item| item.enabled && item.kind != ProviderKind::Jev)
        .collect();
    let missing_key: Vec<&str> = chat
        .iter()
        .filter(|item| item.kind != ProviderKind::Mock)
        .filter(|item| {
            item.api_key
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .is_empty()
        })
        .map(|item| item.id.as_str())
        .collect();
    let insecure: Vec<&str> = chat
        .iter()
        .filter(|item| {
            item.base_url
                .trim()
                .to_ascii_lowercase()
                .starts_with("http://")
        })
        .map(|item| item.id.as_str())
        .collect();
    let default_id = settings.default_provider_id.clone();
    let default_broken = default_id
        .as_deref()
        .filter(|id| !chat.iter().any(|item| item.id == **id))
        .map(|id| (*id).to_string());

    let facts = json!({
        "chatProviders": chat.len(),
        "providers": providers.len(),
        "missingApiKey": missing_key.iter().take(TOP_N).collect::<Vec<_>>(),
        "insecureBaseUrl": insecure.iter().take(TOP_N).collect::<Vec<_>>(),
        "defaultProviderId": default_id,
        "defaultProviderUsable": default_broken.is_none(),
    });

    if chat.is_empty() {
        return check(
            ID,
            Level::Fail,
            TITLE,
            format!("{} 个提供商里没有一个是启用中的对话模型", providers.len()),
            "「设置 → 模型」里启用一个提供商（OpenAI 兼容 / Anthropic / Gemini / MiniMax），或先用手边的 Mock 跑通链路。",
            facts,
        );
    }

    let mut problems = Vec::new();
    if !missing_key.is_empty() {
        problems.push(format!(
            "{} 个没填 apiKey（调用会 401）：{}",
            missing_key.len(),
            missing_key
                .iter()
                .take(TOP_N)
                .copied()
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if !insecure.is_empty() {
        problems.push(format!(
            "{} 个用 http:// 明文（密钥与内容裸奔）：{}",
            insecure.len(),
            insecure
                .iter()
                .take(TOP_N)
                .copied()
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if let Some(id) = &default_broken {
        problems.push(format!(
            "默认提供商 `{id}` 不在启用列表里（新会话会直接没模型）"
        ));
    }

    if !problems.is_empty() {
        return check(
            ID,
            Level::Warn,
            TITLE,
            problems.join("；"),
            "在「设置 → 模型」补齐 apiKey、把地址换成 https、或把默认提供商改成能用的那个。",
            facts,
        );
    }

    check(
        ID,
        Level::Ok,
        TITLE,
        format!(
            "{} 个启用中的对话提供商，默认 `{}`",
            chat.len(),
            default_id.as_deref().unwrap_or("未设置")
        ),
        "提供商配置齐了；换模型在会话顶部切，别改这里的默认值。",
        facts,
    )
}

// ---------------------------------------------------------------------------
// 7) network：只报配置，不做外网探测
// ---------------------------------------------------------------------------

fn network_check(settings: &Result<AppSettings, String>) -> Check {
    const ID: &str = "network";
    const TITLE: &str = "出网与代理";
    let settings = match settings {
        Ok(settings) => settings,
        Err(err) => return read_fail(ID, TITLE, "应用设置", err),
    };
    let net = &settings.network;
    let uses_proxy = lumen_llm::net::current_uses_proxy();
    let description = lumen_llm::net::current_description();
    let env_proxy = lumen_llm::net::env_proxy();
    let explicit = net
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let facts = json!({
        "proxy": explicit.map(mask_proxy),
        "noProxy": net.no_proxy.clone().unwrap_or_default(),
        "connectTimeoutSecs": net.connect_timeout(),
        "usesProxy": uses_proxy,
        "description": description,
        "envProxy": env_proxy.as_deref().map(mask_proxy),
    });

    if let Some(proxy) = explicit {
        if !uses_proxy {
            return check(
                ID,
                Level::Warn,
                TITLE,
                format!("设置里是显式代理 {}，但当前出网客户端仍按直连", mask_proxy(proxy)),
                "改完代理要重启（或在设置页保存一次）才会重建成出网客户端；真连不通用 `POST /api/network/test` 看状态码。",
                facts,
            );
        }
    }

    // `description` 是出网客户端自己说的一句话（「直连」/「代理 http://…」），
    // 以它开头再把配置接上去，避免两边各说一遍同一个词。
    let detail = match explicit {
        Some(proxy) => {
            let no_proxy = net.no_proxy_list();
            if no_proxy.is_empty() {
                format!(
                    "{description}；显式代理 {}，未设 noProxy",
                    mask_proxy(proxy)
                )
            } else {
                format!(
                    "{description}；显式代理 {}，noProxy {}",
                    mask_proxy(proxy),
                    no_proxy.join(",")
                )
            }
        }
        None if uses_proxy => format!(
            "{description}；来自环境变量 {}",
            env_proxy.clone().unwrap_or_else(|| "已生效".into())
        ),
        None => format!("{description}；没配代理，环境变量里也没有"),
    };
    check(
        ID,
        Level::Ok,
        TITLE,
        detail,
        "这里只报配置不探网：要确认真的通，用 `POST /api/network/test`（设置页「测试连接」同一个接口）。",
        facts,
    )
}

fn mask_proxy(proxy: &str) -> String {
    match proxy.split_once('@') {
        Some((_, host)) => format!("••••@{host}"),
        None => proxy.to_string(),
    }
}

// ---------------------------------------------------------------------------
// 8) disk
// ---------------------------------------------------------------------------

fn disk_check(config: &AppConfig) -> Check {
    const ID: &str = "disk";
    const TITLE: &str = "磁盘占用";
    let data_bytes = dir_size(&config.data_dir);
    let db_bytes = file_size(&config.db_path());
    let workspace = config.workspace_root.clone();
    let workspace_bytes = dir_size(&workspace);

    let facts = json!({
        "dataDir": tail(&config.data_dir.to_string_lossy()),
        "dataDirBytes": data_bytes,
        "databaseBytes": db_bytes,
        "workspace": tail(&workspace.to_string_lossy()),
        "workspaceBytes": workspace_bytes,
    });

    if workspace_bytes > WORKSPACE_WARN_BYTES {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "dataDir {}，lumen.db {}，workspace {}（超过 2 GiB）",
                human_bytes(data_bytes),
                human_bytes(db_bytes),
                human_bytes(workspace_bytes)
            ),
            "清掉 workspace 里的旧文件（`ls <dataDir>/workspace`），或在设置里换一个工作区；体检本身不删任何东西。",
            facts,
        );
    }

    check(
        ID,
        Level::Ok,
        TITLE,
        format!(
            "dataDir {}，lumen.db {}，workspace {}",
            human_bytes(data_bytes),
            human_bytes(db_bytes),
            human_bytes(workspace_bytes)
        ),
        "没到警戒线；真满了再看 workspace 里的大文件（构建产物别往这儿放）。",
        facts,
    )
}

// ---------------------------------------------------------------------------
// 9) backup：有没有一份能恢复的东西
// ---------------------------------------------------------------------------

fn backup_check(config: &AppConfig) -> Check {
    const ID: &str = "backup";
    const TITLE: &str = "备份";
    let dir = config.data_dir.join(EXPORTS_DIR);
    // 这里必须是绝对路径：hint 是给人复制粘贴去执行的，tail() 出来的相对路径会跑空。
    let shown = config.data_dir.to_string_lossy();
    let hint = format!(
        "导出：`tar czf {shown}/exports/lumen-$(date +%F).tgz -C {shown} lumen.db`（先停服务，或接受热备不一致）；体检只认 {shown}/exports/ 下的文件。"
    );

    if !dir.is_dir() {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!("没有 {shown}/exports/：这台机器上的数据一份备份都没有"),
            hint.clone(),
            json!({ "exports": false, "bundles": 0, "latest": Value::Null, "latestAgeDays": Value::Null }),
        );
    }

    let mut newest: Option<(String, SystemTime)> = None;
    let mut count = 0usize;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                continue;
            }
            count += 1;
            let name = entry.file_name().to_string_lossy().to_string();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(_, known)| modified > *known) {
                newest = Some((name, modified));
            }
        }
    }

    let Some((name, modified)) = newest else {
        return check(
            ID,
            Level::Warn,
            TITLE,
            "<dataDir>/exports/ 是空的：还没有导出过".to_string(),
            hint.clone(),
            json!({ "exports": true, "bundles": 0, "latest": Value::Null, "latestAgeDays": Value::Null }),
        );
    };

    let age_days = SystemTime::now()
        .duration_since(modified)
        .map(|elapsed| elapsed.as_secs() / 86_400)
        .unwrap_or(0);
    let facts = json!({
        "exports": true,
        "bundles": count,
        "latest": tail(&name),
        "latestAgeDays": age_days,
    });

    if age_days > BACKUP_MAX_AGE_DAYS as u64 {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!("最近一次导出是 {age_days} 天前的 {}（>7 天）", tail(&name)),
            hint.clone(),
            facts,
        );
    }

    check(
        ID,
        Level::Ok,
        TITLE,
        format!(
            "最近一次导出：{}（{age_days} 天前，共 {count} 份）",
            tail(&name)
        ),
        "备份还新鲜；恢复时先停服务，再把 lumen.db 换回去。",
        facts,
    )
}

// ---------------------------------------------------------------------------
// 10) upgrade：自动升级策略
// ---------------------------------------------------------------------------

fn upgrade_check(settings: &Result<AppSettings, String>) -> Check {
    const ID: &str = "upgrade";
    const TITLE: &str = "插件自动升级";
    let settings = match settings {
        Ok(settings) => settings,
        Err(err) => return read_fail(ID, TITLE, "应用设置", err),
    };
    let policy = &settings.plugins.auto_upgrade;
    let trusted = settings.plugins.normalized_keys().len();
    let facts = json!({
        "enabled": policy.enabled,
        "channel": policy.channel,
        "trustRequired": policy.trust_required,
        "trustedKeys": trusted,
    });

    if !policy.enabled {
        return check(
            ID,
            Level::Ok,
            TITLE,
            "策略关着：只在手动 `lumen plugin market plan/auto --apply` 时升级".to_string(),
            "想让它自己出建议就打开策略（也只出建议，装之前一定有人确认）。",
            facts,
        );
    }

    if policy.trust_required && trusted == 0 {
        return check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "开着「通道 {} + 只装可信签名」，但一个信任密钥都没有：计划里每条都会被挡，实际不会装任何东西",
                policy.channel
            ),
            "在「设置 → 插件」里加上维护者的公钥（`lumen plugin keygen` 生成一对，公钥交出去），或关掉「只装可信签名」。",
            facts,
        );
    }

    check(
        ID,
        Level::Ok,
        TITLE,
        format!(
            "开着：通道 {}，{}，{} 个信任密钥",
            policy.channel,
            if policy.trust_required {
                "只装可信签名"
            } else {
                "允许未签名包"
            },
            trusted
        ),
        "策略只出建议；真要升就 `lumen plugin market auto <repo> --apply`，装之前看一眼计划。",
        facts,
    )
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

fn check(
    id: &'static str,
    level: Level,
    title: &'static str,
    detail: String,
    hint: impl Into<String>,
    facts: Value,
) -> Check {
    Check {
        id,
        level,
        title,
        detail,
        hint: hint.into(),
        facts,
    }
}

/// 读库/读设置失败时的统一措辞：这一项判不了，但别谎报 ok。
fn read_fail(id: &'static str, title: &'static str, what: &str, err: &str) -> Check {
    check(
        id,
        Level::Fail,
        title,
        format!("读不出{what}：{}", clip(err)),
        "先看 `database` 项；库读不出来时这一项也判不了，备份后用最近一次导出恢复。",
        json!({ "error": clip(err) }),
    )
}

fn ids(plugins: &[&PluginInfo]) -> Vec<String> {
    plugins
        .iter()
        .take(TOP_N)
        .map(|plugin| plugin.id.clone())
        .collect()
}

/// `blocked` / `error` 两列带原因（原因本身已经是一句人话，截断后给出去）。
fn rows(plugins: &[&PluginInfo]) -> Vec<Value> {
    plugins
        .iter()
        .take(TOP_N)
        .map(|plugin| {
            json!({
                "id": plugin.id,
                "reason": clip(plugin.last_error.as_deref().unwrap_or("没有记下原因")),
            })
        })
        .collect()
}

fn reason_list(plugins: &[&PluginInfo]) -> String {
    plugins
        .iter()
        .take(TOP_N)
        .map(|plugin| {
            format!(
                "{}（{}）",
                plugin.id,
                clip(plugin.last_error.as_deref().unwrap_or("没有记下原因"))
            )
        })
        .collect::<Vec<_>>()
        .join("；")
}

fn clip(text: &str) -> String {
    let mut out = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= CLIP_CHARS {
            out.push('…');
            break;
        }
        out.push(if ch == '\n' { ' ' } else { ch });
    }
    out.trim().to_string()
}

fn tail(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).find(|part| !part.is_empty()) {
        Some(part) => part.to_string(),
        None => "/".to_string(),
    }
}

fn file_size(path: &Path) -> u64 {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.len())
        .unwrap_or(0)
}

/// 目录总字节数：跳过符号链接（不跟出去），也跳过顶层的 `target/`。
fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if depth == 0 && entry.file_name().to_string_lossy() == "target" {
                // 仓库的 `target/` 是构建产物，不是运行数据；数据目录里真有同名目录也照样跳过。
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push((entry.path(), depth + 1));
            } else {
                total += meta.len();
            }
        }
    }
    total
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}
