import { ApiError } from './api';
import { clone, date, db, makeId, persist, restore } from './mock-data';
import type { BindingInput, BindingScope, BudgetInput, BudgetScope, BudgetView, LlmAttempt, PromptBinding, PromptDiff, PromptReleaseView, PromptTemplate, ProviderHealth, ReleaseInput, ReliabilityReport, RouteProbe, RouteResolution, RoutingRule, RoutingRuleInput, TemplateInput, TraceDetail, TraceQuery, TraceStatus } from './types.cost';

const stamp = (days = 0) => ({ createdAt: date(days), updatedAt: date(days) });
const notFound = (label: string): never => { throw new ApiError(404, `未找到${label}`); };
const primary = { providerId: 'prov_mock', modelId: 'lumen-mock' };
const fallback = { providerId: 'prov_mock', modelId: 'lumen-mini' };
const gateway = { providerId: 'prov_gateway', modelId: 'gateway-pro' };
const rules: RoutingRule[] = [
  { ...stamp(), id: 'demo-writing', name: '编辑与写作', enabled: true, priority: 100, sessionId: null, personaId: null, taskTags: ['writing'], minInputTokens: null, maxInputTokens: null, maxAttemptMicrousd: 80_000, strategy: { primary, fallbacks: [fallback] } },
  { ...stamp(), id: 'demo-default', name: '默认回退链', enabled: true, priority: 10, sessionId: null, personaId: null, taskTags: [], minInputTokens: null, maxInputTokens: null, maxAttemptMicrousd: null, strategy: { primary, fallbacks: [fallback] } },
];
const health = (providerId: string, state: ProviderHealth['state'], failures = 0, wait?: number): ProviderHealth => ({
  ...stamp(), providerId, state, generation: 1, consecutiveFailures: failures, lastFailureAtMs: failures ? Date.now() : null,
  openUntilMs: wait ? Date.now() + wait : null, probeAttemptId: null,
});
const providers = [health(primary.providerId, 'closed'), health(gateway.providerId, 'open', 4, 360_000), health('prov_backup', 'halfOpen', 2)];
const budgetConfigs = new Map<string, BudgetInput>([
  ['day', { enabled: true, limitUsd: 5, limitTokens: 400_000, warnPercent: 80, action: 'warn' }],
  ['month', { enabled: true, limitUsd: 50, limitTokens: 3_000_000, warnPercent: 80, action: 'downgrade' }],
  ['session/welcome', { enabled: true, limitUsd: 1, limitTokens: 45_000, warnPercent: 80, action: 'block' }],
]);
const budgetKey = (scope: BudgetScope, id?: string) => scope === 'session' ? `session/${id}` : scope;
function budget(scope: BudgetScope, sessionId?: string): BudgetView {
  const key = budgetKey(scope, sessionId);
  const entry = budgetConfigs.get(key);
  const limitMicrousd = entry?.limitUsd == null ? null : Math.round(entry.limitUsd * 1_000_000);
  const limitTokens = entry?.limitTokens ?? null;
  const [spentMicrousd, spentTokens] = scope === 'month' ? [15_250_000, 811_500] : scope === 'day' ? [4_100_000, 308_410] : sessionId === 'welcome' ? [1_120_000, 39_450] : [0, 0];
  const percentage = (used: number, limit: number | null) => limit && limit > 0 ? used * 100 / limit : null;
  const percentMicrousd = percentage(spentMicrousd, limitMicrousd);
  const percentTokens = percentage(spentTokens, limitTokens);
  const ratio = Math.max(percentMicrousd ?? 0, percentTokens ?? 0);
  const warnPercent = entry?.warnPercent ?? 80;
  const enabled = entry?.enabled ?? true;
  const window = scope === 'session' ? sessionId ?? '' : date().slice(0, scope === 'day' ? 10 : 7);
  return { scope, window, windowKey: window, enabled, id: entry ? key : null, sessionId: sessionId ?? null, limitMicrousd, limitTokens,
    spentMicrousd, spentTokens, reservedMicrousd: null, reservedTokens: null, percentMicrousd, percentTokens,
    warnPercent, action: entry?.action ?? 'warn', exceeded: enabled && ratio >= 100, warn: enabled && ratio >= warnPercent, accountingSince: null, estimated: null };
}
const welcomeVariable = { name: 'audience', kind: 'string' as const, required: true, default: '团队成员' };
const templates: PromptTemplate[] = [
  { ...stamp(1), name: 'weekly-review', version: 2, enabled: true, content: '为 {{audience}} 撰写周报。\n先总结交付，再列风险和下周计划。\n', variables: [welcomeVariable] },
  { ...stamp(8), name: 'weekly-review', version: 1, enabled: true, content: '为 {{audience}} 撰写周报。\n按时间顺序列出交付。\n', variables: [welcomeVariable] },
  { ...stamp(), name: 'research-brief', version: 1, enabled: false, content: '将研究整理成简报，注明证据与假设。\n', variables: [] },
];
const releases = new Map<string, PromptReleaseView>([['weekly-review', { name: 'weekly-review', stableVersion: 1, canaryVersion: 2, canaryPercent: 20, revision: 2 }]]);
const releaseOf = (name: string) => releases.get(name) ?? { name, stableVersion: 0, canaryVersion: null, canaryPercent: 0, revision: 0 };
const template = (name: string, version: number) => templates.find(v => v.name === name && v.version === version) ?? notFound('模板版本');
const bindings = new Map<string, PromptBinding>([['sessions/welcome', { ...stamp(), id: 'demo-binding', sessionId: 'welcome', personaId: null, templateName: 'weekly-review', version: null, vars: { audience: '工作台团队' } }]]);

const traces = new Map<string, TraceDetail>(restore('cost-traces', [] as [string, TraceDetail][]));
const attempts = new Map<string, LlmAttempt>([...traces.values()].flatMap(value => (value.attempts ?? []).map(attempt => [attempt.id, attempt] as const)));
export function recordMockTrace(sessionId: string, id: string, status: TraceStatus = 'complete') {
  const timing = { ...stamp(), createdAt: traces.get(id)?.trace.createdAt ?? date() };
  if (status === 'queued' || status === 'running') {
    traces.set(id, { trace: { ...timing, id, sessionId, status, durationMs: null, detailKept: false, errorCode: null, summary: {}, finishedAt: null }, spans: [], attempts: [] });
    return;
  }
  const isSlow = status === 'degraded';
  const durationMs = isSlow ? 13730 : 6230;
  const attempt = `${id}-attempt`;
  const usage = { tokens_in: 4892, tokens_out: 586, cache_read: 3456, cost_microusd: 2400 };
  const phases = [
    ['route', 0, 90, { provider: primary.providerId, model: primary.modelId }],
    ['admit', 90, 130, { provider: primary.providerId }],
    ['backoff', 480, 500, { reason: 'rate_limit', retry_in_ms: 500 }],
    ['dispatch', 1010, 380, { attempt, provider: primary.providerId, model: primary.modelId, step: 1 }],
    ['first_token', 1390, 210, { attempt }],
    ['stream', 1600, durationMs - 1730, { attempt, ...usage }],
    ['settle', durationMs - 130, 130, usage],
  ] as const;
  const ledger: LlmAttempt = { ...timing, ...primary, id: attempt, turnId: id, sessionId, step: 1, phase: 'initial', retryOf: null,
    usage, phaseState: 'settled', billSource: 'reported', outcome: 'ok', errorCode: null, dayKey: date().slice(0, 10), monthKey: date().slice(0, 7),
    usedTokens: 5478, usedMicrousd: 2400, reservedTokens: 6000, reservedMicrousd: 3000, quote: { tokens: 6000, microusd: 3000 },
  };
  traces.set(id, { trace: { ...timing, id, sessionId, status, durationMs, detailKept: true, errorCode: null,
    summary: { attempts: isSlow ? 2 : 1, steps: 1, switched: isSlow, costMicrousd: 2400 }, finishedAt: timing.updatedAt },
    spans: phases.map(([name, startOffsetMs, durationMs, attrs]) => ({ ...timing, id: `${id}-${name}`, traceId: id, parentId: null, name, startOffsetMs, durationMs, status: 'ok', attrs })),
    attempts: [ledger],
  });
  attempts.set(attempt, ledger);
  if (!id.startsWith('trace-demo-')) persist('cost-traces', [...traces].filter(([key]) => !key.startsWith('trace-demo-')).slice(-100));
}
recordMockTrace('welcome', 'trace-demo-1', 'degraded');
recordMockTrace('welcome', 'trace-demo-2');

export const mockCost = {
  budgets: (sessionId?: string) => ({ items: [budget('day'), budget('month'), ...(sessionId ? [budget('session', sessionId)] : [])] }),
  saveBudget: (scope: BudgetScope, data: BudgetInput) => { budgetConfigs.set(budgetKey(scope, data.sessionId), clone(data)); return budget(scope, data.sessionId); },
  rules: () => clone([...rules].sort((a, b) => b.priority - a.priority)),
  saveRule(data: RoutingRuleInput, id?: string) {
    const index = id ? rules.findIndex(v => v.id === id) : -1;
    if (id && index < 0) notFound('规则');
    const result = { ...stamp(), ...clone(data), id: id ?? makeId('rule-'), ...(index >= 0 ? { createdAt: rules[index].createdAt } : {}) };
    if (index >= 0) rules[index] = result; else rules.push(result);
    return clone(result);
  },
  deleteRule(id: string) {
    const index = rules.findIndex(v => v.id === id);
    if (index < 0) notFound('规则');
    rules.splice(index, 1); return { ok: true, deleted: id };
  },
  resolve(data: RouteProbe): RouteResolution {
    const persona = data.personaId ?? db.sessions.find(v => v.id === data.sessionId)?.personaId;
    const tokens = data.inputTokens ?? 0;
    const rule = mockCost.rules().find(v => v.enabled && (!v.sessionId || v.sessionId === data.sessionId) && (!v.personaId || v.personaId === persona)
      && v.taskTags.every(tag => data.taskTags.includes(tag)) && (v.minInputTokens == null || v.minInputTokens <= tokens) && (v.maxInputTokens == null || v.maxInputTokens >= tokens));
    return { rule: rule ?? null, candidates: rule ? [rule.strategy.primary, ...rule.strategy.fallbacks] : [primary], toolLoop: null, finalAnswer: null };
  },
  templates(name?: string, page?: { limit?: number; offset?: number }) {
    const offset = page?.offset ?? 0;
    const versions = templates.filter(v => !name || v.name === name).slice(offset, offset + (page?.limit ?? 50)).map(({ content: _content, ...v }) => v);
    return clone({ versions, releases: [...new Set(versions.map(v => v.name))].map(releaseOf) });
  },
  template: (name: string, version: number) => clone(template(name, version)),
  createTemplate(data: TemplateInput) {
    const version = 1 + Math.max(0, ...templates.filter(v => v.name === data.name).map(v => v.version));
    const result = { ...stamp(), ...clone(data), version, enabled: false };
    templates.unshift(result); return clone(result);
  },
  enableTemplate(name: string, version: number, enabled: boolean) {
    const release = releaseOf(name);
    if (!enabled && (release.stableVersion === version || release.canaryVersion === version || [...bindings.values()].some(v => v.templateName === name && v.version === version))) throw new ApiError(409, '版本仍被引用');
    const value = template(name, version); value.enabled = enabled; value.updatedAt = date(); return clone(value);
  },
  release(name: string, data: ReleaseInput) {
    const { expectedRevision, ...config } = data;
    if (releaseOf(name).revision !== expectedRevision) throw new ApiError(409, '发布配置版本冲突');
    if (!template(name, config.stableVersion).enabled || (config.canaryVersion != null && !template(name, config.canaryVersion).enabled)) throw new ApiError(400, '请选择已启用的版本');
    const next = { ...config, name, revision: expectedRevision + 1 }; releases.set(name, next); return clone(next);
  },
  diff(name: string, from: number, to: number): PromptDiff {
    const a = template(name, from), b = template(name, to);
    const old = a.content.split('\n'), next = b.content.split('\n');
    const lines: PromptDiff['hunks'][number]['lines'] = [];
    const context = old.findIndex((text, i) => text !== next[i]);
    if (context !== -1 || old.length !== next.length) {
      const start = context === -1 ? old.length : context;
      old.slice(0, start).forEach(text => lines.push({ kind: 'context', text }));
      old.slice(start).forEach(text => lines.push({ kind: 'removed', text }));
      next.slice(start).forEach(text => lines.push({ kind: 'added', text }));
    }
    return { hunks: lines.length ? [{ header: `@@ -1,${old.length} +1,${next.length} @@`, lines }] : [],
      variablesAdded: b.variables.filter(v => !a.variables.some(w => w.name === v.name)).map(v => v.name),
      variablesRemoved: a.variables.filter(v => !b.variables.some(w => w.name === v.name)).map(v => v.name),
      variablesChanged: a.variables.filter(v => b.variables.some(w => w.name === v.name && JSON.stringify(w) !== JSON.stringify(v))).map(v => v.name),
    };
  },
  previewTemplate(data: { name: string; version: number; sessionId?: string; vars: Record<string, unknown> }) {
    const selected = template(data.name, data.version);
    const session = db.sessions.find(v => v.id === data.sessionId);
    const defaults = Object.fromEntries(selected.variables.map(v => [v.name, v.default]));
    const vars = { ...defaults, session_id: session?.id, persona_name: db.personas.find(v => v.id === session?.personaId)?.name, today: date().slice(0, 10), timezone: 'UTC', ...data.vars };
    return { rendered: selected.content.replace(/{{\s*(\w+)\s*}}/g, (_, name: string) => String(vars[name as keyof typeof vars] ?? '')) };
  },
  bindings: (scope?: BindingScope, id?: string) => clone([...bindings].filter(([key]) => (!scope || key.startsWith(`${scope}/`)) && (!id || key.endsWith(`/${id}`))).map(([,v]) => v)),
  bind(scope: BindingScope, id: string, data: BindingInput) {
    const version = data.version ?? releaseOf(data.templateName).stableVersion;
    if (!template(data.templateName, version).enabled) throw new ApiError(400, '请选择已启用的版本');
    const key = `${scope}/${id}`;
    const item = { ...stamp(), ...clone(data), id: bindings.get(key)?.id ?? makeId('binding-'), version: data.version ?? null, sessionId: scope === 'sessions' ? id : null, personaId: scope === 'personas' ? id : null };
    bindings.set(key, item); return clone(item);
  },
  unbind(scope: BindingScope, id: string) {
    const key = `${scope}/${id}`;
    const item = bindings.get(key) ?? notFound('模板绑定'); bindings.delete(key); return { ok: true, deleted: item.id };
  },
  traces(data: TraceQuery) {
    const all = [...traces.values()].map(v => v.trace).filter(v => (!data.sessionId || v.sessionId === data.sessionId) && (!data.status || v.status === data.status)
      && (!data.from || v.createdAt >= data.from) && (!data.to || v.createdAt < data.to));
    all.sort((a, b) => b.createdAt.localeCompare(a.createdAt) || b.id.localeCompare(a.id));
    const start = data.cursor ? Math.max(0, all.findIndex(v => v.id === data.cursor) + 1) : 0;
    const items = all.slice(start, start + (data.limit ?? 50));
    return { items: clone(items), nextCursor: start + items.length < all.length ? items.at(-1)?.id ?? null : null };
  },
  trace: (id: string) => clone(traces.get(id) ?? notFound('追踪')),
  attempt: (id: string) => clone(attempts.get(id) ?? notFound('尝试记录')),
  providerHealth: () => clone(providers),
  recoverProvider(id: string) {
    const index = providers.findIndex(v => v.providerId === id);
    if (index < 0) notFound('提供商');
    const next = { ...health(id, 'closed'), generation: providers[index].generation + 1 };
    providers[index] = next; return clone(next);
  },
  maintenance(kind: 'purge' | 'recover') {
    const count = kind === 'purge' ? [...traces.values()].filter(v => v.trace.createdAt < date(30)).length : 0;
    if (count) traces.forEach((v, id) => { if (v.trace.createdAt < date(30)) traces.delete(id); });
    return { traces: count, inflight: 0, health: 0 };
  },
  reliability(days: number, sessionId?: string): ReliabilityReport {
    return {
      window: { from: date(days), to: date(), days, partial: false },
      providers: clone(providers.map((health, index) => ({ providerId: health.providerId, health,
        attempts: [135, 18, 24][index], successes: [132, 11, 22][index], failures: [3, 7, 2][index], retries: [6, 5, 4][index],
      }))),
      turns: { total: 152, completed: 150, successes: 143, successRate: 143 / 150, averageRetries: 15 / 152, averageAttempts: 177 / 152,
        byModel: [{ ...primary, attempts: 106, tokens: 182_410, costMicrousd: 2_430_000 }, { ...fallback, attempts: 29, tokens: 35_620, costMicrousd: 420_000 }, { ...gateway, attempts: 18, tokens: 66_189, costMicrousd: 1_250_000 }],
      },
      budgets: mockCost.budgets(sessionId).items,
      queue: { queued: 0, capacity: 8 },
      slowTraces: mockCost.traces({ sessionId, limit: 100 }).items.sort((a, b) => (b.durationMs ?? 0) - (a.durationMs ?? 0)).slice(0, 10),
    };
  },
};
