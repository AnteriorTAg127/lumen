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
//! （`--every` 越界、必填缺失——后者由 clap 直接按 2 退出）。

use std::path::PathBuf;

use clap::{Args, Subcommand};
use lumen_core::config::AppConfig;
use lumen_store::{
    NewSessionSchedule, SessionSchedule, Store, SCHEDULE_EVERY_SECS_MAX, SCHEDULE_EVERY_SECS_MIN,
};

/// 用法错误的退出码：与 clap 自己的参数错误一致（2 = 命令行用错了）。
const EXIT_USAGE: i32 = 2;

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

pub fn run(args: ScheduleCli, data_dir: Option<PathBuf>) -> i32 {
    // `--every` 的区间在调用 store 之前就挡住：store 也会报同一句话，但那是 400，
    // CLI 这边必须退 2（「参数写错」），否则脚本没法区分「我写错了」与「库坏了」。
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
        Ok(()) => 0,
        Err(err) => {
            eprintln!("✗ {err}");
            1
        }
    }
}

fn run_inner(action: &ScheduleAction, data_dir: Option<PathBuf>) -> lumen_core::Result<()> {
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
                return Ok(());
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
                return Ok(());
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
            Ok(())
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
            Ok(())
        }
        ScheduleAction::Rm(rm) => {
            // 先读一遍拿到名字：删完就查不到了，而「删了哪条」比「删了某个 id」好核对。
            let schedule = runtime.block_on(store.get_session_schedule(&rm.id))?;
            runtime.block_on(store.delete_session_schedule(&rm.id))?;
            println!("已删除：{}", schedule.name);
            Ok(())
        }
        ScheduleAction::Run(run) => {
            let schedule = runtime.block_on(store.mark_session_schedule_due(&run.id))?;
            println!("已排到下一轮 tick：{}", schedule.name);
            Ok(())
        }
    }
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
            runs: 0,
            created_at: "2026-12-04T01:00:00.000Z".into(),
            updated_at: "2026-12-04T01:00:00.000Z".into(),
        }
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
}
