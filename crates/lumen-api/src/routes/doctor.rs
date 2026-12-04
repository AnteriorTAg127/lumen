//! 体检：`GET /api/doctor` 与 `lumen doctor [--json]` 共用的十五项固定检查，技能库非空时
//! 末尾再按需追加两项技能体检（`skills.thin-description`、`skills.idle`）。十五项里
//! `schedules.failing` 只在真有执行失败的任务时出现，`schedules.empty-streak` 只在
//! 真有「连续几轮没产出」的任务时出现（理由同技能两项，见下）。
//!
//! 与诊断包（[`super::diagnostics`]）的分工：诊断包是「一大坨状态」，给人贴工单；
//! 体检是**一组检查项**，每项一句结论 + 一句该怎么办。两者都不写数据目录。
//!
//! 三条硬规则（`tests/doctor.rs` 逐条钉住）：
//!
//! 1. **形状固定**：`id` / `level` / `title` / `detail` / `hint` / `facts` / `fixable`，
//!    外加可能不出现的 `remedy`（一步就能做的补救，见 [`with_remedy`]）。
//!    `id` 是稳定契约（[`CHECK_IDS`]），改名等于破坏脚本与截图。
//! 2. **等级语义写死**：`fail` = 现在就坏了（数据写不进、库版本对不上、插件崩过）；
//!    `warn` = 能用但有坑；`ok` = 没事。`warn` 不升级成 `fail` 来吓人，
//!    也不为了好看把该报的坑吞成 `ok`。
//! 3. **每项都有 `hint`**：一句话说清点哪、跑哪条命令。没有可操作建议的检查项不要加。
//!    `remedy` 比 `hint` 更严：只给那些真有一个「人按一下就能做完」的动作的项，宁缺勿滥。
//!
//! **默认只读**：唯一一次写是 `data-dir` 的探针文件（写完立刻删）。不做出网探测
//! （`network` 只报配置，真探测在 `POST /api/network/test`），不遍历 `target/`
//! （那是构建目录，不是运行数据）。
//!
//! `--fix` 是第三条路（见 [`apply_fixes`]）：**只做三件安全动作**——建
//! `<data>/exports/`、清掉超过 1 小时的 `plugin-config/**/*.tmp`、用
//! `prune_plugin_stats_daily(90)` 修剪按天台账。三个动作互相独立，一个失败只记一条
//! `failed`，不影响另外两个。做完**不重跑检查**：报告里的十五项（+ 按需的两项技能体检）仍是修复前那一刻的状态
//! （否则看起来像「修好了」，而事实是下一轮体检才知道）。`--dry-run` 只报计划，
//! 一个字节都不改。`GET /api/doctor` 永远走只读那条，`fixes` 不出现。
//!
//! `--fix` 另外落一份 `<data>/exports/skills-missing.md`（缺失技能清单，见
//! [`write_missing_skills_md`]）：它不是第四个 [`Fix`]——写不进去只 warn，不影响退出码，
//! 所以 `FIX_IDS` 仍是三项，JSON 的 `fixes` 数组也不会多出一条。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use lumen_core::config::AppConfig;
use lumen_core::models::{AgentPreset, AppSettings, PluginInfo, Provider, ProviderKind};
use lumen_plugins::grants::declared_of;
use lumen_plugins::registry::dependency_graph;
use lumen_store::{SessionRefs, SkillStore, Store, THIN_DESCRIPTION_CHARS};
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::IntoApi;
use crate::{plugins_bridge, ApiResult, AppState, VERSION};

/// 检查项 id，顺序即输出顺序。**这是对外契约**，改名 = 破坏兼容。
///
/// `schedules.failing` 与 `schedules.empty-streak` 在列表里，但**没有对应任务时它们
/// 不出现**（见 [`schedules_failing_check`] / [`schedules_empty_streak_check`]）：这两条
/// 与技能两项同策略，`checks` 里少一行比多一行「0 条」更有信息量。
pub const CHECK_IDS: [&str; 15] = [
    "data-dir",
    "data.dir-fs",
    "schedules.failing",
    "instance-lock",
    "database",
    "plugins",
    "plugin-grants",
    "providers",
    "network",
    "disk",
    "backup",
    "upgrade",
    "sessions.preset-missing",
    "sessions.skill-missing",
    "schedules.empty-streak",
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
/// `--fix` 落下的缺失技能清单：`<dataDir>/exports/skills-missing.md`。
///
/// 文件名固定、不带时间戳：同一天跑几次 `--fix` 覆盖同一份，不堆文件——这张表是
/// 「现在缺什么」，不是「第几次体检时缺什么」。
const SKILLS_MISSING_FILE: &str = "skills-missing.md";
/// 技能目录名：dataDir 下的 `skills/<name>/SKILL.md`。
const SKILLS_DIR: &str = "skills";
/// 技能主文件名（与 `crates/lumen-store/src/skills.rs` 的 `SKILL_FILE` 同一个）。
const SKILL_FILE: &str = "SKILL.md";
/// 插件配置目录名：`--fix` 只清它下面的 `.tmp`。
const PLUGIN_CONFIG_DIR: &str = "plugin-config";
/// 临时文件后缀（原子写的残留）。
const TMP_SUFFIX: &str = ".tmp";
/// `.tmp` 超过这么久没被改过才算残留（1 小时）：正在写的不能删。
const TMP_STALE_SECS: u64 = 60 * 60;
/// 按天台账保留天数：与宿主那个 24 小时修剪循环用同一个常量（`main.rs` 的
/// `STATS_RETAIN_DAYS`），不许在这边另写一个 90。
const STATS_KEEP_DAYS: i64 = lumen_store::PLUGIN_STATS_RETAIN_DAYS;

/// `--fix` 的动作 id，顺序即输出顺序。和 [`CHECK_IDS`] 一样是对外契约。
pub const FIX_IDS: [&str; 3] = ["backup-dir", "tmp-cleanup", "prune-stats"];

/// **只报告、`--fix` 不动**的检查项（`Check::fixable == false` 的那几项）。
///
/// `data.dir-fs` + `schedules.failing` + 两项会话引用体检 + 两项技能体检。为什么不动：
///
/// - `data.dir-fs` 要动的是**挂载本身**（把数据目录搬到本地盘），体检没有权限也没有
///   资格替人挪数据；它只负责把「`flock` 在这里不一定互斥」说出来。
/// - `schedules.failing` 要动的是**用户的定时任务**（改还是停），而体检不知道那个
///   401 是提供商挂了还是人把 key 删了；`--fix` 里改别人的任务比不动更糟。
/// - 两项会话引用体检一旦"修"，改的就是会话本身（清 `meta.presetId`、从
///   `meta.skills` 里删名字、甚至删会话），而会话是用户的内容，删改不可逆。
/// - `skills.thin-description` 要改的是人写的描述文本、`skills.idle` 要在「删技能」和
///   「补说明 + 加白名单」之间选一条，体检更没理由替人编一句话或删一个技能。
/// - `schedules.empty-streak` 要动的是任务的提示词 / 步数预算，那是用户的意图本身；
///   `--fix` 替人改提示词只会把「它不产出」变成「它产出了你不想要的东西」。
///
/// 七者都只负责把问题摆出来，怎么修由人决定。
pub const MANUAL_CHECK_IDS: [&str; 7] = [
    "data.dir-fs",
    "schedules.failing",
    "sessions.preset-missing",
    "sessions.skill-missing",
    "skills.thin-description",
    "skills.idle",
    "schedules.empty-streak",
];

/// 「描述太短」体检项的 id。**按需出现**（技能库为空时不报），所以不在 [`CHECK_IDS`] 里。
pub const SKILLS_THIN_CHECK_ID: &str = "skills.thin-description";

/// 「冷技能」体检项的 id。**按需出现**（技能库为空时不报），紧跟在
/// [`SKILLS_THIN_CHECK_ID`] 之后，所以同样不在 [`CHECK_IDS`] 里。
pub const SKILLS_IDLE_CHECK_ID: &str = "skills.idle";

/// 「冷技能」的观察窗口：最近 7 天（与 `GET /api/skills/usage` 的缺省窗口同一个手感）。
///
/// 不跟着页面上的 1 / 7 / 30 天开关走：体检要的是一句稳定的结论，窗口一旦可变，
/// 「昨天还是 ok」和「今天变 warn」就分不清是技能没人用了还是人把开关拨了。
const SKILL_IDLE_DAYS: i64 = 7;

/// 「冷技能」的等级阈值：1~4 个 → `Warn`，5 个及以上 → `Fail`。
///
/// 和 [`SESSION_REF_WARN_MAX`] 同一条线、同一个理由：一个技能没人用可能是「还没轮到它」，
/// 攒到 5 个说明技能库里已经躺着一批废条目（模型挑不中、也搜不到），值得当坏消息报。
const SKILL_IDLE_WARN_MAX: usize = SESSION_REF_WARN_MAX;

/// 会话引用体检的等级阈值：1~4 个会话 → `Warn`，5 个及以上 → `Fail`。
///
/// 一个会话的引用断了只是那一个会话"套不回原样"；攒到 5 个说明是批量事故
/// （整批导入丢了预设目录），这时候得当坏消息报。
const SESSION_REF_WARN_MAX: usize = 4;

/// `--fix` 报告里那句必须写清的话：修完不重跑检查。
pub const FIXES_NOTE: &str =
    "修复在十五项固定检查之后执行，且做完不重跑检查：上面的结果仍是修复前那一刻的状态（两条按需出现的技能体检 skills.thin-description / skills.idle 不计入那十五项；schedules.failing 与 schedules.empty-streak 没有对应任务时也不占行），下一轮体检才知道修好没有。";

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
    /// 真有一个「人按一下就能做完」的动作时，那条动作。**不出现**（不是 `null`，与
    /// [`Report::fixes`] 同一个风格）表示这一项没有这种动作——`hint` 已经说清了该看哪儿。
    ///
    /// 判定标准见 [`with_remedy`]：宁缺勿滥，宁可只留 `hint` 也不要把「该怎么想」写成动作。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remedy: Option<String>,
    /// 机器可读的补充事实（计数、字节数、id 列表，最多 [`TOP_N`] 条）。
    pub facts: Value,
    /// 这一项的偏差 `--fix` 能不能碰：`false` = **只报告**，`--fix` 只打一行
    /// `跳过（需人工确认）：<id>`，一个字节都不改。见 [`MANUAL_CHECK_IDS`]。
    pub fixable: bool,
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
    /// 固定检查，顺序同 [`CHECK_IDS`]（`schedules.failing` 一条失败任务都没有时不出现，
    /// `schedules.empty-streak` 同理，所以行数可能是 14 或 15）。
    pub checks: Vec<Check>,
    /// 按等级计数。
    pub summary: Summary,
    /// 生成时刻（UTC，秒级）。
    pub generated_at: String,
    /// 程序版本。
    pub version: &'static str,
    /// `--fix` 做了/没做/做不成什么（[`FIX_IDS`] 顺序）。**不带 `--fix` 时不出现**。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixes: Option<Vec<Fix>>,
    /// 一句话说清「修完不重跑检查」（见 [`FIXES_NOTE`]）。与 `fixes` 同进同出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixes_note: Option<&'static str>,
}

/// 一条修复动作的结果。三档，语义写死：
///
/// - `done` = 真的改了（建了目录 / 删了文件 / 删了行）；
/// - `skipped` = 什么都不用做（已经满足、没有残留、`--dry-run` 只报计划）；
/// - `failed` = 想做但没做成，`detail` 带系统原话。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FixLevel {
    /// 做了，也做成了。
    Done,
    /// 不用做（或 `--dry-run` 下没做）。
    Skipped,
    /// 想做但失败。
    Failed,
}

impl FixLevel {
    /// 小写名字（CLI 的 `[done]` 与 JSON 里的 `level` 同一串字符）。
    pub fn as_str(self) -> &'static str {
        match self {
            FixLevel::Done => "done",
            FixLevel::Skipped => "skipped",
            FixLevel::Failed => "failed",
        }
    }
}

/// 一条修复动作。字段与 [`Check`] 同形（`facts` 也是对象），人读/脚本都不用换解析。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fix {
    /// 稳定 id，见 [`FIX_IDS`]。
    pub id: &'static str,
    /// 三档之一，见 [`FixLevel`]。
    pub level: FixLevel,
    /// 一句话标题（人话，不带具体值）。
    pub title: &'static str,
    /// 具体做了什么 / 为什么没做（带真实路径与条数）。
    pub detail: String,
    /// 机器可读的补充事实（路径、条数、`dryRun`）。
    pub facts: Value,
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

/// 跑一遍固定检查。路由与 `lumen doctor` 都走这里，判定只有一份。
pub async fn report(store: &Store, config: &AppConfig, plugins: &[PluginInfo]) -> Report {
    finish(run_checks(store, config, plugins).await)
}

/// `lumen doctor --fix` 的报告：先跑固定检查（**修复前**那一刻的状态），再执行三类
/// 安全动作，把结果挂到 `fixes` 上。检查**不会**在修复之后重跑——见 [`FIXES_NOTE`]。
///
/// `dry_run` 只报计划，一个字节都不改（三个动作在 dry-run 下都不可能返回 `done`）。
pub async fn report_with_fixes(
    store: &Store,
    config: &AppConfig,
    plugins: &[PluginInfo],
    dry_run: bool,
) -> Report {
    let checks = run_checks(store, config, plugins).await;
    let fixes = apply_fixes(store, config, dry_run).await;
    let mut report = finish(checks);
    debug_assert!(
        fixes.iter().map(|item| item.id).eq(FIX_IDS),
        "修复项顺序与 FIX_IDS 不一致"
    );
    report.fixes = Some(fixes);
    report.fixes_note = Some(FIXES_NOTE);
    report
}

async fn run_checks(store: &Store, config: &AppConfig, plugins: &[PluginInfo]) -> Vec<Check> {
    let settings = store.app_settings().await.map_err(|err| err.to_string());
    let providers = store.list_providers().await.map_err(|err| err.to_string());
    let http = http_grants(store, plugins).await;
    // 会话引用体检：**一次体检只读一次 `sessions` 表、一次 `agent_presets` 表**。
    // 不做 N 次 `get_preset`，也不复用 `list_sessions`（它有 500 条上限，万级会话会被截断）。
    // 技能是否还在用 `<data>/skills/<name>/SKILL.md` 的 `is_file()` 判，按名字缓存。
    let session_refs = store
        .list_session_refs()
        .await
        .map_err(|err| err.to_string());
    let presets = store.list_presets().await.map_err(|err| err.to_string());

    let mut checks = vec![
        data_dir_check(config),
        data_dir_fs_check(config),
        instance_lock_check(config),
        database_check(store, config).await,
        plugins_check(plugins),
        plugin_grants_check(plugins, &http),
        providers_check(&settings, &providers),
        network_check(&settings),
        disk_check(config),
        backup_check(config),
        upgrade_check(&settings),
        sessions_preset_check(session_refs.as_deref(), presets.as_deref()),
        sessions_skill_check(config, session_refs.as_deref()),
    ];
    // `schedules.failing` 的位置写死在 `data.dir-fs` 之后（`CHECK_IDS` 的第 3 项），
    // 但**一条在报错的任务都没有时整行不出现**：没有诊断意义就不占行，比多一行
    // 「0 个失败」干净，也免得人扫过这张表。所以它是先建列表、再插进去。
    if let Some(item) = schedules_failing_check(store).await {
        checks.insert(2, item);
    }
    // `schedules.empty-streak` 同理按需出现，但它是**固定项的最后一项**
    // （`CHECK_IDS` 的第 15 项），所以插在技能两项之前。
    if let Some(item) = schedules_empty_streak_check(store).await {
        checks.push(item);
    }
    // 技能两项按需出现（追加在最后）：技能库为空时它们没有诊断意义，连行都不占。
    // 顺序写死成 thin → idle（`checks` 的顺序是对外契约，与 [`MANUAL_CHECK_IDS`] 无关）。
    if let Some(item) = skills_thin_check(&config.data_dir.join(SKILLS_DIR)) {
        checks.push(item);
    }
    if let Some(item) = skills_idle_check(store, &config.data_dir.join(SKILLS_DIR)).await {
        checks.push(item);
    }
    // 固定项的顺序即 `CHECK_IDS` 的顺序。`schedules.failing` 允许整行缺席（一条失败
    // 任务都没有时），所以比的是「实际出现的固定项」是否按 `CHECK_IDS` 排好，而不是
    // 逐项对齐——技能那两项不在 `CHECK_IDS` 里，靠末尾的位置保证。
    let fixed: Vec<&str> = checks
        .iter()
        .map(|item| item.id)
        .filter(|id| CHECK_IDS.contains(id))
        .collect();
    let ordered: Vec<&str> = CHECK_IDS
        .iter()
        .copied()
        .filter(|id| fixed.contains(id))
        .collect();
    debug_assert_eq!(fixed, ordered, "固定检查必须按 CHECK_IDS 的顺序出现");
    checks
}

fn finish(checks: Vec<Check>) -> Report {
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
        fixes: None,
        fixes_note: None,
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
// 2) data.dir-fs：数据目录所在的文件系统（flock 的独占保证在网络盘上会变弱）
// ---------------------------------------------------------------------------

/// 数据目录在不在网络文件系统上。
///
/// 为什么只有 `warn`：Lumen 在 NFS/CIFS 上**仍然能用**（读写、SQLite、插件目录都照常），
/// 变弱的只有「一个数据目录只有一个宿主」这一条——`flock` 在那类文件系统上的语义取决于
/// 服务端实现，可能根本不互斥，也可能只在同一个挂载点内互斥。所以这一项报「有坑」而不是
/// 「现在就坏了」：用户没在受损，但两个宿主同时跑会各记一套台账。
///
/// 这一项**恒有答案**，所以放在固定项里（与 `data-dir`、`instance-lock` 相邻）：
/// Linux 上读 `/proc/self/mountinfo` 解析 fstype；非 Linux 不读，直接记 `unknown`。
fn data_dir_fs_check(config: &AppConfig) -> Check {
    #[cfg(target_os = "linux")]
    {
        linux_data_dir_fs_check(config)
    }
    #[cfg(not(target_os = "linux"))]
    {
        other_os_data_dir_fs_check(config)
    }
}

/// Linux 那条：读 mountinfo，交给纯函数 [`super::fs_type::fstype_for_path`] 去找挂载点。
#[cfg(target_os = "linux")]
fn linux_data_dir_fs_check(config: &AppConfig) -> Check {
    const ID: &str = "data.dir-fs";
    const TITLE: &str = "数据目录所在文件系统";
    const MOUNTINFO: &str = "/proc/self/mountinfo";
    let dir = &config.data_dir;
    let dir_fact = tail(&dir.to_string_lossy());

    let mountinfo = match std::fs::read_to_string(MOUNTINFO) {
        Ok(text) => text,
        Err(err) => {
            return check(
                ID,
                Level::Ok,
                TITLE,
                format!("读不了 {MOUNTINFO}：{err}——这一项只在 Linux 上检查，没有这个文件的容器里只能跳过"),
                "容器/精简镜像里没有 /proc/self/mountinfo 时这一项恒为 ok；想知道盘的类型，在宿主上跑一次 lumen doctor。",
                json!({ "dir": dir_fact, "fstype": "unknown", "network": false, "platform": "linux" }),
            );
        }
    };

    match super::fs_type::fstype_for_path(&mountinfo, dir) {
        None => check(
            ID,
            Level::Ok,
            TITLE,
            format!(
                "找不到数据目录所在的挂载点（{MOUNTINFO} 里没有匹配行）：{}",
                dir.display()
            ),
            "确认 --data-dir 落在 Linux 的某个挂载点下；目录还不存在时先建出来，或先解决 data-dir 项。",
            json!({ "dir": dir_fact, "fstype": "unknown", "network": false, "platform": "linux" }),
        ),
        Some(fstype) if super::fs_type::is_network_fs(&fstype) => check(
            ID,
            Level::Warn,
            TITLE,
            format!(
                "数据目录在 {fstype} 上：flock 在 NFS/CIFS 上可能不互斥（或只在同一挂载点内有效），两个宿主进程会都以为自己独占着这个数据目录"
            ),
            "把数据目录换到本地盘（--data-dir 指到 ext4/xfs/btrfs 上的目录），或接受并发写风险（两个宿主会各记一套台账）。",
            json!({ "dir": dir_fact, "fstype": fstype, "network": true, "platform": "linux" }),
        ),
        Some(fstype) => check(
            ID,
            Level::Ok,
            TITLE,
            format!("数据目录在本地文件系统上（{fstype}）：flock 按本机语义生效，独占锁可靠"),
            "不用做什么。",
            json!({ "dir": dir_fact, "fstype": fstype, "network": false, "platform": "linux" }),
        ),
    }
}

/// 非 Linux：没有 `/proc/self/mountinfo`，不猜也不 panic，如实写 `unknown`。
#[cfg(not(target_os = "linux"))]
fn other_os_data_dir_fs_check(config: &AppConfig) -> Check {
    const ID: &str = "data.dir-fs";
    const TITLE: &str = "数据目录所在文件系统";
    let dir = &config.data_dir;
    check(
        ID,
        Level::Ok,
        TITLE,
        format!(
            "这一项只在 Linux 上检查（非 Linux 不读 /proc/self/mountinfo），文件系统类型记为 unknown：{}",
            dir.display()
        ),
        "想知道数据目录在不在网络盘上，得在 Linux 宿主上看；非 Linux 上这一项恒为 ok。",
        json!({ "dir": tail(&dir.to_string_lossy()), "fstype": "unknown", "network": false, "platform": "other" }),
    )
}

// ---------------------------------------------------------------------------
// 3) schedules.failing：最近一轮跑挂了的定时任务还在每轮 tick 里重试
// ---------------------------------------------------------------------------
//
// 它是**按需出现的固定项**：一条在报错的任务都没有时连行都不占（策略同技能两项），
// 但它仍然在 [`CHECK_IDS`] 里——位置紧挨 `data.dir-fs`，因为这两项说的都是
// 「实例照常在跑，只是某条流水线一直在失败」。
//
// 禁用中的任务不算：那是用户自己关掉的，属于「明确不要了」，不是「一直在报错」。

/// 错误串进 `detail` 前截多少字符：`last_error` 常常是整段 HTML 或 JSON，全塞进来会
/// 把一行结论变成一坨。
const SCHEDULE_ERROR_CHARS: usize = 60;

/// 失败任务的等级阈值：1~2 个 → `Warn`，3 个及以上 → `Fail`。
///
/// 一个任务挂着可能只是那次网络抖了、provider 临时 502；攒到 3 个说明「每个 tick 都在
/// 烧 token 与配额」已经是常态，而用户还以为它在干活——这时候得当坏消息报。
const SCHEDULES_FAILING_WARN_MAX: usize = 2;

/// `schedules.failing`：最近一次执行失败、**且仍然启用**的定时任务。
///
/// 三条取舍，写在这里免得下一个人"顺手统一"：
/// - **一条都没有 → 不出现**（返回 `None`）。全是过的任务，硬塞一条「0 个失败」只是让
///   报告多一行噪音，还会教人扫过这张表。
/// - **禁用中的不算**：`Store::failing_session_schedules` 的 `WHERE` 里就写着 `enabled = 1`。
///   用户手动关掉的任务不该让体检永远红着——那会让人学会无视整项检查。
/// - **`fixable: false`**（在 [`MANUAL_CHECK_IDS`] 里）：要修的是提供商/网络/凭据，体检
///   不知道那个 401 是提供商挂了还是人把 key 删了；`--fix` 替人改任务（改间隔 / 停用）
///   比不动更糟。
async fn schedules_failing_check(store: &Store) -> Option<Check> {
    const ID: &str = "schedules.failing";
    const TITLE: &str = "定时任务执行失败";
    // 上限交给 store 的 `clamp(1, 200)`，这里只要能拿到「全部」就够：
    // 报告只列前 [`TOP_N`] 个，而 200 条失败任务的实例早就不止一处该报了。
    let failing = match store
        .failing_session_schedules(lumen_store::SCHEDULE_FAILING_LIMIT_MAX)
        .await
    {
        Ok(items) => items,
        // 读不出来就照实报坏：`hint` 指回 `database`，别把这行吞成 ok。
        Err(err) => return Some(read_fail(ID, TITLE, "定时任务表", &err.to_string())),
    };
    if failing.is_empty() {
        return None;
    }

    let facts = json!({
        "failing": failing.len(),
        "items": failing
            .iter()
            .take(TOP_N)
            .map(|item| json!({
                "id": item.id,
                "name": item.name,
                "sessionId": item.session_id,
                "error": item.last_error.as_deref().map(error_head),
            }))
            .collect::<Vec<_>>(),
    });

    let listed: Vec<String> = failing
        .iter()
        .take(TOP_N)
        .map(|item| {
            format!(
                "{}（{}）",
                item.name,
                item.last_error
                    .as_deref()
                    .map(error_head)
                    .unwrap_or_default()
            )
        })
        .collect();
    let mut detail = format!(
        "{} 个启用的定时任务最近一轮执行失败（每个 tick 都会重试，token 与配额照烧）：{}",
        failing.len(),
        listed.join("、")
    );
    if failing.len() > TOP_N {
        // 「等 N 个」里的 N 是总数，不是剩下的条数。
        detail.push_str(&format!(" 等 {} 个", failing.len()));
    }

    let level = if failing.len() > SCHEDULES_FAILING_WARN_MAX {
        Level::Fail
    } else {
        Level::Warn
    };

    Some(with_remedy(
        check(
            ID,
            level,
            TITLE,
            detail,
            "看 `lumen schedule list` 的最后一列，或 `/schedules` 页的红色小字。",
            facts,
        ),
        "修好提供商/网络后 `lumen schedule run <id>` 先手动排一次；不想再跑就先停用。",
    ))
}

/// `last_error` 掐头：超过 [`SCHEDULE_ERROR_CHARS`] 个字符就补一个省略号。
fn error_head(text: &str) -> String {
    let mut out: String = text.trim().chars().take(SCHEDULE_ERROR_CHARS).collect();
    if text.trim().chars().count() > SCHEDULE_ERROR_CHARS {
        out.push('…');
    }
    out
}

// ---------------------------------------------------------------------------
// 3b) schedules.empty-streak：连着几轮一条产出都没有的任务
// ---------------------------------------------------------------------------
//
// 与 `schedules.failing` 的分工：那条问「最近一轮是不是挂了」（`last_error`），这条问
// 「最近几轮有没有真的产出东西」。一个任务可以每轮都"成功结束"却什么都没写出来
// （模型把步数花在调工具上、或者一直在重试同一个动作），这时 `last_error` 是空的，
// 只有运行历史里成排的 `empty` 能说明问题。
//
// 判据完全在 `Store::empty_streaks` 的一条 SQL 里（窗口 5 轮、至少 3 条、只看 enabled），
// 这里只负责措辞与分档，不再二次过滤——否则同一条规则会有两份实现。

/// 连续空产出的等级阈值：1~2 个 → `Warn`，3 个及以上 → `Fail`。
///
/// 和 [`SCHEDULES_FAILING_WARN_MAX`] 同一条线：一个任务没产出可能是提示词偶尔没写清，
/// 攒到 3 个说明「每个 tick 都在烧 token，而且永远不会自己好」是常态了。
const SCHEDULES_EMPTY_STREAK_WARN_MAX: usize = 2;

/// 停因 → `detail` 里的中文短标签。
///
/// **只用于措辞**：判定看 `outcome`（见 [`lumen_store::EmptyStreak`]）。老记录没写
/// `stop_reason`（`None`），照实说「未记录」，不猜。
fn stop_reason_label(reason: Option<&str>) -> &'static str {
    match reason {
        Some("text") => "正常收尾",
        Some("max_steps") => "步数上限",
        Some("tools") => "调完工具没总结",
        Some("canceled") => "被取消",
        Some("error") => "出错",
        Some("empty") => "什么都没输出",
        Some(_) => "未知停因",
        None => "未记录",
    }
}

/// `schedules.empty-streak`：最近几轮一条 `ok` 都没有、且仍然启用的定时任务。
///
/// 三条取舍与 `schedules.failing` 一致，原因也一致：
/// - **一条都没有 → 不出现**：没有任务在空转时，多一行「0 个」只是噪音；
/// - **禁用中的不算**：`Store::empty_streaks` 的 SQL 里就写着 `enabled = 1`；
/// - **`fixable: false`**（在 [`MANUAL_CHECK_IDS`] 里）：要改的是提示词 / 步数预算，
///   `--fix` 替人改提示词只会把「它不产出」变成「它产出了你不想要的东西」。
async fn schedules_empty_streak_check(store: &Store) -> Option<Check> {
    const ID: &str = "schedules.empty-streak";
    const TITLE: &str = "定时任务连续空产出";
    let streaks = match store.empty_streaks().await {
        Ok(items) => items,
        Err(err) => return Some(read_fail(ID, TITLE, "定时任务运行历史", &err.to_string())),
    };
    if streaks.is_empty() {
        return None;
    }

    let facts = json!({
        "streaks": streaks.len(),
        "items": streaks
            .iter()
            .take(TOP_N)
            .map(|item| json!({
                "id": item.schedule_id,
                "name": item.name,
                "sessionId": item.session_id,
                "runs": item.runs,
                "lastStopReason": item.last_stop_reason,
                "lastRanAt": item.last_ran_at,
                "lastError": item.last_error.as_deref().map(error_head),
            }))
            .collect::<Vec<_>>(),
    });

    let listed: Vec<String> = streaks
        .iter()
        .take(TOP_N)
        .map(|item| {
            format!(
                "{}（连续 {} 轮无产出 · 停在 {}）",
                item.name,
                item.runs,
                stop_reason_label(item.last_stop_reason.as_deref())
            )
        })
        .collect();
    let mut detail = format!(
        "{} 个启用的定时任务最近 5 轮里一条产出都没有（至少 3 轮；每轮都照扣 token，而且不会自己好）：{}",
        streaks.len(),
        listed.join("、")
    );
    if streaks.len() > TOP_N {
        // 「等 N 个」里的 N 是总数，不是剩下的条数（与 `schedules.failing` 一致）。
        detail.push_str(&format!(" 等 {} 个", streaks.len()));
    }

    let level = if streaks.len() > SCHEDULES_EMPTY_STREAK_WARN_MAX {
        Level::Fail
    } else {
        Level::Warn
    };

    Some(with_remedy(
        check(
            ID,
            level,
            TITLE,
            detail,
            "停因 `max_steps` → 调大设置的 `max_turn_steps`（或把任务拆小）；`tools` → 在提示词里要求先给结论、再调工具；`error` 不算空产出，那是失败，先按 `schedules.failing` 修。",
            facts,
        ),
        "用 `lumen schedule runs <id>` 看它最近几轮停在哪儿；改完提示词再 `lumen schedule run <id>` 手动排一次。",
    ))
}

// ---------------------------------------------------------------------------
// 4) instance-lock：锁文件 / 心跳 / 本进程是否持锁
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
// 5) database：版本 / quick_check / WAL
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
// 6) plugins：装了多少、谁没加载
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
// 7) plugin-grants：申请了 http 却没授权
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
// 8) providers：有没有能用的对话提供商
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
// 9) network：只报配置，不做外网探测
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
// 10) disk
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
// 11) backup：有没有一份能恢复的东西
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
// 12) upgrade：自动升级策略
// ---------------------------------------------------------------------------

/// 插件自动升级这一项：策略事实 + 定期检查事实。
///
/// 定期检查那一句只读进程内快照——体检**不触发**检查，跑一次 `lumen doctor` 不该顺手
/// 算一轮计划（那是有网络与磁盘代价的动作，体检要保持廉价、只读）。
fn upgrade_check(settings: &Result<AppSettings, String>) -> Check {
    let mut result = upgrade_policy_check(settings);
    let Ok(settings) = settings else {
        return result;
    };
    let hours = settings.plugins.auto_upgrade.check_every_hours;
    let snapshot = super::plugins::scheduled_report();
    let fact = scheduled_check_fact(hours, snapshot.as_ref());
    result.detail = format!("{}；{fact}", result.detail);
    if let Value::Object(map) = &mut result.facts {
        map.insert("checkEveryHours".to_string(), json!(hours));
        match &snapshot {
            Some(report) => {
                map.insert("lastCheckedAt".to_string(), json!(report.checked_at));
                map.insert("nextCheckAt".to_string(), json!(report.next_check_at));
            }
            None => {
                map.insert("lastCheckedAt".to_string(), Value::Null);
            }
        }
    }
    result
}

/// 定期检查那一句事实：`每 N 小时自动检查（上次 …）` 或 `未开启自动检查`。
fn scheduled_check_fact(
    every_hours: u32,
    snapshot: Option<&super::plugins::ScheduledReport>,
) -> String {
    if every_hours == 0 {
        return "未开启自动检查".to_string();
    }
    match snapshot {
        Some(report) => format!(
            "每 {every_hours} 小时自动检查（上次 {}）",
            report.checked_at
        ),
        // 快照是进程内的：`lumen doctor` 自己这个进程永远是空的，只有 serve 进程里那份
        // 才可能是刚跑过的。所以这里说「本进程」，别一口咬定「从没检查过」。
        None => {
            format!("每 {every_hours} 小时自动检查（本进程没有上次记录，快照只活在 serve 内存里）")
        }
    }
}

/// 策略本身那几项（开关、通道、信任密钥）。
fn upgrade_policy_check(settings: &Result<AppSettings, String>) -> Check {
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
// `--fix`：三件安全动作
// ---------------------------------------------------------------------------
//
// 收进来的门槛只有一条：**不做这件事，下一轮体检一定会再说一次，而且不做不会更糟**。
// 三件事都满足：建一个空目录、删本工具自己写废的临时文件、删自己按天攒的旧台账。
// 都不是「修数据」，都不碰 `lumen.db` 的内容语义（台账是纯统计，删旧行不改变任何
// 正在用的状态）；三件都不幂等地依赖彼此，任何一个失败都不影响另外两个。
//
// 刻意**不收**进来的（理由写在 `docs/API.md` 的 Doctor 一节，别再讨论一遍）：
// - 清陈旧锁 `lumen.lock`：另一起宿主可能正在启动，删锁 = 两个宿主写同一个库；
// - 重建索引 / `VACUUM`：这是对库的写放大操作，可能几分钟，且体检不该有这种耗时；
// - 删 `workspace/` 里的旧文件：那是用户的数据，doctor 没有资格猜哪个能删；
// - 迁移 / 改 `PRAGMA user_version`：库版本只有一个写入口（启动时的迁移）；
// - 生成备份 / 跑 `tar`：备份要停服务或接受热备不一致，属于用户的决策，不是体检的。

/// 依次执行三类动作。**互相独立**：一个失败只是多一条 `failed`，后面的照做。
pub async fn apply_fixes(store: &Store, config: &AppConfig, dry_run: bool) -> Vec<Fix> {
    vec![
        fix_backup_dir(config, dry_run),
        fix_tmp_cleanup(config, dry_run),
        fix_prune_stats(store, dry_run).await,
    ]
}

/// 1) `<data>/exports/` 不存在就建。**只建目录**：不生成空 tar，不建占位文件。
fn fix_backup_dir(config: &AppConfig, dry_run: bool) -> Fix {
    const ID: &str = "backup-dir";
    const TITLE: &str = "创建备份目录";
    let dir = config.data_dir.join(EXPORTS_DIR);
    let path = dir.to_string_lossy().to_string();
    let facts = |created: bool| {
        json!({
            "path": path,
            "created": created,
            "exists": dir.is_dir(),
            "dryRun": dry_run,
        })
    };

    if dir.is_dir() {
        return fix(
            ID,
            FixLevel::Skipped,
            TITLE,
            format!("已存在 {path}，没动它"),
            facts(false),
        );
    }

    // 数据目录本身没有时不 `create_dir_all`：那会把 `--data-dir` 指错的整条路径也建出来。
    if !config.data_dir.is_dir() {
        let why = format!(
            "数据目录不存在：{}，先解决 data-dir 项",
            config.data_dir.display()
        );
        let level = if dry_run {
            FixLevel::Skipped
        } else {
            FixLevel::Failed
        };
        let detail = if dry_run {
            format!("dry-run：建不了——{why}")
        } else {
            why
        };
        return fix(ID, level, TITLE, detail, facts(false));
    }

    if dry_run {
        return fix(
            ID,
            FixLevel::Skipped,
            TITLE,
            format!("dry-run：会创建 {path}（未执行）"),
            json!({ "path": path, "created": false, "exists": false, "dryRun": true }),
        );
    }

    match std::fs::create_dir(&dir) {
        Ok(()) => fix(
            ID,
            FixLevel::Done,
            TITLE,
            format!("已创建 {path}"),
            json!({ "path": path, "created": true, "exists": true, "dryRun": false }),
        ),
        Err(err) => fix(
            ID,
            FixLevel::Failed,
            TITLE,
            format!("建不了 {path}：{err}"),
            json!({
                "path": path,
                "created": false,
                "exists": false,
                "dryRun": false,
                "error": clip(&err.to_string()),
            }),
        ),
    }
}

/// 2) 删 `<data>/plugin-config/` 下结尾 `.tmp`、且 mtime 超过 1 小时的文件。
///
/// 只认**普通文件**：符号链接、目录一律跳过（链接可能是用户自己搭的，跟出去就删错了）。
/// 一分钟内改过的 `.tmp` 是正在写的那个，留着；时间读不出来也不碰。
fn fix_tmp_cleanup(config: &AppConfig, dry_run: bool) -> Fix {
    const ID: &str = "tmp-cleanup";
    const TITLE: &str = "清理临时残留";
    let root = config.data_dir.join(PLUGIN_CONFIG_DIR);
    let dir = root.to_string_lossy().to_string();
    let facts = |removed: u64, would: u64, kept: usize| {
        json!({
            "dir": dir,
            "removed": removed,
            "wouldRemove": would,
            "kept": kept,
            "dryRun": dry_run,
        })
    };

    if !root.is_dir() {
        return fix(
            ID,
            FixLevel::Skipped,
            TITLE,
            format!("没有 {dir}：没有临时文件可清"),
            facts(0, 0, 0),
        );
    }

    let mut stale: Vec<PathBuf> = Vec::new();
    let mut kept = 0usize;
    let mut seen = 0usize;
    let mut stack = vec![root.clone()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                // `history/<id>/` 里的快照也在这个目录树里，一并看。
                stack.push(path);
                continue;
            }
            if !entry.file_name().to_string_lossy().ends_with(TMP_SUFFIX) {
                continue;
            }
            seen += 1;
            let age = meta
                .modified()
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok());
            match age {
                Some(elapsed) if elapsed.as_secs() > TMP_STALE_SECS => stale.push(path),
                // 太新（可能正在写）或 mtime 在未来：都不动。
                _ => kept += 1,
            }
        }
    }
    stale.sort();

    if dry_run {
        let detail = if stale.is_empty() {
            format!("dry-run：没有超过 1 小时的 .tmp（扫到 {seen} 个，{kept} 个还在写）")
        } else {
            format!(
                "dry-run：会删除 {} 个超过 1 小时的 .tmp（扫到 {seen} 个，{kept} 个还在写的留着）；未执行",
                stale.len()
            )
        };
        return fix(
            ID,
            FixLevel::Skipped,
            TITLE,
            detail,
            facts(0, stale.len() as u64, kept),
        );
    }

    let mut removed = 0u64;
    let mut errors: Vec<String> = Vec::new();
    for path in &stale {
        match std::fs::remove_file(path) {
            Ok(()) => removed += 1,
            Err(err) => errors.push(format!("{}：{err}", path.display())),
        }
    }

    if !errors.is_empty() {
        let listed = errors
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        return fix(
            ID,
            FixLevel::Failed,
            TITLE,
            format!("删掉 {removed} 个，{} 个删不掉：{listed}", errors.len()),
            json!({
                "dir": dir,
                "removed": removed,
                "wouldRemove": 0,
                "kept": kept,
                "dryRun": false,
                "errors": errors.iter().take(TOP_N).cloned().collect::<Vec<_>>(),
            }),
        );
    }

    if removed == 0 {
        return fix(
            ID,
            FixLevel::Skipped,
            TITLE,
            format!("没有超过 1 小时的 .tmp（扫到 {seen} 个，{kept} 个还在写）"),
            facts(0, 0, kept),
        );
    }

    fix(
        ID,
        FixLevel::Done,
        TITLE,
        format!("已删除 {removed} 个超过 1 小时的 .tmp（{kept} 个还在写的没动）"),
        facts(removed, 0, kept),
    )
}

/// 3) 删 `plugin_stats_daily` 里 `day` 早于 90 天（UTC）的行，报删除条数。
///
/// 删只用现成的 [`Store::prune_plugin_stats_daily`]（`keep_days` 在里面夹到
/// `1..=365`，与宿主那个 24 小时修剪循环同一套判定）；dry-run 只要一个条数，
/// 用 `Store::call` 跑一条 `COUNT(*)`，判定条件与 prune 逐字对齐。
async fn fix_prune_stats(store: &Store, dry_run: bool) -> Fix {
    const ID: &str = "prune-stats";
    const TITLE: &str = "修剪按天台账";
    let keep = STATS_KEEP_DAYS;
    let cutoff = stats_cutoff(keep);
    let facts = |removed: u64, would: u64| {
        json!({
            "keepDays": keep,
            "cutoff": cutoff,
            "removed": removed,
            "wouldRemove": would,
            "dryRun": dry_run,
        })
    };

    if dry_run {
        return match stale_stats_rows(store, &cutoff).await {
            Ok(0) => fix(
                ID,
                FixLevel::Skipped,
                TITLE,
                format!("dry-run：没有 day < {cutoff}（早于 {keep} 天）的台账行；未执行"),
                facts(0, 0),
            ),
            Ok(would) => fix(
                ID,
                FixLevel::Skipped,
                TITLE,
                format!(
                    "dry-run：会从 plugin_stats_daily 删掉 {would} 行（day < {cutoff}）；未执行"
                ),
                facts(0, would),
            ),
            Err(err) => fix(
                ID,
                FixLevel::Failed,
                TITLE,
                format!("dry-run 数不出过期台账：{err}"),
                facts(0, 0),
            ),
        };
    }

    match store.prune_plugin_stats_daily(keep).await {
        Ok(0) => fix(
            ID,
            FixLevel::Skipped,
            TITLE,
            format!("没有 day < {cutoff}（早于 {keep} 天）的台账行，没删东西"),
            facts(0, 0),
        ),
        Ok(removed) => fix(
            ID,
            FixLevel::Done,
            TITLE,
            format!(
                "已从 plugin_stats_daily 删除 {removed} 行（day < {cutoff}，保留最近 {keep} 天）"
            ),
            facts(removed, 0),
        ),
        Err(err) => fix(
            ID,
            FixLevel::Failed,
            TITLE,
            format!("修剪台账失败：{}", clip(&err.to_string())),
            json!({
                "keepDays": keep,
                "cutoff": cutoff,
                "removed": 0,
                "wouldRemove": 0,
                "dryRun": false,
                "error": clip(&err.to_string()),
            }),
        ),
    }
}

/// dry-run 用的条数：条件与 `prune_plugin_stats_daily` 的 `DELETE` 一字不差。
async fn stale_stats_rows(store: &Store, cutoff: &str) -> Result<u64, String> {
    let cutoff = cutoff.to_string();
    store
        .call(move |conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM plugin_stats_daily WHERE day < ?1",
                    [&cutoff],
                    |row| row.get(0),
                )
                .map_err(|err| lumen_core::Error::internal(format!("数过期台账失败：{err}")))?;
            Ok(count.max(0) as u64)
        })
        .await
        .map_err(|err| err.to_string())
}

/// `prune_plugin_stats_daily` 里的截止日，逐字对齐
/// `crates/lumen-store/src/plugin_stats.rs` 的 `utc_day_before(keep_days - 1)`：
/// `day` 是 UTC 的 `YYYY-MM-DD`，`day < cutoff` 就是「早于最近 `keep_days` 天」。
/// （那边没把 `utc_day_before` 导出来，而这次不许改 `lumen-store`，就地算一遍。）
fn stats_cutoff(keep_days: i64) -> String {
    let days = (keep_days - 1).max(0);
    (Utc::now() - chrono::Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

// ---------------------------------------------------------------------------
// 13) sessions.preset-missing / 14) sessions.skill-missing：会话侧的外部引用
// ---------------------------------------------------------------------------
//
// 会话上挂着两处「指向别处」的引用：`meta.presetId`（套用过的预设）与
// `meta.skills`（技能白名单）。预设表 `agent_presets` 与磁盘 `<data>/skills/<name>/
// SKILL.md` 都可能先没了（预设被删、数据目录换了、导入时丢了技能），会话这边还留着
// 一个指不着的 id。这两项就是把这种不一致摆出来。
//
// 三条自己定的规矩：
//
// 1. **只报告，不自动修**（[`MANUAL_CHECK_IDS`]）：删/改会话是破坏性的，体检不碰。
// 2. **一次一条 `SELECT`**：`Store::list_session_refs` 读完整张表，`list_presets` 读
//    完整张预设表；后面全是内存里的分组，几千条会话也是毫秒级。
// 3. **计数按会话**（1~4 个 → warn，≥5 → fail），**展示按目标聚合**（`名字（几个会话）`）。
//
// 这两项也是 `remedy` 唯一的两处用武之地：毛病是「会话里留着一个指不着的引用」，而收敛
// 它的动作短到一句话能说完（重新套一个预设、按同名建技能、导入带正文的预设包）。

/// `sessions.preset-missing` 的 `remedy`：两句路都是现成入口，不用手改库。
///
/// 「清掉 `meta.presetId`」不写具体命令：它不在 `PATCH /api/sessions/<id>` 的可写字段
/// 里（那一层故意不给它开写口），撤销那次套用会连带清掉它——文案只说「清掉」这件事，
/// 具体用哪只手由人挑。
const PRESET_REMEDY: &str =
    "预设已被删除：在聊天页「套用预设」重新选一个（会覆盖这条会话的旧引用），\
                             或直接清掉该会话的 `meta.presetId`。";

/// `sessions.skill-missing` 的两条路，顺序就是「先搬、再建」。
///
/// 两条都真能走通：导出带正文是 0.74.0 起的 `lumen-preset/2`（`withSkills=1` 才升级成
/// `/2`，否则文件里只有名字）；`/skills` 新建是本地那条，名字必须逐字一致——白名单存的是
/// 名字，差一个字符就还是悬空，这条写漏了整句话就白给。
const SKILL_REMEDY_PATHS: [&str; 2] = [
    "如果这些技能是从别的机器带过来的预设：在那台机器上 `GET /api/presets/{id}/export?withSkills=1` \
     导出 `lumen-preset/2`，本机导入时连正文一起落地",
    "否则在 `/skills` 按同名新建（名字必须完全一致——白名单存的是名字）",
];

/// 把两条路连成 `remedy` 那一段话：JSON 里只有一个 `remedy` 字段，`exports/skills-missing.md`
/// 末尾那条编号列表用的也是这两句，两处不许各写一份。
fn skill_remedy() -> String {
    format!(
        "两条路：①{}；②{}。",
        SKILL_REMEDY_PATHS[0], SKILL_REMEDY_PATHS[1]
    )
}

/// 一个「被引用、但目标已经不在了」的东西，按目标聚合后的展示单位。
struct RefGroup {
    /// 聚合键：预设 `id` / 技能目录名。
    key: String,
    /// 展示名：`meta.presetName`（没有就用 id）/ 技能名本身。
    label: String,
    /// 有几个会话引用它。
    sessions: usize,
}

/// 从 `meta` 里取预设引用：`meta.presetId` 非空才算一次引用；
/// 展示名优先 `meta.presetName`（老会话没有就退回 id）。
fn preset_ref(meta: &Value) -> Option<(String, Option<String>)> {
    let id = meta.get("presetId")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let name = meta
        .get("presetName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    Some((id.to_string(), name))
}

/// `meta.skills` 里的名字：只认字符串元素（`meta` 不是对象、`skills` 不是数组、
/// 元素不是字符串——一律当没写，不猜、不报错）。
fn skill_refs(meta: &Value) -> Vec<String> {
    let Some(items) = meta.get("skills").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .map(|name| name.trim().to_string())
        .collect()
}

/// 技能还在不在：名字合法 **且** `<data>/skills/<name>/SKILL.md` 是个文件。
/// 同一个名字在几个会话里重复出现只 stat 一次。
fn skill_present(root: &Path, name: &str, cache: &mut HashMap<String, bool>) -> bool {
    if let Some(hit) = cache.get(name) {
        return *hit;
    }
    let present =
        lumen_store::SkillStore::is_valid_name(name) && root.join(name).join(SKILL_FILE).is_file();
    cache.insert(name.to_string(), present);
    present
}

/// 一个会话缺了哪些技能：检查项按目标聚合，`--fix` 的清单按会话逐行——两种呈现，
/// 一份事实（拆成两份，迟早会有一天两边算得不一样）。
struct MissingSkills {
    /// 会话 id。
    id: String,
    /// 缺的技能名：升序、去重；空名字原样留着（清单里画成「（空名字）」）。
    names: Vec<String>,
    /// 会话标题：检测时留空（`list_session_refs` 只读 `id`/`meta`），写清单时回填。
    title: String,
}

/// 逐会话找出 `meta.skills` 里磁盘上找不到的技能（目录或 `SKILL.md` 没了，或名字本身不合法）。
///
/// 同一个名字在几个会话里重复出现只 stat 一次（`cache` 跨会话共用）；同一个会话里写了
/// 两次同名技能只算一次引用——与检查项的计数口径完全一致。
fn missing_skills(root: &Path, refs: &[SessionRefs]) -> Vec<MissingSkills> {
    let mut cache: HashMap<String, bool> = HashMap::new();
    let mut out: Vec<MissingSkills> = Vec::new();
    for session in refs {
        let mut seen: HashSet<String> = HashSet::new();
        let mut names: Vec<String> = Vec::new();
        for name in skill_refs(&session.meta) {
            if !seen.insert(name.clone()) {
                continue;
            }
            if skill_present(root, &name, &mut cache) {
                continue;
            }
            names.push(name);
        }
        if names.is_empty() {
            continue;
        }
        names.sort();
        out.push(MissingSkills {
            id: session.id.clone(),
            names,
            title: String::new(),
        });
    }
    out
}

/// 按「引用数降序 → 名字升序 → key 升序」排，保证同一份库每次渲染同一句。
fn sort_ref_groups(items: &mut [RefGroup]) {
    items.sort_by(|a, b| {
        b.sessions
            .cmp(&a.sessions)
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// `深度研究（2）、临时（1）`；同名不同 id 时补 `·` + id 尾 6 位兜底区分。
fn ref_list(items: &[RefGroup]) -> String {
    let mut same: HashMap<&str, usize> = HashMap::new();
    for item in items {
        *same.entry(item.label.as_str()).or_default() += 1;
    }
    let shown: Vec<String> = items
        .iter()
        .take(TOP_N)
        .map(|item| {
            if same.get(item.label.as_str()).copied().unwrap_or(0) > 1 {
                format!("{}·{}（{}）", item.label, id_tail(&item.key), item.sessions)
            } else {
                format!("{}（{}）", item.label, item.sessions)
            }
        })
        .collect();
    let mut out = shown.join("、");
    if items.len() > TOP_N {
        out.push_str(&format!("等 {} 个", items.len()));
    }
    out
}

/// id 尾 6 位（`pres_ab12cd` → `ab12cd`）；短于 6 位就整串。
fn id_tail(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    let start = chars.len().saturating_sub(6);
    chars[start..].iter().collect()
}

fn ref_level(missing_sessions: usize) -> Level {
    if missing_sessions > SESSION_REF_WARN_MAX {
        Level::Fail
    } else {
        Level::Warn
    }
}

/// `sessions.preset-missing`：会话的 `meta.presetId` 在 `agent_presets` 里查不到。
fn sessions_preset_check(
    refs: Result<&[SessionRefs], &String>,
    presets: Result<&[AgentPreset], &String>,
) -> Check {
    const ID: &str = "sessions.preset-missing";
    const TITLE: &str = "会话引用的预设";
    let refs = match refs {
        Ok(refs) => refs,
        Err(err) => return read_fail(ID, TITLE, "会话表", err),
    };
    let presets = match presets {
        Ok(presets) => presets,
        Err(err) => return read_fail(ID, TITLE, "预设表", err),
    };

    let alive: HashSet<&str> = presets.iter().map(|preset| preset.id.as_str()).collect();
    let mut groups: HashMap<String, RefGroup> = HashMap::new();
    let mut missing = 0usize;
    for session in refs {
        let Some((id, name)) = preset_ref(&session.meta) else {
            continue;
        };
        if alive.contains(id.as_str()) {
            continue;
        }
        missing += 1;
        // 同一个 id 在不同会话里可能带着不同的 `presetName`（中间改过名）：
        // 采第一个非空的，剩下的只加计数。
        groups
            .entry(id.clone())
            .or_insert_with(|| RefGroup {
                key: id,
                label: clip(name.as_deref().unwrap_or_default()),
                sessions: 0,
            })
            .sessions += 1;
    }

    let mut items: Vec<RefGroup> = groups.into_values().collect();
    // 老会话可能没写 `meta.presetName`：展示名退回 id。
    for item in &mut items {
        if item.label.is_empty() {
            item.label = item.key.clone();
        }
    }
    sort_ref_groups(&mut items);
    let facts = ref_facts(refs.len(), missing, &items, "presets");

    if items.is_empty() {
        return check(
            ID,
            Level::Ok,
            TITLE,
            format!("{} 个会话的 meta.presetId 都能在预设表里查到", refs.len()),
            "没有悬空的预设引用，不用做什么。",
            facts,
        );
    }

    with_remedy(
        check(
            ID,
            ref_level(missing),
            TITLE,
            format!("{} 个会话引用了已删除的预设：{}", missing, ref_list(&items)),
            "预设被删 / 导入时丢了：要么用同名重建它，要么就让这条会话少掉「套过哪个预设」这段历史。\
             体检只把不一致摆出来，**不改会话**——改哪边由你定。",
            facts,
        ),
        PRESET_REMEDY,
    )
}

/// `sessions.skill-missing`：会话的 `meta.skills` 里有磁盘上不存在的技能
/// （目录或 `SKILL.md` 没了，或名字本身不合法）。
fn sessions_skill_check(config: &AppConfig, refs: Result<&[SessionRefs], &String>) -> Check {
    const ID: &str = "sessions.skill-missing";
    const TITLE: &str = "会话引用的技能";
    let refs = match refs {
        Ok(refs) => refs,
        Err(err) => return read_fail(ID, TITLE, "会话表", err),
    };
    let root = config.data_dir.join(SKILLS_DIR);
    let rows = missing_skills(&root, refs);
    let missing = rows.len();

    let mut groups: HashMap<String, RefGroup> = HashMap::new();
    for row in &rows {
        for name in &row.names {
            let label = if name.is_empty() {
                "（空名字）".to_string()
            } else {
                clip(name)
            };
            groups
                .entry(name.clone())
                .or_insert_with(|| RefGroup {
                    key: name.clone(),
                    label,
                    sessions: 0,
                })
                .sessions += 1;
        }
    }

    let mut items: Vec<RefGroup> = groups.into_values().collect();
    sort_ref_groups(&mut items);
    let facts = ref_facts(refs.len(), missing, &items, "skills");

    if items.is_empty() {
        return check(
            ID,
            Level::Ok,
            TITLE,
            format!(
                "{} 个会话的 meta.skills 都能在 {} 下找到",
                refs.len(),
                SKILLS_DIR
            ),
            "没有悬空的技能引用，不用做什么。",
            facts,
        );
    }

    with_remedy(
        check(
            ID,
            ref_level(missing),
            TITLE,
            format!("{} 个会话引用了已删除的技能：{}", missing, ref_list(&items)),
            "把技能放回 `<dataDir>/skills/<name>/SKILL.md`（`lumen skills` 能看/导入），\
             或用 `PATCH /api/sessions/<id>` 的 `skills` 字段重写白名单去掉它。\
             体检查出不一致但**不改会话**。",
            facts,
        ),
        skill_remedy(),
    )
}

/// 两项共用的 `facts`：会话总数、悬空引用的会话数、前 [`TOP_N`] 个目标。
fn ref_facts(sessions: usize, missing: usize, items: &[RefGroup], key: &str) -> Value {
    let listed: Vec<Value> = items
        .iter()
        .take(TOP_N)
        .map(|item| {
            json!({
                "id": item.key,
                "name": item.label,
                "sessions": item.sessions,
            })
        })
        .collect();
    let mut facts = json!({
        "sessions": sessions,
        "missingSessions": missing,
        "groups": items.len(),
    });
    if let Some(object) = facts.as_object_mut() {
        object.insert(key.to_string(), Value::Array(listed));
    }
    facts
}

// ---------------------------------------------------------------------------
// 15) skills.thin-description：描述太短，模型挑不准
// ---------------------------------------------------------------------------
//
// 它是**按需出现的第 15 项**：技能库为空时连行都不占，所以不在 [`CHECK_IDS`] 里。

/// `skills.thin-description`：有几条技能的 description 短到模型难判断什么时候该用。
///
/// 三条取舍写在这里，免得下一个人"顺手统一"：
/// - **技能库为空 → 不出现**（返回 `None`）。没有技能就没有可诊断的东西，硬塞一条 `ok`
///   只是让报告多一行噪音；这也是它进不了 [`CHECK_IDS`] 的原因。
/// - **最多 `Warn`，不分级**。`sessions.skill-missing` 按 1~4 / ≥5 分档，是因为攒到 5 个
///   意味着批量事故（整批导入丢了预设目录）；而 20 条短描述只是 20 段待补的文案，
///   不是事故。报 `Fail` 会把「全绿」这个结论被文案拖脏，却换不来任何一个额外动作。
///   上下分成多少档也都没有意义——每一项都是独立的一句人话，不存在"批量"这回事。
/// - **`fixable: false`**（在 [`MANUAL_CHECK_IDS`] 里）：要改的是人写的描述，体检不代人
///   编一句「什么时候该用这个技能」，那是替人做主。
fn skills_thin_check(root: &Path) -> Option<Check> {
    const ID: &str = SKILLS_THIN_CHECK_ID;
    const TITLE: &str = "技能描述够不够模型挑";
    let items = match SkillStore::new(root).list() {
        Ok(items) => items,
        Err(err) => return Some(read_fail(ID, TITLE, "技能目录", &err.to_string())),
    };
    if items.is_empty() {
        return None;
    }

    let mut thin: Vec<(&str, usize)> = items
        .iter()
        .filter(|item| item.thin_description)
        .map(|item| (item.name.as_str(), description_chars(&item.description)))
        .collect();
    // 字符数升序、同分按名字升序：同一份库每次体检列出的前 5 个逐字相同。
    thin.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(right.0)));

    let facts = json!({
        "skills": items.len(),
        "thin": thin.len(),
        "threshold": THIN_DESCRIPTION_CHARS,
        "items": thin
            .iter()
            .take(TOP_N)
            .map(|(name, chars)| json!({ "name": clip(name), "chars": chars }))
            .collect::<Vec<_>>(),
    });

    if thin.is_empty() {
        return Some(check(
            ID,
            Level::Ok,
            TITLE,
            format!(
                "{} 个技能的描述都够长（≥ {} 字）",
                items.len(),
                THIN_DESCRIPTION_CHARS
            ),
            "不用做什么；以后新增技能时照样写清「什么时候该用」就行。",
            facts,
        ));
    }

    let listed: Vec<String> = thin
        .iter()
        .take(TOP_N)
        .map(|(name, chars)| format!("{}（{chars} 字）", clip(name)))
        .collect();
    let mut detail = format!(
        "{} 个技能的描述太短（< {} 字），模型难判断何时该用：{}",
        thin.len(),
        THIN_DESCRIPTION_CHARS,
        listed.join("、")
    );
    if thin.len() > TOP_N {
        detail.push_str(&format!("（还有 {} 个）", thin.len() - TOP_N));
    }

    Some(with_remedy(
        check(
            ID,
            Level::Warn,
            TITLE,
            detail,
            "挑一个短的：`lumen skill show <name>` 看正文，把 frontmatter 的 `description` \
             补成「什么时候该用它、产出什么」（≥ 12 个字）再写回去；`skill_write` 或编辑器都行。",
            facts,
        ),
        "`lumen skill show <name>` 看一眼正文，改 `description` 后整篇 `skill_write` 回去；\
         怎么写见 `docs/features/skills.md` 的「描述怎么写（12 字门槛的由来）」。\
         只是警告、不阻断：短描述的技能照样能用，只是模型在清单里容易漏挑它。",
    ))
}

/// 描述字数：与 `lumen_store::thin_description` 同一口径（先 `trim` 再数**字符**）。
fn description_chars(description: &str) -> usize {
    description.trim().chars().count()
}

// ---------------------------------------------------------------------------
// 16) skills.idle：最近 7 天一次都没被看见的技能（「冷技能」）
// ---------------------------------------------------------------------------
//
// 和 15) 一样是**按需出现的第 16 项**：技能库为空时连行都不占，所以也不在 [`CHECK_IDS`] 里。

/// `skills.idle`：技能库里那些「最近 7 天一次都没被看见过」的技能。
///
/// 「看见过」= 台账四列之和 > 0：被挑进候选清单（`picked`）、出现在检索命中里
/// （`searched`）、被 `skill_read` 读过（`read`）、或者曾经被白名单挡掉（`blocked`）。
/// 四条全 0 意味着这个技能**既没被挑中、也没被搜到、也没被读过，连挡掉都没发生过**
/// ——白名单里根本没提过它。它大概率是一条废条目：描述写不到让人（和模型）想不起来
/// 什么时候该用它。
///
/// **必须用「技能库全量 − 台账里出现过的名字」来算，不能去 `items` 里找全 0 的行。**
/// `Store::skill_usage` 的 `items` 是 `skill_usage_daily` 按 `skill` 聚合出来的：没有
/// 事件就没有行，一个「冷」技能在最常见的形态下**根本不在 `items` 里**。指望 `items`
/// 给出 `picked == searched == read == blocked == 0` 的行，等于要求有人先给它记一笔
/// 「什么都没发生」——那正是它不满足的条件。所以分母取 `SkillStore::list()`（磁盘上的
/// 技能库），台账只用来**减掉**已经露过面的名字。
///
/// 三条取舍（与 14) 的写法刻意保持一致）：
/// - **技能库为空 → 不出现**（返回 `None`）：没有技能就没有可诊断的东西，一条「0 个技能的
///   0 个冷技能」只会教人忽略体检；这也是它进不了 [`CHECK_IDS`] 的原因。
/// - **1~4 → `Warn`、≥5 → `Fail`**（[`SKILL_IDLE_WARN_MAX`]）：一个冷技能可能只是「还没轮到
///   它」，攒到 5 个就说明技能库里躺着一批模型挑不中、也搜不到的废条目。
/// - **`fixable: false`**（在 [`MANUAL_CHECK_IDS`] 里）：两条修法（删掉它 / 补一句
///   「什么时候该用」再加进会话或预设的白名单）都要人先判断「这个技能还有没有用」，
///   体检不替人删技能，也不替人编那句话。
async fn skills_idle_check(store: &Store, root: &Path) -> Option<Check> {
    const ID: &str = SKILLS_IDLE_CHECK_ID;
    const TITLE: &str = "有没有从没被看见的技能";
    let items = match SkillStore::new(root).list() {
        Ok(items) => items,
        // 与 14) 同一句措辞：目录读不出来时这一项也判不了，别谎报 ok（`hint` 指回 `database`）。
        Err(err) => return Some(read_fail(ID, TITLE, "技能目录", &err.to_string())),
    };
    if items.is_empty() {
        return None;
    }
    let usage = match store.skill_usage(SKILL_IDLE_DAYS).await {
        Ok(usage) => usage,
        Err(err) => return Some(read_fail(ID, TITLE, "技能台账", &err.to_string())),
    };

    // 「露过面」= 四列之和 > 0。`items` 里本来只会有 bump 过的技能（写侧一次只加一列），
    // 这里仍然按和判一次：坏库/手改出来的全 0 行不该把某个技能从冷名单里捞出去。
    let seen: Vec<&str> = usage
        .items
        .iter()
        .filter(|row| row.picked + row.searched + row.read + row.blocked > 0)
        .map(|row| row.skill.as_str())
        .collect();
    // 集合运算（库全量 − 出现过、去重、名字升序）交给 `lumen_store::idle_skills`：
    // `lumen skill idle` 调的是同一个函数，两条路径不可能给出两份名单。这里只负责
    // 取数据与拼 `Check`。0.92.0 之前这段是内联的，行为一个字都没变。
    let library: Vec<String> = items.iter().map(|item| item.name.clone()).collect();
    let idle: Vec<String> = lumen_store::idle_skills(&library, &seen);

    let facts = json!({
        "skills": items.len(),
        "idle": idle.len(),
        "days": SKILL_IDLE_DAYS,
        "since": usage.since,
        "ledgerSkills": usage.totals.skills,
        "items": idle
            .iter()
            .take(TOP_N)
            .map(|name| json!({ "name": clip(name.as_str()) }))
            .collect::<Vec<_>>(),
    });

    if idle.is_empty() {
        return Some(check(
            ID,
            Level::Ok,
            TITLE,
            format!(
                "{} 天内每个技能都至少被看见过一次（{} 个技能：挑中、搜到、读过、被挡掉，四者之一）",
                SKILL_IDLE_DAYS,
                items.len()
            ),
            "不用做什么；以后新增技能时记得给它配一个能用上它的会话/预设白名单。",
            facts,
        ));
    }

    let level = if idle.len() > SKILL_IDLE_WARN_MAX {
        Level::Fail
    } else {
        Level::Warn
    };
    let listed: Vec<&str> = idle.iter().take(TOP_N).map(String::as_str).collect();
    let mut detail = format!(
        "最近 {} 天有 {} 个技能一次都没被看见（没挑中、没搜到、没读过，也没被白名单挡过）：{}",
        SKILL_IDLE_DAYS,
        idle.len(),
        listed.join("、")
    );
    if idle.len() > TOP_N {
        // 「等 N 个」里的 N 是总数，不是剩下的条数：这句话要让人知道名单有多长。
        detail.push_str(&format!(" 等 {} 个", idle.len()));
    }

    Some(with_remedy(
        check(
            ID,
            level,
            TITLE,
            detail,
            "先 `lumen skill show <name>` 看一眼正文：要么补一句「什么时候该用」并加进某个\
             会话/预设的白名单，要么从 `<dataDir>/skills/<name>/` 删掉它。",
            facts,
        ),
        "删掉它，或给它补一句能说明「什么时候该用」的描述并加进某个会话/预设的白名单\
         （`lumen skill show <name>` 先看一眼正文）；只是警告/坏消息，`--fix` 不替人删技能。",
    ))
}

// ---------------------------------------------------------------------------
// `--fix` 的产物：缺失技能清单（`<data>/exports/skills-missing.md`）
// ---------------------------------------------------------------------------
//
// 它不是 [`Fix`]：`Fix` 的 `failed` 会把退出码变成 1，而这张表写不进去只是少了一份方便
// （体检结论照样有效），所以只 warn、也不进 [`FIX_IDS`]。也因此 `--json` 里没有它的位置
// ——多出来的是文件，不是数组元素；那句「已写入 …」在 `--json` 下走 stderr。

/// `--fix` 顺手落一份缺失技能清单，交回一行「写没写成」的提示。
///
/// 三条边界：
/// - **只有 `sessions.skill-missing` 非 `ok` 时才写**：全绿时既不建文件，也**不删**旧文件——
///   体检不替人决定「这张旧表是不是没用了」。
/// - **文件名固定**（[`SKILLS_MISSING_FILE`]）：同一天跑几次 `--fix` 覆盖同一份，不堆文件。
/// - **读不出会话表就什么也不写**：那一项自己已经是 `fail`，再补一句「没写清单」只是噪音。
///
/// `dry_run` 只回一句「会写哪儿」，一个字节都不落盘。
pub async fn write_missing_skills_md(
    store: &Store,
    config: &AppConfig,
    report: &Report,
    dry_run: bool,
) -> Option<String> {
    let skill = report
        .checks
        .iter()
        .find(|item| item.id == "sessions.skill-missing")?;
    if skill.level == Level::Ok {
        return None;
    }

    let refs = store.list_session_refs().await.ok()?;
    let mut rows = missing_skills(&config.data_dir.join(SKILLS_DIR), &refs);
    if rows.is_empty() {
        // 报了非 ok 却一个缺口都复现不出来（刚被人补上）：不写一份空表糊弄人。
        return None;
    }
    for row in &mut rows {
        row.title = session_title(store, &row.id).await;
    }

    let path = config.data_dir.join(EXPORTS_DIR).join(SKILLS_MISSING_FILE);
    let shown = path.display();
    let total: usize = rows.iter().map(|row| row.names.len()).sum();
    let summary = format!("{} 个会话 · {} 个技能", rows.len(), total);
    if dry_run {
        return Some(format!(
            "缺失技能清单：--dry-run，没有写 {shown}（{summary}）"
        ));
    }

    let body = missing_skills_markdown(config, &rows, &report.generated_at);
    let parent = path.parent().unwrap_or(&config.data_dir);
    match std::fs::create_dir_all(parent).and_then(|()| std::fs::write(&path, body)) {
        Ok(()) => Some(format!("缺失技能清单：已写入 {shown}（{summary}）")),
        Err(err) => Some(format!(
            "缺失技能清单：写不进 {shown}：{err}（不影响退出码）"
        )),
    }
}

/// 清单里那一行的标题：`list_session_refs` 只带 `id`/`meta`，标题得单独读一条。
///
/// 逐行读是刻意的：会话量由「缺技能的会话数」决定，正常是零到几条；换成整表
/// `list_sessions` 反而会被它的 500 条上限截断，于是清单和检查项对不上号。
async fn session_title(store: &Store, id: &str) -> String {
    match store.get_session(id).await {
        Ok(session) => md_cell(&session.title, "（无标题）"),
        Err(_) => "（读不到标题）".to_string(),
    }
}

/// 清单正文：一段说明 + 一张表 + 末尾两条补救路线（与 `remedy` 同一段话，不许分叉）。
///
/// 顺序跟着 `list_session_refs` 的 `id` 升序，同一份库每次生成的内容逐字相同。
fn missing_skills_markdown(
    config: &AppConfig,
    rows: &[MissingSkills],
    generated_at: &str,
) -> String {
    let total: usize = rows.iter().map(|row| row.names.len()).sum();
    let mut out = String::from("# 缺失技能清单\n\n");
    out.push_str(&format!(
        "`GET /api/doctor` 的 `sessions.skill-missing` 报了 {} 个会话、{} 个技能：会话的技能白名单里\
         存的是名字，磁盘上 `<dataDir>/{}/<name>/{}` 已经找不到它了。名字还挂在会话上，这些会话\
         套不回原样，点进技能面板也是空的。\n\n",
        rows.len(),
        total,
        SKILLS_DIR,
        SKILL_FILE
    ));
    out.push_str(&format!(
        "本文件由 `lumen doctor --fix` 在 {generated_at} 生成（数据目录 `{}`）；同一份数据目录再跑\
         一次会覆盖它，不堆文件。没有缺失项时 `--fix` 不建这个文件，也不删旧的。\n\n",
        config.data_dir.display()
    ));
    out.push_str("| 会话 | 标题 | 缺失技能 |\n| --- | --- | --- |\n");
    for row in rows {
        let names: Vec<String> = row
            .names
            .iter()
            .map(|name| md_cell(name, "（空名字）"))
            .collect();
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            md_cell(&row.id, "（无 id）"),
            row.title,
            names.join("、")
        ));
    }
    out.push_str("\n## 两条补救路线（挑一条）\n\n");
    for (index, path) in SKILL_REMEDY_PATHS.iter().enumerate() {
        out.push_str(&format!("{}. {path}。\n", index + 1));
    }
    out
}

/// 表格里的一格：`|` 会提前截断这一行、换行会多出一行，都换成安全写法；空值给个占位。
///
/// 技能名来自 `meta.skills`（是用户可写的字符串，可能带 `|` 或换行），不转义的话一张表
/// 能被一个技能名拆散。
fn md_cell(text: &str, empty: &str) -> String {
    if text.trim().is_empty() {
        return empty.to_string();
    }
    clip(text)
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace(['\n', '\r'], " ")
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
        remedy: None,
        facts,
        fixable: !MANUAL_CHECK_IDS.contains(&id),
    }
}

/// 给一项检查挂上「一步就能做完的补救」。
///
/// **宁缺勿滥**：只有真的存在一个「用户知道该按哪儿、按一下就能收敛」的动作时才用；
/// 其余检查项一律不填 [`Check::remedy`]——`hint` 已经说了该点哪，再塞一条 remedy 只会
/// 变成第二句 hint，读的人还得自己判断哪句才是动作。
///
/// 现在只有两项会话引用体检用得上：它们的毛病是「会话里留着一个指不着的引用」，而收敛
/// 它的动作是现成的（重新套一个预设 / 在 `/skills` 建同名技能 / 导入带正文的预设包）。
/// 别为了「每项都有个按钮」给 `backup`、`providers` 这些加——那些要人自己权衡配置。
fn with_remedy(mut item: Check, remedy: impl Into<String>) -> Check {
    item.remedy = Some(remedy.into());
    item
}

/// 一条修复结果的构造入口：字段与 [`check`] 一一对应，只是没有 `hint`。
fn fix(
    id: &'static str,
    level: FixLevel,
    title: &'static str,
    detail: String,
    facts: Value,
) -> Fix {
    Fix {
        id,
        level,
        title,
        detail,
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

#[cfg(test)]
mod scheduled_fact_tests {
    use super::scheduled_check_fact;
    use crate::routes::plugins::{ScheduledReport, ScheduledSummary};

    fn report(checked_at: &str) -> ScheduledReport {
        ScheduledReport {
            checked_at: checked_at.to_string(),
            every_hours: 6,
            next_check_at: "2026-12-01T13:00:00Z".to_string(),
            sources: Vec::new(),
            summary: ScheduledSummary::default(),
        }
    }

    #[test]
    fn fact_says_off_when_the_interval_is_zero() {
        assert_eq!(scheduled_check_fact(0, None), "未开启自动检查");
        // 关着的时候即使内存里还有旧快照，也只说「未开启」。
        assert_eq!(
            scheduled_check_fact(0, Some(&report("2026-12-01T07:00:00Z"))),
            "未开启自动检查"
        );
    }

    #[test]
    fn fact_names_the_last_check_when_the_snapshot_is_there() {
        let fact = scheduled_check_fact(6, Some(&report("2026-12-01T07:00:00Z")));
        assert_eq!(fact, "每 6 小时自动检查（上次 2026-12-01T07:00:00Z）");
    }

    #[test]
    fn fact_admits_the_snapshot_is_process_local() {
        let fact = scheduled_check_fact(6, None);
        assert!(
            fact.starts_with("每 6 小时自动检查（本进程没有上次记录"),
            "{fact}"
        );
    }
}
