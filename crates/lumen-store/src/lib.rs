//! Lumen 存储层。
//!
//! 设计取舍：
//! - 本地单文件 SQLite（WAL），跨平台零外部依赖；
//! - 所有查询在线程池中执行，避免阻塞 tokio 运行时；
//! - 搜索用 LIKE 而非 FTS5：中文分词在 FTS5 默认 tokenizer 下不可用，本地数据量
//!   也不需要倒排索引，直接子串匹配更可靠。

pub mod audit;
pub mod db;
mod migrate_v10;
mod migrate_v11;
mod migrate_v12;
mod migrate_v13;
mod migrate_v14;
mod migrate_v15;
mod migrate_v16;
mod migrate_v17;
mod migrate_v18;
mod migrate_v19;
mod migrate_v2;
mod migrate_v20;
mod migrate_v21;
mod migrate_v22;
mod migrate_v23;
mod migrate_v24;
mod migrate_v25;
mod migrate_v26;
mod migrate_v3;
mod migrate_v4;
mod migrate_v5;
mod migrate_v6;
mod migrate_v7;
mod migrate_v8;
mod migrate_v9;
pub mod schema;

mod attempts;
mod budgets;
mod context;
pub mod devices;
pub mod diagnostics;
pub mod embeddings;
pub mod knowledge;
mod memory;
mod messages;
pub mod orchestration;
mod page_actions;
mod personas;
mod plugin_grants;
pub mod plugin_logs;
pub mod plugin_stats;
mod plugins;
mod presets;
mod prompt_templates;
mod providers;
mod routing;
mod session_schedules;
mod sessions;
mod settings;
mod skill_index;
mod skill_usage;
mod skills;
pub mod teams;
mod todos;
mod traces;
mod usage;

pub use attempts::{AttemptContext, AttemptFilter};
pub use audit::{
    AuditBucket, AuditDay, AuditFilter, AuditRollup, AuditTotals, NewAuditEvent, AUDIT_RETAIN,
    AUDIT_ROLLUP_DAYS, AUDIT_ROLLUP_DAYS_MAX, AUDIT_ROLLUP_SUBJECTS,
};
pub use budgets::{
    budget_window_keys, Admission, AdmissionRequest, DEFAULT_BUDGET_ACTION,
    DEFAULT_DAY_LIMIT_MICROUSD, DEFAULT_DAY_LIMIT_TOKENS, DEFAULT_MONTH_LIMIT_MICROUSD,
    DEFAULT_MONTH_LIMIT_TOKENS, DEFAULT_SESSION_LIMIT_MICROUSD, DEFAULT_SESSION_LIMIT_TOKENS,
    DEFAULT_WARN_PERCENT,
};
pub use db::Store;
pub use lumen_core::models::cost::*;
pub use memory::MemoryFilter;
pub use page_actions::{NewPageActionToken, PageActionToken};
pub use plugin_logs::{
    normalize_log_since, PluginLogEntry, PluginLogOrphan, PluginLogSession,
    PluginLogSessionSummary, PluginLogSessions, PLUGIN_LOG_MESSAGE_MAX, PLUGIN_LOG_ORPHAN_TITLE,
    PLUGIN_LOG_PAGE_MAX, PLUGIN_LOG_RETAIN, PLUGIN_LOG_SESSION_LIMIT, PLUGIN_LOG_SESSION_LIMIT_MAX,
};
pub use plugin_stats::{
    DailyStats, PLUGIN_STATS_KEEP_DAYS_MAX, PLUGIN_STATS_QUERY_DAYS_MAX, PLUGIN_STATS_RETAIN_DAYS,
};
pub use presets::{
    normalize_preset_name, PresetPatch, PRESET_ALLOWED_TOOLS_MAX, PRESET_NAME_MAX_CHARS,
    PRESET_SKILLS_MAX,
};
pub use prompt_templates::{prompt_bucket, release_version, render, render_with_system};
pub use session_schedules::{
    aggregate_insight_targets, aggregate_insights, stop_reason_label, CapacityChange,
    CapacityFollowup, EmptyStreak, InsightTarget, InsightTargetRow, NewScheduleRun,
    NewSessionSchedule, RecoveryAttempt, RecoveryTrend, RunVerdict, ScheduleInsights,
    SchedulePrompt, ScheduleRun, ScheduleRunOutcome, SessionSchedule, SessionSchedulePatch,
    StopReasonBucket, ADVICE_INSIGHTS_NONE, ADVICE_REGRESSING, ADVICE_STUCK,
    CAPACITY_FIELD_MAX_TURN_STEPS, CAPACITY_VERDICT_NO_EFFECT, CAPACITY_VERDICT_PENDING,
    CAPACITY_VERDICT_WORKED, EMPTY_STREAK_MIN_RUNS, EMPTY_STREAK_WINDOW, INSIGHT_TARGET_MAX,
    INSIGHT_TARGET_MIN_RUNS, RECOVERY_ATTEMPTS_DEFAULT, RECOVERY_ATTEMPTS_LIMIT_MAX,
    RECOVERY_TREND_WINDOW, SCHEDULE_DUE_LIMIT_MAX, SCHEDULE_EVERY_SECS_MAX,
    SCHEDULE_EVERY_SECS_MIN, SCHEDULE_FAILING_LIMIT_MAX, SCHEDULE_INSIGHTS_DAYS_DEFAULT,
    SCHEDULE_INSIGHTS_DAYS_MAX, SCHEDULE_INSIGHTS_DAYS_MIN, SCHEDULE_NAME_MAX_CHARS,
    SCHEDULE_PROMPTS_LIMIT_MAX, SCHEDULE_PROMPTS_PER_TASK, SCHEDULE_PROMPT_MAX_CHARS,
    SCHEDULE_RUNS_LIMIT_MAX, SCHEDULE_RUNS_PER_TASK, STOP_REASON_UNRECORDED_LABEL,
};
pub use sessions::{auto_title, SessionFilter, SessionRefs};
pub use skill_index::{shared_index, tokenize, IndexStats, SearchOutcome, SkillIndex, SkillMatch};
pub use skill_usage::{
    gap_limit, idle_skills, since_day, SkillUsageGap, SkillUsageKind, SkillUsagePage,
    SkillUsageRow, SkillUsageSummary, SkillUsageTotals, SKILL_USAGE_DAYS_MAX, SKILL_USAGE_DAYS_MIN,
    SKILL_USAGE_GAPS_MAX, SKILL_USAGE_KIND_NEWCOMER, SKILL_USAGE_KIND_STALE,
    SKILL_USAGE_PAGE_LIMIT_MAX, SKILL_USAGE_THIN_GAPS_MAX,
};
pub use skills::{
    description_chars, thin_description, Draft, DraftBucket, DraftOrigin, DraftSummary,
    PurgeReport, Skill, SkillStore, SkillSummary, MAX_DRAFTS, SLEEPING_AFTER_DAYS,
    STALE_AFTER_DAYS, THIN_DESCRIPTION_CHARS,
};
pub use traces::TraceFilter;

use rusqlite::{types::Type, Row};
use teams::{all, read_json};

fn read_enum<T>(row: &Row<'_>, key: &str) -> rusqlite::Result<T>
where
    T: std::str::FromStr<Err = lumen_core::Error>,
{
    let index = row.as_ref().column_index(key)?;
    row.get::<_, String>(index)?
        .parse()
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(err)))
}
