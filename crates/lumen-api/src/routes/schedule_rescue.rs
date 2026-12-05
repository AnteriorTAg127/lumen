//! 定时任务的「抢救建议」：为什么被暂停、下一步改什么、改成什么样（0.103.0）。
//!
//! 0.102.0 让调度器在「连续几轮没有产出」时自己把任务停掉，并把一句原因写进
//! `paused_reason`。那句话只回答了「为什么」，没回答「接下来怎么办」——用户看到
//! 「连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停」只会接着问三件事：
//!
//! - 最近这几轮到底是怎么收尾的？（`runs` + `diagnosis.stopReasons`）
//! - 我该改哪里？（`suggestions`：调上限 / 改提示词 / 先修报错 / 放宽间隔）
//! - 改完的提示词长什么样？（`draftPrompt`：原文 + 一行收敛条件，可直接写回）
//! - 我改之前写的是什么、能不能退回去？（`previousPrompts`，0.105.0：被替换掉的
//!   旧文案，最新在前，最多 5 条，**不含当前这一版**）
//!
//! 所以这个端点是**只读**的：不恢复任务、不改库、不调用模型。恢复仍然只有
//! `POST …/resume` 一条路径——「看建议」和「重新开始」混在一个动作里，会让用户
//! 点一下就把还没看清的任务放回调度队列。
//!
//! 未暂停的任务也返回 200（不是 409）：`enabled=false` 是用户自己的选择，但「最近
//! 五轮里几次没产出」依旧是有效信息；这时 `headline` 明说「这个任务没有被自动暂停」，
//! `draftPrompt` 原样返回，不往用户的提示词里塞东西。
//!
//! 与 `POST …/resume` 同一套错误口径：未知 id → 404（复用 `get_session_schedule`
//! 的 `定时任务 {id} 不存在`），不返回一份空诊断。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use lumen_store::{ScheduleRun, ScheduleRunOutcome, SCHEDULE_PROMPTS_LIMIT_MAX};
use serde_json::{json, Value};

use crate::error::{ApiResult, IntoApi};
use crate::state::AppState;

/// 诊断窗口：最近 5 轮。
///
/// 和调度器判「连续空产出」用的 `EMPTY_STREAK_WINDOW` 同一个数，但**不复用常量**：
/// 那边是「至少几轮没 ok 才自动暂停」的判定阈值，这边是「给你看几轮」的展示窗口；
/// 将来判定改成 6 轮，这里的 5 条仍然是最好的解释材料（第 6 条会被自动暂停挤掉，
/// 反而是多余的）。
const RESCUE_RUNS: i64 = 5;

/// 抢救面板带出几版旧提示词（0.105.0）。
///
/// 5 是面板能摆下的上限：再多的「上一版」已经分不出先后，用户只会随便点一个。
/// 更长的历史仍然在 `/attempts` 与库里的 20 条上限里，想要更早的版本去那边找。
const RESCUE_PREVIOUS_PROMPTS: usize = 5;

/// 提示词历史最多读几条：与 store 的 `SCHEDULE_PROMPTS_LIMIT_MAX` 同一个值。
///
/// 读 20 再截 5，而不是直接读 5：`A → B → A` 这种来回改会让「旧版本」与当前文案
/// 逐字相同，那些条目要被过滤掉——先读 5 条再过滤，可能只剩 2 条，白白丢掉更早的
/// 版本。
const RESCUE_PROMPTS_READ: i64 = SCHEDULE_PROMPTS_LIMIT_MAX;

/// 提示词里出现这四个字，就认为用户已经自己写过收敛条件。
const CONVERGENCE_MARK: &str = "收敛条件";

/// 追加到草稿末尾的那一行。**只追加、不覆盖**：用户的提示词是他写的，系统没有
/// 资格改写；能做的只是在末尾补一句「没内容就收尾」。
const CONVERGENCE_CLAUSE: &str =
    "收敛条件：如果这次没有新内容可总结，只回复一句「这次没有新内容」，不要重复执行工具。";

/// 停因的中文说法。
///
/// 与 `lumen_agent::scheduler::stop_reason_zh` 同表，改动时两处一起改；没有抽公共
/// crate 是因为调度器那侧是常量函数（判定/记账用）、api 侧只用于展示，抽出去会让
/// agent 依赖 api 的展示层（或者为一个 6 行映射新起一个 crate）。那边没 `pub`，
/// 这里也就不去动它——本文件只读 `stop_reason` 字符串。
fn stop_reason_zh(stop_reason: &str) -> &'static str {
    match stop_reason {
        "text" => "正常回答",
        "tools" => "只调了工具",
        "max_steps" => "撞到步数上限",
        "empty" => "没有产出",
        "canceled" => "被取消",
        "error" => "出错",
        _ => "未知原因",
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/session-schedules/{id}/rescue", get(rescue_schedule))
}

/// 一组停因：稳定标签 + 展示用中文 + 次数。
#[derive(Debug, Clone)]
struct StopReasonGroup {
    reason: String,
    label: String,
    count: usize,
}

/// 一轮的「停因标签」。
///
/// `outcome == failed` 优先于 `stop_reason`：失败轮的 `stop_reason` 可能是 `NULL`
/// （老调用方 / 更早的记录），但结局已经说明它出错了，归到 `unknown`（「没记录
/// 停因」）会给出错误建议——「补停因记录」而不是「先修报错」。
fn run_reason(run: &ScheduleRun) -> String {
    if run.outcome == ScheduleRunOutcome::Failed {
        return "error".to_string();
    }
    run.stop_reason
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

fn reason_label(reason: &str) -> String {
    match reason {
        // 库里允许 `stop_reason IS NULL`（0.100.0 之前的行），它不是「未知标签」，
        // 而是「当时还没这一列」——措辞上要分开。
        "unknown" => "没记录停因".to_string(),
        other => stop_reason_zh(other).to_string(),
    }
}

/// 按停因分组计数，按 count 降序、同 count 按 label 升序（再按标签兜底，保证
/// 输出顺序稳定——`HashMap` 的迭代顺序不该决定用户看到的次序）。
fn group_stop_reasons(runs: &[ScheduleRun]) -> Vec<StopReasonGroup> {
    let mut groups: Vec<StopReasonGroup> = Vec::new();
    for run in runs {
        let reason = run_reason(run);
        match groups.iter_mut().find(|group| group.reason == reason) {
            Some(group) => group.count += 1,
            None => groups.push(StopReasonGroup {
                label: reason_label(&reason),
                reason,
                count: 1,
            }),
        }
    }
    groups.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.reason.cmp(&b.reason))
    });
    groups
}

/// 最近一轮（`runs` 最新在前）的停因中文，`runs` 为空时给一句不误导的话。
fn latest_label(runs: &[ScheduleRun]) -> String {
    runs.first()
        .map(|run| reason_label(&run_reason(run)))
        .unwrap_or_else(|| "还没跑过".to_string())
}

fn ok_count(runs: &[ScheduleRun]) -> usize {
    runs.iter()
        .filter(|run| run.outcome == ScheduleRunOutcome::Ok)
        .count()
}

fn headline(runs: &[ScheduleRun], ok: usize) -> String {
    if runs.is_empty() {
        return "最近还没有跑过，暂时没有可诊断的轮次".to_string();
    }
    if ok > 0 {
        // 有一次 ok 就不是「连续空产出」——那句话是调度器暂停的理由，不能拿来
        // 解释一个还在正常工作的任务。
        return format!("最近 {} 轮里有 {} 轮正常", runs.len(), ok);
    }
    format!(
        "最近 {} 轮都没有产出，最近一次停在{}",
        runs.len(),
        latest_label(runs)
    )
}

/// 每个停因对应一句话：为什么这样、修法的大方向。
fn reason_hint(reason: &str) -> &'static str {
    match reason {
        "max_steps" => "，任务每次都在用完步数后才收尾——多半是提示词让它反复确认/反复查同一件事。",
        "tools" => "，每一轮都调了工具却没留下结论——提示词缺一句「先判断有没有新内容」。",
        "empty" => "，跑完了却没有可展示的文本——提示词没有规定产出格式。",
        "error" => "，这些轮次是失败而不是空产出——先修报错，别急着改提示词。",
        "canceled" => "，这些轮次被人为打断——先确认不是有人在手动取消。",
        "unknown" => "，这些轮次没记停因（0.100.0 之前的旧行）——只能从 outcome 推断。",
        _ => "。",
    }
}

fn detail(runs: &[ScheduleRun], ok: usize, groups: &[StopReasonGroup]) -> String {
    if runs.is_empty() {
        return "还没有运行历史：等它跑过一轮之后再看这里。".to_string();
    }
    let head = if ok > 0 {
        format!(
            "{} 轮里有 {} 轮正常，{} 轮没有产出",
            runs.len(),
            ok,
            runs.len() - ok
        )
    } else {
        match groups.first() {
            Some(group) => format!(
                "{} 轮里有 {} 轮停在{}",
                runs.len(),
                group.count,
                group.label
            ),
            None => format!("最近 {} 轮", runs.len()),
        }
    };
    let tail = groups
        .first()
        .map(|group| reason_hint(&group.reason))
        .unwrap_or("。");
    format!("{head}{tail}")
}

/// 按停因给「下一步改什么」，最后恒定追加一条「放宽间隔」。
///
/// `max_steps` 的数字从设置里读；读不到（库里的 settings 坏了）就只给动作、
/// 不给具体数——编一个「从 8 到 12」比不给更糟。
fn build_suggestions(
    groups: &[StopReasonGroup],
    every_secs: i64,
    max_turn_steps: Option<u32>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(groups.len() + 1);
    for group in groups {
        let text = match group.reason.as_str() {
            "max_steps" => match max_turn_steps {
                Some(current) => format!(
                    "在设置里把 `max_turn_steps` 从 {current} 调到 {}（设置 → 通用 → 回合上限）",
                    current.saturating_add(4)
                ),
                None => "在设置里把 `max_turn_steps` 调高（设置 → 通用 → 回合上限）".to_string(),
            },
            "tools" => "让它在动手前先判断『有没有新内容』，否则只回一句结束语".to_string(),
            "empty" => "明确要求产出格式，例如『用 3 条要点回答，没有就直说没有』".to_string(),
            "error" => "先处理 `schedules.failing` 里那条错误，再恢复".to_string(),
            "canceled" => "确认是不是有人在手动打断".to_string(),
            _ => "给任务补一条停因记录（0.100.0 之后才会写 stopReason），否则只能靠 outcome 猜"
                .to_string(),
        };
        out.push(text);
    }
    // 恒定一条：连续跑空最常见的系统性原因其实是「跑得太勤」——每个 tick 都去
    // 找新内容，而新内容一天才有一次。这条与停因无关，所以永远排最后。
    out.push(format!(
        "把触发间隔调大（现在是 {every_secs} 秒），连续跑空通常是触发太勤"
    ));
    out
}

async fn rescue_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    // 404 排在读历史之前：不存在的任务没有「最近几轮」可诊断，回一份空诊断只会
    // 让客户端以为任务还在。
    let schedule = state.store.get_session_schedule(&id).await.api()?;
    let runs = state
        .store
        .list_schedule_runs(&id, RESCUE_RUNS)
        .await
        .api()?;
    // 设置读不到不算错误：建议里少一个具体数字，比整个端点 500 强。
    let max_turn_steps = state
        .store
        .app_settings()
        .await
        .ok()
        .map(|settings| settings.max_turn_steps);

    let ok = ok_count(&runs);
    let groups = group_stop_reasons(&runs);
    let paused_reason = schedule.paused_reason.clone();
    let already_has_clause = schedule.prompt.contains(CONVERGENCE_MARK);
    let draft_prompt = if paused_reason.is_some() && !already_has_clause {
        format!("{}\n\n{}", schedule.prompt, CONVERGENCE_CLAUSE)
    } else {
        schedule.prompt.clone()
    };

    let (headline, detail, suggestions) = match &paused_reason {
        Some(_) => (
            headline(&runs, ok),
            detail(&runs, ok, &groups),
            build_suggestions(&groups, schedule.every_secs, max_turn_steps),
        ),
        None => (
            "这个任务没有被自动暂停".to_string(),
            "没有自动暂停的原因要解释；这里只给一条与停因无关的通用建议。".to_string(),
            build_suggestions(&[], schedule.every_secs, max_turn_steps),
        ),
    };

    // 只挑「解释和建议需要的六列」。`ScheduleRun` 还有 id / scheduleId /
    // messageId，那是 `/runs` 的契约；这里再用一份不同的形状，是因为 `summary`
    // 这一列在历史表里不存在（`lastSummary` 只在任务行上保留最近一次），所以
    // 恒为 null——写进响应是为了让前端两个端点的行可以并排渲染。
    let runs_json: Vec<Value> = runs
        .iter()
        .map(|run| {
            json!({
                "ranAt": run.ran_at,
                "outcome": run.outcome,
                "steps": run.steps,
                "stopReason": run.stop_reason,
                "summary": Value::Null,
                "error": run.error,
            })
        })
        .collect();

    // 0.105.0：把「上一版」也带出来。历史表里存的都是**被替换掉**的文案，按定义
    // 不含当前这一版；仍然显式过滤一次，是因为 `A → B → A` 会让某个旧版本与当前
    // 文案逐字相同——把它列成「上一版」，用户点回退会发现什么都没变。
    //
    // 读失败就整个端点 500（不是「少带一个字段」）：旧文案是这次唯一能「退回去」的
    // 东西，静默丢掉它比报错更糟——用户会以为根本没有历史。
    let previous_prompts: Vec<Value> = state
        .store
        .list_schedule_prompts(&id, RESCUE_PROMPTS_READ)
        .await
        .api()?
        .into_iter()
        .filter(|entry| entry.prompt != schedule.prompt)
        .take(RESCUE_PREVIOUS_PROMPTS)
        .map(|entry| json!({ "prompt": entry.prompt, "replacedAt": entry.replaced_at }))
        .collect();

    let stop_reasons: Vec<Value> = groups
        .iter()
        .map(|group| {
            json!({
                "reason": group.reason,
                "label": group.label,
                "count": group.count,
            })
        })
        .collect();

    Ok(Json(json!({
        "schedule": schedule,
        "pausedReason": paused_reason,
        "runs": runs_json,
        "diagnosis": {
            "headline": headline,
            "detail": detail,
            "stopReasons": stop_reasons,
        },
        "suggestions": suggestions,
        "draftPrompt": draft_prompt,
        "alreadyHasClause": already_has_clause,
        "previousPrompts": previous_prompts,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(outcome: ScheduleRunOutcome, stop_reason: Option<&str>) -> ScheduleRun {
        ScheduleRun {
            id: "srun_test".into(),
            schedule_id: "sched_test".into(),
            ran_at: "2026-12-05T00:00:00.000Z".into(),
            outcome,
            message_id: None,
            error: None,
            steps: 1,
            stop_reason: stop_reason.map(str::to_string),
            // 0.104.0（迁移 v24）的三列：抢救视图不读它们（对比只回答「恢复后有没有变好」，
            // 与「为什么停了」是两件事），这里只是把结构体补齐。
            verdict: None,
            baseline_runs: None,
            baseline_ok: None,
        }
    }

    /// 分组只认 `stop_reason`，空串与 NULL 都归 `unknown`，并按 count/label 排序。
    #[test]
    fn groups_sort_by_count_then_label() {
        let runs = vec![
            run(ScheduleRunOutcome::Empty, Some("tools")),
            run(ScheduleRunOutcome::Empty, Some("max_steps")),
            run(ScheduleRunOutcome::Empty, Some("max_steps")),
            run(ScheduleRunOutcome::Empty, Some("")),
        ];
        let groups = group_stop_reasons(&runs);
        let shape: Vec<(&str, usize)> = groups
            .iter()
            .map(|group| (group.reason.as_str(), group.count))
            .collect();
        assert_eq!(
            shape,
            vec![("max_steps", 2), ("tools", 1), ("unknown", 1)],
            "count 降序；同 count 按中文 label 升序（没记录停因 < 只调了工具）"
        );
    }

    /// 失败轮优先按 outcome 归「出错」，不吃 stop_reason 的 NULL。
    #[test]
    fn failed_outcome_is_error_whatever_stop_reason_says() {
        assert_eq!(
            run_reason(&run(ScheduleRunOutcome::Failed, None)),
            "error",
            "failed 且 stop_reason 为 NULL 时仍然是出错，不是没记录停因"
        );
        assert_eq!(
            run_reason(&run(ScheduleRunOutcome::Failed, Some("canceled"))),
            "error",
            "失败结局优先：这一轮就是报错了"
        );
    }

    #[test]
    fn headline_names_the_last_stop_reason() {
        let runs = vec![
            run(ScheduleRunOutcome::Empty, Some("max_steps")),
            run(ScheduleRunOutcome::Empty, Some("tools")),
        ];
        assert_eq!(
            headline(&runs, 0),
            "最近 2 轮都没有产出，最近一次停在撞到步数上限"
        );
        assert_eq!(headline(&runs, 1), "最近 2 轮里有 1 轮正常");
    }

    #[test]
    fn max_steps_suggestion_uses_settings_number() {
        let groups = group_stop_reasons(&[run(ScheduleRunOutcome::Empty, Some("max_steps"))]);
        let out = build_suggestions(&groups, 600, Some(8));
        assert_eq!(
            out,
            vec![
                "在设置里把 `max_turn_steps` 从 8 调到 12（设置 → 通用 → 回合上限）".to_string(),
                "把触发间隔调大（现在是 600 秒），连续跑空通常是触发太勤".to_string(),
            ]
        );
        let no_settings = build_suggestions(&groups, 600, None);
        assert_eq!(
            no_settings[0], "在设置里把 `max_turn_steps` 调高（设置 → 通用 → 回合上限）",
            "读不到设置就不给数字"
        );
    }
}
