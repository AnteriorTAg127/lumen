// 领域字段与 crates/lumen-core/src/models/cost.rs 对齐；响应包装与路由实现对齐。
type Stamp = { createdAt: string; updatedAt: string };
export type ModelRef = { providerId: string; modelId: string };
export type PhaseStrategy = { primary: ModelRef; fallbacks: ModelRef[] };
export type RoutingStrategy = PhaseStrategy & { toolLoop?: PhaseStrategy | null; finalAnswer?: PhaseStrategy | null };
export type RoutingRuleInput = {
  name: string; enabled: boolean; priority: number; sessionId: string | null; personaId: string | null;
  taskTags: string[]; minInputTokens: number | null; maxInputTokens: number | null;
  maxAttemptMicrousd: number | null; strategy: RoutingStrategy;
};
export type RoutingRule = RoutingRuleInput & Stamp & { id: string };
export type RouteProbe = { sessionId?: string; personaId?: string; taskTags: string[]; inputTokens?: number };
export type RouteResolution = { rule: RoutingRule | null; candidates: ModelRef[]; toolLoop: ModelRef[] | null; finalAnswer: ModelRef[] | null };

export type BudgetScope = 'day' | 'month' | 'session';
export type BudgetAction = 'warn' | 'downgrade' | 'block';
export type BudgetInput = { sessionId?: string; enabled: boolean; limitUsd: number | null; limitTokens: number | null; warnPercent: number; action: BudgetAction };
export type BudgetView = {
  scope: BudgetScope; window: string; windowKey: string; enabled: boolean; id: string | null; sessionId: string | null;
  limitMicrousd: number | null; limitTokens: number | null; spentMicrousd: number; spentTokens: number;
  reservedMicrousd: number | null; reservedTokens: number | null; percentMicrousd: number | null; percentTokens: number | null;
  warnPercent: number; action: BudgetAction; exceeded: boolean; warn: boolean; accountingSince: string | null; estimated: boolean | null; note?: string;
};
export type HealthState = 'closed' | 'halfOpen' | 'open';
export type ProviderHealth = Stamp & {
  providerId: string; state: HealthState; generation: number; consecutiveFailures: number;
  lastFailureAtMs: number | null; openUntilMs: number | null; probeAttemptId: string | null;
};

export type PromptVariable = { name: string; kind: 'string' | 'integer' | 'boolean'; required: boolean; default: string | null };
export type PromptTemplateMeta = Stamp & { name: string; version: number; variables: PromptVariable[]; enabled: boolean };
export type PromptTemplate = PromptTemplateMeta & { content: string };
export type TemplateInput = Pick<PromptTemplate, 'name' | 'content' | 'variables'>;
export type PromptReleaseView = { name: string; stableVersion: number; canaryVersion: number | null; canaryPercent: number; revision: number };
export type ReleaseInput = Omit<PromptReleaseView, 'name' | 'revision'> & { expectedRevision: number };
export type TemplateList = { versions: PromptTemplateMeta[]; releases: PromptReleaseView[] };
export type PromptDiff = {
  hunks: { header: string; lines: { kind: 'added' | 'removed' | 'context'; text: string }[] }[];
  variablesAdded: string[]; variablesRemoved: string[]; variablesChanged: string[];
};
export type BindingScope = 'sessions' | 'personas';
export type BindingInput = { templateName: string; version?: number | null; vars: Record<string, unknown> };
export type PromptBinding = Stamp & Required<BindingInput> & { id: string; sessionId: string | null; personaId: string | null };

export type TraceStatus = 'queued' | 'running' | 'complete' | 'error' | 'canceled' | 'degraded';
export type TurnTrace = Stamp & {
  id: string; sessionId: string; status: TraceStatus; detailKept: boolean; durationMs: number | null;
  errorCode: string | null; summary: Record<string, unknown>; finishedAt: string | null;
};
export type TraceSpan = Stamp & {
  id: string; traceId: string; parentId: string | null; name: string; startOffsetMs: number;
  durationMs: number; status: string; attrs: Record<string, unknown>;
};
export type TraceDetail = { trace: TurnTrace; spans: TraceSpan[]; attempts?: LlmAttempt[] };
export type TraceQuery = { sessionId?: string; status?: TraceStatus; from?: string; to?: string; cursor?: string; limit?: number };
export type TraceList = { items: TurnTrace[]; nextCursor: string | null };
export type LlmAttempt = Stamp & ModelRef & {
  id: string; turnId: string | null; sessionId: string; step: number; phase: string; retryOf: string | null;
  usage: unknown; phaseState: 'reserved' | 'dispatched' | 'settled'; billSource: 'reported' | 'estimated' | 'notBilled' | null;
  outcome: string | null; errorCode: string | null; dayKey: string; monthKey: string;
  reservedTokens: number; reservedMicrousd: number; usedTokens: number; usedMicrousd: number; quote: unknown;
};

export type ReliabilityProvider = {
  providerId: string; attempts: number; successes: number; failures: number; retries: number; health: ProviderHealth | null;
};
export type ReliabilityModel = ModelRef & { attempts: number; tokens: number; costMicrousd: number };
export type ReliabilityReport = {
  window: { from: string; to: string; days: number; partial: boolean };
  providers: ReliabilityProvider[];
  turns: { total: number; completed: number; successes: number; successRate: number | null; averageRetries: number | null; averageAttempts?: number | null; byModel?: ReliabilityModel[] };
  budgets: BudgetView[];
  queue: { queued: number; capacity: number | null; note?: string };
  slowTraces: TurnTrace[];
};
