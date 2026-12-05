import { mock } from './mock';
import { demoRequested } from './mock-data';
import { readSse } from './sse';
import type { PluginBundle, PluginImportReport,
  AppSettings, ApprovalAuditEvent, ApprovalAuditPage, ApprovalAuditRollup, ApprovalInputDecision, ApprovalRequest, ApprovalResult, BlockDetails, CancelResult,
  ChatBody, ChatEvent, CompactInput, CompactResult, ContextBlock, ContextResult, ContextStatus,
  DecompressResult, Deleted, DiscoverModelsInput, DiscoverModelsResult, DiscoveredModel, ExportFormat, InboxBatchResult, InboxCall, InboxResponse,
  Health, MemoryHit, MemoryInput, MemoryItem, Message,
  McpServerInput, McpServerStatus, McpToolSpec, MessageDeletion, MessageHit, Meta, ModelRow,
  NetworkProbe, NetworkStatus,
  InstallOrderResult, MarketHealth, MarketIndex, MarketInstallResult, MarketPlan, MarketRepoList, MarketUpgradeReport, ScheduledCheckReport, UpgradePlan, UpgradePlanApplyReport, PageActionCancelResult, PendingPageActions, Persona, PersonaInput, PluginConfigDiff, PluginConfigHistory, PluginConfigRollback, PluginConfigSaved, PluginConfigVersionView, PluginConfigView, PluginCommandInfo, PluginCommandsView, PluginGrantEvents, PluginGrantList, PluginGrantResult, PluginGrants, PluginGraph, PluginLogCleared, PluginLogCounts, PluginLogLevelCounts, PluginLogList, PluginLogOptions, PluginLogPage, PluginLogSessionsView, PluginLogTally, AggregateLogEntry, AggregateLogOptions, AggregateLogPage, LogExportFormat, PluginHookCallsView, PluginHookTryInput, PluginHookTryResult, PluginInfo, PluginLintReport, PluginPageActionConfirmResult, PluginPageActionResponse, PluginPageActionResult, PluginPagesView, PluginStatsHistory, PluginStatsList, PluginStatsReset, HookCallList, HookCallCleared,
  Provider, ProviderKind,
  AgentPreset, PresetApplied, PresetDownload, PresetImportOptions, PresetPreview, PresetImport, PresetImported, PresetInput, PresetList, PresetSaved, PresetUndo,
  ProviderInput, ProviderTestResult, Session, SessionInput, SessionStats,
  SkillDeleted, SkillDetail, SkillDraftDeleted, SkillDraftDetail, SkillDraftInput, SkillDraftListResult, SkillDraftPromoteResult, SkillDraftSummary,
  DraftBucket, DraftPurgeReport,
  SkillIndexStats, SkillListResult, SkillSaveInput, SkillSaveResult, SkillSearchResult, SkillToggleResult,
  SkillUsageOptions, SkillUsageSummary,
  SessionSchedule, NewSessionSchedule, SessionSchedulePatch, ScheduleRunsPage, ScheduleRescue,
  RecoveryAttemptsPage, ScheduleInsights,
  StatsReport, ToolCallInput,
  ToolCallResult, ToolLog, ToolSpec, TurnFinished, UploadedFile,
} from './types';
import type { ConflictApplyResult, ConflictResolution } from './types.collab';

const base = '/api';
const explicitMock = import.meta.env.VITE_MOCK === '1' || demoRequested;
type Mode = 'mock' | 'live';
let probe: Promise<Mode> | undefined;
const segment = encodeURIComponent;
const sessionRoute = (id: string) => `/sessions/${segment(id)}`;
const presetRoute = (id: string) => `/presets/${segment(id)}`;
const query = (params: Record<string, string | number | boolean | undefined>) => {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) if (value !== undefined) search.set(key, String(value));
  return search.size ? `?${search}` : '';
};

export class ApiError extends Error {
  constructor(readonly status: number, message: string, readonly code?: string, readonly detail?: string | null) {
    super(message);
    this.name = 'ApiError';
  }
}

export class TurnInterruptedError extends Error {
  constructor() {
    super('SSE 已关闭，但未收到 turnFinished；已持久化的消息可刷新查看');
    this.name = 'TurnInterruptedError';
  }
}

function readToken() {
  try { return localStorage.getItem('lumen_token')?.trim(); } catch { return undefined; }
}

async function request(method: string, route: string, data?: unknown, signal?: AbortSignal, accept = 'application/json', contentType = 'application/json') {
  const headers = new Headers({ Accept: accept });
  const token = readToken();
  if (token) headers.set('Authorization', `Bearer ${token}`);
  let body: BodyInit | undefined;
  if (data instanceof FormData) body = data;
  else if (data !== undefined) {
    headers.set('Content-Type', contentType);
    body = contentType === 'text/plain' && typeof data === 'string' ? data : JSON.stringify(data);
  }
  const response = await fetch(`${base}${route}`, { method, headers, body, signal });
  if (response.ok) return response;

  const raw = (await response.text()).trim();
  let message = raw && !/^\s*</.test(raw) ? raw.slice(0, 1200) : `请求失败（HTTP ${response.status}）`;
  let code: string | undefined;
  let detail: string | null | undefined;
  if (response.headers.get('content-type')?.includes('application/json')) {
    try {
      const parsed = JSON.parse(raw) as { error?: unknown; code?: unknown; detail?: unknown } | null;
      if (typeof parsed?.error === 'string') message = parsed.error;
      if (typeof parsed?.code === 'string') code = parsed.code;
      if (typeof parsed?.detail === 'string' || parsed?.detail === null) detail = parsed.detail;
    } catch { /* Keep the extractor/proxy error body. */ }
  }
  throw new ApiError(response.status, message, code, detail);
}

async function json<T>(method: string, route: string, data?: unknown, signal?: AbortSignal): Promise<T> {
  const result = await request(method, route, data, signal);
  if (!result.headers.get('content-type')?.includes('application/json')) throw new Error('API 未返回 JSON');
  return result.json() as Promise<T>;
}
export const get = <T,>(route: string, signal?: AbortSignal) => json<T>('GET', route, undefined, signal);
export const post = <T,>(route: string, body?: unknown) => json<T>('POST', route, body);
export const patch = <T,>(route: string, body: unknown) => json<T>('PATCH', route, body);
export const del = <T,>(route: string) => json<T>('DELETE', route);
export const put = <T,>(route: string, body: unknown) => json<T>('PUT', route, body);

/**
 * 裁决一条插件状态冲突（协作页的「保留本机 / 用对方」）。
 *
 * 与 `POST /sync/conflicts/{id}/resolve` 的区别：`remote` 会把包里那份配置与启用状态
 * 真的写回本机（密钥占位 `••••` 不会写），`local` 只把冲突标成已处理、本机值不动。
 */
export const applySyncConflict = (id: string, resolution: ConflictResolution) =>
  post<ConflictApplyResult>(`/sync/conflicts/${segment(id)}/apply`, { resolution });

function getMode(): Promise<Mode> {
  if (explicitMock) return Promise.resolve('mock');
  // Decide once per load. Never reissue a mutation against the demo after a live request fails.
  return probe ??= get<Health>('/health', AbortSignal.timeout(3500)).then(
    () => 'live',
    error => error instanceof ApiError && error.status < 500 ? 'live' : 'mock',
  );
}
async function via<T>(live: () => Promise<T>, demo: () => T | Promise<T>): Promise<T> {
  return (await getMode()) === 'live' ? live() : demo();
}

async function stream(route: string, body: ChatBody, onEvent: (event: ChatEvent) => void, signal?: AbortSignal) {
  const response = await request('POST', route, body, signal, 'text/event-stream');
  if (!response.headers.get('content-type')?.startsWith('text/event-stream')) throw new Error('API 未返回 SSE 响应');
  let finished: TurnFinished | undefined;
  await readSse(response, data => {
    const event = JSON.parse(data) as ChatEvent;
    onEvent(event);
    if (event.type === 'turnFinished') { finished = event; return true; }
  });
  if (!finished) throw new TurnInterruptedError();
  return finished;
}

function providerPayload(input: ProviderInput): ProviderInput {
  const { apiKey, ...rest } = input;
  const key = apiKey?.trim();
  return key && !/^•{4,}/u.test(key) ? { ...rest, apiKey: key } : rest;
}

/** 拉列表时同样剔除脱敏密钥与空基址，避免把 `••••` 发到上游。 */
function discoverPayload(input: DiscoverModelsInput): DiscoverModelsInput {
  const key = input.apiKey?.trim();
  const baseUrl = input.baseUrl?.trim();
  return {
    ...(input.kind ? { kind: input.kind } : {}),
    ...(input.name?.trim() ? { name: input.name.trim() } : {}),
    ...(baseUrl ? { baseUrl } : {}),
    ...(key && !/^•{4,}/u.test(key) ? { apiKey: key } : {}),
  };
}

// Demo 模式没有后端可问，就地给一份与各协议风格一致的回放清单。
const demoCatalog: Record<ProviderKind, DiscoveredModel[]> = {
  open_ai: [
    { id: 'gpt-4.1', displayName: 'GPT-4.1', contextWindow: 1047576, maxOutput: 32768, ownedBy: 'openai' },
    { id: 'gpt-4.1-mini', displayName: 'GPT-4.1 mini', contextWindow: 1047576, maxOutput: 32768, ownedBy: 'openai' },
    { id: 'o3-mini', displayName: 'o3-mini', contextWindow: 200000, maxOutput: 100000, ownedBy: 'openai' },
  ],
  anthropic: [
    { id: 'claude-sonnet-4-5', displayName: 'Claude Sonnet 4.5', contextWindow: 200000, maxOutput: 64000, ownedBy: 'anthropic' },
    { id: 'claude-haiku-4-5', displayName: 'Claude Haiku 4.5', contextWindow: 200000, maxOutput: 64000, ownedBy: 'anthropic' },
  ],
  gemini: [
    { id: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro', contextWindow: 1048576, maxOutput: 65536, ownedBy: 'google' },
    { id: 'gemini-2.5-flash', displayName: 'Gemini 2.5 Flash', contextWindow: 1048576, maxOutput: 65536, ownedBy: 'google' },
  ],
  // MiniMax：对话走 OpenAI 兼容入口，图像/视频/语音/音乐是原生接口，靠 modality 区分槽位。
  minimax: [
    { id: 'MiniMax-M3.1-Flash', displayName: 'MiniMax M3.1 Flash', contextWindow: 1000000, maxOutput: 32768, ownedBy: 'minimax', modality: 'chat' },
    { id: 'MiniMax-H3-Image', displayName: 'MiniMax H3 Image', contextWindow: null, maxOutput: null, ownedBy: 'minimax', modality: 'image' },
    { id: 'MiniMax-H3', displayName: 'MiniMax H3 Video', contextWindow: null, maxOutput: null, ownedBy: 'minimax', modality: 'video' },
    { id: 'speech-2.8-hd', displayName: 'MiniMax Speech 2.8 HD', contextWindow: null, maxOutput: null, ownedBy: 'minimax', modality: 'audio' },
    { id: 'music-3.0', displayName: 'MiniMax Music 3.0', contextWindow: null, maxOutput: null, ownedBy: 'minimax', modality: 'music' },
  ],
  // Jev 没有模型清单接口，决策模型由用户手填（如 typesafe/jev-1.13）。
  jev: [],
  mock: [{ id: 'lumen-mock', displayName: 'Lumen Mock 1.0', contextWindow: 32768, maxOutput: 4096, ownedBy: 'lumen' }],
};
function demoDiscover(input: DiscoverModelsInput): DiscoverModelsResult {
  const models = demoCatalog[input.kind ?? 'open_ai'];
  return { providerId: null, count: models.length, models };
}

/**
 * 收件箱调用的两种形状归一：新契约直接是 `{method, path, body}`；
 * 旧调用点给的是 `"POST /api/..."` 字符串，第二个参数才是 body。
 */
function normalizeInboxCall(call: InboxCall | string, legacyBody: Record<string, unknown>): InboxCall {
  if (typeof call !== 'string') return call;
  const [first, second] = call.trim().split(/\s+/, 2);
  return second
    ? { method: first, path: second, body: legacyBody }
    : { method: 'POST', path: first, body: legacyBody };
}

/** 等级名次：demo 模式算「≥ 某级别」用，顺序与后端 `LogLevel::rank` 一致。 */
const LOG_RANK: Record<'debug' | 'info' | 'warn' | 'error', number> = { debug: 0, info: 1, warn: 2, error: 3 };

/** 后端 `PLUGIN_LOG_SEARCH_MAX`：搜索词按**字符**数截到 200，截断只回显不报错。 */
const LOG_SEARCH_MAX = 200;

/**
 * 与 SQLite `LIKE` 同一口径的大小写折叠：只折 ASCII 大写（`KV` → `kv`），
 * `Ä`/`İ`/中文原样。demo 态要照抄这一条，否则演示数据会搜出后端永远搜不到的行。
 */
function asciiFold(value: string): string {
  return value.replace(/[A-Z]/g, ch => ch.toLowerCase());
}

/**
 * demo 模式的搜索词归一：trim（空白等于不筛）→ 超 200 字符按字符截断（中文不会被切坏）→
 * 回显真正生效的词。`needle` 已折叠，空串表示不过滤。
 */
function demoLogSearch(raw?: string): { needle: string; search: string | null; searchTruncated: boolean } {
  const trimmed = raw?.trim() ?? '';
  if (!trimmed) return { needle: '', search: null, searchTruncated: false };
  const chars = Array.from(trimmed);
  const truncated = chars.length > LOG_SEARCH_MAX;
  const search = truncated ? chars.slice(0, LOG_SEARCH_MAX).join('') : trimmed;
  return { needle: asciiFold(search), search, searchTruncated: truncated };
}

/**
 * demo 模式的聚合页：把每个演示插件的日志拼起来，再按与后端**同一套口径**筛选、
 * 排序、分页——演示数据小，直接在内存里做比在 mock 里造四个新接口划算。
 *
 * 三块数据的口径必须跟后端一致，否则演示态会「看起来像 bug」：
 * `levels` 不吃 `level` 也不吃 `search`（只吃时间窗与插件集合）、`plugins` 吃
 * `level` 与 `search`（和明细一样）但忽略游标与分页。
 */
function demoAggregatePage(options: AggregateLogOptions): AggregateLogPage {
  const search = demoLogSearch(options.search);
  const scoped = options.plugins?.length ? options.plugins : mock.plugins().map(plugin => plugin.id);
  const rows: AggregateLogEntry[] = [];
  for (const id of scoped) {
    try {
      rows.push(...mock.pluginLogs(id, 500, undefined, options.since).entries);
    } catch {
      // 演示数据里没有这个插件（例如刚卸载）：按「没有日志」处理，和后端一样不报 404。
    }
  }
  const until = options.until;
  const windowed = until ? rows.filter(entry => entry.at <= until) : rows;
  // 搜索先过一遍：`levels` 仍按 `windowed` 数（不吃搜索词），明细与 tally 用 `within`。
  const within = search.needle
    ? windowed.filter(entry => asciiFold(entry.message).includes(search.needle))
    : windowed;
  const threshold = options.level ? LOG_RANK[options.level] : 0;
  const matched = within.filter(entry => LOG_RANK[entry.level] >= threshold);
  // `(at, id)` 全序，新的在前——和 SQL 里的 `ORDER BY at DESC, id DESC` 同一个键。
  const sorted = [...matched].sort((left, right) => (left.at === right.at
    ? (left.id < right.id ? 1 : -1)
    : (left.at < right.at ? 1 : -1)));
  const cursor = options.beforeId ? matched.find(entry => entry.id === options.beforeId) : undefined;
  const after = cursor
    ? sorted.filter(entry => entry.at < cursor.at || (entry.at === cursor.at && entry.id < cursor.id))
    : sorted;
  const limit = Math.max(1, Math.min(500, Math.trunc(options.limit ?? 200) || 200));
  const levels: PluginLogLevelCounts = { debug: 0, info: 0, warn: 0, error: 0 };
  for (const entry of windowed) levels[entry.level] += 1;
  const tally = new Map<string, PluginLogTally>();
  for (const entry of matched) {
    const row = tally.get(entry.pluginId) ?? { id: entry.pluginId, total: 0, warn: 0, error: 0 };
    row.total += 1;
    if (entry.level === 'warn') row.warn += 1;
    if (entry.level === 'error') row.error += 1;
    tally.set(entry.pluginId, row);
  }
  const plugins = [...tally.values()].sort((left, right) => right.error - left.error
    || right.warn - left.warn || right.total - left.total || left.id.localeCompare(right.id));
  return {
    items: after.slice(0, limit),
    levels,
    plugins,
    since: options.since ?? null,
    until: options.until ?? null,
    hasMore: after.length > limit,
    search: search.search,
    searchTruncated: search.searchTruncated,
  };
}

/**
 * demo 模式的补形：`mock.pluginLogs` 只会给「最近一页」，没有筛选与游标，
 * 这里把它的旧形状补成 `PluginLogPage`（含 `search` 过滤），页面与报告只认一种形状。
 *
 * `levels` 不吃 `search`（理由同后端：跟着搜索词跳的计数会让人以为筛选坏了），
 * 明细与 `total` 吃；`levels` 只能按这一页的可见行数出来——演示数据本来就那么多行，
 * 真实数据走 HTTP，`levels` 是后端的全量计数。
 */
function demoLogPage(view: PluginLogList, search?: string): PluginLogPage {
  const levels: PluginLogLevelCounts = { debug: 0, info: 0, warn: 0, error: 0 };
  for (const entry of view.entries) levels[entry.level] += 1;
  const normalized = demoLogSearch(search);
  const items = normalized.needle
    ? view.entries.filter(entry => asciiFold(entry.message).includes(normalized.needle))
    : view.entries;
  return {
    ...view,
    entries: items,
    items,
    total: items.length,
    levels,
    since: null,
    until: null,
    hasMore: false,
    search: normalized.search,
    searchTruncated: normalized.searchTruncated,
  };
}

export const api = {
  mode: getMode,
  meta: () => via(() => get<Meta>('/meta'), mock.meta),
  sessions: (includeArchived = true) => via(() => get<Session[]>(`/sessions${query({ includeArchived })}`), () => mock.sessions(includeArchived)),
  session: (id: string) => via(() => get<Session>(sessionRoute(id)), () => mock.session(id)),
  createSession: (input: SessionInput = {}) => via(() => post<Session>('/sessions', input), () => mock.createSession(input)),
  updateSession: (id: string, input: SessionInput) => via(() => patch<Session>(sessionRoute(id), input), () => mock.updateSession(id, input)),
  deleteSession: (id: string) => via(() => del<Deleted>(sessionRoute(id)), () => mock.deleteSession(id)),
  forkSession: (id: string, uptoSeq?: number) => via(() => post<Session>(`${sessionRoute(id)}/fork`, { uptoSeq }), () => mock.forkSession(id, uptoSeq)),
  search: (q: string) => via(() => get<MessageHit[]>(`/search${query({ q })}`), () => mock.search(q)),
  exportSession: (id: string, format: ExportFormat) => via(async () => {
    const response = await request('GET', `${sessionRoute(id)}/export${query({ format })}`, undefined, undefined, format === 'json' ? 'application/json' : 'text/markdown');
    return response.blob();
  }, () => mock.exportSession(id, format)),
  messages: (id: string, visibleOnly = true, signal?: AbortSignal) => via(() => get<Message[]>(`${sessionRoute(id)}/messages${query({ visibleOnly })}`, signal), () => mock.messages(id, visibleOnly)),
  send: (id: string, body: ChatBody, onEvent: (event: ChatEvent) => void, signal?: AbortSignal) => via(() => stream(`${sessionRoute(id)}/messages`, body, onEvent, signal), () => mock.stream(id, body, onEvent, signal)),
  regenerate: (id: string, body: ChatBody, onEvent: (event: ChatEvent) => void, signal?: AbortSignal) => via(() => stream(`${sessionRoute(id)}/regenerate`, body, onEvent, signal), () => mock.stream(id, body, onEvent, signal)),
  cancel: (id: string) => via(() => post<CancelResult>(`${sessionRoute(id)}/cancel`), () => mock.cancel(id)),
  deleteMessage: (id: string, messageId: string) => via(() => del<MessageDeletion>(`${sessionRoute(id)}/messages/${segment(messageId)}`), () => mock.deleteMessage(id, messageId)),
  uploadFile: (file: File) => via(() => { const form = new FormData(); form.append('file', file); return post<UploadedFile>('/files', form); }, () => mock.uploadFile(file)),
  downloadFile: (id: string) => via(async () => (await request('GET', `/files/${segment(id)}?download=true`, undefined, undefined, '*/*')).blob(), () => mock.downloadFile(id)),
  context: (id: string, signal?: AbortSignal) => via(() => get<ContextStatus>(`${sessionRoute(id)}/context`, signal), () => mock.context(id)),
  blocks: (id: string, activeOnly = true) => via(() => get<ContextBlock[]>(`${sessionRoute(id)}/blocks${query({ activeOnly })}`), () => mock.blocks(id, activeOnly)),
  block: (id: string) => via(() => get<BlockDetails>(`/blocks/${segment(id)}`), () => mock.block(id)),
  decompress: (id: string, blockRef: string) => via(() => post<DecompressResult>(`${sessionRoute(id)}/context/decompress`, { blockRef }), () => mock.decompress(id, blockRef)),
  compact: (id: string, input: CompactInput = {}) => via(() => post<CompactResult>(`${sessionRoute(id)}/compact`, input), () => mock.compact(id, input)),
  searchContext: (id: string, q: string) => via(() => get<ContextResult>(`${sessionRoute(id)}/context/search${query({ q })}`), () => mock.searchContext(id, q)),
  systemPrompt: (id: string) => via(() => get<{ prompt: string }>(`${sessionRoute(id)}/system-prompt`), () => mock.systemPrompt(id)),
  mcpServers: (signal?: AbortSignal) => get<McpServerStatus[]>('/mcp/servers', signal),
  createMcpServer: (input: McpServerInput) => post<McpServerStatus>('/mcp/servers', input),
  deleteMcpServer: async (name: string) => { await request('DELETE', `/mcp/servers/${segment(name)}`); },
  reloadMcpServer: (name: string) => post<McpServerStatus>(`/mcp/servers/${segment(name)}/reload`),
  mcpServerTools: (name: string) => get<McpToolSpec[]>(`/mcp/servers/${segment(name)}/tools`),
  mcpConfig: async () => (await request('GET', '/mcp/config')).text(),
  replaceMcpConfig: async (text: string): Promise<McpServerStatus[]> => {
    const result = await request('PUT', '/mcp/config', text, undefined, 'application/json', 'text/plain');
    if (!result.headers.get('content-type')?.includes('application/json')) throw new Error('API 未返回 JSON');
    return result.json();
  },
  tools: () => via(() => get<ToolSpec[]>('/tools'), mock.tools),
  callTool: (name: string, input: ToolCallInput) => via(() => post<ToolCallResult>(`/tools/${segment(name)}/call`, input), () => mock.callTool(name, input)),
  toolLogs: (id: string) => via(() => get<ToolLog[]>(`${sessionRoute(id)}/tool-calls`), () => mock.toolLogs(id)),
  stats: (days: number, signal?: AbortSignal) => via(() => get<StatsReport>(`/stats${query({ days })}`, signal), () => mock.stats(days)),
  sessionStats: (id: string, days = 7, signal?: AbortSignal) => via(() => get<SessionStats>(`${sessionRoute(id)}/stats${query({ days })}`, signal), () => mock.sessionStats(id, days)),
  memories: () => via(() => get<MemoryItem[]>('/memory'), mock.memories),
  createMemory: (input: MemoryInput) => via(() => post<MemoryItem>('/memory', input), () => mock.createMemory(input)),
  updateMemory: (id: string, input: MemoryInput) => via(() => patch<MemoryItem>(`/memory/${segment(id)}`, input), () => mock.updateMemory(id, input)),
  deleteMemory: (id: string) => via(() => del<Deleted>(`/memory/${segment(id)}`), () => mock.deleteMemory(id)),
  searchMemory: (q: string, sessionId?: string) => via(() => get<MemoryHit[]>(`/memory/search${query({ q, sessionId })}`), () => mock.searchMemory(q, sessionId)),
  providers: () => via(() => get<Provider[]>('/providers'), mock.providers),
  createProvider: (input: ProviderInput) => via(() => post<Provider>('/providers', providerPayload(input)), () => mock.createProvider(providerPayload(input))),
  updateProvider: (id: string, input: ProviderInput) => via(() => patch<Provider>(`/providers/${segment(id)}`, providerPayload(input)), () => mock.updateProvider(id, providerPayload(input))),
  deleteProvider: (id: string) => via(() => del<Deleted>(`/providers/${segment(id)}`), () => mock.deleteProvider(id)),
  testProvider: (id: string) => via(() => post<ProviderTestResult>(`/providers/${segment(id)}/test`), () => mock.testProvider(id)),
  /** 用库里已保存的配置拉远程模型列表，`input` 可临时覆盖密钥/基址。 */
  discoverProviderModels: (id: string, input: DiscoverModelsInput = {}) => via(
    () => post<DiscoverModelsResult>(`/providers/${segment(id)}/discover-models`, discoverPayload(input)),
    () => demoDiscover(input),
  ),
  /** 不落库：新建提供商时先用表单值看一份可用模型。 */
  discoverModels: (input: DiscoverModelsInput) => via(
    () => post<DiscoverModelsResult>('/providers/discover-models', discoverPayload(input)),
    () => demoDiscover(input),
  ),
  models: () => via(() => get<ModelRow[]>('/models'), mock.models),
  personas: () => via(() => get<Persona[]>('/personas'), mock.personas),
  createPersona: (input: PersonaInput) => via(() => post<Persona>('/personas', input), () => mock.createPersona(input)),
  updatePersona: (id: string, input: PersonaInput) => via(() => patch<Persona>(`/personas/${segment(id)}`, input), () => mock.updatePersona(id, input)),
  deletePersona: (id: string) => via(() => del<Deleted>(`/personas/${segment(id)}`), () => mock.deletePersona(id)),
  setDefaultPersona: (id: string) => via(() => post<{ ok: boolean; defaultPersonaId: string }>(`/personas/${segment(id)}/default`), () => mock.setDefaultPersona(id)),
  /** 会话预设：可复用的会话起点（人格 + 模型 + 工具白名单 + 提示词模板 + 工作区）。 */
  presets: () => via(() => get<PresetList>('/presets'), mock.presets),
  preset: (id: string) => via(() => get<AgentPreset>(presetRoute(id)), () => mock.preset(id)),
  createPreset: (input: PresetInput) => via(() => post<PresetSaved>('/presets', input), () => mock.createPreset(input)),
  updatePreset: (id: string, input: PresetInput) => via(() => patch<PresetSaved>(presetRoute(id), input), () => mock.updatePreset(id, input)),
  deletePreset: (id: string) => via(() => del<Deleted>(presetRoute(id)), () => mock.deletePreset(id)),
  /**
   * 只算差异、不落库：弹窗拿它渲染 `before → after`，用户点「确认套用」才走 `applyPreset`
   * （`POST /api/sessions/{id}/preset`）。失败时弹窗内显示错误，不写会话。
   */
  previewPreset: (sessionId: string, presetId: string) => via(
    () => get<PresetPreview>(`${sessionRoute(sessionId)}/preset/${segment(presetId)}/preview`),
    () => mock.previewPreset(sessionId, presetId),
  ),
  applyPreset: (sessionId: string, presetId: string) => via(
    () => post<PresetApplied>(`${sessionRoute(sessionId)}/preset`, { presetId }),
    () => mock.applyPreset(sessionId, presetId),
  ),
  /**
   * 撤销上次套用：只回退一步（`meta.presetUndo` 记的是最近那次套用前的快照）。
   * 套用之后手改过同一批字段会被后端判冲突（409），前端如实顯示原文。
   */
  undoPreset: (sessionId: string) => via(
    () => post<PresetUndo>(`${sessionRoute(sessionId)}/preset/undo`),
    () => mock.undoPreset(sessionId),
  ),
  /** 复制：后端生成「原名 副本」「原名 副本 2」…，前端只把新行插进列表。 */
  duplicatePreset: (id: string) => via(
    () => post<PresetSaved>(`${presetRoute(id)}/duplicate`),
    () => mock.duplicatePreset(id),
  ),
  /**
   * 导出：走 `GET /api/presets/{id}/export`，文件名优先取 `content-disposition`
   * （拿不到就返回空串，调用方自己拼 `lumen-preset-<name>.json`）。
   * `withSkills` 时拼 `?withSkills=1`：响应升级成 `lumen-preset/2`，多带各技能正文。
   */
  exportPreset: (id: string, options: { withSkills?: boolean } = {}) => via(async (): Promise<PresetDownload> => {
    const response = await request('GET', `${presetRoute(id)}/export${query({ withSkills: options.withSkills ? 1 : undefined })}`);
    const disposition = response.headers.get('content-disposition') ?? '';
    const matched = /filename\*?=(?:UTF-8'')?"?([^";]+)"?/i.exec(disposition);
    const blob = await response.blob();
    return { blob, filename: matched ? decodeURIComponent(matched[1].trim()) : '' };
  }, () => mock.exportPreset(id, options)),
  /**
   * 导入：把导出文件的 JSON 原样回灌；`renameOnConflict` 为假时后端会对重名回 409。
   * `/2` 文件带 `skills` 正文，技能重名按 `skillConflict` 处理（缺省交给后端 rename）。
   */
  importPreset: (payload: PresetImport, options: PresetImportOptions = {}) => via(
    () => post<PresetImported>('/presets/import', {
      format: payload.format || (payload.skills?.length ? 'lumen-preset/2' : 'lumen-preset/1'),
      preset: payload.preset,
      // 技能正文原样回灌；没有就别发空键（老后端不认也无所谓，但契约里它是可选的）。
      ...(payload.skills?.length ? { skills: payload.skills } : {}),
      // 只有真要改名的场景才带这个字段：契约里它是可选的 `true`，缺省仍是 409。
      ...(options.renameOnConflict ? { renameOnConflict: true } : {}),
      ...(options.skillConflict ? { skillConflict: options.skillConflict } : {}),
    }),
    () => mock.importPreset(payload, options),
  ),
  settings: () => via(() => get<AppSettings>('/settings'), mock.settings),
  updateSettings: (input: Partial<AppSettings>) => via(() => patch<AppSettings>('/settings', input), () => mock.updateSettings(input)),
  network: () => via(() => get<NetworkStatus>('/network'), mock.network),
  testNetwork: (url?: string) => via<NetworkProbe>(
    () => post<NetworkProbe>('/network/test', url ? { url } : {}),
    () => mock.testNetwork(url),
  ),
  commands: () => via(() => get<PluginCommandsView>('/commands'), mock.commands),
  plugins: () => via(() => get<PluginInfo[]>('/plugins'), mock.plugins),
  plugin: (id: string) => via(() => get<PluginInfo>(`/plugins/${segment(id)}`), () => mock.plugin(id)),
  installPlugin: (path: string) => via(() => post<PluginInfo>('/plugins/install', { path }), () => mock.installPlugin(path)),
  scanPlugins: () => via(() => post<PluginInfo[]>('/plugins/scan'), mock.plugins),
  reloadPlugins: () => via(() => post<PluginInfo[]>('/plugins/reload'), mock.plugins),
  enablePlugin: (id: string, enabled: boolean) => via(() => post<PluginInfo>(`/plugins/${segment(id)}/enabled`, { enabled }), () => mock.enablePlugin(id, enabled)),
  deletePlugin: (id: string) => via(() => del<Deleted>(`/plugins/${segment(id)}`), () => mock.deletePlugin(id)),
  marketIndex: (repo: string) => via(() => get<MarketIndex>(`/plugins/market?repo=${encodeURIComponent(repo)}`), () => mock.marketIndex(repo)),
  /** 收藏的插件源 + 每个源的实时可达性；坏源只带错误，不影响整份列表。 */
  marketRepos: () => via(() => get<MarketRepoList>('/plugins/market/repos'), mock.marketRepos),
  /** 一次巡检所有收藏源：可达性 + 签名档位 + 索引新鲜度；summary 由服务端汇总。 */
  marketHealth: () => via(() => get<MarketHealth>('/plugins/market/health'), mock.marketHealth),
  /** `withDependencies` 为 true 时后端会先算计划，把缺的依赖按顺序一起装。 */
  marketInstall: (repo: string, id: string, upgrade = false, withDependencies = false) => via(
    () => post<MarketInstallResult>('/plugins/market/install', { repo, id, upgrade, withDependencies }),
    () => mock.marketInstall(repo, id, upgrade, withDependencies),
  ),
  /** 带依赖安装的预演：会装谁、谁已满足、谁挡住（挡路也返回 200，原因在 blocked 里）。 */
  marketPlan: (repo: string, id: string) => via(
    () => get<MarketPlan>(`/plugins/market/plan?repo=${encodeURIComponent(repo)}&id=${encodeURIComponent(id)}`),
    () => mock.marketPlan(repo, id),
  ),
  /** 一键升级：只升「本机装了且仓库版本更高」的条目，单个失败不中断；`dryRun` 只算不装。 */
  marketUpgradeAll: (repo: string, dryRun = false, allowHashMismatch = false) => via(
    () => post<MarketUpgradeReport>('/plugins/market/upgrade-all', { repo, dryRun, allowHashMismatch }),
    () => mock.marketUpgradeAll(repo, dryRun),
  ),
  /** 按策略算一份升级计划：只出建议，不装任何东西（`action` = upgrade / skip / blocked）。 */
  marketUpgradePlan: (repo?: string) => via(
    () => get<UpgradePlan>(`/plugins/market/upgrade-plan${repo?.trim() ? `?repo=${encodeURIComponent(repo.trim())}` : ''}`),
    () => mock.marketUpgradePlan(repo),
  ),
  /**
   * 上次定期检查的结果：只读进程内快照（不会触发新检查、不装任何东西）。
   * 离线下没有后台任务在跑，回一个「关闭且从未检查」的空视图，界面据此显示未开启。
   */
  marketUpgradePlanLast: () => via(
    () => get<ScheduledCheckReport>('/plugins/market/upgrade-plan/last'),
    () => ({ enabled: false, everyHours: 0, checkedAt: null, nextCheckAt: null, sources: [], summary: { upgradable: 0, blocked: 0, sources: 0 } }),
  ),
  /** 执行策略计划：只装计划里 `upgrade` 的条目，按依赖序、单个失败不中断；`dryRun` 只算不装。 */
  marketUpgradePlanApply: (repo: string, dryRun = false) => via(
    () => post<UpgradePlanApplyReport>('/plugins/market/upgrade-plan/apply', { repo, dryRun }),
    () => mock.marketUpgradePlanApply(repo, dryRun),
  ),
  /** 预览安装顺序：不传 repo 就看本机这批已装插件怎么排。 */
  installOrder: (repo?: string) => via(
    () => post<InstallOrderResult>('/plugins/install-order', repo?.trim() ? { repo: repo.trim() } : {}),
    () => mock.installOrder(),
  ),
  /** 依赖图：节点 / 边 / 拓扑序 / 环 / 缺依赖，插件页的「依赖关系」卡片只吃这一份。 */
  pluginGraph: () => via(() => get<PluginGraph>('/plugins/graph'), () => mock.pluginGraph()),
  /** 能力授权：一次拿全部插件的 declared / granted / pending（列表按 `pending` 标「待授权」）。 */
  pluginGrants: () => via(() => get<PluginGrantList>('/plugins/grants'), mock.pluginGrants),
  pluginGrant: (id: string) => via(() => get<PluginGrants>(`/plugins/${segment(id)}/grants`), () => mock.pluginGrant(id)),
  /** 授予/撤销一项能力：后端会就地重载该插件，返回它的新状态与授权视图。 */
  setPluginGrant: (id: string, capability: string, grant: boolean) => via(
    () => post<PluginGrantResult>(`/plugins/${segment(id)}/grants`, { capability, grant }),
    () => mock.setPluginGrant(id, capability, grant),
  ),
  /** 最近 50 条授予/撤销事件（`auto` 是常规能力首次落库，不是你点的）。 */
  pluginGrantEvents: (id: string) => via(() => get<PluginGrantEvents>(`/plugins/${segment(id)}/grants/events`), () => mock.pluginGrantEvents(id)),
  /**
   * 插件日志：新的在前，`limit` 只影响 entries（后端夹到 1–500），`total` 是当前筛选下的总量。
   * 传 `sessionId` 只看那一轮会话写的行；传 `since`（RFC3339）只看该时间之后的日志；
   * 传 `search` 按**消息内容**做子串匹配（大小写不敏感、`%`/`_` 按字面、超 200 字截断）。
   * 空串/不传都等于不筛；`levels` 不吃 `search`，响应回显归一后的 `search` 与 `searchTruncated`。
   */
  pluginLogs: (id: string, limit = 200, options: PluginLogOptions = {}) => via(
    () => get<PluginLogPage>(`/plugins/${segment(id)}/logs?limit=${Math.trunc(limit)}${
      options.sessionId ? `&sessionId=${encodeURIComponent(options.sessionId)}` : ''}${
      options.level ? `&level=${encodeURIComponent(options.level)}` : ''}${
      options.since ? `&since=${encodeURIComponent(options.since)}` : ''}${
      options.until ? `&until=${encodeURIComponent(options.until)}` : ''}${
      options.beforeId ? `&beforeId=${encodeURIComponent(options.beforeId)}` : ''}${
      options.search ? `&search=${encodeURIComponent(options.search)}` : ''}`),
    () => demoLogPage(mock.pluginLogs(id, limit, options.sessionId, options.since), options.search),
  ),
  /**
   * 跨插件日志：一个页面看全部插件的 warn/error，不用逐个插件点开。
   *
   * 三块数据的口径不同（见 [`AggregateLogPage`]）：`items` 是这一页明细，`levels` 是
   * 时间窗内、**不受 `level`/`search` 影响**的四级计数，`plugins` 是当前筛选下每插件的
   * `{total, warn, error}`（吃 `level`/`search`，忽略游标与分页）。`plugins` 为空数组等于
   * 「全部插件」。`search` 与单插件版同一套口径。
   */
  aggregateLogs: (options: AggregateLogOptions = {}) => via(
    () => get<AggregateLogPage>(`/plugins/logs${query({
      level: options.level,
      since: options.since,
      until: options.until,
      // 空集合不拼参数：后端把「没这一项」和「空串」都当成不筛。
      plugin: options.plugins?.length ? options.plugins.join(',') : undefined,
      beforeId: options.beforeId,
      limit: options.limit,
      search: options.search,
    })}`),
    () => demoAggregatePage(options),
  ),
  /** 清空该插件的日志；删了不补写，所以界面上要二次确认。 */
  clearPluginLogs: (id: string) => via(() => del<PluginLogCleared>(`/plugins/${segment(id)}/logs`), () => mock.clearPluginLogs(id)),
  /**
   * 按会话汇总该插件的日志：`sessions` 最多 20 个、最近活跃的在前，`orphan` 是
   * 未归属回合的全量计数（不占 20 个名额）。`since` 同时收窄两组。
   * 会话下拉与「只看异常」用它，不用再翻一遍明细。
   */
  pluginLogSessions: (id: string, since?: string) => via(
    () => get<PluginLogSessionsView>(`/plugins/${segment(id)}/logs/sessions${
      since ? `?since=${encodeURIComponent(since)}` : ''}`),
    () => mock.pluginLogSessions(id, since),
  ),
  /** 一次拿到全部插件的日志条数（列表卡上的小徽标用）；`since` 只数该时间之后的日志。 */
  pluginLogCounts: (since?: string) => via(
    () => get<PluginLogCounts>(`/plugins/log-counts${since ? `?since=${encodeURIComponent(since)}` : ''}`),
    () => mock.pluginLogCounts(since),
  ),
  /** 全部插件的运行时台账：只含这个进程里跑过的，重启清零。 */
  pluginStats: () => via(() => get<PluginStatsList>('/plugins/stats'), () => mock.pluginStats()),
  /** 清空一个插件的台账（不影响它的日志）；后端幂等，本来没记录也返回 ok。 */
  resetPluginStats: (id: string) => via(
    () => post<PluginStatsReset>(`/plugins/${segment(id)}/stats/reset`, {}),
    () => mock.resetPluginStats(id),
  ),
  /** 台账按天历史：`days` 默认两周，后端夹在 1..90；`plugin` 省略表示全部。 */
  pluginStatsHistory: (days = 14, plugin?: string) => via(
    () => get<PluginStatsHistory>(`/plugins/stats/history${query({ days, plugin })}`),
    () => mock.pluginStatsHistory(days, plugin),
  ),
  /** 单个插件的按天历史：路径里的 id 生效。 */
  pluginStatsHistoryOf: (id: string, days = 14) => via(
    () => get<PluginStatsHistory>(`/plugins/${segment(id)}/stats/history${query({ days })}`),
    () => mock.pluginStatsHistory(days, id),
  ),
  /**
   * 最近 N 次钩子回调的逐条证据（新的在前）；`point` 省略 = 全部钩子点。
   *
   * 只返回形状：交出去的顶层键名与字节数，不含载荷内容——载荷里有用户文本与工具参数。
   * 数据只在宿主进程内存里（环形缓冲 500 条），重启清零。
   */
  hookLog: (id: string, point?: string, limit = 50) => via(
    () => get<HookCallList>(`/plugins/${segment(id)}/hook-log?limit=${Math.trunc(limit)}${point ? `&point=${encodeURIComponent(point)}` : ''}`),
    () => mock.hookLog(id, point, limit),
  ),
  /** 清空一个插件的钩子记录；幂等，本来没有记录也回 `cleared: 0`。 */
  clearHookLog: (id: string) => via(
    () => del<HookCallCleared>(`/plugins/${segment(id)}/hook-log`),
    () => mock.clearHookLog(id),
  ),
  exportPlugins: (secrets = false) => via(() => get<PluginBundle>(`/plugins/export${secrets ? '?secrets=true' : ''}`), () => mock.exportPlugins(secrets)),
  importPlugins: (bundle: PluginBundle, dryRun = false) => via(() => post<PluginImportReport>('/plugins/import', { bundle, dryRun }), () => mock.importPlugins(bundle, dryRun)),
  pluginPages: (id: string) => via(() => get<PluginPagesView>(`/plugins/${segment(id)}/pages`), () => mock.pluginPages(id)),
  /**
   * 让插件页面执行一个动作。
   *
   * 只读工具直接返回结果；非只读工具回 HTTP 202 + `needsApproval`，工具**没有执行**。
   * 确认权在宿主界面：`PluginPage.tsx` 渲染确认层，再调 `pluginPageActionConfirm`。
   * 未声明或越界的动作是 400（`Error` 抛出），工具自己失败则是 200 + `isError`。
   */
  pluginPageAction: (id: string, page: string, tool: string, args?: Record<string, unknown>, sessionId?: string) => via(
    () => post<PluginPageActionResponse>(
      `/plugins/${segment(id)}/pages/${segment(page)}/actions/${segment(tool)}`,
      { args: args ?? {}, sessionId },
    ),
    () => mock.pluginPageAction(id, page, tool, args, sessionId),
  ),
  /**
   * 确认或取消一个待执行的页面动作。
   *
   * 令牌一次性：允许、取消、过期、归属不匹配都会消耗掉它。`approve=false` 回
   * `{ok:false,cancelled:true}`；过期是 410，重放/错配是 400。
   */
  pluginPageActionConfirm: (id: string, page: string, tool: string, approvalId: string, approve: boolean) => via(
    () => post<PluginPageActionConfirmResult>(
      `/plugins/${segment(id)}/pages/${segment(page)}/actions/${segment(tool)}/confirm`,
      { approvalId, approve },
    ),
    () => mock.pluginPageActionConfirm(id, page, tool, approvalId, approve),
  ),
  /**
   * 宿主侧账本：所有还挂着的待确认页面动作。
   *
   * iframe 里那台页面看不到这份数据——它只知道「自己发了个动作、在等结果」。列表归宿主，
   * 所以撤销也只能在宿主这边做。`items` 最老的在前，过期项仍留在里面（`remainingMs` 为 0）。
   */
  pendingPageActions: () => via(
    () => get<PendingPageActions>('/plugins/page-actions/pending'),
    () => mock.pendingPageActions(),
  ),
  /**
   * 撤回一条待确认动作：令牌当场作废，审计落一条 `deny`。
   *
   * 不存在/已处理是 404，过期是 410——两种都说明这条号已经没用了，界面应该刷新列表。
   * `note` 会接在审计文案后面，用来记「为什么撤」。
   */
  cancelPageAction: (id: string, note?: string) => via(
    () => post<PageActionCancelResult>(`/plugins/page-actions/${segment(id)}/cancel`, note ? { note } : {}),
    () => mock.cancelPageAction(id, note),
  ),
  pluginConfig: (id: string) => via(() => get<PluginConfigView>(`/plugins/${segment(id)}/config`), () => mock.pluginConfig(id)),
  savePluginConfig: (id: string, values: Record<string, unknown>) => via(() => put<PluginConfigSaved>(`/plugins/${segment(id)}/config`, { values }), () => mock.savePluginConfig(id, values)),
  pluginConfigHistory: (id: string) => via(() => get<PluginConfigHistory>(`/plugins/${segment(id)}/config/history`), () => mock.pluginConfigHistory(id)),
  pluginConfigVersion: (id: string, file: string) => via(() => get<PluginConfigVersionView>(`/plugins/${segment(id)}/config/history/${segment(file)}`), () => mock.pluginConfigVersion(id, file)),
  rollbackPluginConfig: (id: string, file: string) => via(() => post<PluginConfigRollback>(`/plugins/${segment(id)}/config/rollback`, { file }), () => mock.rollbackPluginConfig(id, file)),
  /** 一版与对照方（`current` 或另一份快照）的逐键差异；密钥只出现 ••••。 */
  pluginConfigDiff: (id: string, file: string, against = 'current') => via(
    () => get<PluginConfigDiff>(`/plugins/${segment(id)}/config/history/${segment(file)}/diff?against=${segment(against)}`),
    () => mock.pluginConfigDiff(id, file, against),
  ),
  validatePlugin: (dir: string) => via(() => post<PluginLintReport>('/plugins/validate', { dir }), () => mock.validatePlugin(dir)),
  /** 试跑一次钩子：三种取样方式互斥；都不给就用后端按钩子点构造的默认载荷。 */
  tryPluginHook: (id: string, point: string, input: PluginHookTryInput = {}) => {
    const body: Record<string, unknown> = {};
    if (input.payload !== undefined) body.payload = input.payload;
    if (input.fromSessionId) body.fromSessionId = input.fromSessionId;
    if (input.toolName) body.toolName = input.toolName;
    return via(
      () => post<PluginHookTryResult>(`/plugins/${segment(id)}/hooks/${segment(point)}/try`, body),
      () => mock.tryPluginHook(id, point, input),
    );
  },
  /** 会话里最近几次真实工具调用：试跑取样选择用（只读消息表）。 */
  pluginHookCalls: (sessionId: string, limit = 5) => via(
    () => get<PluginHookCallsView>(`/plugins/hook-calls?sessionId=${encodeURIComponent(sessionId)}&limit=${limit}`),
    () => mock.pluginHookCalls(sessionId, limit),
  ),
  /**
   * 待确认的工具审批（**旧函数名保留**，实现读收件箱）。
   *
   * 0.56.0 起旧的 `GET /api/approvals` 已删除，读待确认只剩
   * `GET /api/approvals/inbox?source=tool` 这一条路。
   * 返回形状仍是 `ApprovalRequest[]`——聊天页的审批弹窗（`useChat` / `App`）
   * 靠 `preview` 与 `arguments` 渲染，所以带 `include=request` 让工具项多一份
   * 原始请求；收件箱默认响应只有脱敏后的 `detail`。
   */
  approvals: () => via(
    async () => {
      const envelope = await get<InboxResponse>('/approvals/inbox?source=tool&include=request');
      return envelope.items.flatMap(item => (item.request ? [item.request] : []));
    },
    mock.approvals,
  ),
  /**
   * 待确认收件箱：工具审批 + 插件页面动作合成一张表，只读。
   *
   * 每项自带 `resolve.confirm / resolve.deny`（`POST /api/...`），界面照它发请求即可，
   * 不用在这边重复拼端点。GET 不改状态：过期的页面动作仍留在列表里，`remainingMs` 为 0。
   */
  approvalsInbox: () => via(
    () => get<InboxResponse>('/approvals/inbox'),
    () => mock.approvalsInbox(),
  ),
  /** 统一审批日志（工具审批 + 插件授权），倒序、只读；kind 省略表示全部。 */
  audit: (options: { kind?: 'tool' | 'plugin'; sessionId?: string; subject?: string; since?: string; limit?: number } = {}) => via(
    () => get<ApprovalAuditEvent[]>(`/audit${query({ kind: options.kind, sessionId: options.sessionId, subject: options.subject, since: options.since, limit: options.limit })}`),
    () => mock.audit(options),
  ),
  /** 游标分页的审批日志：`items / nextCursor / total`，列表页只走这一条。 */
  auditPage: (options: { kind?: 'tool' | 'plugin'; action?: string; sessionId?: string; subject?: string; since?: string; limit?: number; cursor?: number } = {}) => via(
    () => get<ApprovalAuditPage>(`/audit/page${query({ kind: options.kind, action: options.action, sessionId: options.sessionId, subject: options.subject, since: options.since, limit: options.limit, cursor: options.cursor })}`),
    () => mock.auditPage(options),
  ),
  /** 聚合视图：按对象 / 按天 / 合计；`since` 优先于 `days`，只影响按天窗口。 */
  auditSummary: (options: { kind?: 'tool' | 'plugin'; subject?: string; sessionId?: string; since?: string; days?: number } = {}) => via(
    () => get<ApprovalAuditRollup>(`/audit/summary${query({ kind: options.kind, subject: options.subject, sessionId: options.sessionId, since: options.since, days: options.days })}`),
    () => mock.auditSummary(options),
  ),
  /** 导出当前过滤条件下的审计记录；CSV 带 BOM，后端最多给 5000 条。 */
  auditExport: (options: { kind?: 'tool' | 'plugin'; action?: string; sessionId?: string; subject?: string; since?: string } = {}, format: 'json' | 'csv' = 'json') => via(
    async () => {
      const response = await request('GET', `/audit/export${query({ format, kind: options.kind, action: options.action, sessionId: options.sessionId, subject: options.subject, since: options.since })}`);
      return { blob: await response.blob(), truncated: response.headers.get('x-lumen-truncated') === '1' };
    },
    () => mock.auditExport(options, format),
  ),
  decideApproval: (id: string, decision: ApprovalInputDecision) => via(() => post<ApprovalResult>(`/approvals/${segment(id)}`, { decision }), () => mock.decideApproval(id, decision)),
  /**
   * 照收件箱给的 `resolve.allow / resolve.deny` 原样发一次裁决。
   *
   * 0.53.0 的契约是一条现成调用：`{method, path, body}`（统一为
   * `POST /api/approvals/resolve`，body 带 `{id, decision}`）。这里只做两件事：
   * 去掉 `/api` 前缀交给传输层、把非 2xx 翻成带 `status` / `code` 的 `ApiError`
   * （410 过期、409 冲突、404 已处理都要让界面能分别说清楚）。
   *
   * 兼容旧形状：传字符串（0.52 及更早的调用点给的 `POST /api/...`）时按 endpoint
   * 发送，第二个参数当 body——这条分支等调用点全部迁完就能删。
   */
  inboxResolve: async (call: InboxCall | string, legacyBody: Record<string, unknown> = {}) => {
    const shaped = normalizeInboxCall(call, legacyBody);
    const method = shaped.method.trim().toUpperCase() || 'POST';
    const path = shaped.path.trim();
    if (!path.startsWith(`${base}/`)) throw new Error(`收件箱给了不认识的路径：${path || '（空）'}`);
    const body = shaped.body ?? {};
    const route = path.slice(base.length);
    return via(
      () => (method === 'GET' || method === 'DELETE'
        ? json<unknown>(method, route)
        : json<unknown>(method, route, body)),
      () => mock.inboxResolve(shaped),
    );
  },
  /**
   * 一次裁决多条待确认（`POST /api/approvals/resolve-batch`）。
   *
   * 与 [`api.inboxResolve`] 的关系：单条走收件箱给的那两次现成调用，批量走这里——
   * 后者只在「选中好几行」时用得上，所以不追求与 `resolve.allow/deny` 同形。
   * 后端逐条裁决，**200 里可能混着失败**：`results` 按传入顺序回，界面按 `id` 合并，
   * 失败的那几条继续留在选中集合里，成功的那几条从表里消失。
   */
  inboxResolveBatch: (ids: string[], decision: 'allow' | 'deny', note?: string) => via(
    () => post<InboxBatchResult>('/approvals/resolve-batch', { ids, decision, ...(note ? { note } : {}) }),
    () => mock.inboxResolveBatch(ids, decision),
  ),
  /** 诊断包：脱敏后的运行态快照（版本 / 表规模 / 插件 / 台账），给用户导出排查用；与本机状态强相关，不进 mock。 */
  diagnostics: () => get<Record<string, unknown>>('/diagnostics'),
  // 技能是磁盘上的 SKILL.md：读写直连后端；列表在演示模式回放两条只读种子（预设的技能白名单要用）。
  listSkills: (input: { query?: string; enabledOnly?: boolean } = {}) => via(
    () => get<SkillListResult>(`/skills${query({ query: input.query, enabledOnly: input.enabledOnly })}`),
    () => mock.skills(input),
  ),
  /**
   * 全文检索：`GET /api/skills/search`（`q` 空由后端回 400，界面不该发这种请求）。
   *
   * `limit` 缺省 10、后端夹到 1–50；返回值里的 `partial` 说明「还有更多没放进来」，
   * 面板据此把「只显示前 N 个」写进摘要。演示模式用同一套 tokenize 规则在内存里回放。
   */
  searchSkills: (q: string, limit = 10) => via(
    () => get<SkillSearchResult>(`/skills/search${query({ q, limit })}`),
    () => mock.searchSkills(q, limit),
  ),
  /** 索引体检：`GET /api/skills/index`，打开检索面板时拉一次。 */
  skillIndex: () => via(
    () => get<SkillIndexStats>('/skills/index'),
    () => mock.skillIndex(),
  ),
  /**
   * 技能使用台账：`GET /api/skills/usage?days=7`（`days` 缺省由后端按 7 处理）。
   *
   * 只读——台账由后端在「挑技能 / 检索 / 读技能」时写入，没有面向用户的写入口；
   * 技能页挂载时拉一次，用来在清单里标「这条到底有没有被用上」。
   * `days` 只在调用方传了才拼进 URL，缺省时把口径（7）留给后端。
   *
   * 0.85.0 起多了一个视图开关：`thinOnly` 为真时后端只把 `gaps` 换成「薄缺口」名单
   * （`totals` / `items` 不筛，全量分母照旧）。两种调用写法都收——
   * 老的 `skillUsage(7)` 仍按 days 处理，新的 `skillUsage({ days: 7, thinOnly: true })`
   * 拼成 `?days=7&thinOnly=1`。`thinOnly` 只拼真值：关掉时 URL 里干脆不出现这个参数，
   * 免得同一份全量数据因为 `thinOnly=0` 而变成一个「新 URL」，白白丢掉缓存。
   *
   * 0.86.0 起多了分页：`limit` / `offset` 原样拼进 query（`?thinOnly=1&limit=50&offset=50`），
   * 响应里的 `matched` / `hasMore` / `limit` / `offset` 都由服务端回显——前端不自己算边界，
   * 否则「服务端按 50 截断、前端以为拿了 60」这种错位会一直藏着。
   */
  skillUsage: (options?: number | SkillUsageOptions) => {
    const { days, thinOnly, limit, offset }: SkillUsageOptions =
      typeof options === 'number' ? { days: options, thinOnly: false } : options ?? {};
    // `limit` / `offset` 只在调用方给了才拼：缺省值由服务端按视图决定（薄 50 / 全量 20），
    // 前端写死一份就等于把「缺省」也变成一个会漂的常量。`offset: 0` 照样拼进去——
    // 第一页显式写 0，URL 里才看得见「这次是从头取」，翻页时前后两趟也能直接对比。
    return via(
      () => get<SkillUsageSummary>(
        `/skills/usage${query({ days, thinOnly: thinOnly ? 1 : undefined, limit, offset })}`,
      ),
      () => mock.skillUsage(days, { thinOnly, limit, offset }),
    );
  },
  readSkill: (name: string) => via(
    () => get<SkillDetail>(`/skills/${segment(name)}`),
    () => mock.readSkill(name),
  ),
  saveSkill: (name: string, input: SkillSaveInput) => via(
    () => json<SkillSaveResult>('PUT', `/skills/${segment(name)}`, input),
    () => mock.saveSkill(name, input),
  ),
  toggleSkill: (name: string, enabled: boolean) => via(
    () => patch<SkillToggleResult>(`/skills/${segment(name)}`, { enabled }),
    () => mock.toggleSkill(name, enabled),
  ),
  deleteSkill: (name: string) => via(
    () => del<SkillDeleted>(`/skills/${segment(name)}`),
    () => mock.deleteSkill(name),
  ),
  // 候选技能：模型用 `skill_draft` 沉淀的草稿，采纳后才变成技能。这五个方法都是「人 review 用」的，
  // 模型没有采纳工具，所以这里也只在技能页调用。
  /**
   * 列候选。`bucket` 传了就只回那一档（`fresh` / `stale` / `sleeping`，后端对别的值回 400）。
   *
   * 面板的四个计数**不走这里筛**：一次不带 `bucket` 的全量拉取就够算全部分档的条数，
   * 切换 chip 只在前端过滤——每档发一次请求会白跑三趟，还会让四个数字读到不同时刻的快照。
   */
  skillDrafts: (bucket?: DraftBucket) => via(
    () => get<SkillDraftListResult>(`/skills/drafts${bucket ? query({ bucket }) : ''}`),
    () => mock.skillDrafts(bucket),
  ),
  /**
   * 批量清理候选（`POST /api/skills/drafts/purge`）：按「多少天没动」一刀切，只由人触发。
   *
   * `dryRun: true` 只算不删（`deleted` 恒 0、`names` 是要删的那批），界面拿它先开确认浮层；
   * 确认之后再用 `dryRun: false` 重发。名字按 `ageDays` 降序（先删最老的）。
   */
  purgeSkillDrafts: (olderThanDays: number, dryRun = false) => via(
    () => post<DraftPurgeReport>('/skills/drafts/purge', dryRun ? { olderThanDays, dryRun: true } : { olderThanDays }),
    () => mock.purgeSkillDrafts(olderThanDays, dryRun),
  ),
  skillDraft: (name: string) => via(
    () => get<SkillDraftDetail>(`/skills/drafts/${segment(name)}`),
    () => mock.skillDraft(name),
  ),
  saveSkillDraft: (input: SkillDraftInput) => via(
    // 后端创建后回的是 `DraftSummary`（不带 body）；要看全文得再 GET 一次。
    () => post<SkillDraftSummary>('/skills/drafts', input),
    () => mock.saveSkillDraft(input),
  ),
  /**
   * 采纳一条候选。技能已存在且没给 `overwrite` 时后端回 **409**——调用方要先把
   * 「用草稿覆盖它吗？」问清楚，再带 `overwrite: true` 重发。
   */
  promoteSkillDraft: (name: string, overwrite = false) => via(
    () => post<SkillDraftPromoteResult>(`/skills/drafts/${segment(name)}/promote`, overwrite ? { overwrite: true } : {}),
    () => mock.promoteSkillDraft(name, overwrite),
  ),
  deleteSkillDraft: (name: string) => via(
    () => del<SkillDraftDeleted>(`/skills/drafts/${segment(name)}`),
    () => mock.deleteSkillDraft(name),
  ),

  // ------------------------------------------------------------ 会话定时任务
  // 路径是 `/session-schedules` 不是 `/schedules`：后者是 0.94.0 的编排计划
  //（rootSessionId + workflowId + cron），两条资源在 axum 里不能共用一个路径。
  // 这些方法都走 `via(live, demo)`，所以 `?demo=1` 不会去打真接口。
  sessionSchedules: (session?: string) => via(
    () => get<{ items: SessionSchedule[]; count: number }>(`/session-schedules${query({ session })}`),
    () => mock.sessionSchedules(session),
  ),
  /**
   * 跨任务透视（0.108.0）：把一段时间里**所有**任务的运行按停因归堆。
   *
   * 与 `scheduleAttempts` 是两个问题：那个是「这一条任务恢复过几次、每次变好没有」，
   * 这个是「我这些任务整体死在哪儿」——页顶那张卡只读它，一个操作都不带
   *（结论归用户，动作仍然留在下面的任务行里）。
   * `days` 只有三档（7/30/90），后端会把越界值夹回 1–90 并在响应里回真实窗口
   *（`days`/`since`），所以界面显示服务端那份，不拿本地期望值冒充。
   */
  scheduleInsights: (days = 30) => via(
    () => get<ScheduleInsights>(`/session-schedules/insights${query({ days })}`),
    () => mock.scheduleInsightsMock(days),
  ),
  createSessionSchedule: (input: NewSessionSchedule) => via(
    () => post<SessionSchedule>('/session-schedules', input),
    () => mock.createSessionSchedule(input),
  ),
  patchSessionSchedule: (id: string, input: SessionSchedulePatch) => via(
    () => patch<SessionSchedule>(`/session-schedules/${segment(id)}`, input),
    () => mock.patchSessionSchedule(id, input),
  ),
  deleteSessionSchedule: (id: string) => via(
    () => del<Deleted>(`/session-schedules/${segment(id)}`),
    () => mock.deleteSessionSchedule(id),
  ),
  /**
   * 恢复被系统自动暂停的任务：`enabled: true` + `pausedReason: null` + `recoveredAt: <now>`。
   *
   * 与「启用」不是同一条路：人是按停的就该按人再开（`PATCH enabled`），系统按停的要用这个
   * 端点把原因一起清掉——否则行上会留着一句「已自动暂停」而状态是「启用」，自相矛盾。
   * 后端**不改 `next_run_at`**：暂停多发生在一串失败之后，那个时刻通常已经过去，
   * 恢复后的下一轮 tick 就会领走它（演示的 mock 照抄这条语义）。
   *
   * 回来的 `recoveredAt` 是「这次恢复」的时间戳：界面上它只说明「对比还没出来」，
   * 不是状态。调度器跑完恢复后的第一轮会把它清回 `null`，并在那一轮上行写下 `verdict`。
   */
  resumeSchedule: (id: string) => via(
    () => post<SessionSchedule>(`/session-schedules/${segment(id)}/resume`),
    () => mock.resumeSchedule(id),
  ),
  /** 只「置到期」：`due: true` 表示已排进下一轮 tick，不代表已经跑完。 */
  runSessionSchedule: (id: string) => via(
    () => post<{ due: boolean; schedule: SessionSchedule }>(`/session-schedules/${segment(id)}/run`),
    () => mock.runSessionSchedule(id),
  ),
  /**
   * 最近几轮执行记录。`count` 是**总数**，`items` 只有最近 `limit` 条（1–200，默认 20）：
   * 两者不等时调用方要自己说清「还有多少更早的没显示」——别把一页当成全部历史。
   *
   * **恢复后的第一次运行**那条额外带 `verdict` + `baselineRuns` + `baselineOk`（其余行为空）：
   * 「变好了没有」只有服务端知道基线是哪几轮，界面不自己算。
   * 任务不存在是 404（`ApiError.status === 404`），不是空列表：空列表的意思是「跑过 0 轮」。
   */
  scheduleRuns: (id: string, limit = 20) => via(
    () => get<ScheduleRunsPage>(`/session-schedules/${segment(id)}/runs${query({ limit })}`),
    () => mock.scheduleRunsMock(id, limit),
  ),
  /**
   * 每次「恢复之后」的对比结论与趋势（`trend`）：回答「恢复过几次、每次结果如何」。
   *
   * 与 `scheduleRuns` 分两个端点，因为它们是两个问题：`runs` 是「跑成什么样」全量历史，
   * `attempts` 只挑恢复后的那几轮、并且带着服务端算好的基线与趋势（improving/regressing/stuck）。
   * 基线在前端算不出来——它要看恢复前的几轮，界面手上没有那份数据。
   *
   * `limit` 只截 `items`（1–200，默认 10）：`trend` 的计数始终是全量，
   * 所以「恢复过 5 次、4 次更差」不会因为只看最近 10 条而说小了。
   * `versions` 同理是**全量**（0 起、由旧到新，最后一版是当前提示词）——时间线只画最近
   * 几颗圆点，但「这个任务到底试过几版、哪一版真的变好过」不能被 `limit` 截断。
   * 请求参数没有因为它多出任何一项。
   * 任务不存在是 404（`ApiError.status === 404`），不是空趋势：空趋势的意思是「恢复过 0 次」。
   */
  scheduleAttempts: (id: string, limit = 10) => via(
    () => get<RecoveryAttemptsPage>(`/session-schedules/${segment(id)}/attempts${query({ limit })}`),
    () => mock.scheduleAttemptsMock(id, limit),
  ),
  /**
   * 「为什么被暂停」的救急包：最近几轮 + 停因分布 + 可以试的办法 + 一份改好的提示词草稿。
   *
   * 只读：`apply` 那条路是调用方自己发 `PATCH …/{id}`（改提示词）再发 `POST …/{id}/resume`，
   * 与页面上的两个既有动词同一口径，不在这里合成一个「救急并恢复」的新端点。
   * 未暂停的任务同样 200（`diagnosis.headline` 会说「这个任务没有被自动暂停」）；
   * 任务不存在是 404（`ApiError.status`），不是空诊断。
   */
  scheduleRescue: (id: string) => via(
    () => get<ScheduleRescue>(`/session-schedules/${segment(id)}/rescue`),
    () => mock.scheduleRescueMock(id),
  ),
};

/**
 * 插件日志导出的地址（`GET /api/plugins/logs/export`）：**只拼 URL，不发请求**。
 *
 * 导出走的是浏览器的下载通道（响应带 `content-disposition: attachment`），所以调用方
 * 拿到字符串之后应该 `window.location.assign(url)`、或者塞进 `<a href download>`——
 * 用 `fetch` 反而要先把几千行读进内存再拼 `Blob`，白白多一次拷贝，还丢掉浏览器的
 * 「另存为」与断点续传。
 *
 * 筛选口径与 [`api.aggregateLogs`] 完全一样（后端是同一个校验函数），差别只有三点：
 * - `format`：`csv`（后端缺省）或 `json`，其它值后端 400；
 * - `beforeId` **不参与**：导出的是「当前筛选下最新的一批」快照，不是可续传的分片，
 *   后端会忽略它（传了也不报错）——所以把地址栏里现有的筛选条件原样带过来是安全的；
 * - `limit` 是「这次最多导多少行」，上限 5000，只会往下夹；被截断时后端在响应头
 *   `x-lumen-truncated: 1` 里说明「还有更多」，这个函数不管响应，也就看不到它。
 */
export function aggregateLogsExportUrl(format: LogExportFormat, options: AggregateLogOptions = {}): string {
  return `${base}/plugins/logs/export${query({
    format,
    level: options.level,
    since: options.since,
    until: options.until,
    // 空集合不拼参数：后端把「没这一项」和「空串」都当成不筛。
    plugin: options.plugins?.length ? options.plugins.join(',') : undefined,
    limit: options.limit,
    search: options.search,
    session: options.session,
  })}`;
}

// Shared transport for the lazily loaded governance features.
export { query as costQuery, json as costRequest };
