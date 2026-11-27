//! 多智能体编排的领域模型（B 线实现）。设计见 `docs/features/agent-teams.md`。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ApprovalMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamTaskStatus {
    Pending,
    InProgress,
    Completed,
    Blocked,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeammateStatus {
    Running,
    Inactive,
    Failed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    Teammate,
    Workflow,
    Goal,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Completed,
    Blocked,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamTask {
    pub id: String,
    pub root_session_id: String,
    pub title: String,
    pub description: String,
    pub owner: Option<String>,
    pub status: TeamTaskStatus,
    pub write_scopes: Vec<String>,
    pub blocked_by: Vec<String>,
    pub block_reason: Option<String>,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskEvent {
    pub seq: i64,
    pub root_session_id: String,
    pub task_id: String,
    pub actor_id: String,
    pub action: String,
    pub before_state: Option<TeamTask>,
    pub after_state: TeamTask,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Teammate {
    pub id: String,
    pub root_session_id: String,
    pub run_id: String,
    pub parent_id: Option<String>,
    pub session_id: String,
    pub name: String,
    pub description: String,
    pub status: TeammateStatus,
    pub provider_id: String,
    pub model_id: String,
    pub allowed_tools: Vec<String>,
    pub approval_mode: ApprovalMode,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    pub id: String,
    pub root_session_id: String,
    pub name: String,
    pub source: String,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub root_session_id: String,
    pub workflow_id: String,
    pub cron: String,
    pub timezone: String,
    pub input: Value,
    pub paused: bool,
    pub next_at: String,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub root_session_id: String,
    pub workflow_id: Option<String>,
    pub schedule_id: Option<String>,
    pub scheduled_at: Option<String>,
    pub kind: RunKind,
    pub status: RunStatus,
    pub workspace_dir: String,
    pub spec: RunSpec,
    pub result: Option<Value>,
    pub reason_code: Option<String>,
    pub round: u32,
    pub max_rounds: u32,
    pub budget_microusd: i64,
    pub spent_microusd: i64,
    pub reserved_microusd: i64,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RunSpec {
    Teammate {
        prompt: String,
        opts: AgentOptions,
    },
    Workflow {
        source: String,
        workflow_revision: i64,
        input: Value,
    },
    Goal {
        objective: String,
        acceptance: Vec<GoalCheck>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum GoalCheck {
    FileExists {
        id: String,
        path: String,
    },
    TextContains {
        id: String,
        path: String,
        text: String,
    },
    Manual {
        id: String,
        description: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOptions {
    pub name: Option<String>,
    pub description: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub allowed_tools: Vec<String>,
    pub approval_mode: ApprovalMode,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMessage {
    pub seq: i64,
    pub run_id: String,
    pub sender_id: Option<String>,
    pub recipient_id: Option<String>,
    pub client_message_id: String,
    pub text: String,
    pub created_at: String,
    pub updated_at: String,
    pub delivered_at: Option<String>,
}

impl Default for AgentOptions {
    fn default() -> Self {
        Self {
            name: None,
            description: None,
            provider_id: None,
            model_id: None,
            allowed_tools: Vec::new(),
            approval_mode: ApprovalMode::ReadOnly,
        }
    }
}

impl RunSpec {
    pub fn kind(&self) -> RunKind {
        match self {
            Self::Teammate { .. } => RunKind::Teammate,
            Self::Workflow { .. } => RunKind::Workflow,
            Self::Goal { .. } => RunKind::Goal,
        }
    }
}

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

macro_rules! sql_names {
    ($ty:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        impl $ty {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }
        }
    };
}

sql_names!(TeamTaskStatus {
    Pending => "pending", InProgress => "in_progress", Completed => "completed",
    Blocked => "blocked", Failed => "failed", Cancelled => "cancelled",
});
sql_names!(TeammateStatus { Running => "running", Inactive => "inactive", Failed => "failed" });
sql_names!(RunKind { Teammate => "teammate", Workflow => "workflow", Goal => "goal" });
sql_names!(RunStatus {
    Queued => "queued", Running => "running", Completed => "completed", Blocked => "blocked",
    Failed => "failed", Cancelled => "cancelled",
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDependency {
    pub root_session_id: String,
    pub task_id: String,
    pub blocked_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEvent {
    pub seq: i64,
    pub run_id: String,
    pub kind: String,
    pub payload: Value,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetLedgerEntry {
    pub seq: i64,
    pub run_id: String,
    pub reserved_microusd: i64,
    pub actual_microusd: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunBudgetSummary {
    pub run_id: String,
    pub budget_microusd: i64,
    pub spent_microusd: i64,
    pub reserved_microusd: i64,
    pub available_microusd: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeConflict {
    pub task_id: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_scope: Option<String>,
}
