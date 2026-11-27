//! 计划调度器：把到期的 `schedules` 变成新的运行，并推进 `nextAt`。
//!
//! 设计见 `docs/features/agent-teams.md`。调度器只做三件事：
//! 1. 取到期计划（`due_schedules`）；
//! 2. 按计划快照创建工作流运行（`(schedule_id, scheduled_at)` 唯一，重复触发会被 Store 拒绝）；
//! 3. 写回下一次触发时间，并在后台驱动这一轮运行。
//!
//! 进程重启不会丢计划：`next_at` 落在库里，重启后 `tick` 会补上错过的最近一次。

use std::str::FromStr;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use lumen_core::models::teams::{Run, Schedule};
use lumen_core::{Error, Result};
use serde::Serialize;

use super::{CreateRunRequest, TeamService};

/// 一次调度的结果。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleTick {
    /// 本轮新建的运行 id。
    pub created: Vec<String>,
    /// 已经触发过、被唯一约束拦下的计划 id。
    pub skipped: Vec<String>,
    /// 失败的计划与原因。
    pub failed: Vec<(String, String)>,
}

impl TeamService {
    /// 调度一次：把到期计划全部转成运行。返回本轮结果。
    pub async fn tick_schedules(self: &std::sync::Arc<Self>) -> Result<ScheduleTick> {
        let now = Utc::now();
        let due = self.store.due_schedules(&now.to_rfc3339()).await?;
        let mut tick = ScheduleTick::default();
        for schedule in due {
            match self.trigger_schedule(&schedule, now).await {
                Ok(Some(run)) => tick.created.push(run.id),
                Ok(None) => tick.skipped.push(schedule.id),
                Err(err) => tick.failed.push((schedule.id, err.to_string())),
            }
        }
        Ok(tick)
    }

    /// 后台调度循环：每 `interval_secs` 秒触发一次，返回 `JoinHandle`。
    pub fn spawn_scheduler(
        self: &std::sync::Arc<Self>,
        interval_secs: u64,
    ) -> tokio::task::JoinHandle<()> {
        let service = std::sync::Arc::clone(self);
        let period = interval_secs.max(5);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(period));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                match service.tick_schedules().await {
                    Ok(tick) if !tick.created.is_empty() || !tick.failed.is_empty() => {
                        tracing::info!(
                            created = tick.created.len(),
                            failed = tick.failed.len(),
                            "计划调度完成"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => tracing::warn!(error = %err, "计划调度失败"),
                }
            }
        })
    }

    /// 触发单条计划。返回 `None` 表示这次时间点已经触发过。
    async fn trigger_schedule(
        self: &std::sync::Arc<Self>,
        schedule: &Schedule,
        now: DateTime<Utc>,
    ) -> Result<Option<Run>> {
        let scheduled_at = normalize(&schedule.next_at)?;
        let mut request = CreateRunRequest::new(&schedule.workflow_id);
        request.input = schedule.input.clone();
        let created = self
            .create_run_for_schedule(
                &schedule.root_session_id,
                request,
                Some((schedule.id.clone(), scheduled_at.clone())),
            )
            .await;
        let run = match created {
            Ok(run) => run,
            Err(Error::Conflict(_)) => {
                // 同一个时间点已经建过运行：只推进时间，不再重复触发。
                self.advance_schedule(schedule, now).await?;
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        self.advance_schedule(schedule, now).await?;
        self.spawn_run(&run.id);
        Ok(Some(run))
    }

    /// 写回下一次触发时间（`nextAt` 必须前进，否则暂停计划避免死循环）。
    async fn advance_schedule(&self, schedule: &Schedule, now: DateTime<Utc>) -> Result<()> {
        let mut edit = schedule.clone();
        match next_occurrence(&schedule.cron, &schedule.timezone, now)? {
            Some(next) => edit.next_at = next,
            None => {
                edit.paused = true;
                tracing::warn!(schedule = %schedule.id, "cron 不再产生下一次触发，已暂停计划");
            }
        }
        self.store.update_schedule(edit).await?;
        Ok(())
    }

    /// 后台驱动一次运行（事件无人订阅时会自动丢弃，不影响持久事件）。
    fn spawn_run(self: &std::sync::Arc<Self>, run_id: &str) {
        let service = std::sync::Arc::clone(self);
        let run_id = run_id.to_owned();
        tokio::spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(64);
            let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
            if let Err(err) = service.drive_run(&run_id, tx).await {
                tracing::warn!(error = %err, run = %run_id, "计划触发的运行失败");
            }
            drain.abort();
        });
    }
}

fn normalize(text: &str) -> Result<String> {
    Ok(DateTime::parse_from_rfc3339(text)
        .map_err(|_| Error::bad_request("计划的 nextAt 不是合法时间"))?
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// 按五段 cron 与 IANA 时区算下一次触发（UTC ISO 8601，毫秒精度）。
pub(super) fn next_occurrence(
    cron: &str,
    timezone: &str,
    after: DateTime<Utc>,
) -> Result<Option<String>> {
    // Lumen 对外用标准五段 cron（分 时 日 月 周）；cron crate 需要秒在前。
    let normalized = match cron.split_whitespace().count() {
        5 => format!("0 {cron}"),
        6 | 7 => cron.trim().to_owned(),
        _ => {
            return Err(Error::bad_request(
                "无效的 cron 表达式（需要五段，例如 `0 9 * * 1-5`）",
            ))
        }
    };
    let schedule = cron::Schedule::from_str(&normalized)
        .map_err(|_| Error::bad_request("无效的 cron 表达式（需要五段，例如 `0 9 * * 1-5`）"))?;
    let tz = Tz::from_str(timezone.trim())
        .map_err(|_| Error::bad_request("未知的时区（例如 Asia/Shanghai）"))?;
    let local = after.with_timezone(&tz);
    let Some(next) = schedule.after(&local).next() else {
        return Ok(None);
    };
    Ok(Some(
        next.to_utc()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    ))
}

#[cfg(test)]
mod tests {
    use super::next_occurrence;
    use chrono::{TimeZone, Utc};

    #[test]
    fn daily_nine_local_is_converted_to_utc() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let next = next_occurrence("0 9 * * *", "Asia/Shanghai", start)
            .unwrap()
            .unwrap();
        // 09:00 +08:00 = 01:00Z
        assert_eq!(next, "2026-01-01T01:00:00.000Z");
    }

    #[test]
    fn invalid_cron_is_rejected() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        assert!(next_occurrence("nope", "UTC", start).is_err());
        assert!(next_occurrence("0 9 * * *", "Mars/Base", start).is_err());
    }

    #[test]
    fn every_five_minutes_moves_forward() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 3, 0).unwrap();
        let next = next_occurrence("*/5 * * * *", "UTC", start)
            .unwrap()
            .unwrap();
        assert_eq!(next, "2026-01-01T00:05:00.000Z");
    }
}
