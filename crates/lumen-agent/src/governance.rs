//! Per-turn routing snapshot, transactional attempts and content-free trace.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures_util::{Stream, StreamExt};
use lumen_core::error::{FailureKind, UpstreamFailure};
use lumen_core::events::ChatEvent;
use lumen_core::models::{
    microusd_from_usd, AppSettings, AttemptQuote, BillSource, BudgetAction, ContentPart,
    HealthTicket, HealthVerdict, ModelRef, ModelSpec, Persona, Provider, ProviderKind, RoutingMode,
    RoutingStrategy, Session, TraceSpan, TraceStatus, Usage,
};
use lumen_core::{ids, time, tokens, Error, Result};
use lumen_llm::{stream_chat, ChatRequest, StreamEvent};
use lumen_store::{budget_window_keys, Admission, AdmissionRequest, AttemptContext, Store};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{self as clock, Instant};

use crate::TurnRequest;

pub const RETRIES_PER_MODEL: usize = 2;
pub const MAX_ATTEMPTS_PER_STEP: usize = 5;
const STEP_TIMEOUT: Duration = Duration::from_secs(180);
const FIRST_TIMEOUT: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const BACKOFF_BUDGET_MS: u64 = 3_000;
const BUFFER_LIMIT: usize = 256 * 1024;
const NO_MODEL: &str = "没有可用的模型：请配置提供商或路由规则";

pub type EventSink = mpsc::Sender<ChatEvent>;
pub type GovernedStream<'a> = Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send + 'a>>;
pub(crate) type Cooldowns = Mutex<HashMap<String, Instant>>;
type Candidate = (Provider, ModelSpec);

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Primary,
    ToolLoop,
    Final,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::ToolLoop => "tool_loop",
            Self::Final => "final_answer",
        }
    }
}

/// Fixed routing rule and model pricing snapshot for the turn.
pub struct ChainPlan {
    primary: Vec<Candidate>,
    tool_loop: Option<Vec<Candidate>>,
    final_answer: Option<Vec<Candidate>>,
    reason: &'static str,
    cap: Option<i64>,
}

impl ChainPlan {
    pub async fn resolve(
        store: &Store,
        session: &Session,
        persona: &Persona,
        settings: &AppSettings,
        req: &TurnRequest,
        input_tokens: u32,
    ) -> Result<Self> {
        let mut tags = req.task_tags.clone();
        if tags.len() > 8
            || tags.iter().any(|tag| {
                tag.is_empty()
                    || tag.len() > 32
                    || !tag.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                    })
            })
        {
            return Err(Error::bad_request(
                "taskTags 最多 8 项，每项须为 1–32 个小写字母、数字、下划线或连字符",
            ));
        }
        tags.sort_unstable();
        tags.dedup();
        let providers = store.list_providers().await?;
        let explicit_provider = req.provider_id.as_deref().filter(|id| !id.is_empty());
        let explicit_model = req.model_id.as_deref().filter(|id| !id.is_empty());
        let explicit = explicit_provider.is_some() || explicit_model.is_some();
        let auto = !explicit
            && req.routing_mode.unwrap_or_else(|| {
                if session.meta["routing"]["mode"].as_str() == Some("auto") {
                    RoutingMode::Auto
                } else {
                    RoutingMode::Fixed
                }
            }) == RoutingMode::Auto;
        let make_chain = |primary: &ModelRef, fallbacks: &[ModelRef]| {
            let mut seen = HashSet::new();
            std::iter::once(primary)
                .chain(fallbacks)
                .filter(|r| seen.insert((&r.provider_id, &r.model_id)))
                .filter_map(|r| {
                    let p = providers
                        .iter()
                        .find(|p| p.enabled && p.id == r.provider_id)?;
                    Some((p.clone(), p.model(&r.model_id)?.clone()))
                })
                .collect::<Vec<_>>()
        };
        if auto {
            // Store orders by priority, specificity and id (in that order).
            if let Some(rule) = store.list_routing_rules().await?.into_iter().find(|rule| {
                let input = i64::from(input_tokens);
                rule.enabled
                    && rule.session_id.as_ref().is_none_or(|id| id == &session.id)
                    && rule.persona_id.as_ref().is_none_or(|id| id == &persona.id)
                    && rule
                        .task_tags
                        .iter()
                        .all(|tag| tags.binary_search(tag).is_ok())
                    && rule.min_input_tokens.is_none_or(|min| min <= input)
                    && rule.max_input_tokens.is_none_or(|max| input <= max)
            }) {
                let RoutingStrategy {
                    primary,
                    fallbacks,
                    tool_loop,
                    final_answer,
                } = rule.strategy;
                return Ok(Self {
                    primary: make_chain(&primary, &fallbacks),
                    tool_loop: tool_loop.map(|phase| make_chain(&phase.primary, &phase.fallbacks)),
                    final_answer: final_answer
                        .map(|phase| make_chain(&phase.primary, &phase.fallbacks)),
                    reason: "routing_rule",
                    cap: rule.max_attempt_microusd,
                });
            }
        }
        let session_pair = (session.provider_id.as_deref(), session.model_id.as_deref());
        let app_pair = (
            settings.default_provider_id.as_deref(),
            settings.default_model_id.as_deref(),
        );
        let persona_pair = (persona.provider_id.as_deref(), persona.model_id.as_deref());
        let chosen = if let Some(provider) = explicit_provider {
            (Some(provider), explicit_model)
        } else if let Some(model) = explicit_model {
            (session_pair.0.or(app_pair.0), Some(model))
        } else {
            let pairs = [
                session_pair,
                if auto { persona_pair } else { (None, None) },
                app_pair,
            ];
            pairs
                .into_iter()
                .find(|pair| pair.0.is_some())
                .unwrap_or((None, None))
        };
        let provider = chosen
            .0
            .and_then(|id| providers.into_iter().find(|p| p.enabled && p.id == id))
            .ok_or_else(|| Error::bad_request(NO_MODEL))?;
        let model = match chosen.1 {
            Some(id) => provider.model(id),
            None => provider.default_model(),
        }
        .cloned()
        .ok_or_else(|| Error::bad_request(NO_MODEL))?;
        Ok(Self {
            primary: vec![(provider, model)],
            tool_loop: None,
            final_answer: None,
            reason: if explicit { "explicit" } else { "default" },
            cap: None,
        })
    }

    pub(crate) fn phased(&self) -> bool {
        self.final_answer.is_some()
    }

    pub(crate) fn phase(step: usize, tools: bool) -> Phase {
        match (step, tools) {
            (_, false) => Phase::Final,
            (0, true) => Phase::Primary,
            _ => Phase::ToolLoop,
        }
    }

    fn chain(&self, phase: Phase) -> &[Candidate] {
        match phase {
            Phase::Primary => &self.primary,
            Phase::ToolLoop => self.tool_loop.as_ref().unwrap_or(&self.primary),
            Phase::Final => self.final_answer.as_ref().unwrap_or(&self.primary),
        }
    }

    pub(crate) fn first(&self, phase: Phase) -> Result<&Candidate> {
        self.chain(phase)
            .first()
            .ok_or_else(|| Error::bad_request(NO_MODEL))
    }

    pub(crate) fn validate_initial(
        &self,
        tools_available: bool,
        input: u32,
        messages: &[lumen_core::models::Message],
        max_tokens: u32,
    ) -> Result<()> {
        let vision = has_vision_request(messages);
        self.chain(Self::phase(0, tools_available))
            .iter()
            .any(|(provider, model)| {
                has_credentials(provider)
                    && (!vision || model.supports_vision)
                    && (!tools_available || model.supports_tools)
                    && self.cap.is_none_or(|cap| {
                        let requested = if max_tokens == 0 {
                            model.max_output
                        } else {
                            max_tokens
                        };
                        let output = requested.min(model.max_output.max(256)).max(1);
                        reserve_quote(model, output, input).microusd <= cap
                    })
            })
            .then_some(())
            .ok_or_else(|| Error::bad_request(NO_MODEL))
    }
}

#[derive(Clone)]
pub struct GovernedStep {
    pub provider: Provider,
    pub model: ModelSpec,
    pub usage: Usage,
    pub attempts: usize,
    pub switched: bool,
}

#[derive(Default)]
pub struct AttemptStats {
    pub result: Option<GovernedStep>,
    pub canceled: bool,
    pub usage: Usage,
    pub total_usage: Usage,
    pub last_model: Option<ModelSpec>,
}

/// Internal stream framing; diagnostics are converted to ChatEvent before forwarding.
pub enum StepEvent {
    Delta(StreamEvent),
    AttemptFailed { kind: String },
    RouteChosen { reason: String },
}

pub struct TurnTraceHandle {
    pub id: String,
    started: Instant,
    spans: Vec<TraceSpan>,
    pub(crate) steps: usize,
    attempts: usize,
    providers: BTreeSet<String>,
    models: BTreeSet<String>,
    switched: bool,
    last_route: Option<(String, String)>,
    cost: i64,
}

impl TurnTraceHandle {
    pub async fn begin(store: &Store, session_id: &str, turn_id: &str) -> Result<Self> {
        store
            .create_trace(turn_id, session_id, TraceStatus::Queued)
            .await?;
        store.mark_trace_running(turn_id).await?;
        Ok(Self {
            id: turn_id.into(),
            started: Instant::now(),
            spans: Vec::new(),
            steps: 0,
            attempts: 0,
            providers: BTreeSet::new(),
            models: BTreeSet::new(),
            switched: false,
            last_route: None,
            cost: 0,
        })
    }

    pub(crate) fn span(
        &mut self,
        name: &'static str,
        start: Instant,
        status: &'static str,
        attrs: Value,
    ) {
        debug_assert!(matches!(
            name,
            "route"
                | "admit"
                | "backoff"
                | "dispatch"
                | "first_token"
                | "stream"
                | "settle"
                | "tool"
                | "compact"
                | "memory"
        ));
        debug_assert!(attrs
            .as_object()
            .is_some_and(|o| o.keys().all(|key| matches!(
                key.as_str(),
                "provider"
                    | "model"
                    | "step"
                    | "attempt"
                    | "status"
                    | "retry_in_ms"
                    | "tokens_in"
                    | "tokens_out"
                    | "cache_read"
                    | "cost_microusd"
                    | "tool"
                    | "reason"
            ))));
        // Keep one overflow marker for Store's truncation accounting.
        if self.spans.len() >= 513 {
            return;
        }
        let timestamp = time::now_iso();
        self.spans.push(TraceSpan {
            id: ids::new_id(),
            trace_id: self.id.clone(),
            parent_id: None,
            name: name.into(),
            start_offset_ms: start.saturating_duration_since(self.started).as_millis() as i64,
            duration_ms: start.elapsed().as_millis() as i64,
            status: status.into(),
            attrs,
            created_at: timestamp.clone(),
            updated_at: timestamp,
        });
    }

    pub async fn finish(
        self,
        store: &Store,
        status: TraceStatus,
        code: Option<&str>,
    ) -> Result<()> {
        store.append_spans(&self.id, &self.spans).await?;
        store
            .finish_trace(
                &self.id,
                status,
                self.started.elapsed().as_millis() as i64,
                code,
                json!({"steps":self.steps,"attempts":self.attempts,"providers":self.providers,
                "models":self.models,"switched":self.switched,"costMicrousd":self.cost}),
            )
            .await?;
        Ok(())
    }
}

pub struct TurnGovernor<'a> {
    store: &'a Store,
    session_id: &'a str,
    plan: &'a ChainPlan,
    cooldowns: &'a Cooldowns,
}

impl<'a> TurnGovernor<'a> {
    pub(crate) fn new(
        store: &'a Store,
        session_id: &'a str,
        plan: &'a ChainPlan,
        cooldowns: &'a Cooldowns,
    ) -> Self {
        Self {
            store,
            session_id,
            plan,
            cooldowns,
        }
    }

    pub async fn begin(&self, turn_id: &str) -> Result<TurnTraceHandle> {
        TurnTraceHandle::begin(self.store, self.session_id, turn_id).await
    }

    pub async fn step_stream<'s>(
        &'s self,
        step: usize,
        request: ChatRequest,
        tools_available: bool,
        turn: &'s mut TurnTraceHandle,
        sink: &'s EventSink,
        cancel: &'s (dyn Fn() -> bool + Sync),
    ) -> Result<(GovernedStream<'s>, Arc<Mutex<AttemptStats>>)> {
        let phase = ChainPlan::phase(step, tools_available);
        let chain = self.plan.chain(phase);
        if chain.is_empty() {
            return Err(Error::bad_request(NO_MODEL));
        }
        let stats = Arc::new(Mutex::new(AttemptStats::default()));
        let ctx = StepContext {
            governor: self,
            step,
            phase,
            turn,
            sink,
            cancel,
            stats: Arc::clone(&stats),
        };
        Ok((Box::pin(run_attempts(ctx, request, chain)), stats))
    }
}

struct StepContext<'a> {
    governor: &'a TurnGovernor<'a>,
    step: usize,
    phase: Phase,
    turn: &'a mut TurnTraceHandle,
    sink: &'a EventSink,
    cancel: &'a (dyn Fn() -> bool + Sync),
    stats: Arc<Mutex<AttemptStats>>,
}

impl StepContext<'_> {
    fn canceled(&self) -> bool {
        self.sink.is_closed() || (self.cancel)()
    }

    async fn notice(&self, action: BudgetAction, message: &str) {
        if let Ok(statuses) = self
            .governor
            .store
            .budget_status(Utc::now(), self.governor.session_id)
            .await
        {
            for status in statuses
                .into_iter()
                .filter(|status| status.warn || status.exceeded)
            {
                for (metric, used, limit, percent) in [
                    (
                        "microusd",
                        status.spent_microusd,
                        status.limit_microusd,
                        status.percent_microusd,
                    ),
                    (
                        "tokens",
                        status.spent_tokens,
                        status.limit_tokens,
                        status.percent_tokens,
                    ),
                ] {
                    if let Some(percent) = percent {
                        self.emit(ChatEvent::BudgetNotice {
                            turn_id: self.turn.id.clone(),
                            scope: status.scope.to_string(),
                            percent,
                            metric: metric.into(),
                            used,
                            reserved: 0,
                            limit,
                            action: action.to_string(),
                            message: message.into(),
                        })
                        .await;
                    }
                }
            }
        }
    }

    async fn emit(&self, event: ChatEvent) {
        tokio::select! { _ = self.sink.send(event) => {}, _ = wait_cancel(self.sink, self.cancel) => {} }
    }
}

async fn wait_cancel(sink: &EventSink, cancel: &(dyn Fn() -> bool + Sync)) {
    loop {
        if cancel() {
            return;
        }
        tokio::select! { _ = sink.closed() => return, _ = clock::sleep(Duration::from_millis(20)) => {} }
    }
}

fn estimate_input(
    system: &str,
    messages: &[lumen_core::models::Message],
    tools: &impl serde::Serialize,
) -> u32 {
    let schema = serde_json::to_string(tools).unwrap_or_default();
    messages
        .iter()
        .map(|message| message.estimate_tokens())
        .fold(
            tokens::estimate_tokens(system).saturating_add(tokens::estimate_tokens(&schema)),
            u32::saturating_add,
        )
}

pub(crate) fn estimate_prompt(
    system: &str,
    messages: &[lumen_core::models::Message],
    tools: &impl serde::Serialize,
) -> u32 {
    estimate_input(system, messages, tools)
}

fn finalize_usage(usage: &mut Usage, model: &ModelSpec) -> AttemptQuote {
    usage.total_tokens = usage
        .total_tokens
        .max(usage.prompt_tokens.saturating_add(usage.completion_tokens));
    usage.finalize();
    usage.cost_usd = usage.price(model).max(0.0);
    AttemptQuote {
        tokens: i64::from(usage.total_tokens),
        microusd: microusd_from_usd(usage.cost_usd),
    }
}

fn reserve_quote(model: &ModelSpec, output: u32, input: u32) -> AttemptQuote {
    let input = (f64::from(input) * 1.2).ceil() as i64;
    let output = i64::from(output);
    let max_input = model
        .price_in
        .max(model.price_cache_read)
        .max(model.price_cache_write);
    AttemptQuote {
        tokens: input + output,
        microusd: (input as f64 * max_input + output as f64 * model.price_out)
            .ceil()
            .max(0.0) as i64,
    }
}

fn has_vision_request(messages: &[lumen_core::models::Message]) -> bool {
    messages
        .iter()
        .flat_map(|m| &m.parts)
        .any(|part| matches!(part, ContentPart::Image { .. }))
}

fn has_credentials(provider: &Provider) -> bool {
    provider.kind == ProviderKind::Mock
        || provider
            .api_key
            .as_deref()
            .is_some_and(|key| !key.trim().is_empty())
}

fn backoff_ms(id: &str, retry: usize) -> u64 {
    let base = (250u64 << retry).min(2000);
    let hash = id.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    base / 2 + hash % (base / 2 + 1)
}

fn failure(
    kind: FailureKind,
    provider: &Provider,
    model: &ModelSpec,
    message: &'static str,
) -> Error {
    let transient = matches!(kind, FailureKind::Timeout | FailureKind::StreamBroken);
    UpstreamFailure {
        kind,
        status: None,
        provider: provider.id.clone(),
        model: model.id.clone(),
        message: message.into(),
        raw: None,
        retry_after_ms: None,
        retryable: transient,
        switchable: transient,
        same_provider_excluded: false,
        counts_for_breaker: transient,
    }
    .into()
}

fn kind_name(kind: FailureKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

fn delta_bytes(event: &StreamEvent) -> Option<usize> {
    match event {
        StreamEvent::Text(delta)
        | StreamEvent::Reasoning(delta)
        | StreamEvent::ToolCallArgs { delta, .. } => Some(delta.len()),
        StreamEvent::ToolCallStart { id, name, .. } => Some(id.len() + name.len()),
        _ => None,
    }
}

async fn report(
    store: &Store,
    ticket: Option<HealthTicket>,
    success: bool,
    retryable: bool,
    canceled: bool,
) -> Result<()> {
    if let Some(ticket) = ticket {
        store
            .report_health(
                ticket,
                HealthVerdict {
                    success,
                    retryable,
                    dispatched: !canceled,
                    canceled,
                },
                Utc::now().timestamp_millis(),
            )
            .await?;
    }
    Ok(())
}

fn budget_error(reason: &str) -> Error {
    Error::bad_request(format!("预算已用尽：{reason}"))
}

fn run_attempts<'a>(
    ctx: StepContext<'a>,
    request: ChatRequest,
    chain: &'a [Candidate],
) -> impl Stream<Item = Result<StreamEvent>> + Send + 'a {
    async_stream::try_stream! {
        let store = ctx.governor.store;
        let phase = ctx.phase.name();
        let step = ctx.step;
        ctx.turn.steps = step + 1;
        let deadline = Instant::now() + STEP_TIMEOUT;
        let mut backoff_left = BACKOFF_BUDGET_MS;
        let mut attempts = 0;
        let mut excluded = HashSet::new();
        let mut last_error = None;
        let mut prior = ctx.turn.last_route.clone();
        let mut eligible = Vec::with_capacity(chain.len());
        let input = estimate_input(&request.system, &request.messages, &request.tools);
        let vision = has_vision_request(&request.messages);
        let buffered = ctx.governor.plan.phased() && !request.tools.is_empty();
        for (index, (provider, model)) in chain.iter().enumerate() {
            if (vision && !model.supports_vision) || (!request.tools.is_empty() && !model.supports_tools) {
                continue;
            }
            let mut req = request.clone();
            req.provider = provider.clone();
            req.model = model.clone();
            if provider.kind != request.provider.kind {
                for message in &mut req.messages { message.parts.retain(|part| !matches!(part, ContentPart::Reasoning { .. })); }
            }
            let quote = reserve_quote(&req.model, req.effective_max_tokens(), input);
            if ctx.governor.plan.cap.is_some_and(|cap| quote.microusd > cap) { continue; }
            eligible.push((index, req, quote));
        }
        let candidates: Vec<_> = eligible.iter().map(|(_, req, _)| format!("{}/{}",req.provider.id,req.model.id)).collect();
        let mut queue = std::collections::VecDeque::from(eligible);
        let mut downgraded = false;
        while let Some((index, mut req, quote)) = queue.pop_front() {
            let model = req.model.clone();
            let provider_id = req.provider.id.clone();
            if excluded.contains(&provider_id) { continue; }
            let mut retry_of = None;
            for retry in 0..=RETRIES_PER_MODEL {
                if ctx.canceled() { ctx.stats.lock().canceled = true; return; }
                if attempts == MAX_ATTEMPTS_PER_STEP { break; }
                if Instant::now() >= deadline {
                    Err(failure(FailureKind::Timeout, &req.provider, &model, "模型步执行超时（180 秒）"))?;
                }
                // Recheck enablement and credentials; retain pinned prices and capabilities.
                req.provider = match store.get_provider(&provider_id).await {
                    Ok(provider) if provider.enabled && provider.model(&model.id).is_some() => provider,
                    Ok(_) | Err(Error::NotFound(_)) => break,
                    Err(err) => Err(err)?,
                };
                if !has_credentials(&req.provider) { break; }
                let not_before = ctx.governor.cooldowns.lock().get(&provider_id).copied();
                if let Some(until) = not_before.filter(|until| *until > Instant::now()) {
                    let delay = (until - Instant::now()).as_millis() as u64 + 1;
                    if delay > backoff_left || until >= deadline { break; }
                    let start = Instant::now();
                    tokio::select! { _ = wait_cancel(ctx.sink, ctx.cancel) => { ctx.stats.lock().canceled = true; return; }, _ = clock::sleep_until(until) => {} }
                    backoff_left -= delay;
                    ctx.turn.span("backoff", start, "ok", json!({"provider":provider_id,"step":step,"retry_in_ms":delay,"reason":"retry_after"}));
                }
                if retry == 0 {
                    let cause = if downgraded { "budget_downgrade" }
                        else if index != 0 { "fallback" } else { ctx.governor.plan.reason };
                    let reason = format!("{cause}:{phase}");
                    ctx.turn.span("route", Instant::now(), "ok", json!({"provider":provider_id,"model":model.id,"step":step,"reason":reason}));
                    ctx.emit(ChatEvent::RouteChosen { turn_id: ctx.turn.id.clone(), step, provider_id: provider_id.clone(),
                        model_id: model.id.clone(), reason, candidates: candidates.clone(), phase: phase.into(), degraded: false,
                        from_provider_id: prior.as_ref().map(|pair| pair.0.clone()),
                        from_model_id: prior.as_ref().map(|pair| pair.1.clone()),
                    }).await;
                    prior = Some((provider_id.clone(), model.id.clone()));
                    ctx.turn.last_route.clone_from(&prior);
                }
                if ctx.canceled() { ctx.stats.lock().canceled = true; return; }
                let id = ids::new_id();
                let now = Utc::now();
                let (day_key, month_key) = budget_window_keys(now);
                let admit_start = Instant::now();
                let (admission, ticket) = store.admit_provider_attempt(AdmissionRequest { attempt_id: id.clone(),
                    session_id: ctx.governor.session_id.into(), day_key, month_key, quote: quote.clone() },
                    AttemptContext { turn_id: Some(ctx.turn.id.clone()), provider_id: provider_id.clone(),
                        model_id: model.id.clone(), step: step as i64, phase: phase.into(), retry_of: retry_of.take() },
                    now.timestamp_millis()).await?;
                let (status, reason) = match admission {
                    Admission::Allow => ("ok", "allowed"), Admission::Warn => ("warn", "budget_warning"),
                    Admission::Downgrade => ("blocked", "budget_downgrade"),
                    Admission::BlockBudget { .. } => ("blocked", "budget_exceeded"),
                    Admission::SkipCircuit => ("skipped", "circuit_open"),
                };
                ctx.turn.span("admit", admit_start, status, json!({"provider":provider_id,"model":model.id,"step":step,"attempt":id,"status":status,"reason":reason}));
                match admission {
                    Admission::SkipCircuit => break,
                    Admission::BlockBudget { ref reason } => { Err(budget_error(reason))?; }
                    Admission::Downgrade => {
                        ctx.notice(BudgetAction::Downgrade, "预算超限，尝试更低成本的候选").await;
                        let remaining = queue.make_contiguous();
                        remaining.sort_by_key(|(_, _, quote)| quote.microusd);
                        queue.retain(|(_, _, other)| other.microusd < quote.microusd || other.tokens < quote.tokens);
                        downgraded = true;
                        break;
                    }
                    Admission::Warn => ctx.notice(BudgetAction::Warn, "预算接近或达到上限").await,
                    Admission::Allow => {}
                }
                if ctx.canceled() || Instant::now() >= deadline {
                    let released = store.release_attempt(&id).await;
                    let health = report(store, ticket, false, false, true).await;
                    released?;
                    health?;
                    if ctx.canceled() { ctx.stats.lock().canceled = true; return; }
                    Err(failure(FailureKind::Timeout, &req.provider, &model, "模型步执行超时（180 秒）"))?;
                    return;
                }
                let dispatched_at = Instant::now();
                match store.mark_dispatched(&id).await {
                    Ok(true) => {}
                    other => {
                        let _ = store.release_attempt(&id).await;
                        let _ = report(store, ticket, false, false, true).await;
                        other?;
                        Err(Error::internal("尝试账本状态异常"))?;
                        return;
                    }
                }
                attempts += 1;
                ctx.turn.attempts += 1;
                ctx.turn.providers.insert(provider_id.clone());
                ctx.turn.models.insert(model.id.clone());
                ctx.turn.span("dispatch", dispatched_at, "ok", json!({"provider":provider_id,"model":model.id,"step":step,"attempt":id}));
                ctx.stats.lock().last_model = Some(model.clone());
                let mut network = stream_chat(req.clone());
                let mut usage = Usage::default();
                let mut snapshot = false;
                let mut final_usage = false;
                let mut waterline = AttemptQuote::default();
                let mut committed = false;
                let mut first_token = None;
                let mut buffered_bytes: usize = 0;
                let mut estimated_out = 0u32;
                let mut buffered_deltas = Vec::new();
                let mut has_calls = false;
                let mut hard_stop = None;
                let mut warned = admission == Admission::Warn;
                let mut was_canceled = false;
                let mut saw_event = false;
                let mut event_deadline = dispatched_at + FIRST_TIMEOUT;
                let outcome: Result<Option<StreamEvent>> = loop {
                    let until = event_deadline.min(deadline);
                    let item = tokio::select! {
                        biased;
                        _ = wait_cancel(ctx.sink, ctx.cancel) => { was_canceled = true; break Ok(None); }
                        item = clock::timeout_at(until, network.next()) => item,
                    };
                    let event = match item {
                        Err(_) => break Err(failure(FailureKind::Timeout, &req.provider, &model,
                            if until == deadline { "模型步执行超时（180 秒）" }
                            else if saw_event { "模型流空闲超时（30 秒）" } else { "等待首个模型事件超时（20 秒）" })),
                        Ok(None) => break Err(failure(FailureKind::StreamBroken, &req.provider, &model, "模型流提前结束")),
                        Ok(Some(Err(err))) => break Err(err),
                        Ok(Some(Ok(event))) => event,
                    };
                    saw_event = true;
                    event_deadline = Instant::now() + IDLE_TIMEOUT;
                    match event {
                        event @ (StreamEvent::UsageSnapshot(_) | StreamEvent::Usage(_)) => {
                            let (next, is_final) = match event {
                                StreamEvent::UsageSnapshot(next) => (next, false),
                                StreamEvent::Usage(next) => (next, true),
                                _ => unreachable!(),
                            };
                            // Adapters may emit default zero usage when unsupported; don't call it reported.
                            let has_usage = next.total_tokens > 0 || next.prompt_tokens > 0 || next.completion_tokens > 0;
                            final_usage |= is_final && has_usage;
                            snapshot |= has_usage;
                            if has_usage { usage = next; }
                            let actual = finalize_usage(&mut usage, &model);
                            waterline.tokens = waterline.tokens.max(actual.tokens);
                            waterline.microusd = waterline.microusd.max(actual.microusd);
                            match store.update_attempt_usage(&id, actual, json!(usage)).await {
                                Ok(action @ (Admission::BlockBudget { .. } | Admission::Downgrade)) => {
                                    hard_stop = Some(if action == Admission::Downgrade { BudgetAction::Downgrade } else { BudgetAction::Block });
                                    break Err(budget_error("生成过程中达到硬上限，已停止生成"));
                                }
                                Ok(Admission::Warn) if !warned => {
                                    warned = true;
                                    ctx.notice(BudgetAction::Warn, "生成过程中接近或达到预算上限").await;
                                }
                                Ok(_) => {}
                                Err(err) => break Err(err),
                            }
                        }
                        StreamEvent::Finish { ref reason } if reason == "error" => {
                            break Err(failure(FailureKind::Protocol, &req.provider, &model, "模型以错误状态结束"));
                        }
                        event @ StreamEvent::Finish { .. } => break Ok(Some(event)),
                        event => {
                            if first_token.is_none() {
                                first_token = Some(dispatched_at.elapsed().as_millis() as u64);
                                ctx.turn.span("first_token", dispatched_at, "ok", json!({"provider":provider_id,"model":model.id,"step":step,"attempt":id}));
                            }
                            match &event {
                                StreamEvent::Text(delta) | StreamEvent::Reasoning(delta) | StreamEvent::ToolCallArgs { delta, .. } => {
                                    estimated_out = estimated_out.saturating_add(tokens::estimate_tokens(delta));
                                }
                                StreamEvent::ToolCallStart { .. } => has_calls = true,
                                _ => {}
                            }
                            if buffered {
                                buffered_bytes = buffered_bytes.saturating_add(delta_bytes(&event).unwrap_or_default());
                                if buffered_bytes > BUFFER_LIMIT {
                                    break Err(Error::bad_request("工具阶段输出超过 256 KiB 暂存上限"));
                                }
                                buffered_deltas.push(event);
                            } else {
                                committed = true;
                                yield event;
                            }
                        }
                    }
                };
                // Cancellation may become visible while the network poll reports an error.
                let outcome = if outcome.is_err() && hard_stop.is_none() && ctx.canceled() {
                    was_canceled = true;
                    Ok(None)
                } else { outcome };
                // Drop HTTP stream before another DB query, notices, or backoff.
                drop(network);
                let outcome_label = if hard_stop.is_some() { "budget_blocked_during_stream" }
                    else if was_canceled { "canceled" } else if outcome.is_ok() { "ok" } else { "error" };
                ctx.turn.span("stream", dispatched_at, outcome_label, json!({"provider":provider_id,"model":model.id,"step":step,"attempt":id}));
                let upstream = match &outcome { Err(Error::Upstream(f)) => Some(f.as_ref()), _ => None };
                let rejected = upstream.and_then(|f| f.status).is_some_and(|status| (400..500).contains(&status) && status != 408);
                let bill = if final_usage || (hard_stop.is_some() && snapshot) { BillSource::Reported }
                    else if (rejected || (was_canceled && !saw_event)) && !snapshot && estimated_out == 0 { BillSource::NotBilled }
                    else {
                        usage.prompt_tokens = usage.prompt_tokens.max(input);
                        usage.completion_tokens = usage.completion_tokens.max(estimated_out);
                        BillSource::Estimated
                    };
                usage.ttft_ms = usage.ttft_ms.or(first_token);
                usage.duration_ms = usage.duration_ms.or(Some(dispatched_at.elapsed().as_millis() as u64));
                let mut actual = finalize_usage(&mut usage, &model);
                actual.tokens = actual.tokens.max(waterline.tokens);
                actual.microusd = actual.microusd.max(waterline.microusd);
                usage.total_tokens = u32::try_from(actual.tokens).unwrap_or(u32::MAX);
                usage.cost_usd = lumen_core::models::usd_from_microusd(actual.microusd);
                let settle_start = Instant::now();
                let code = if hard_stop.is_some() { Some("budget_blocked_during_stream".into()) }
                    else if let Some(f) = upstream { Some(kind_name(f.kind)) }
                    else { outcome.as_ref().err().map(|e| e.code().into()) };
                let settled = store.settle_attempt_with_usage(&id, actual.clone(), bill, Some(outcome_label), code.as_deref(), json!(usage)).await;
                let health = report(store, ticket.clone(), outcome.is_ok() && !was_canceled,
                    upstream.is_some_and(|f| f.counts_for_breaker && f.retryable),
                    was_canceled || (outcome.is_err() && upstream.is_none())).await;
                if !settled? { Err(Error::internal("尝试账本结算状态异常"))?; }
                health?;
                ctx.turn.cost = ctx.turn.cost.saturating_add(actual.microusd);
                ctx.turn.span("settle", settle_start, outcome_label, json!({"provider":provider_id,"model":model.id,
                    "step":step,"attempt":id,"tokens_in":usage.prompt_tokens,"tokens_out":usage.completion_tokens,
                    "cache_read":usage.cached_tokens,"cost_microusd":actual.microusd}));
                {
                    let mut stats = ctx.stats.lock();
                    stats.usage = usage.clone();
                    crate::turn::accumulate_usage(&mut stats.total_usage, &usage);
                }
                if let Some(action) = hard_stop { ctx.notice(action, "生成过程中达到预算硬上限").await; }
                if was_canceled { ctx.stats.lock().canceled = true; return; }
                match outcome {
                    Ok(finish) => {
                        let switched = index != 0;
                        ctx.turn.switched |= switched;
                        ctx.stats.lock().result = Some(GovernedStep { provider: req.provider, model, usage, attempts, switched });
                        if has_calls {
                            for delta in buffered_deltas {
                                if matches!(delta, StreamEvent::ToolCallStart { .. } | StreamEvent::ToolCallArgs { .. }) { yield delta; }
                            }
                        }
                        if let Some(event) = finish { yield event; }
                        return;
                    }
                    Err(err) => {
                        let Error::Upstream(ref f) = err else { Err(err)?; return; };
                        let retry_after = f.retry_after_ms.and_then(|ms| u64::try_from(ms).ok()).unwrap_or(0);
                        if retry_after > 0 {
                            let until = Instant::now() + Duration::from_millis(retry_after);
                            let mut cooldowns = ctx.governor.cooldowns.lock();
                            let existing = cooldowns.entry(provider_id.clone()).or_insert(until);
                            *existing = (*existing).max(until);
                        }
                        if f.same_provider_excluded || retry_after > backoff_left { excluded.insert(provider_id.clone()); }
                        let delay = backoff_ms(&id, retry).max(retry_after);
                        let will_retry = !committed && f.retryable && !excluded.contains(&provider_id)
                            && !ticket.is_some_and(|ticket| ticket.is_probe)
                            && retry < RETRIES_PER_MODEL && attempts < MAX_ATTEMPTS_PER_STEP
                            && delay <= backoff_left && Instant::now() + Duration::from_millis(delay) < deadline;
                        let next = (!committed && f.switchable && attempts < MAX_ATTEMPTS_PER_STEP).then(|| {
                            queue.iter().find(|(_, next, _)| !excluded.contains(&next.provider.id))
                        }).flatten();
                        ctx.emit(ChatEvent::AttemptFailed { turn_id: ctx.turn.id.clone(), step,
                            provider_id: provider_id.clone(), model_id: model.id.clone(), kind: kind_name(f.kind),
                            message: f.message.clone(), retryable: will_retry, switchable: next.is_some(),
                            retry_in_ms: will_retry.then_some(delay), retry_index: (retry + 1) as u32,
                            delay_ms: will_retry.then_some(delay), reason: kind_name(f.kind),
                            next_provider_id: next.filter(|_| !will_retry).map(|(_, next, _)| next.provider.id.clone()),
                            next_model_id: next.filter(|_| !will_retry).map(|(_, next, _)| next.model.id.clone()),
                        }).await;
                        if ctx.canceled() { ctx.stats.lock().canceled = true; return; }
                        if will_retry {
                            let start = Instant::now();
                            tokio::select! {
                                _ = wait_cancel(ctx.sink, ctx.cancel) => { ctx.stats.lock().canceled = true; return; },
                                _ = clock::sleep_until((start + Duration::from_millis(delay)).min(deadline)) => {}
                            }
                            ctx.turn.span("backoff", start, "ok", json!({"provider":provider_id,"model":model.id,"step":step,"attempt":id,"retry_in_ms":delay}));
                            backoff_left -= delay;
                            retry_of = Some(id);
                            last_error = Some(err);
                            continue;
                        }
                        if next.is_none() { Err(err)?; return; }
                        last_error = Some(err);
                        break;
                    }
                }
            }
        }
        if downgraded { Err(budget_error("没有可容纳的低成本候选"))?; }
        Err(last_error.unwrap_or_else(|| Error::bad_request(NO_MODEL)))?;
    }
}
