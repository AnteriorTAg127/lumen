//! 里程碑 E：成本与可靠性的领域模型。

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Error;

// Serde uses camelCase at the API boundary; as_str uses the SQLite spelling.
macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$attr:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
        $(#[$meta])*
        #[serde(rename_all = "camelCase")]
        pub enum $name { $($(#[$attr])* $variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }
        }

        impl FromStr for $name {
            type Err = Error;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($value => Ok(Self::$variant),)+
                    _ => Err(Error::bad_request(format!("无效的 {}: {value}", stringify!($name)))),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

text_enum!(#[derive(Default)] RoutingMode { #[default] Fixed => "fixed", Auto => "auto" });
text_enum!(BudgetScope { Day => "day", Month => "month", Session => "session" });
text_enum!(BudgetAction { Block => "block", Downgrade => "downgrade", Warn => "warn" });
text_enum!(HealthState { Closed => "closed", Open => "open", HalfOpen => "half_open" });
text_enum!(VarType { String => "string", Integer => "integer", Boolean => "boolean" });
text_enum!(TraceStatus { Queued => "queued", Running => "running", Complete => "complete", Error => "error", Canceled => "canceled", Degraded => "degraded" });
text_enum!(AttemptPhase { Reserved => "reserved", Dispatched => "dispatched", Settled => "settled" });
text_enum!(BillSource { Reported => "reported", Estimated => "estimated", NotBilled => "not_billed" });

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoutingStrategy {
    pub primary: ModelRef,
    pub fallbacks: Vec<ModelRef>,
    pub tool_loop: Option<PhaseStrategy>,
    pub final_answer: Option<PhaseStrategy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PhaseStrategy {
    pub primary: ModelRef,
    pub fallbacks: Vec<ModelRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoutingRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub priority: i64,
    pub session_id: Option<String>,
    pub persona_id: Option<String>,
    pub task_tags: Vec<String>,
    pub min_input_tokens: Option<i64>,
    pub max_input_tokens: Option<i64>,
    pub max_attempt_microusd: Option<i64>,
    pub strategy: RoutingStrategy,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NewRoutingRule {
    pub name: String,
    pub enabled: bool,
    pub priority: i64,
    pub session_id: Option<String>,
    pub persona_id: Option<String>,
    pub task_tags: Vec<String>,
    pub min_input_tokens: Option<i64>,
    pub max_input_tokens: Option<i64>,
    pub max_attempt_microusd: Option<i64>,
    pub strategy: RoutingStrategy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    pub id: String,
    pub scope: BudgetScope,
    pub session_id: Option<String>,
    pub enabled: bool,
    pub limit_microusd: Option<i64>,
    pub limit_tokens: Option<i64>,
    pub warn_percent: i64,
    pub action: BudgetAction,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BudgetWindow {
    pub key: String,
    pub spent_microusd: i64,
    pub spent_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BudgetStatus {
    pub scope: BudgetScope,
    pub window: String,
    pub limit_microusd: Option<i64>,
    pub limit_tokens: Option<i64>,
    pub spent_microusd: i64,
    pub spent_tokens: i64,
    pub percent_microusd: Option<f64>,
    pub percent_tokens: Option<f64>,
    pub action: BudgetAction,
    pub exceeded: bool,
    pub warn: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderHealth {
    pub provider_id: String,
    pub state: HealthState,
    pub generation: i64,
    pub consecutive_failures: i64,
    pub last_failure_at_ms: Option<i64>,
    pub open_until_ms: Option<i64>,
    pub probe_attempt_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HealthTicket {
    pub provider_id: String,
    pub attempt_id: String,
    pub generation: i64,
    pub is_probe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HealthVerdict {
    pub success: bool,
    pub retryable: bool,
    pub dispatched: bool,
    pub canceled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromptTemplate {
    pub name: String,
    pub version: i64,
    pub content: String,
    pub variables: Vec<PromptVariable>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromptVariable {
    pub name: String,
    pub kind: VarType,
    pub required: bool,
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromptBinding {
    pub id: String,
    pub session_id: Option<String>,
    pub persona_id: Option<String>,
    pub template_name: String,
    pub version: Option<i64>,
    pub vars: Map<String, Value>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PromptRelease {
    pub stable_version: i64,
    pub canary_version: Option<i64>,
    pub canary_percent: i64,
    pub revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TurnTrace {
    pub id: String,
    pub session_id: String,
    pub status: TraceStatus,
    pub detail_kept: bool,
    pub duration_ms: Option<i64>,
    pub error_code: Option<String>,
    pub summary: Value,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TraceSpan {
    pub id: String,
    pub trace_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub start_offset_ms: i64,
    pub duration_ms: i64,
    pub status: String,
    pub attrs: Value,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LlmAttempt {
    pub id: String,
    pub turn_id: Option<String>,
    pub session_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub step: i64,
    pub phase: String,
    pub retry_of: Option<String>,
    pub usage: Value,
    pub phase_state: AttemptPhase,
    pub bill_source: Option<BillSource>,
    pub outcome: Option<String>,
    pub error_code: Option<String>,
    pub day_key: String,
    pub month_key: String,
    pub reserved_tokens: i64,
    pub reserved_microusd: i64,
    pub used_tokens: i64,
    pub used_microusd: i64,
    pub quote: Value,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AttemptQuote {
    pub tokens: i64,
    pub microusd: i64,
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider_id, self.model_id)
    }
}

impl FromStr for ModelRef {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (provider_id, model_id) = value
            .split_once('/')
            .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
            .ok_or_else(|| Error::bad_request("模型引用应为 provider/model"))?;
        Ok(Self {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
        })
    }
}

pub fn microusd_from_usd(usd: f64) -> i64 {
    (usd * 1_000_000.0).round() as i64
}

pub fn usd_from_microusd(microusd: i64) -> f64 {
    microusd as f64 / 1_000_000.0
}
