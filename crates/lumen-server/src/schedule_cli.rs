//! `lumen schedule` 子命令：会话定时任务的增删查与手动置到期。
//!
//! 与 `GET/POST/PATCH/DELETE /api/session-schedules` 同源同一套 store 方法，所以
//! 校验文案、`nextRunAt` 的算法、`/run` 的语义都不需要在这里抄一遍——这里只负责
//! 「参数 → 调用 → 打印」。
//!
//! 两条刻意的克制：
//!
//! - **不执行**。`run` 与 HTTP 的 `POST …/run` 一样只把 `nextRunAt` 置成 now，
//!   真正那一轮由服务端调度器的下一次 tick 领走。CLI 里同步跑一轮对话会把一条
//!   命令挂成几分钟，还会绕开 tick 的并发上限与错误记录。
//! - **不读库外的东西**。`--session` 只透传给 `list_session_schedules`，会话存不
//!   存在由 store 判（不存在时是 404 文案，不是空列表）。
//!
//! `list --failing` 是体检 `schedules.failing` 的命令行那一半：查的是**同一个 store
//! 方法**（`failing_session_schedules`），所以「哪几条算在报错」只有一份定义——
//! 禁用中的不算、`last_error` 空的不算。
//!
//! 退出码沿用其它子命令的约定：0 成功、1 运行期失败（读库/写库）、2 参数写错
//! （`--every` 越界、`--limit` 越界、必填缺失——后者由 clap 直接按 2 退出）。
//!
//! `runs` 是「运行历史」的命令行入口（0.101.0）：数据来自 `list_schedule_runs`，与
//! 页面和 `GET /api/session-schedules/{id}/runs` 同一份记录。它**只读**，也不去
//! 消息表里拼摘要——历史行没有 `summary` 字段，摘要/错误列只认这一行自己的 `error`。

use std::path::PathBuf;

use clap::{Args, Subcommand};
use lumen_core::config::AppConfig;
use lumen_store::{
    NewSessionSchedule, ScheduleInsights, ScheduleRun, ScheduleRunOutcome, SessionSchedule,
    StopReasonBucket, Store, SCHEDULE_EVERY_SECS_MAX, SCHEDULE_EVERY_SECS_MIN,
    SCHEDULE_INSIGHTS_DAYS_DEFAULT, SCHEDULE_INSIGHTS_DAYS_MAX, SCHEDULE_INSIGHTS_DAYS_MIN,
    SCHEDULE_RUNS_LIMIT_MAX,
};

/// 用法错误的退出码：与 clap 自己的参数错误一致（2 = 命令行用错了）。
const EXIT_USAGE: i32 = 2;

/// `runs` 缺省显示几轮。与页面的「最近 10 轮」对齐。
const RUNS_LIMIT_DEFAULT: usize = 10;

/// 摘要/错误列最多显示多少个字符（按 `char` 算，不按字节）。
const RUNS_SUMMARY_CHARS: usize = 40;

/// 人读表格的列宽（按显示宽度算，中文占两格）。
const COL_TIME: usize = 11; // `MM-DD HH:mm`
const COL_OUTCOME: usize = 6; // 空产出 = 6 格
const COL_STEPS: usize = 4;
const COL_STOP: usize = 12; // 撞到步数上限 = 12 格

/// `lumen schedule` 的参数（由 `main.rs` 的 `Command::Schedule` 传入）。
#[derive(Debug, Args)]
pub struct ScheduleCli {
    #[command(subcommand)]
    pub action: ScheduleAction,
}

#[derive(Debug, Subcommand)]
pub enum ScheduleAction {
    /// 列出定时任务（默认全库，`--session` 只看某个会话，`--failing` 只看在报错的）
    List(ListArgs),
    /// 新建一条：到点把 prompt 喂给会话
    Add(AddArgs),
    /// 删除一条
    Rm(RmArgs),
    /// 手动置到期（只排进下一轮 tick，不同步执行）
    Run(RunArgs),
    /// 看最近几轮运行历史：结局、步数、停因、摘要/错误（`--json` 打机器可读的一份）
    Runs(RunsArgs),
    /// 跨任务透视：这段时间各停因分别坏了多少轮、恢复后有没有变好（`--json` 同源）
    Insights(InsightsArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// 只看某个会话的定时任务
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    /// 只列「最近一轮执行失败、且仍然启用」的任务（体检 `schedules.failing` 的那一批）
    #[arg(long)]
    pub failing: bool,
    /// 输出 JSON（字段与 HTTP 响应一致）
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AddArgs {
    /// 归属会话（必须已存在）
    #[arg(long, value_name = "ID")]
    pub session: String,
    /// 名字，trim 后 1..=80 个字符
    #[arg(long, value_name = "NAME")]
    pub name: String,
    /// 每轮喂给会话的提示词，trim 后 1..=8000 个字符
    #[arg(long, value_name = "TEXT")]
    pub prompt: String,
    /// 间隔秒数（60 = 1 分钟 ..= 2592000 = 30 天）
    #[arg(long, value_name = "SECS")]
    pub every: i64,
    /// 建好先不启用（默认启用）
    #[arg(long)]
    pub disabled: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RmArgs {
    /// 定时任务 id（`sched_…`）
    #[arg(value_name = "ID")]
    pub id: String,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// 定时任务 id（`sched_…`）
    #[arg(value_name = "ID")]
    pub id: String,
}

#[derive(Debug, Args)]
pub struct RunsArgs {
    /// 定时任务 id（`sched_…`）
    #[arg(value_name = "ID")]
    pub id: String,
    /// 最多显示几轮（1–200，缺省 10；更早的用更大的值往回看）
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// 输出 JSON（字段与 `GET /api/session-schedules/{id}/runs` 一致）
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct InsightsArgs {
    /// 回看多少天（1–365，缺省 30）
    #[arg(long, value_name = "N")]
    pub days: Option<i64>,
    /// 输出 JSON（字段与 `GET /api/session-schedules/insights` 一致）
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: ScheduleCli, data_dir: Option<PathBuf>) -> i32 {
    // 参数错误在调用 store 之前就挡住：store 读历史时会静默 clamp，CLI 这边必须退 2，
    // 否则脚本没法区分「我写错了」与「库坏了」。文案与退出码同 `lumen skill usage --limit`。
    if let ScheduleAction::Runs(runs) = &args.action {
        if let Some(limit) = runs.limit {
            if !(1..=SCHEDULE_RUNS_LIMIT_MAX as usize).contains(&limit) {
                eprintln!("--limit 必须是 1–200 的整数（收到：{limit}）");
                return EXIT_USAGE;
            }
        }
    }
    if let ScheduleAction::Insights(insights) = &args.action {
        if let Some(days) = insights.days {
            if !(SCHEDULE_INSIGHTS_DAYS_MIN..=SCHEDULE_INSIGHTS_DAYS_MAX).contains(&days) {
                // 与 HTTP 的 400 同一句话：两个入口说不一样的话，用户会以为规则不同。
                eprintln!("--days 必须是 1–365 的整数（收到：{days}）");
                return EXIT_USAGE;
            }
        }
    }
    // `--every` 的区间同理。
    if let ScheduleAction::Add(add) = &args.action {
        let every = add.every;
        if !(SCHEDULE_EVERY_SECS_MIN..=SCHEDULE_EVERY_SECS_MAX).contains(&every) {
            eprintln!(
                "✗ everySecs 必须在 {SCHEDULE_EVERY_SECS_MIN} 到 {SCHEDULE_EVERY_SECS_MAX} 之间（秒）"
            );
            return EXIT_USAGE;
        }
    }
    match run_inner(&args.action, data_dir) {
        // 返回值就是退出码：多数分支是 0，`runs` 找不到任务时是 1（已经按契约把
        // 裸文案打到 stderr，不再套 `✗`）。
        Ok(code) => code,
        Err(err) => {
            eprintln!("✗ {err}");
            1
        }
    }
}

fn run_inner(action: &ScheduleAction, data_dir: Option<PathBuf>) -> lumen_core::Result<i32> {
    let config = AppConfig::resolve(data_dir, None)?;
    let store = Store::open(config.db_path())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| lumen_core::Error::internal(format!("创建运行时失败：{err}")))?;

    match action {
        ScheduleAction::List(list) => {
            let session = list.session.as_deref().filter(|s| !s.is_empty());
            let items = if list.failing {
                // 与体检项同一个查询：禁用中的不算，`last_error` 空的不算。
                // 上限交给 store 的 `clamp(1, 200)`，这里要的是「全部」。
                let mut items = runtime.block_on(
                    store.failing_session_schedules(lumen_store::SCHEDULE_FAILING_LIMIT_MAX),
                )?;
                if let Some(session) = session {
                    items.retain(|item| item.session_id == session);
                }
                items
            } else {
                runtime.block_on(store.list_session_schedules(session))?
            };
            // `--json` 的形状不变：还是那个数组（过滤之后的那一批），字段与 HTTP 一致。
            if list.json {
                print_json(&items)?;
                return Ok(0);
            }
            if items.is_empty() {
                // 空列表也打一行：脚本里 `| wc -l` 得到 0 比「什么都没有」更好判断。
                println!(
                    "{}",
                    if list.failing {
                        "（没有一直在失败的任务）"
                    } else {
                        "（没有定时任务）"
                    }
                );
                return Ok(0);
            }
            for item in &items {
                println!("{}", human_line(item));
            }
            if list.failing {
                // 末尾这一行是给人看的总结：数一数，再给下一步命令。
                println!(
                    "{} 条一直在失败（修好后 lumen schedule run <id> 先手动排一次）",
                    items.len()
                );
            }
            Ok(0)
        }
        ScheduleAction::Add(add) => {
            let created = runtime.block_on(store.create_session_schedule(NewSessionSchedule {
                session_id: add.session.clone(),
                name: add.name.clone(),
                prompt: add.prompt.clone(),
                every_secs: add.every,
                enabled: !add.disabled,
            }))?;
            if add.json {
                print_json(&created)?;
            } else {
                println!("{}", human_line(&created));
            }
            Ok(0)
        }
        ScheduleAction::Rm(rm) => {
            // 先读一遍拿到名字：删完就查不到了，而「删了哪条」比「删了某个 id」好核对。
            let schedule = runtime.block_on(store.get_session_schedule(&rm.id))?;
            runtime.block_on(store.delete_session_schedule(&rm.id))?;
            println!("已删除：{}", schedule.name);
            Ok(0)
        }
        ScheduleAction::Run(run) => {
            let schedule = runtime.block_on(store.mark_session_schedule_due(&run.id))?;
            println!("已排到下一轮 tick：{}", schedule.name);
            Ok(0)
        }
        ScheduleAction::Runs(runs) => {
            // 先单独查一次任务：`list_schedule_runs` 对不存在的任务回空数组，
            // 直接打「这个任务还没有跑过」会把「id 打错了」说成「没跑过」。
            match runtime.block_on(store.get_session_schedule(&runs.id)) {
                Ok(_) => {}
                Err(err) if err.code() == "not_found" => {
                    eprintln!("定时任务 {} 不存在", runs.id);
                    return Ok(1);
                }
                Err(err) => return Err(err),
            }
            let limit = runs.limit.unwrap_or(RUNS_LIMIT_DEFAULT);
            let items = runtime.block_on(store.list_schedule_runs(&runs.id, limit as i64))?;
            if runs.json {
                print_json(&RunsJson::of(&items))?;
                return Ok(0);
            }
            if items.is_empty() {
                // 与空列表同一个思路：一句话，而不是半个空表。
                println!("这个任务还没有跑过");
                return Ok(0);
            }
            print!("{}", runs_table(&items));
            println!("{}", runs_footer(items.len(), limit));
            Ok(0)
        }
        ScheduleAction::Insights(insights) => {
            let days = insights.days.unwrap_or(SCHEDULE_INSIGHTS_DAYS_DEFAULT);
            let report = runtime.block_on(store.schedule_insights(days))?;
            if insights.json {
                print_json(&report)?;
                return Ok(0);
            }
            print!("{}", insights_text(&report));
            Ok(0)
        }
    }
}

/// 人读格式：头行 → 每个停因桶一行（结果分布写成「正常 X · 没产出 Y · 失败 Z」，
/// 为 0 的段不写）→ 桶级建议缩进 → 全局结论。
///
/// 为什么 0 的段不写：一屏里有五六个桶，全写出来满眼都是 `0`，真正非零的那一段
/// 反而要数着读。总数在头行，读者需要时能自己加起来。
fn insights_text(report: &ScheduleInsights) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "近 {} 天（{} 起）：{} 轮 · {} 条任务\n",
        report.days, report.since, report.runs, report.tasks
    ));
    if report.runs == 0 {
        out.push_str("这段时间没有定时任务跑过\n");
        return out;
    }
    for bucket in &report.by_stop_reason {
        out.push_str(&bucket_line(bucket));
        out.push('\n');
        if !bucket.advice.is_empty() {
            out.push_str(&format!("    ⇒ {}\n", bucket.advice));
        }
    }
    if !report.targets.is_empty() {
        out.push_str("\n该动手的是容量，不是措辞——这几条反复撞到步数上限：\n");
        for target in &report.targets {
            out.push_str(&format!("· {}\n", target_line(target)));
        }
        out.push_str("  提高 max_turn_steps（页面透视卡上可直接提到下一档）\n");
    }
    if let Some(capacity) = &report.capacity {
        out.push_str(&format!(
            "\n{}：{}\n",
            capacity_head(capacity),
            capacity_body(capacity)
        ));
        // 连续两次没用才说「步数不是瓶颈」：一次没用可能只是那几轮恰好都难，
        // 两次都不动才是「这个方向本身就错」。advice 由后端给，缺省才自己拼。
        if let Some(advice) = &capacity.advice {
            out.push_str(&format!("  ↳ {advice}\n"));
        } else if capacity.no_effect_streak >= 2 {
            out.push_str(&format!(
                "  ↳ 连续 {} 次调高都没用：步数不是瓶颈，去看这几条任务的工具调用\n",
                capacity.no_effect_streak
            ));
        }
    }
    if !report.advice.is_empty() {
        out.push_str("\n结论：\n");
        for line in &report.advice {
            out.push_str(&format!("· {line}\n"));
        }
    }
    out
}

/// 回访的头：把「什么时候从几改成几」说清楚。
///
/// 时间只取 `MM-DD HH:mm`（UTC）：命令行里读一行字的人关心的是
/// 「是不是我上次调的那次」，不是秒；完整时间戳留给 `--json`。
fn capacity_head(capacity: &lumen_store::CapacityFollowup) -> String {
    let from = capacity
        .from_value
        .map(|value| format!("{value} 步"))
        .unwrap_or_else(|| "未知".into());
    format!(
        "上次把步数上限从 {from} 改成 {} 步（{} UTC）之后的回访",
        capacity.to_value,
        capacity.changed_at.format("%m-%d %H:%M")
    )
}

/// 回访的体：三态说清楚「有没有用」，`no-effect` 直接给出下一步该看什么。
fn capacity_body(capacity: &lumen_store::CapacityFollowup) -> String {
    match capacity.verdict.as_str() {
        "pending" => "还没跑过，等这几条任务下一轮再说".into(),
        "worked" => format!("没再撞过上限（{} 轮）", capacity.runs),
        _ => format!(
            "仍然撞了 {} 次（共 {} 轮）：问题多半不在步数，去看这几条任务的工具调用为什么没收敛",
            capacity.still_max_steps, capacity.runs
        ),
    }
}

/// 一条「该动手」的任务：名字 + 轮数 + 非零的结局段 + 状态。
///
/// 不在名单里写「建议改成 12 步」：步数上限是全局设置，CLI 只报告事实，
/// 改动留给 `lumen settings set`（或页面上的那一颗按钮），别让一次只读查询
/// 顺手替用户做了决定。
fn target_line(target: &lumen_store::InsightTarget) -> String {
    let mut parts: Vec<String> = Vec::new();
    if target.failed > 0 {
        parts.push(format!("失败 {}", target.failed));
    }
    if target.empty > 0 {
        parts.push(format!("没产出 {}", target.empty));
    }
    let mix = if parts.is_empty() {
        "结局未记录".to_string()
    } else {
        parts.join(" · ")
    };
    let state = if target.enabled {
        "启用中"
    } else {
        "已停用"
    };
    format!("{}  {} 轮 · {}（{}）", target.name, target.runs, mix, state)
}

fn bucket_line(bucket: &StopReasonBucket) -> String {
    let mut parts: Vec<String> = Vec::new();
    if bucket.ok > 0 {
        parts.push(format!("正常 {}", bucket.ok));
    }
    if bucket.empty > 0 {
        parts.push(format!("没产出 {}", bucket.empty));
    }
    if bucket.failed > 0 {
        parts.push(format!("失败 {}", bucket.failed));
    }
    let mix = if parts.is_empty() {
        // 结构上不可能：每个桶至少有一轮，那一轮必有结局。留着是为了别在坏了
        // 的库上打出「（无）」这种看着像正常空态的东西。
        "结局未知".to_string()
    } else {
        parts.join(" · ")
    };
    let verdict = recovery_mix(bucket);
    let tail = if verdict.is_empty() {
        String::new()
    } else {
        format!("  恢复后 {verdict}")
    };
    format!(
        "{:<18} {:>4} 轮  {}{}",
        bucket.label, bucket.runs, mix, tail
    )
}

/// 「更好 2 / 一样 1 / 更差 3」——只有非零项；一次对比都没有时是空串。
fn recovery_mix(bucket: &StopReasonBucket) -> String {
    let mut parts: Vec<String> = Vec::new();
    if bucket.better > 0 {
        parts.push(format!("更好 {}", bucket.better));
    }
    if bucket.same > 0 {
        parts.push(format!("一样 {}", bucket.same));
    }
    if bucket.worse > 0 {
        parts.push(format!("更差 {}", bucket.worse));
    }
    parts.join(" / ")
}

/// 人读格式：`<id>  <name>  每 N 分钟  <enabled|disabled>  下次 <RFC3339>`。
fn human_line(schedule: &SessionSchedule) -> String {
    let cadence = if schedule.every_secs % 60 == 0 {
        format!("每 {} 分钟", schedule.every_secs / 60)
    } else {
        // 60 是下界，但 90 秒这种不是整分钟，硬除会显示成「每 1 分钟」。
        format!("每 {} 秒", schedule.every_secs)
    };
    let state = if schedule.enabled {
        "enabled"
    } else {
        "disabled"
    };
    let head = format!(
        "{}  {}  {}  {}  下次 {}",
        schedule.id, schedule.name, cadence, state, schedule.next_run_at
    );
    // 有结果就多给一行：`lumen schedule list` 是「现在到底在跑什么」的入口，
    // 只报下次时间等于让人再去开页面看它上次说了什么。
    match schedule.last_summary.as_deref() {
        Some(summary) if !summary.is_empty() => {
            format!("{head}\n    最近：{summary}")
        }
        _ => head,
    }
}

/// 人读表格：一行表头 + 每行一轮，最新在前（store 已排序）。
///
/// 列宽按**显示宽度**算（中文两格）：`结局` / `停因` 两列的值是中文，用 `{:<6}`
/// 这种按 `char` 补空格的写法会让 `空产出` 那行整体左移一格，表格就歪了。
fn runs_table(runs: &[ScheduleRun]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {} {} {} 摘要/错误",
        pad_display("时间", COL_TIME),
        pad_display("结局", COL_OUTCOME),
        pad_display("步数", COL_STEPS),
        pad_display("停因", COL_STOP),
    );
    for run in runs {
        let row = format!(
            "{} {} {:>width$} {} {}",
            pad_display(&short_ran_at(&run.ran_at), COL_TIME),
            pad_display(outcome_cn(run.outcome), COL_OUTCOME),
            run.steps,
            pad_display(stop_reason_cn(run.stop_reason.as_deref()), COL_STOP),
            summary_cell(run.error.as_deref()),
            width = COL_STEPS,
        );
        // 摘要列没有内容时不留下行尾空格，管道里 diff 才干净。
        let _ = writeln!(out, "{}", row.trim_end());
    }
    out
}

/// 表尾那句：条数与上限一起说，避免 `--limit` 的输出被误读成「历史只有这么多」。
fn runs_footer(count: usize, limit: usize) -> String {
    format!("共 {count} 条（最多显示 {limit} 条；更早的用 --limit 调大）")
}

/// 时间列：RFC3339 → 本地时区 `MM-DD HH:mm`（与页面同一套「本地时间」口径）。
///
/// 不为这一列把 chrono 拖进 `lumen-server`：`lumen_core::time` 已经拿着它，并且
/// `resolve_tz("")` 就回退到系统本地时区。
fn short_ran_at(ran_at: &str) -> String {
    let Some(at) = lumen_core::time::parse_iso(ran_at) else {
        // 库里的脏值不该让整张表消失：原样显示，至少还认得出是哪一行。
        return ran_at.to_string();
    };
    at.with_timezone(&lumen_core::time::resolve_tz(""))
        .format("%m-%d %H:%M")
        .to_string()
}

fn outcome_cn(outcome: ScheduleRunOutcome) -> &'static str {
    match outcome {
        ScheduleRunOutcome::Ok => "成功",
        ScheduleRunOutcome::Empty => "空产出",
        ScheduleRunOutcome::Failed => "失败",
    }
}

fn stop_reason_cn(reason: Option<&str>) -> &'static str {
    match reason {
        Some("text") => "正常回答",
        Some("tools") => "只调了工具",
        Some("max_steps") => "撞到步数上限",
        Some("empty") => "没产出",
        Some("canceled") => "被取消",
        Some("error") => "出错",
        // 旧行（0.99.0 之前）没有这一列，未知标签也只是「诊断信息缺一块」，
        // 统一显示占位符，不猜。
        _ => "—",
    }
}

/// 摘要/错误列：只认这一行自己的 `error`（历史行没有 `summary` 字段），
/// 超过 [`RUNS_SUMMARY_CHARS`] 个字符就截断补 `…`；没有错误就留空。
fn summary_cell(error: Option<&str>) -> String {
    let Some(error) = error else {
        return String::new();
    };
    let text = error.trim();
    if text.is_empty() {
        return String::new();
    }
    let mut out: String = text.chars().take(RUNS_SUMMARY_CHARS).collect();
    if text.chars().count() > RUNS_SUMMARY_CHARS {
        out.push('…');
    }
    out
}

/// 按终端显示宽度补空格（CJK 与全角标点占两格）。
fn pad_display(text: &str, width: usize) -> String {
    let mut out = String::from(text);
    let mut used = display_width(text);
    while used < width {
        out.push(' ');
        used += 1;
    }
    out
}

fn display_width(text: &str) -> usize {
    text.chars().map(|c| if is_wide(c) { 2 } else { 1 }).sum()
}

/// 粗略的「东亚宽字符」判定：够这张表用（中文、全角标点），不引 unicode-width。
fn is_wide(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
    )
}

/// `--json` 的顶层：`{"count":N,"items":[…]}`，与 HTTP 同一形状。
#[derive(serde::Serialize)]
struct RunsJson<'a> {
    count: usize,
    items: Vec<RunView<'a>>,
}

impl<'a> RunsJson<'a> {
    fn of(runs: &'a [ScheduleRun]) -> Self {
        Self {
            count: runs.len(),
            items: runs.iter().map(RunView::of).collect(),
        }
    }
}

/// 一行的 JSON 形状。单独一个结构体是为了**固定键序**（`steps` / `stopReason`
/// 排在 `messageId` 之前），也让 `null` 的三个键原样出现——HTTP 那边不 skip，
/// 这里同样不 skip。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RunView<'a> {
    id: &'a str,
    schedule_id: &'a str,
    ran_at: &'a str,
    outcome: ScheduleRunOutcome,
    steps: i64,
    stop_reason: Option<&'a str>,
    message_id: Option<&'a str>,
    error: Option<&'a str>,
}

impl<'a> RunView<'a> {
    fn of(run: &'a ScheduleRun) -> Self {
        Self {
            id: &run.id,
            schedule_id: &run.schedule_id,
            ran_at: &run.ran_at,
            outcome: run.outcome,
            steps: run.steps,
            stop_reason: run.stop_reason.as_deref(),
            message_id: run.message_id.as_deref(),
            error: run.error.as_deref(),
        }
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> lumen_core::Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(value)
            .map_err(|err| lumen_core::Error::internal(format!("序列化失败：{err}")))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(every_secs: i64, enabled: bool) -> SessionSchedule {
        SessionSchedule {
            id: "sched_0123456789abcdef0123456789abcdef".into(),
            session_id: "ses_1".into(),
            name: "早上总结".into(),
            prompt: "整理昨天的构建结论".into(),
            every_secs,
            enabled,
            last_run_at: None,
            next_run_at: "2026-12-05T01:00:00.000Z".into(),
            last_error: None,
            last_message_id: None,
            last_summary: None,
            paused_reason: None,
            recovered_at: None,
            runs: 0,
            created_at: "2026-12-04T01:00:00.000Z".into(),
            updated_at: "2026-12-04T01:00:00.000Z".into(),
        }
    }

    fn bucket(
        reason: Option<&str>,
        runs: i64,
        ok: i64,
        empty: i64,
        failed: i64,
    ) -> StopReasonBucket {
        StopReasonBucket {
            reason: reason.map(|r| r.to_string()),
            label: "撞到步数上限".into(),
            runs,
            ok,
            empty,
            failed,
            better: 1,
            same: 0,
            worse: 2,
            advice: "先把 max_turn_steps 调高".into(),
        }
    }

    #[test]
    fn insights_days_out_of_range_exits_2() {
        for days in [0, 366, -1] {
            let code = run(
                ScheduleCli {
                    action: ScheduleAction::Insights(InsightsArgs {
                        days: Some(days),
                        json: false,
                    }),
                },
                None,
            );
            assert_eq!(code, EXIT_USAGE, "--days {days} 应退 2");
        }
    }

    #[test]
    fn bucket_line_skips_zero_segments_and_appends_verdicts() {
        let line = bucket_line(&bucket(Some("max_steps"), 12, 0, 0, 12));
        assert!(line.contains("12 轮"), "{line}");
        assert!(line.contains("失败 12"), "{line}");
        assert!(!line.contains("正常 0"), "0 的段不该写：{line}");
        assert!(line.contains("恢复后 更好 1 / 更差 2"), "{line}");
    }

    #[test]
    fn insights_text_lists_advice_and_the_null_window() {
        let report = ScheduleInsights {
            days: 30,
            since: "2026-11-06T00:00:00Z".into(),
            runs: 0,
            tasks: 0,
            by_stop_reason: Vec::new(),
            targets: Vec::new(),
            capacity: None,
            advice: Vec::new(),
        };
        let text = insights_text(&report);
        assert!(text.contains("这段时间没有定时任务跑过"), "{text}");
        let report = ScheduleInsights {
            runs: 12,
            tasks: 2,
            advice: vec!["近一半的轮次撞在步数上限".into()],
            ..report
        };
        let text = insights_text(&report);
        assert!(
            text.contains("近 30 天（2026-11-06T00:00:00Z 起）：12 轮 · 2 条任务"),
            "{text}"
        );
        assert!(text.contains("结论："), "{text}");
    }

    #[test]
    fn capacity_line_says_whether_the_raise_helped() {
        let mut capacity = lumen_store::CapacityFollowup {
            changed_at: "2026-12-05T11:42:32Z".parse().expect("固定时间戳"),
            field: "maxTurnSteps".into(),
            from_value: Some(8),
            to_value: 12,
            runs: 3,
            still_max_steps: 1,
            verdict: lumen_store::CAPACITY_VERDICT_NO_EFFECT.into(),
            no_effect_streak: 0,
            advice: None,
        };
        assert!(capacity_body(&capacity).contains("仍然撞了 1 次"));
        assert!(capacity_body(&capacity).contains("工具调用"));
        capacity.verdict = lumen_store::CAPACITY_VERDICT_WORKED.into();
        assert!(capacity_body(&capacity).contains("没再撞过上限（3 轮）"));
        capacity.verdict = lumen_store::CAPACITY_VERDICT_PENDING.into();
        assert!(capacity_body(&capacity).contains("还没跑过"));
        let head = capacity_head(&capacity);
        assert!(head.contains("8 步"), "{head}");
        assert!(head.contains("12 步"), "{head}");
        capacity.no_effect_streak = 2;
        capacity.advice = Some("连续两次调高上限都没用：步数不是瓶颈".into());
        let report = ScheduleInsights {
            days: 30,
            since: "2026-11-06T00:00:00Z".into(),
            runs: 3,
            tasks: 1,
            by_stop_reason: Vec::new(),
            targets: Vec::new(),
            capacity: Some(capacity),
            advice: Vec::new(),
        };
        let text = insights_text(&report);
        assert!(text.contains("步数不是瓶颈"), "{text}");
        assert!(text.contains("↳"), "{text}");
    }

    #[test]
    fn target_line_names_the_task_and_skips_zero_segments() {
        let target = lumen_store::InsightTarget {
            schedule_id: "sched_1".into(),
            name: "每日构建摘要".into(),
            runs: 2,
            failed: 2,
            empty: 0,
            last_label: "撞到步数上限".into(),
            enabled: true,
            last_message_id: None,
        };
        let line = target_line(&target);
        assert!(line.contains("每日构建摘要"), "{line}");
        assert!(line.contains("2 轮 · 失败 2"), "{line}");
        assert!(!line.contains("没产出 0"), "{line}");
        assert!(line.contains("启用中"), "{line}");
    }

    #[test]
    fn insights_text_lists_targets_before_advice() {
        let report = ScheduleInsights {
            days: 30,
            since: "2026-11-06T00:00:00Z".into(),
            runs: 4,
            tasks: 1,
            by_stop_reason: Vec::new(),
            capacity: None,
            targets: vec![lumen_store::InsightTarget {
                schedule_id: "sched_1".into(),
                name: "每日构建摘要".into(),
                runs: 2,
                failed: 2,
                empty: 0,
                last_label: "撞到步数上限".into(),
                enabled: true,
                last_message_id: Some("msg_run_1".into()),
            }],
            advice: vec!["近一半的轮次撞在步数上限".into()],
        };
        let text = insights_text(&report);
        let targets_at = text.find("该动手的是容量").expect("应有名单");
        let advice_at = text.find("结论：").expect("应有结论");
        assert!(targets_at < advice_at, "名单要在结论之前：{text}");
        assert!(text.contains("提高 max_turn_steps"), "{text}");
    }

    #[test]
    fn recovery_mix_is_empty_without_comparisons() {
        let mut b = bucket(Some("empty"), 3, 3, 0, 0);
        b.better = 0;
        b.worse = 0;
        assert_eq!(recovery_mix(&b), "");
    }

    #[test]
    fn human_line_matches_the_documented_shape() {
        assert_eq!(
            human_line(&sample(600, true)),
            "sched_0123456789abcdef0123456789abcdef  早上总结  每 10 分钟  enabled  下次 2026-12-05T01:00:00.000Z"
        );
    }

    #[test]
    fn last_summary_gets_its_own_indented_line() {
        let mut schedule = sample(600, true);
        schedule.last_summary = Some("昨天合并了 12 个提交，其中 2 个动了迁移。".into());
        let line = human_line(&schedule);
        let mut lines = line.lines();
        assert!(
            lines
                .next()
                .unwrap()
                .starts_with("sched_0123456789abcdef0123456789abcdef"),
            "{line}"
        );
        assert_eq!(
            lines.next(),
            Some("    最近：昨天合并了 12 个提交，其中 2 个动了迁移。")
        );
        assert_eq!(lines.next(), None, "只应多出一行");
    }

    #[test]
    fn cadence_falls_back_to_seconds_when_not_whole_minutes() {
        // 90 秒不能被 60 整除：硬除会变成「每 1 分钟」，比不换算更误导。
        assert_eq!(
            human_line(&sample(90, false)),
            "sched_0123456789abcdef0123456789abcdef  早上总结  每 90 秒  disabled  下次 2026-12-05T01:00:00.000Z"
        );
    }

    /// 一行历史：时间固定，结局/停因/步数/错误由用例给。
    fn stored_run(
        outcome: ScheduleRunOutcome,
        stop_reason: Option<&str>,
        steps: i64,
        error: Option<&str>,
    ) -> ScheduleRun {
        ScheduleRun {
            id: "srun_0123456789abcdef0123456789abcdef".into(),
            schedule_id: "sched_0123456789abcdef0123456789abcdef".into(),
            ran_at: "2026-12-05T01:02:00.000Z".into(),
            outcome,
            message_id: None,
            error: error.map(str::to_owned),
            steps,
            stop_reason: stop_reason.map(str::to_owned),
            verdict: None,
            baseline_runs: None,
            baseline_ok: None,
        }
    }

    #[test]
    fn runs_prints_table_with_outcomes() {
        let runs = [
            stored_run(ScheduleRunOutcome::Ok, Some("text"), 3, None),
            stored_run(ScheduleRunOutcome::Empty, Some("max_steps"), 8, None),
            stored_run(
                ScheduleRunOutcome::Failed,
                Some("error"),
                0,
                Some("provider 401：invalid api key"),
            ),
        ];
        let table = runs_table(&runs);
        let lines: Vec<&str> = table.lines().collect();
        // 一行表头 + 三行数据：不多不少。
        assert_eq!(lines.len(), 4, "{table}");
        for header in ["时间", "结局", "步数", "停因", "摘要/错误"] {
            assert!(lines[0].contains(header), "表头缺 {header}：{}", lines[0]);
        }
        // 时间列固定 11 字符（`MM-DD HH:mm`）+ 一列间距；三行都从同一列起。
        for row in &lines[1..] {
            assert_eq!(row.len() - row[12..].len(), 12, "时间列宽度变了：{row}");
            assert!(row[..12].ends_with(' '), "时间列后应有分隔：{row}");
        }
        let cells: Vec<Vec<&str>> = lines[1..]
            .iter()
            .map(|row| row[12..].split_whitespace().collect())
            .collect();
        assert_eq!(cells[0][..3], ["成功", "3", "正常回答"], "{:?}", cells[0]);
        assert_eq!(
            cells[1][..3],
            ["空产出", "8", "撞到步数上限"],
            "{:?}",
            cells[1]
        );
        assert_eq!(cells[2][..3], ["失败", "0", "出错"], "{:?}", cells[2]);
        // 摘要列只认这一行的 error，按 char 截 40。
        assert_eq!(
            cells[2][3..].join(" "),
            "provider 401：invalid api key",
            "{:?}",
            cells[2]
        );
        assert_eq!(
            cells[0].len(),
            3,
            "没有 error 时摘要列应为空：{:?}",
            cells[0]
        );
        // 表尾那句单独渲染：条数 + 上限。
        assert_eq!(
            runs_footer(runs.len(), 10),
            "共 3 条（最多显示 10 条；更早的用 --limit 调大）"
        );
    }

    #[test]
    fn runs_json_is_camel_case() {
        let mut ok = stored_run(ScheduleRunOutcome::Ok, Some("text"), 4, None);
        ok.message_id = Some("msg_0123456789abcdef0123456789abcdef".into());
        let runs = [
            ok,
            stored_run(ScheduleRunOutcome::Failed, None, 0, Some("model timeout")),
        ];
        let value = serde_json::to_value(RunsJson::of(&runs)).expect("serialize");
        assert_eq!(value["count"], 2);
        let items = value["items"].as_array().expect("items 是数组");
        let first = items[0].as_object().expect("一行是对象");
        let mut keys: Vec<&str> = first.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "error",
                "id",
                "messageId",
                "outcome",
                "ranAt",
                "scheduleId",
                "steps",
                "stopReason",
            ]
        );
        assert_eq!(
            first["scheduleId"],
            "sched_0123456789abcdef0123456789abcdef"
        );
        assert_eq!(first["outcome"], "ok");
        assert_eq!(first["steps"], 4);
        assert_eq!(first["stopReason"], "text");
        assert_eq!(first["messageId"], "msg_0123456789abcdef0123456789abcdef");
        // null 也保留键，客户端才能按 `=== null` 判断，而不是「缺键」。
        assert!(first["error"].is_null());
        let second = items[1].as_object().expect("一行是对象");
        assert!(second.contains_key("messageId") && second["messageId"].is_null());
        assert!(second.contains_key("stopReason") && second["stopReason"].is_null());
        assert_eq!(second["error"], "model timeout");
    }

    #[test]
    fn runs_limit_out_of_range_exits_2() {
        for limit in [0, 201] {
            let code = run(
                ScheduleCli {
                    action: ScheduleAction::Runs(RunsArgs {
                        id: "sched_0123456789abcdef0123456789abcdef".into(),
                        limit: Some(limit),
                        json: false,
                    }),
                },
                None,
            );
            assert_eq!(code, EXIT_USAGE, "--limit {limit} 应退 2");
        }
    }

    #[test]
    fn runs_unknown_id_exits_1() {
        let dir = TempDir::new("runs-unknown");
        let code = run(
            ScheduleCli {
                action: ScheduleAction::Runs(RunsArgs {
                    id: "sched_00000000000000000000000000000000".into(),
                    limit: None,
                    json: false,
                }),
            },
            Some(dir.path.clone()),
        );
        assert_eq!(code, 1, "任务不存在应退 1");
    }

    /// 每个用例一个临时数据目录，`Drop` 时删掉（与 `skill_cli` / `instance` 的测试
    /// 同一形状：本 crate 没有 `tempfile` 依赖，为一个夹具引新依赖不值得）。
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
                "lumen-schedule-cli-{}-{tag}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
