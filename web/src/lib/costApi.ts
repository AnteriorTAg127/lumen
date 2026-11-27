import { api, costRequest, costQuery } from './api';
import type { BindingInput, BindingScope, BudgetInput, BudgetScope, BudgetView, LlmAttempt, PromptBinding, PromptDiff, PromptReleaseView, PromptTemplate, ProviderHealth, ReleaseInput, ReliabilityReport, RouteProbe, RouteResolution, RoutingRule, RoutingRuleInput, TemplateInput, TemplateList, TraceDetail, TraceList, TraceQuery } from './types.cost';

const e = encodeURIComponent;
const templates = '/prompt-templates';
const rules = '/routing-rules';
const named = (name: string) => `${templates}/${e(name)}`;
const versioned = (name: string, version: number) => `${named(name)}/${version}`;
const binding = (scope: BindingScope, id: string) => `/prompt-bindings/${scope}/${e(id)}`;
const via = async <T,>(live: () => Promise<T>, mock: (m: typeof import('./mock-cost').mockCost) => T | Promise<T>) =>
  await api.mode() === 'live' ? live() : mock((await import('./mock-cost')).mockCost);
const get = <T,>(path: string) => costRequest<T>('GET', path);
export const costApi = {
  reliability: (days = 7, sessionId?: string) => via(() => get<ReliabilityReport>(`/stats/reliability${costQuery({ days, sessionId })}`), m => m.reliability(days, sessionId)),
  budgets: (sessionId?: string) => via(() => get<{ items: BudgetView[] }>(`/budgets${costQuery({ sessionId })}`), m => m.budgets(sessionId)),
  saveBudget: (scope: BudgetScope, data: BudgetInput) => via(() => costRequest<BudgetView>('PUT', `/budgets/${scope}`, data), m => m.saveBudget(scope, data)),
  rules: () => via(async () => {
    const out: RoutingRule[] = [];
    const limit = 200;
    for (let offset = 0; ; offset += limit) {
      const page = await get<RoutingRule[]>(`${rules}${costQuery({ limit, offset })}`);
      out.push(...page);
      if (page.length < limit) return out;
    }
  }, m => m.rules()),
  createRule: (data: RoutingRuleInput) => via(() => costRequest<RoutingRule>('POST', rules, data), m => m.saveRule(data)),
  updateRule: (id: string, data: RoutingRuleInput) => via(() => costRequest<RoutingRule>('PATCH', `${rules}/${e(id)}`, data), m => m.saveRule(data, id)),
  deleteRule: (id: string) => via(() => costRequest<{ ok: boolean; deleted: string }>('DELETE', `${rules}/${e(id)}`), m => m.deleteRule(id)),
  resolve: (data: RouteProbe) => via(() => costRequest<RouteResolution>('POST', `${rules}/resolve`, data), m => m.resolve(data)),
  templates: (name?: string, page?: { limit?: number; offset?: number }) => via(() => get<TemplateList>(`${templates}${costQuery({ name, ...page })}`), m => m.templates(name, page)),
  template: (name: string, version: number) => via(() => get<PromptTemplate>(versioned(name, version)), m => m.template(name, version)),
  createTemplate: (data: TemplateInput) => via(() => costRequest<PromptTemplate>('POST', templates, data), m => m.createTemplate(data)),
  enableTemplate: (name: string, version: number, enabled: boolean) => via(() => costRequest<PromptTemplate>('PATCH', versioned(name, version), { enabled }), m => m.enableTemplate(name, version, enabled)),
  release: (name: string, data: ReleaseInput) => via(() => costRequest<PromptReleaseView>('PUT', `${named(name)}/release`, data), m => m.release(name, data)),
  diff: (name: string, from: number, to: number) => via(() => get<PromptDiff>(`${named(name)}/diff${costQuery({ from, to })}`), m => m.diff(name, from, to)),
  previewTemplate: (data: { name: string; version: number; sessionId?: string; vars: Record<string, string | number | boolean> }) => via(() => costRequest<{ rendered: string }>('POST', `${templates}/preview`, data), m => m.previewTemplate(data)),
  bindings: (scope?: BindingScope, id?: string) => via(() => get<PromptBinding[]>(`/prompt-bindings${costQuery({ scope, id })}`), m => m.bindings(scope, id)),
  bind: (scope: BindingScope, id: string, data: BindingInput) => via(() => costRequest<PromptBinding>('PUT', binding(scope, id), data), m => m.bind(scope, id, data)),
  unbind: (scope: BindingScope, id: string) => via(() => costRequest<{ ok: boolean; deleted: string }>('DELETE', binding(scope, id)), m => m.unbind(scope, id)),
  traces: (data: TraceQuery = {}) => via(() => get<TraceList>(`/traces${costQuery(data)}`), m => m.traces(data)),
  trace: (id: string) => via(() => get<TraceDetail>(`/traces/${e(id)}`), m => m.trace(id)),
  attempt: (id: string) => via(() => get<LlmAttempt>(`/attempts/${e(id)}`), m => m.attempt(id)),
  providerHealth: () => via(() => get<ProviderHealth[]>('/provider-health'), m => m.providerHealth()),
  recoverProvider: (id: string) => via(() => costRequest<ProviderHealth>('POST', `/provider-health/${e(id)}/recover`), m => m.recoverProvider(id)),
  maintenance: (kind: 'purge' | 'recover') => via(() => costRequest<{ traces: number; inflight: number; health: number }>('POST', `/maintenance/${kind}`), m => m.maintenance(kind)),
};
