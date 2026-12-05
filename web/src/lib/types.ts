// Wire DTOs: docs/API.md, TypeScript 类型附录。
export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type IsoUtc = string;
export type ProviderKind = 'open_ai' | 'anthropic' | 'gemini' | 'minimax' | 'jev' | 'mock';
export type ApprovalMode = 'auto' | 'ask' | 'read_only';
export type ApprovalDecision = 'approve' | 'deny' | 'always_allow';
export type MemoryScope = 'off' | 'session' | 'global';
export type Role = 'system' | 'user' | 'assistant' | 'tool';
export type MessageStatus = 'pending' | 'streaming' | 'complete' | 'error' | 'cancelled';
export type TurnStatus = 'complete' | 'error' | 'canceled';
export type TodoStatus = 'pending' | 'in_progress' | 'completed';
export interface Health { ok: boolean; name: string; version: string; uptimeSecs: number }
export interface Meta {
  name: string; version: string;
  features: { wasmPlugins: boolean; contextManagement: boolean };
  counts: { sessions: number; memories: number; plugins: number; providers: number };
  toolCount: number;
}
export interface Deleted { ok: boolean; deleted: string }
export interface Session {
  id: string; title: string; personaId: string | null; providerId: string | null;
  modelId: string | null; systemPromptOverride: string | null; workspaceDir: string | null;
  status: 'active' | 'archived'; pinned: boolean; parentSessionId: string | null;
  forkedFromSeq: number | null; messageCount: number; lastMessagePreview: string | null;
  createdAt: IsoUtc; updatedAt: IsoUtc; lastMessageAt: IsoUtc | null; meta: Json;
}
export type ContentPart =
  | { type: 'text'; text: string }
  | { type: 'reasoning'; text: string }
  | { type: 'image'; mime: string; data: string; name: string | null }
  | { type: 'file'; name: string; mime: string; path: string; size: number; extracted_text: string | null };
export type ContentPartInput =
  | Extract<ContentPart, { type: 'text' | 'reasoning' }>
  | { type: 'image'; mime: string; data: string; name?: string | null }
  | { type: 'file'; name: string; mime: string; path: string; size?: number; extracted_text?: string | null };
export interface ChatBody {
  text?: string | null; parts?: ContentPartInput[] | null;
  providerId?: string | null; modelId?: string | null; personaId?: string | null;
  approvalMode?: ApprovalMode | null; messageId?: string | null;
}
export interface ToolCall { id: string; name: string; arguments: string }
export interface Message {
  id: string; sessionId: string; seq: number; role: Role; parts: ContentPart[];
  toolCalls: ToolCall[]; toolCallId: string | null; name: string | null;
  status: MessageStatus; model: string | null; usage: Usage | null; error: string | null;
  foldedBlockId: string | null; tokenEstimate: number; createdAt: IsoUtc; updatedAt: IsoUtc; meta: Json;
}
export interface Usage {
  promptTokens: number; completionTokens: number; cachedTokens: number;
  cacheWriteTokens: number; reasoningTokens: number; totalTokens: number; costUsd: number;
  ttftMs: number | null; durationMs: number | null; tokensPerSec: number | null;
}
export interface Provider {
  id: string; name: string; kind: ProviderKind; baseUrl: string; apiKey: string | null;
  headers: Record<string, string>; enabled: boolean; models: ModelSpec[];
  createdAt: IsoUtc; updatedAt: IsoUtc;
}
export type ModelModality = 'chat' | 'embedding' | 'image' | 'audio' | 'music' | 'video' | 'decision' | 'rerank';
export interface ModelSpec {
  id: string; displayName: string; contextWindow: number; maxOutput: number;
  priceIn: number; priceOut: number; priceCacheRead: number; priceCacheWrite: number;
  supportsTools: boolean; supportsVision: boolean; supportsCache: boolean;
  reasoning: boolean; streamUsage: boolean; modality?: ModelModality;
}
export interface ModelRow {
  providerId: string; providerName: string; kind: ProviderKind; enabled: boolean; spec: ModelSpec;
}
export interface Persona {
  id: string; name: string; description: string | null; systemPrompt: string;
  avatar: string | null; color: string | null; providerId: string | null; modelId: string | null;
  temperature: number; topP: number; maxTokens: number; approval: ApprovalMode;
  allowedTools: string[]; memoryScope: MemoryScope; timeAwareness: boolean; autoCompact: boolean;
  isDefault: boolean; isBuiltin: boolean; createdAt: IsoUtc; updatedAt: IsoUtc;
}
/**
 * 会话预设：一套可复用的「会话起点」——人格 + 模型 + 工具白名单 + 提示词模板 + 工作区。
 * `approval` / `memoryScope` 与 [`Persona`] 同一个枚举；`providerId` / `modelId` 留空表示「跟随会话」。
 */
export interface AgentPreset {
  id: string; name: string; description?: string | null;
  systemPrompt: string;
  providerId?: string | null; modelId?: string | null;
  temperature: number; topP: number; maxTokens: number;
  approval: ApprovalMode;
  allowedTools: string[];
  /**
   * 技能白名单：只允许 `skill_list` / `skill_read` 看见这些技能；**空数组 = 不限技能**（与 `allowedTools` 同一套语义）。
   * 名字规则 `^[a-z0-9][a-z0-9_-]{0,63}$`，最多 32 项；缺省按 `[]` 处理。
   */
  skills?: string[];
  memoryScope: MemoryScope;
  timeAwareness: boolean; autoCompact: boolean;
  promptTemplate?: string | null; workspaceDir?: string | null;
  createdAt: IsoUtc; updatedAt: IsoUtc;
  /** 被套用过几次（服务端字段，客户端传了也会被忽略）。 */
  useCount?: number;
  /** 最近一次真正套用的时间；没用过是 null。 */
  lastUsedAt?: string | null;
}
export interface PresetList { items: AgentPreset[]; count: number }
export interface PresetSaved { preset: AgentPreset; notice: string }
export interface PresetApplied { session: Session; persona: Persona; notice: string }
/**
 * 撤销上次套用的结果。`restored` 是真正被改回去的中文项名（与套用时的 notice 同一套词），
 * 只回退一步：套用两次就只能撤最近那次。
 */
export interface PresetUndo { session: Session; restored: string[]; notice: string }
/**
 * 预览里的一行差异：`before → after`。
 * 值可能是 id、名字、技能数组，字段被清空时是 `null`；空数组表示「不限技能」。
 */
export type PresetChangeValue = string | string[] | number | null;
export interface PresetChange {
  /** 会话/预设上的字段名，例如 `personaId`、`modelId`、`skills`。 */
  field: string;
  /** 给人看的中文名字，例如「人设」。 */
  label: string;
  before: PresetChangeValue;
  after: PresetChangeValue;
}
/**
 * 预设预览：只算差异、不落库。`applied` 是这次真正会变的项，`changes` 是逐条 `before → after`，
 * `persona` 是套用后会生效的人设（名字给弹窗标题用，可能缺省）。
 */
export interface PresetPreview {
  notice: string;
  applied: string[];
  changes: PresetChange[];
  persona?: { id: string; name: string };
}
export type PresetInput = Partial<Omit<AgentPreset, 'id' | 'createdAt' | 'updatedAt'>>;
/** 带技能导出时随附的一条技能正文：名字 + `SKILL.md` 原文。 */
export interface PresetExportSkill { name: string; content: string }
/**
 * 导出文件体：`GET /api/presets/{id}/export` 原样返回这份 JSON（文件名走 content-disposition）。
 * `?withSkills=1` 时格式升级成 `lumen-preset/2`，多出 `skills`（找得到的技能正文）；
 * 预设引用了、但导出端找不到的技能名落进 `skillsOmitted`。不带参数时仍是 `/1`，没有技能键。
 */
export interface PresetExport {
  format: 'lumen-preset/1' | 'lumen-preset/2';
  exportedAt: IsoUtc;
  /** 文件里**没有** `id` / `createdAt` / `updatedAt` / `useCount` / `lastUsedAt`：导出的是配方。 */
  preset: PresetInput & { id?: string };
  skills?: PresetExportSkill[];
  skillsOmitted?: string[];
}
/**
 * 导入请求体：`preset` 里的 `id` / 时间戳由后端重建，前端只把文件里的对象递上去。
 * `/2` 文件把技能正文放在 `skills` 里，原样回灌。
 */
export interface PresetImport {
  format?: string; exportedAt?: string; preset: PresetInput & { id?: string };
  skills?: PresetExportSkill[];
  skillsOmitted?: string[];
  renameOnConflict?: boolean;
}
/** 导入时技能重名的处理策略（缺省 rename）。 */
export type PresetSkillConflict = 'rename' | 'skip' | 'overwrite';
export interface PresetImportOptions { renameOnConflict?: boolean; skillConflict?: PresetSkillConflict }
/**
 * 导入结果：`renamed` 为真表示重名，后端已经按「原名 副本 2」的样子改过名。
 * `skills` 只在带技能导入时出现：四条计数 + 落地后的技能名。
 */
export interface PresetImported {
  preset: AgentPreset; notice: string; renamed: boolean;
  skills?: { imported: number; renamed: number; skipped: number; overwritten: number; ignored: number; names: string[] };
}
/** 导出下载：`blob` 由调用方交给隐藏的 `<a download>`，`filename` 可能为空（那就自己拼一个）。 */
export interface PresetDownload { blob: Blob; filename: string }
export interface ContextBlock {
  id: string; sessionId: string; ordinal: number; level: number; title: string;
  summary: string; startSeq: number; endSeq: number; tokenEstimate: number; sourceCount: number;
  parentBlockId: string | null; active: boolean; origin: string; createdAt: IsoUtc; updatedAt: IsoUtc;
}
export interface ContextBlockPreview {
  ref: string; level: number; startSeq: number; endSeq: number;
  summary: string; tokens: number; createdAt: IsoUtc;
}
export type CompactBlock = Omit<ContextBlock, 'tokenEstimate' | 'parentBlockId' | 'updatedAt'> & {
  ref: string; tokens: number;
};
export interface ContextStatus {
  sessionId: string; contextWindow: number;
  tokens: { system: number; messages: number; blocks: number; total: number; percent: number };
  messages: { total: number; visible: number; folded: number };
  blocks: ContextBlockPreview[];
  autoCompact: { enabled: boolean; threshold: number; keepRecent: number };
  memory: { count: number };
}
export type ContextHit = { ref: string; snippet: string; seq: number; sessionId: string } & (
  { type: 'block'; endSeq: number } | { type: 'message' }
);
export interface MemoryItem {
  id: string; scope: string; scopeRef: string | null; kind: string; content: string;
  tags: string[]; importance: number; sourceSessionId: string | null; sourceMessageId: string | null;
  hitCount: number; lastHitAt: IsoUtc | null; createdAt: IsoUtc; updatedAt: IsoUtc; expiresAt: string | null;
}
export type MemoryHit = MemoryItem & { score: number };
export interface TodoItem {
  id: string; sessionId: string; content: string; status: TodoStatus; position: number;
  createdAt: IsoUtc; updatedAt: IsoUtc;
}
export type ToolSource = { type: 'builtin' }
  | { type: 'plugin'; pluginId: string; pluginName: string }
  | { type: 'mcp'; server: string; tool: string };
export interface ToolSpec {
  name: string; description: string; parameters: Json; readOnly: boolean; dangerous: boolean; source: ToolSource;
}
export type McpServerStatus = {
  name: string;
  transport: 'stdio' | 'http';
  enabled: boolean;
  status: 'connecting' | 'connected' | 'failed' | 'disabled';
  toolCount: number;
  lastError?: string | null;
  stderrTail?: string[];
};
export type McpServerInput = {
  name: string;
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  cwd?: string;
  url?: string;
  headers?: Record<string, string>;
  enabled?: boolean;
  approval?: 'inherit' | 'auto' | 'ask' | 'read_only';
};
export type McpToolSpec = ToolSpec & { source: Extract<ToolSource, { type: 'mcp' }> };
export type FileDiff = { stageId: string; path: string; added: number; removed: number; diff: string; baseHash: string; expiresAt: number };
export type CommittedFileDiff = Omit<FileDiff, 'expiresAt'> & { kind: 'committed' };
export interface ToolLog {
  id: string; callId: string; name: string; args: Json; result: string | null;
  isError: boolean; status: string; startedAt: IsoUtc; finishedAt: IsoUtc | null; durationMs: number | null;
  display?: Json;
}
export interface PluginInfo {
  id: string; name: string; version: string; description: string | null; author: string | null;
  path: string; enabled: boolean; kind: string; tools: ToolSpec[]; permissions: Json; manifest: Json;
  status: string; lastError: string | null; installedAt: IsoUtc; updatedAt: IsoUtc;
  /** 已声明的钩子名（`tool.before` / `tool.after` / `turn.before` / `turn.after`）。旧后端没有该字段，统一按 `[]` 处理。 */
  hooks?: string[];
  /** 同一批钩子的声明面（`description` / `reads` / `writes` / 拦截还是通知）。旧后端没有该字段。 */
  hookDetails?: PluginHookDetail[];
  /**
   * 加载期的「声明与实际不符」：钩子 `kind` 与真实能力不符、`reads` / `writes` 越界、
   * 页面入口缺失、`min_lumen` 比较不了、目录里有未声明的文件。
   *
   * **不是**错误：这些插件照样加载（`status` 仍是 `loaded`）。后端空数组不序列化，
   * 旧后端完全没有这个字段，两种都按 `[]` 处理。
   */
  warnings?: string[];
  /**
   * 这个实例最后一次「把宿主搞挂」的样子（wasm trap 或宿主线程 panic）。
   *
   * 只在内存里：重载插件或重启进程就清空——旧崩溃不该在修好之后还挂在清单上。
   */
  lastCrash?: { at: string; kind: 'trap' | 'panic'; op: string; detail: string; argsPreview?: string; stack?: string[] };
}

/**
 * 清单能力白名单：插件能调的宿主能力（`crates/lumen-plugins/src/abi.rs` 的四个 CAP_*）。
 * `permissions` 在清单与 `PluginInfo` 里都是这个字符串数组，只有这四类会被宿主放行。
 */
export type PluginCapability = 'log' | 'kv' | 'http' | 'time';

/** 权限审计的一行：某项能力被哪些插件申请。`network` 用来标红「能出网」的那一类。 */
export interface PluginPermissionSummary {
  capability: PluginCapability;
  /** 申请该能力的插件 id，按 id 排序。 */
  plugins: string[];
  /** `http` 是唯一能访问网络的能力：面板据它统计「共 N 个插件申请网络权限」。 */
  network: boolean;
}

/**
 * 能力授权视图：`GET /api/plugins/{id}/grants`。
 *
 * `declared` 是清单声明的、`granted` 是宿主真的会放行的、`pending` 是两者之差——
 * 只要 `pending` 非空，插件就是 `blocked`（工具与页面都不生效）。
 */
export interface PluginGrants {
  id: string;
  declared: string[];
  granted: string[];
  pending: string[];
}
/** 列表端点的一行：授权视图 + 该插件当前状态。 */
export interface PluginGrantRow extends PluginGrants { status: string }
export interface PluginGrantList { items: PluginGrantRow[] }
/** `POST /api/plugins/{id}/grants` 的返回：改动后的插件与它的新授权视图。 */
export interface PluginGrantResult { id: string; plugin: PluginInfo; grants: PluginGrants }
/** 一次授予/撤销的审计事件；`action` 为 `auto` 的是「常规能力首次落库」。 */
export interface PluginGrantEvent {
  id: number; pluginId: string; capability: string;
  action: 'grant' | 'revoke' | 'auto'; at: IsoUtc; note: string | null;
}
export interface PluginGrantEvents { id: string; events: PluginGrantEvent[] }

/**
 * 插件日志的等级：宿主写入时归一化，库里只会有这四个值
 * （`warning` / `fatal` / `trace` 之类统统落到 `info`）。
 */
export type PluginLogLevel = 'debug' | 'info' | 'warn' | 'error';

/**
 * 一行插件日志：`GET /api/plugins/{id}/logs`。
 *
 * 来源是插件自己调的 `host_call("log", {level, message})`：宿主除了写 tracing，
 * 还落一份进库（每插件最多留 2000 条），所以进程重启后仍然看得到。
 * `sessionId` 是触发那次调用的回合：加载期（还没进回合）调用时为 `null`。
 * 插件在 `log` 参数里自己塞的 `sessionId` 不作数，以宿主记录为准。
 */
export interface PluginLogEntry {
  id: string;
  pluginId: string;
  level: PluginLogLevel;
  message: string;
  at: IsoUtc;
  sessionId: string | null;
}

/** 该插件日志出现过的会话：`title` 已由后端 join 好，无标题时回落 id 前 12 位。 */
export interface PluginLogSession { id: string; title: string; count: number }

/**
 * `GET /api/plugins/{id}/logs/sessions` 的一行：一个会话在该插件日志里的汇总。
 * `sessionId` 一定非空——「未归属回合」不进 `sessions`，而是由响应顶层的 `orphan`
 * 单独给出，且不占 20 个会话的名额。
 */
export interface PluginLogSessionSummary {
  sessionId: string;
  title: string;
  total: number;
  warn: number;
  error: number;
  firstAt: IsoUtc;
  lastAt: IsoUtc;
}

/** 未归属回合的日志条数：加载期钩子、`sessionId` 为 NULL 的历史数据。 */
export interface PluginLogOrphan { total: number; warn: number; error: number }

/**
 * `GET /api/plugins/{id}/logs/sessions`：会话汇总（最近活跃的在前，最多 20 个）
 * + 未归属回合的一组。页面下拉与「只看异常」用它，不必再翻明细。
 */
export interface PluginLogSessionsView {
  id: string;
  sessions: PluginLogSessionSummary[];
  orphan: PluginLogOrphan;
}

/**
 * `GET /api/plugins/{id}/logs`：`entries` 受 `limit` 限制，`total` 是当前筛选下的总量；
 * `sessions` 是该插件在 `since` 范围内出现过的全部会话（不受 `sessionId` 筛选影响）。
 */
export interface PluginLogList {
  id: string;
  entries: PluginLogEntry[];
  total: number;
  sessions: PluginLogSession[];
}

/**
 * `GET /api/plugins/{id}/logs` 的**完整**响应（0.58 起）。
 *
 * 比 [`PluginLogList`] 多的几样都是筛选/分页的产物：
 * - `items`：本页明细，和 `entries` 是同一个数组（旧字段名保留给报告导出与 e2e 脚本）；
 * - `levels`：该插件**全量**的四级计数，**不受任何筛选影响**（`search` 也不吃）——
 *   级别下拉里的「≥ warn（12）」要是自己也被筛过，就永远看不出「还有多少条 debug」；
 * - `since` / `until`：服务端归一后的时间窗（RFC3339 UTC，没传就是 `null`）；
 * - `hasMore`：这个筛选下还有更早的行，页面据此决定「加载更早」能不能点；
 * - `search` / `searchTruncated`：服务端归一后**真正生效**的搜索词（没搜就是 `null`，
 *   空白串同义），以及原词是否超过 200 字符被截断——截断不报错，但页面得能看见。
 */
export interface PluginLogPage extends PluginLogList {
  items: PluginLogEntry[];
  levels: PluginLogLevelCounts;
  since: IsoUtc | null;
  until: IsoUtc | null;
  hasMore: boolean;
  search: string | null;
  searchTruncated: boolean;
}

/** 一个插件全量日志的四级计数（`levels`）：四级之和永远等于 `total` 的全量版。 */
export interface PluginLogLevelCounts {
  debug: number;
  info: number;
  warn: number;
  error: number;
}

/**
 * 日志查询的筛选条件：拼进 `GET /api/plugins/{id}/logs` 的查询串。
 *
 * 语义和后端一一对应：`level` 是**阈值**（`warn` = `warn` + `error`），
 * `since`/`until` 是闭区间，`beforeId` 是「只看比这条更早的」游标（上一页最后一条的 id），
 * `search` 按**消息内容**做子串匹配（ASCII 大小写不敏感、`%`/`_`/`\` 按字面、空白等于不筛、
 * 超 200 字符由服务端截断），与其它条件是 AND。
 */
export interface PluginLogOptions {
  sessionId?: string;
  level?: PluginLogLevel;
  since?: string;
  until?: string;
  beforeId?: string;
  search?: string;
}
/** `DELETE /api/plugins/{id}/logs`：删掉的条数。 */
export interface PluginLogCleared { id: string; removed: number }
/** `GET /api/plugins/log-counts`：没有日志的插件不出现。 */
export interface PluginLogCounts { counts: Record<string, number> }

/**
 * 跨插件聚合视图的一行：`GET /api/plugins/logs` 的 `items`。
 *
 * 字段和 [`PluginLogEntry`] 一模一样——同一张表、同一套写入归一，差别只在查询条件
 * （那边绑一个插件，这边绑一个插件集合）。单独起个名字是为了让 review 一眼看出
 * 「这行来自聚合页还是单插件面板」：两个端点的行形状相同，混用时编译器帮不上忙。
 */
export type AggregateLogEntry = PluginLogEntry;

/**
 * 一个插件在当前筛选下的计数：聚合页「按插件」那条（一个插件一行）。
 *
 * `total` 里含着 `warn` 与 `error`（不是「其它」）；数组按「谁在刷错」排：
 * `error` 降序 → `warn` 降序 → `total` 降序 → 插件 id 升序。
 * 没有日志的插件不出现（不是全 0 行）。
 */
export interface PluginLogTally {
  id: string;
  total: number;
  warn: number;
  error: number;
}

/**
 * `GET /api/plugins/logs`：一个页面看全部插件的日志。
 *
 * 三块数据的口径**故意不同**，别拿其中一个去校验另一个：
 * - `items`：本页明细（新的在前，`(at, id)` 全序），受 `level`/时间窗/`plugins`/
 *   `beforeId`/`limit`/`search` 全部约束；
 * - `levels`：当前时间窗 + 插件集合下的四级计数，**不吃 `level`**（也不吃 `search`）——
 *   四张卡要能显示被阈值挡掉的那两级，否则切到「≥ warn」时 debug/info 永远是 0；
 * - `plugins`：每个插件的 `{total, warn, error}`，**吃**时间窗 + `level` + 插件集合
 *   （**也吃 `search`**：榜要回答「在这个筛选下谁在刷错」，否则「命中 2 条」下面会列着
 *   12 条的插件合计），但**忽略** `beforeId`/`limit`（它是整个筛选的汇总，不是这一页）。
 *
 * 响应里没有 `total`：`levels` 的四级之和就是当前窗口里的总条数（再叠 `level` 阈值
 * 时用「≥ 该级别」的和），多给一个 `total` 就是第二份真相。
 * `search` / `searchTruncated` 与单插件版**同一套口径**（服务端同一个 `normalize_log_search`）。
 */
export interface AggregateLogPage {
  items: AggregateLogEntry[];
  levels: PluginLogLevelCounts;
  plugins: PluginLogTally[];
  since: IsoUtc | null;
  until: IsoUtc | null;
  hasMore: boolean;
  search: string | null;
  searchTruncated: boolean;
}

/**
 * 跨插件日志的筛选条件：拼进 `GET /api/plugins/logs` 的查询串。
 *
 * `level` 是**阈值**（`warn` = `warn` + `error`），`since`/`until` 是闭区间，
 * `plugins` 是插件集合（**空数组等于全部插件**，不是「一个都不要」），
 * `beforeId` 是「只看比这条更早的」游标（上一页最后一条的 id），
 * `search` 与单插件版同义（消息内容子串、`%`/`_` 按字面、空白等于不筛）。
 */
export interface AggregateLogOptions {
  level?: PluginLogLevel;
  since?: string;
  until?: string;
  plugins?: string[];
  beforeId?: string;
  limit?: number;
  search?: string;
  /** 只导出某个会话的日志（空 = 不筛）。会话被删也不报错：日志是历史事实。 */
  session?: string;
}

/**
 * 插件日志导出的格式：`csv`（Excel 直接开）或 `json`（连筛选条件一起留档）。
 *
 * 单独给个名字是因为页面要把用户选的格式存进 state、再传给
 * `aggregateLogsExportUrl()`；两处各写一个 `'csv' | 'json'` 是两份真相。
 */
export type LogExportFormat = 'csv' | 'json';

/**
 * 插件运行时台账的一行：`GET /api/plugins/stats`。
 *
 * 和日志不是一回事：日志是**插件自己写的**（落库、重启还在），台账是**宿主数出来的**
 * （只在内存里、重启清零）。所以没跑过的插件不会出现在列表里——是「没有记录」，
 * 不是「全 0」；`lastCallAt` / `lastErrorAt` 也只在真有调用/失败时才有值。
 */
export interface PluginStats {
  id: string;
  /** 工具 / 页面动作 / 斜杠指令的调用次数：一次 wasm 进去算一次。 */
  calls: number;
  /** 失败的调用数：宿主拒单（没声明的工具）、guest trap、超时都算。 */
  failures: number;
  /** 钩子回调次数：`tool.before` / `tool.after` / `turn.before` / `turn.after`。 */
  hookRuns: number;
  /** 钩子返回 `{"action":"deny"}` 的次数（拦下来是正常工作，不算失败）。 */
  hookDenials: number;
  /** 撞上宿主硬超时（8.5s）或钩子超时（5s）的次数，同时计入 `failures`。 */
  timeouts: number;
  /** 平均一次调用/钩子的耗时（毫秒，两位小数；亚毫秒调用也看得出差别）。 */
  avgMs: number;
  /** 最慢一次的耗时（毫秒）。 */
  maxMs: number;
  /** 最近一次错误的原文；后来的成功**不会**清空它。 */
  lastError: string | null;
  lastErrorAt: IsoUtc | null;
  lastCallAt: IsoUtc | null;
}
/** `GET /api/plugins/stats`：只列有记录的插件，按 id 升序。 */
export interface PluginStatsList { plugins: PluginStats[] }
/** `POST /api/plugins/{id}/stats/reset`：幂等，本来就没记录也返回 `ok`。 */
export interface PluginStatsReset { ok: boolean; id: string }

/**
 * 插件台账的**按天**一行：`GET /api/plugins/stats/history`。
 *
 * 和 `PluginStats` 的分工：`PluginStats` 是宿主内存里的「这个进程」，重启清零；
 * 这一行来自落库的 `plugin_stats_daily`（宿主每 60 秒把内存增量按 UTC 日期累加），
 * 所以重启之后还看得到。按天粒度没有 `lastCallAt`，`lastError` 保留当天最近一次。
 * `avgMs` 的分母是 `calls + hookRuns`，和内存台账同口径。
 */
export interface PluginStatsDaily {
  pluginId: string;
  /** UTC 日期，`YYYY-MM-DD`。 */
  day: string;
  calls: number;
  failures: number;
  hookRuns: number;
  hookDenials: number;
  timeouts: number;
  /** 平均一次调用/钩子的耗时（毫秒，两位小数）。 */
  avgMs: number;
  /** 当天最慢一次的耗时（毫秒，两位小数）。 */
  maxMs: number;
  lastError: string | null;
  /** 最后一次落库时间（RFC3339）。 */
  updatedAt: IsoUtc;
}

/** `GET /api/plugins/stats/history`：`days` 是夹取之后**实际生效**的窗口。 */
export interface PluginStatsHistory {
  days: number;
  /** 按 `day` 升序、同天按 `pluginId` 升序。 */
  rows: PluginStatsDaily[];
}

/**
 * 统一审批日志的一行：`GET /api/audit`。
 *
 * `kind='tool'` 是工具调用的审批决定（`allow` / `deny` / `always`），
 * `kind='plugin'` 是插件能力授权（`grant` / `revoke` / `auto`）。
 * 只读：后端没有删除或修改接口。
 */
export type ApprovalAuditKind = 'tool' | 'plugin';
export type ApprovalAuditAction = 'allow' | 'deny' | 'always' | 'grant' | 'revoke' | 'auto';
export interface ApprovalAuditEvent {
  id: number;
  kind: ApprovalAuditKind;
  subject: string;
  action: ApprovalAuditAction;
  actor: string;
  at: IsoUtc;
  sessionId: string | null;
  /** 会话标题（后端 LEFT JOIN 派生）；会话已删或没有会话时为 null。 */
  sessionTitle: string | null;
  note: string | null;
  /** 原始 meta JSON，原样保留；想读人话用 metaView。 */
  meta: string | null;
  metaView: ApprovalAuditMetaView;
}

/** `meta` 的只读派生：认识的键翻成字段，认不出的留在 `rawKeys`。 */
export interface ApprovalAuditMetaView {
  tool: string | null;
  argumentsPreview: string | null;
  callId: string | null;
  mode: string | null;
  approvalId: string | null;
  capability: string | null;
  pluginId: string | null;
  grantedAtNote: string | null;
  rawKeys: string[];
  /** meta 不是 JSON 对象（含解析失败）。 */
  rawInvalid: boolean;
}

/** `GET /api/audit/page`：游标分页 + 过滤后的总数。 */
export interface ApprovalAuditPage {
  items: ApprovalAuditEvent[];
  /** 下一页游标；null 表示已到底。 */
  nextCursor: number | null;
  total: number;
}

/** 聚合视图里的一个对象：`GET /api/audit/summary` 的 `bySubject`。 */
export interface ApprovalAuditBucket {
  subject: string;
  kind: ApprovalAuditKind;
  allow: number;
  deny: number;
  always: number;
  grant: number;
  revoke: number;
  auto: number;
  lastAt: IsoUtc;
}

/** 聚合视图里的一天（UTC `YYYY-MM-DD`），缺的日期后端已补 0。 */
export interface ApprovalAuditDay { day: string; count: number; deny: number }

/** 过滤后整个集合的合计。 */
export interface ApprovalAuditTotals {
  total: number;
  allow: number;
  deny: number;
  always: number;
  grant: number;
  revoke: number;
  auto: number;
  firstAt: IsoUtc | null;
  lastAt: IsoUtc | null;
}

/** 导出接口的前端结果：blob 直接喂给下载链接，truncated 对应响应头。 */
export interface ApprovalAuditExport {
  blob: Blob;
  truncated: boolean;
}

export interface ApprovalAuditRollup {
  bySubject: ApprovalAuditBucket[];
  byDay: ApprovalAuditDay[];
  totals: ApprovalAuditTotals;
}

/** 插件页面桥 `sessions` 键的返回项：只有元数据，没有消息内容，也没有 `meta`。 */
export type PluginPageSession = Pick<Session, 'id' | 'title' | 'messageCount' | 'updatedAt' | 'pinned'> & { archived: boolean };
/** 插件页面桥 `stats` 键的返回：全局累计的只读聚合数字。 */
export type PluginPageStats = Pick<StatsBase, 'requests' | 'promptTokens' | 'cachedTokens' | 'completionTokens' | 'costUsd' | 'cacheHitRate' | 'avgTokensPerSec'>;
/**
 * 配置项类型，对齐 AstrBot 的 `_conf_schema.json`：
 * 文本/多行文本、数字/整数/浮点、布尔、下拉、结构化 JSON、插件目录内的文件。
 *
 * `dict` / `list` 是 AstrBot 的叫法，Lumen 收下它们当 `json` 的（更严的）别名：
 * `dict` 只收 JSON 对象、`list` 只收 JSON 数组。接口原样回声明名，所以界面能标出
 * 「dict / list（AstrBot 兼容写法）」，而不是把它当成 `json` 显示。
 */
export type PluginConfigKind = 'string' | 'text' | 'number' | 'int' | 'float' | 'boolean' | 'select' | 'json' | 'dict' | 'list' | 'file';

export interface PluginConfigField {
  key: string;
  kind: PluginConfigKind;
  label: string | null;
  description: string | null;
  default: unknown;
  options: string[];
  /** `int` / `float` 声明的下界（没声明是 null）。 */
  min: number | null;
  /** `int` / `float` 声明的上界（没声明是 null）。 */
  max: number | null;
  /** `text` 的字符上限（后端已把缺省 8000 / 硬顶 20000 算好）。 */
  maxChars: number | null;
  /** `json` / `dict` / `list` 的字节上限（缺省 16 KiB / 硬顶 64 KiB）。 */
  maxBytes: number | null;
  secret: boolean;
  hasValue: boolean;
}

export interface PluginConfigView {
  id: string;
  fields: PluginConfigField[];
  values: Record<string, unknown>;
}

/** `GET /api/plugins/{id}/config/history`：一版配置的摘要（回滚时把 `file` 原样传回）。 */
export interface PluginConfigVersion {
  savedAt: IsoUtc;
  file: string;
  /** 这一版里的所有配置键。 */
  keys: string[];
  /** 与上一版相比值有变化的键；首版是全部键。 */
  changed: string[];
}

export interface PluginConfigHistory {
  id: string;
  versions: PluginConfigVersion[];
}

/** `GET .../history/{file}`：某一版的取值，密钥已掩码成 ••••。 */
export interface PluginConfigVersionView {
  id: string;
  file: string;
  savedAt: IsoUtc;
  values: Record<string, unknown>;
}

/** `POST .../config/rollback`：回滚后的新取值与这次写盘产生的快照时间。 */
export interface PluginConfigRollback {
  id: string;
  values: Record<string, unknown>;
  savedAt: IsoUtc;
}

/** 差异表的一行：`before` / `after` 缺一边就表示这个键被新增或删除。 */
export interface PluginConfigDiffRow {
  key: string;
  /** 较旧那一侧的取值；`null` = 当时没有这个键。 */
  before: unknown;
  /** 较新那一侧的取值；`null` = 现在没有这个键。 */
  after: unknown;
  /** 清单里 `secret = true`：两侧的值都已掩码成 ••••。 */
  secret: boolean;
}

/** `GET .../history/{file}/diff`：某一版与对照方（`current` 或另一份快照）的逐键差异。 */
export interface PluginConfigDiff {
  /** 被对比的那一版（请求路径里的文件名）。 */
  file: string;
  /** 对照方：`current`，或另一份快照的文件名。 */
  other: string;
  changes: PluginConfigDiffRow[];
  /** 两侧取值一致的键（只给键名，不带值）。 */
  unchanged: string[];
}

export interface PluginPageInfo {
  name: string;
  title: string;
  entry: string;
  /**
   * 页面可以调用的动作：本插件声明的工具名，只读与否都行（最多 8 个）。
   * 页面桥只放行这里的工具，别的一律 `ok:false` 且不发请求。
   */
  actions: string[];
  /** `actions` 中需要宿主界面二次确认的工具名（非只读工具必须在这里）。 */
  confirm: string[];
}

/** 一次页面动作的执行结果：`content` 是工具输出文本，`isError` 是工具自己报的错。 */
export interface PluginPageActionResult {
  plugin: string;
  page: string;
  tool: string;
  /** 校验和执行都通过；`isError` 为 true 时仍是 200，`ok` 也会是 false。 */
  ok: boolean;
  content: string;
  /** 后端给了结构化展示值才有。 */
  display?: Json;
  isError: boolean;
}

/**
 * 非只读动作的第一步：宿主不发结果，先回一个一次性确认令牌（HTTP 202）。
 * 插件页面拿不到这个对象——`PluginPage.tsx` 会把它换成宿主侧的确认层。
 */
export interface PluginPageActionApproval {
  needsApproval: true;
  approvalId: string;
  plugin: string;
  page: string;
  tool: string;
  args: Json;
  spec: { name: string; description: string };
  /** 令牌有效期；过期后确认接口回 410。 */
  expiresInSec: number;
}

/** 页面动作首次调用的响应：只读工具直接给结果，非只读工具给确认令牌。 */
export type PluginPageActionResponse = PluginPageActionResult | PluginPageActionApproval;

/** 用户在宿主界面取消：没有执行，审计里落一条 `deny`。 */
export interface PluginPageActionCancelled {
  ok: false;
  cancelled: true;
}

/** 确认接口的结果：允许 → 正常执行结果；取消 → `cancelled`。 */
export type PluginPageActionConfirmResult = PluginPageActionResult | PluginPageActionCancelled;

/**
 * 宿主侧账本里的一条待确认动作（`GET /api/plugins/page-actions/pending`）。
 *
 * iframe 拿不到这份数据：页面只知道「我发了个动作、在等结果」，看不到别人发的、
 * 也撤不回。列表与撤回都只属于宿主界面。
 */
export interface PendingPageAction {
  /** 一次性确认号，撤回与确认都用它。 */
  id: string;
  plugin: string;
  page: string;
  tool: string;
  /** 发起时带的会话 id；没带就是 null。 */
  sessionId: string | null;
  /** 令牌发出到现在过了多久（毫秒），列表按它升序。 */
  ageMs: number;
  /** 距离作废还有多久（毫秒）；已过期的不低于 0。 */
  remainingMs: number;
}

/** `{ttlMs, max, items}`：`ttlMs` 是令牌寿命，`max` 是内存里最多留几条。 */
export interface PendingPageActions {
  ttlMs: number;
  max: number;
  /** 最老的在最前面；过期的仍留在列表里（`remainingMs` 为 0），GET 不清它。 */
  items: PendingPageAction[];
}

/** 撤回一条待确认动作：令牌当场作废，审计落一条 `deny`。 */
export interface PageActionCancelResult {
  ok: true;
  id: string;
  cancelled: true;
}

/** 一条插件斜杠指令：`/name 参数` 命中后直接跑 `tool`，一个模型请求都不发。 */
export interface PluginCommandInfo {
  name: string;
  description: string;
  /** 声明它的插件 id。 */
  plugin: string;
  /** 实际执行的插件工具名。 */
  tool: string;
  /** 清单声明的参数名（顺序即位置）；空数组表示整段原文交给插件。 */
  args?: string[];
}

/** `GET /api/commands`：已注册指令 + 宿主是否可用（不可用时客户端隐藏下拉）。 */
export interface PluginCommandsView {
  items: PluginCommandInfo[];
  pluginAvailable: boolean;
}

/**
 * 钩子能读到的 payload 字段白名单（`[[hooks]] reads` / `writes`）。
 *
 * `plugin.config` / `plugin.kv` 不是 payload 字段，是插件一直能读的自家配置与 KV，
 * 所以每个钩子点都能声明它们。
 */
export type PluginHookField =
  | 'tool.name'
  | 'tool.args'
  | 'tool.result'
  | 'turn.text'
  | 'turn.note'
  | 'session.id'
  | 'plugin.config'
  | 'plugin.kv';

/** `gate` 会拦截（宿主采纳 deny）；`notify` 只通知，返回值被忽略。 */
export type PluginHookKind = 'gate' | 'notify';

/**
 * 钩子的声明面：市场条目与插件页用它渲染
 * 「钩子 · 工具调用前（拦截）· 读工具名与参数」。
 *
 * `title` / `kind` 由钩子点推导，`description` 来自清单（可能没写）。
 * 0.40 起「声明即边界」：声明了 `reads` 的钩子只收到声明字段，没声明 `writes` 的
 * `turn.note` 会被丢弃；`kind` 与实际能力不符仍只是 lint 警告（那是语义，不是约束）。
 */
export interface PluginHookDetail {
  name: string;
  title: string;
  kind: PluginHookKind;
  description: string | null;
  reads: string[];
  writes: string[];
  /** 声明了 `reads` 或 `writes`，宿主要按声明裁剪载荷 / 写回；老后端没有这个字段。 */
  enforced?: boolean;
}

/** `GET /api/plugins/{id}/hooks`：清单里声明的钩子（声明面 + 旧字段 `label`）。 */
export interface PluginHookInfo extends PluginHookDetail {
  /** `title` 的旧名，0.34 之前只有 `name` / `label`。 */
  label: string;
}

/** 试跑的载荷来源：手填 JSON（最高优先级）/ 审计记录 / 会话历史 / 默认载荷。 */
export type PluginHookPayloadSource = 'payload' | 'audit' | 'session' | 'default';

/** 试跑取样：三种来源互斥，`payload` 优先。 */
export interface PluginHookTryInput {
  payload?: Json;
  fromSessionId?: string;
  /** 只和 `fromSessionId` 一起用；缺省取最近一次任意工具调用。 */
  toolName?: string;
}

/** `POST /api/plugins/{id}/hooks/{point}/try`：真的执行一次钩子，把结果摊给作者。 */
export interface PluginHookTryResult {
  plugin: string;
  point: string;
  /** 失败即放行：插件调用出错时也是 true，原因放在 error。 */
  allowed: boolean;
  deniedBy: string | null;
  reason: string | null;
  latencyMs: number;
  /** 插件返回的 JSON 文本，服务端截断到 2000 字符。 */
  raw: string | null;
  error: string | null;
  /** 这次用的是哪种载荷。 */
  source: PluginHookPayloadSource;
  /** 实际发给钩子的载荷（脱敏后，服务端截断到 2000 字符）。 */
  payloadPreview: string;
  /** 取样出处：会话 abc12345 · 工具 time_now · 消息 m00002 / 审计记录 12（脱敏后为空串时也有说明）。 */
  payloadNote: string;
}

/** `GET /api/plugins/hook-calls`：会话里最近几次真实工具调用（按工具名去重，保留最新一次）。 */
export interface PluginHookCall {
  tool: string;
  callId: string;
  messageSeq: number;
  at: IsoUtc;
  /** 参数预览：与试跑同一套脱敏规则，截到 300 字符。 */
  preview: string;
}

export interface PluginHookCallsView {
  sessionId: string;
  calls: PluginHookCall[];
}

/** 一次钩子回调的结局：放行 / 插件主动拒绝 / 出错 / 撞上宿主 5 s 超时。 */
export type HookCallVerdict = 'allow' | 'deny' | 'error' | 'timeout';

/**
 * `GET /api/plugins/{id}/hook-log` 里的一条记录：**只描述形状，不含载荷内容**。
 *
 * 载荷里有用户文本、工具参数和结果预览，所以宿主只留「交出去的顶层键」与字节数；
 * 想知道具体内容，去插件自己的日志（`GET /api/plugins/{id}/logs`）里找它写下来的东西。
 */
export interface HookCallEntry {
  /** 进程内自增序号：越大越新，也是倒序排列的依据。 */
  id: number;
  plugin: string;
  /** 钩子点：`tool.before` / `tool.after` / `turn.before` / `turn.after`。 */
  point: string;
  verdict: HookCallVerdict;
  /** 这次回调的耗时（微秒）。 */
  micros: number;
  /** `micros` 的毫秒换算，后端顺手给的，免得前端到处除 1000。 */
  ms: number;
  at: IsoUtc;
  /** 载荷里带的会话 id（没有就是 null）。 */
  sessionId: string | null;
  /** 载荷里带的工具名；回合钩子通常为 null。 */
  tool: string | null;
  /** `deny` 的理由，或 `error` / `timeout` 的错误摘要；各截 200 字符。 */
  note: string | null;
  /** 裁剪后真正交给插件的 payload 顶层键，排序去重。 */
  payloadKeys: string[];
  /** 上面那个 payload 的 JSON 字节数。 */
  payloadBytes: number;
}

/** 最近 N 次回调，新的在前；`capacity` 是环形缓冲上限（500）。 */
export interface HookCallList {
  plugin: string;
  items: HookCallEntry[];
  capacity: number;
}

/** 清空结果：幂等，本来没有记录也回 `cleared: 0`。 */
export interface HookCallCleared {
  id: string;
  cleared: number;
}

export interface PluginBundlePlugin {
  id: string;
  version: string;
  enabled: boolean;
  minLumen: string | null;
  config: Record<string, unknown>;
  redacted: string[];
}

export interface PluginBundle {
  format: string;
  exportedAt: string;
  lumen: string;
  plugins: PluginBundlePlugin[];
}

export interface PluginImportReport {
  dryRun: boolean;
  applied: { id: string; enabled: boolean | null; configKeys: string[] }[];
  skipped: { id: string; reason: string }[];
}

export interface PluginPagesView {
  id: string;
  pages: PluginPageInfo[];
}

/** 体检问题级别：error 阻断（退出码 1 / `ok:false`），warning 只提示。 */
export type PluginLintLevel = 'error' | 'warning';

export interface PluginLintIssue {
  level: PluginLintLevel;
  field: string;
  message: string;
}

/** 信任档位：当前密钥 / 退役密钥 / 未信任 / 未强制 / 未签名。 */
export type MarketTrust = 'active' | 'retired' | 'untrusted' | 'unverified' | 'unsigned';

/** `POST /api/plugins/validate` 的结果：只读目录，不安装。 */
export interface PluginLintReport {
  ok: boolean;
  id: string;
  version: string;
  toolCount: number;
  pageCount: number;
  configCount: number;
  issues: PluginLintIssue[];
}

export interface MarketEntry {
  id: string;
  name: string;
  version: string;
  description: string | null;
  author: string | null;
  permissions: string[];
  /** 提供的工具数量（工具名属于插件详情，市场只摊数量）。 */
  tools: number;
  /** 自带的页面名：安装前就能看到它会往设置里加哪些界面。 */
  pages: string[];
  /** 订阅的钩子名（安装前可见）。 */
  hooks: string[];
  /** 钩子的声明面（它做什么、读什么、能不能拦）。老索引没有这个字段。 */
  hookDetails?: PluginHookDetail[];
  minLumen: string | null;
  sha256: string;
  path: string;
  installed: boolean;
  compatible: boolean;
  /** 本机已装版本；没装过是 null。 */
  installedVersion: string | null;
  /** 已装版本低于仓库版本（两者都是合法 semver 才可能为真）。 */
  hasUpdate: boolean;
  /** 仓库索引带 ed25519 签名（仓库维度的状态，同仓库每条都一样）。 */
  signed?: boolean;
  /** 这条插件所签仓库的信任档位（老服务没有这个字段）。 */
  trust?: MarketTrust;
  /** 命中信任列表那把钥匙的前 8 位 hex；未命中为 null。 */
  trustKeyPrefix?: string | null;
  /** 依赖 id → 版本约束（老索引没有这个字段）。 */
  dependencies?: Record<string, string>;
  /** 仓库里声明了、本机没装的依赖（空数组或缺失表示依赖齐全）。 */
  missingDependencies?: string[];
}

/** `GET /plugins/market/plan` 里的一条待装插件：确认层要显示「装谁、什么版本」。 */
export interface MarketPlanEntry {
  id: string;
  name: string;
  version: string;
  description: string | null;
  permissions: string[];
  /** 提供的工具数量（与市场列表同一口径）。 */
  tools: number;
  minLumen: string | null;
  /** 当前 Lumen 够不够这个条目；不够时确认层照旧能看，装的时候后端会拦。 */
  compatible: boolean;
  sha256: string;
  path: string;
  /** 依赖 id → 版本约束（它自己欠的，不是整条链）。 */
  dependencies: Record<string, string>;
}

/** 挡住带依赖安装的两类原因；都为空表示可以照 `order` 装。 */
export interface MarketPlanBlocked {
  /** 本机装了但版本不满足（后端不擅自升降级）。 */
  versionIssues: { id: string; requirement: string; installed: string | null }[];
  /** 仓库里也没有的依赖：`requirement` 形如 `base >=0.2.0`。 */
  missing: { plugin: string; requirement: string }[];
  /** 一句话原因，直接显示；没有挡路时为 null。 */
  reason: string | null;
}

/** `GET /plugins/market/plan`：带依赖安装的预演（挡路也 200，原因在 `blocked` 里）。 */
export interface MarketPlan {
  /** 后端实际读的那个仓库（远程是索引地址，本地是解析后的绝对路径）。 */
  repo: string;
  id: string;
  /** 这次会装的顺序：被依赖的在前，含目标自己。 */
  order: string[];
  /** 已满足、这次不重装的依赖。 */
  already: string[];
  install: MarketPlanEntry[];
  blocked: MarketPlanBlocked;
}

/** `POST /plugins/install-order` 的预览：先装谁、还缺什么、为什么排不出来。 */
export interface InstallOrderResult {
  /** 拓扑序：被依赖的插件在前；有 errors 时为空（先修问题再预览）。 */
  order: string[];
  /** 连候选集合也补不上的依赖，形如 `base-tools >=0.2.0（当前未安装）`。 */
  missing: string[];
  /** 缺失依赖 / 版本不满足 / 环（环给出闭环路径，如 `a → b → a`）。 */
  errors: string[];
}

/**
 * `GET /plugins/graph`：本机所有插件的依赖图（画图用，不含版本号——那是 `PluginInfo` 的事）。
 *
 * 后端一次算全：`nodes` / `edges` 是图，`order` 是能排出来的那部分，`cycles` 是环，
 * `missing` 是缺口。前端不重复推导，免得两边对同一个环给出不同说法。
 */
export interface PluginGraph {
  /** 节点 id，字典序。 */
  nodes: string[];
  /** 有向边 `[依赖方, 被依赖方]`；自依赖是 `[a, a]`，留着才能画出来。 */
  edges: [string, string][];
  /** 可加载部分的分层拓扑序（被依赖的在前、同层按 id 字典序）；环上的插件不在里面。 */
  order: string[];
  /** 每条环给一条闭环路径，首尾同 id：`['a', 'b', 'a']`，自依赖是 `['a', 'a']`。 */
  cycles: string[][];
  /** 缺口：`[依赖方, 缺的依赖或版本不符的依赖]`，标签形如 `base >=0.2.0`。 */
  missing: [string, string][];
}

/** 市场安装结果：`PluginInfo` + 升级来源（非升级时为 null）。 */
export interface MarketInstallResult extends PluginInfo {
  upgradedFrom: string | null;
  /** 旧密钥签名时提示重签；当前密钥/未强制校验为 null。 */
  signatureWarning?: string | null;
  /** 带依赖安装时，这次真正装上的插件（按安装顺序）；老服务的单个安装没有这个字段。 */
  installed?: string[];
  /** 带依赖安装时，本来就满足、没有重装的依赖。 */
  already?: string[];
}

/** 仓库索引的签名状态：`trusted` 表示 keyId 命中设置里的信任公钥。 */
export interface MarketSignature {
  signed: boolean;
  keyId: string | null;
  trusted: boolean;
  verified: boolean;
  /** 设置里填了信任公钥（= 强制签名）。 */
  enforced?: boolean;
  /** 仓库维度的信任档位。 */
  trust?: MarketTrust;
  /** 命中钥匙的前 8 位 hex。 */
  trustKeyPrefix?: string | null;
  /** 「已签名 · keyId abc…（可信）」这类可直接显示的短语。 */
  label?: string;
  /** 一句说明：为什么不可信、该怎么修。 */
  detail?: string;
}

export interface MarketIndex {
  repo: string;
  name: string;
  generatedAt: string;
  currentVersion: string;
  signature?: MarketSignature;
  plugins: MarketEntry[];
}

/** 收藏的插件仓库及其实时探测结果（`GET /api/plugins/market/repos`）。 */
export interface MarketRepo {
  url: string;
  kind: 'remote' | 'local';
  name: string;
  reachable: boolean;
  plugins: number;
  error: string | null;
  /** 索引带 ed25519 签名（只代表作者签过；不可达时为 false）。 */
  signed: boolean;
  /** 验签档位；没有签名或源不可达时为 null（老服务没有这个字段）。 */
  trust: MarketTrust | null;
  /** 索引 `generatedAt` 原文；读不到索引时为 null。 */
  generatedAt: string | null;
  /** 索引过期：生成时间距今 > 7 天，或缺失/解析不了。不可达的源固定为 false。 */
  stale: boolean;
  /** 索引里 `minLumen` 高于当前宿主版本的插件条数（本机装不动）。 */
  entryIssues: number;
}

export interface MarketRepoList {
  repos: MarketRepo[];
}

/** 源健康巡检的汇总：服务端算好，前端/CLI 不各算一遍。 */
export interface MarketHealthSummary {
  /** 收藏源总数。 */
  total: number;
  /** 索引读得到的源数。 */
  reachable: number;
  /** 索引过期（或生成时间缺失/解析不了）的源数。 */
  stale: number;
  /** 可达但没签名的源数（坏源不重复计）。 */
  unsigned: number;
  /** 验签命中信任列表（active 或 retired）的源数。 */
  trusted: number;
}

/** `GET /api/plugins/market/health`：一次巡检所有收藏源。 */
export interface MarketHealth {
  /** 巡检时间（UTC，毫秒精度 RFC3339）。 */
  checkedAt: IsoUtc;
  /** 逐个源的探测结果，顺序与收藏顺序一致。 */
  repos: MarketRepo[];
  summary: MarketHealthSummary;
}

/** 一键升级里的一条结果：成功和失败都在 `upgraded` 里，靠 `ok` 区分。 */
export interface MarketUpgradeItem {
  id: string;
  /** 是否装上/校验通过。 */
  ok: boolean;
  /** 升级前本机版本；没装过（正常情况下不会出现）时为 null。 */
  fromVersion: string | null;
  /** 仓库里的目标版本。 */
  toVersion: string;
  /** 失败原因；成功时为 null。 */
  error: string | null;
}

/** 没升级的条目 + 具体理由（需要更高 Lumen / 不降级 / 签名不可信 / 缺依赖）。 */
export interface MarketUpgradeSkip {
  id: string;
  reason: string;
}

/** 一键升级的计数：candidates 只算通过初筛的，skipped 是初筛挡下的。 */
export interface MarketUpgradeSummary {
  candidates: number;
  upgraded: number;
  skipped: number;
  failed: number;
}

/** `POST /api/plugins/market/upgrade-all`：逐个升级已装且仓库更新的插件，单个失败不中断。 */
export interface MarketUpgradeReport {
  /** 实际读取的仓库地址（相对路径已解析成绝对路径）。 */
  repo: string;
  /** 只算不装时为 true。 */
  dryRun: boolean;
  upgraded: MarketUpgradeItem[];
  skipped: MarketUpgradeSkip[];
  summary: MarketUpgradeSummary;
}

/** 自动升级通道：`patch` 只吃补丁号，`minor` 也吃次版本；major 永远不吃。 */
export type UpgradeChannel = 'patch' | 'minor';

/**
 * 自动升级策略（`AppSettings.plugins.autoUpgrade`）。
 * 它只决定「计划里哪些能升」，真正落盘永远要人点确认——策略只做建议。
 */
export interface AutoUpgradeSettings {
  enabled: boolean;
  channel: UpgradeChannel;
  /** 只装通过信任校验的签名：打开后未签名/不可信的源整片 blocked。 */
  trustRequired: boolean;
  /**
   * 定期检查间隔（小时）：`0` = 不自动检查，`1..=168` = 每 N 小时给收藏源各算一次建议。
   * 它只调度「算计划」，结果进 `GET /api/plugins/market/upgrade-plan/last`，一个字节都不装。
   */
  checkEveryHours?: number;
}

/** 定期检查里单个收藏源的结论：`ok=false` 时 `error` 一定在，且不影响别的源。 */
export interface ScheduledSourceReport {
  repo: string;
  ok: boolean;
  upgradable: number;
  blocked: number;
  error?: string;
}

/**
 * `GET /api/plugins/market/upgrade-plan/last`：上一次定期检查的结果。
 * 快照只活在服务进程内存里（重启清零），所以从没跑过时 `checkedAt` 是 `null`。
 */
export interface ScheduledCheckReport {
  /** 当前设置开着吗（`everyHours !== 0`）。 */
  enabled: boolean;
  everyHours: number;
  checkedAt: string | null;
  nextCheckAt: string | null;
  sources: ScheduledSourceReport[];
  summary: { upgradable: number; blocked: number; sources: number };
}

export type UpgradePlanAction = 'upgrade' | 'skip' | 'blocked';

/** 计划里的一条：`action` 决定确认层里的颜色与分组。 */
export interface UpgradePlanItem {
  id: string;
  installedVersion: string;
  availableVersion: string;
  action: UpgradePlanAction;
  /** 中文理由：补丁版本 / 超出通道（minor） / 未签名，策略要求可信 / 依赖缺失：x … */
  reason: string;
}

/** `GET /api/plugins/market/upgrade-plan`：只出建议，一个字节都不装。 */
export interface UpgradePlan {
  repo: string;
  channel: UpgradeChannel;
  enabled: boolean;
  items: UpgradePlanItem[];
  upgradable: number;
  blocked: number;
}

export interface UpgradeAppliedItem {
  id: string;
  from: string;
  to: string;
}

export interface UpgradeFailedItem {
  id: string;
  error: string;
}

/** `POST /api/plugins/market/upgrade-plan/apply`：只装计划里 `action === 'upgrade'` 的条目。 */
export interface UpgradePlanApplyReport {
  applied: UpgradeAppliedItem[];
  failed: UpgradeFailedItem[];
  /** 计划里 skip + blocked 的条数（一个字都没动的那些）。 */
  skipped: number;
}

export interface PluginConfigSaved {
  id: string;
  values: Record<string, unknown>;
}
export interface ApprovalRequest {
  id: string; sessionId: string; callId: string; tool: string; arguments: Json; reason: string | null; createdAt: IsoUtc;
  preview?: FileDiff;
}
export interface StatsPoint {
  date: string; promptTokens: number; cachedTokens: number; completionTokens: number; costUsd: number; requests: number;
}
export interface ModelUsage {
  providerId: string; modelId: string; requests: number; promptTokens: number;
  cachedTokens: number; completionTokens: number; costUsd: number;
}
export interface StatsBase {
  requests: number; promptTokens: number; cachedTokens: number; cacheWriteTokens: number;
  completionTokens: number; costUsd: number; cacheHitRate: number; avgTokensPerSec: number; timeline: StatsPoint[];
}
export interface StatsReport extends StatsBase {
  byModel: ModelUsage[];
  /** 全生命周期累计（不受天数筛选影响），用于「总平均缓存命中率」。 */
  lifetime?: StatsBase;
}
export interface SessionStats extends StatsBase {
  sessionId: string; reasoningTokens: number; avgTtftMs: number;
  contextTokens: number; contextWindow: number; contextUsage: number;
}
export interface KnowledgeSettings {
  enabled: boolean; embedProviderId: string | null; embedModelId: string | null; embedDims: number;
  remoteEmbed: boolean; chunkChars: number; chunkOverlap: number; maxDocumentBytes: number;
  retentionDays: number; autoLinkMemory: boolean;
}
export interface ModelBinding { providerId: string; modelId: string }
export interface CapabilitySettings {
  decision: ModelBinding | null; music: ModelBinding | null; video: ModelBinding | null;
  image: ModelBinding | null; audio: ModelBinding | null; embedding: ModelBinding | null; rerank: ModelBinding | null;
}
export interface NetworkSettings {
  proxy?: string | null;
  noProxy?: string | null;
  connectTimeoutSecs?: number | null;
}
/** `GET /api/network` 的实时状态：设置 + 进程里真正生效的客户端。 */
export interface NetworkStatus {
  proxy: string;
  noProxy: string;
  connectTimeoutSecs: number;
  description: string;
  usesProxy: boolean;
  envProxy: string | null;
  defaultProbeUrl: string;
}
export interface NetworkProbe {
  ok: boolean;
  status: number;
  latencyMs: number;
  url: string;
  description: string;
  usesProxy: boolean;
  detail?: string;
  error?: string;
}
export interface AppSettings {
  defaultProviderId: string | null; defaultModelId: string | null; defaultPersonaId: string | null;
  autoCompactThreshold: number; compactKeepRecent: number; memoryEnabled: boolean; memoryAutoExtract: boolean;
  memoryExtractEvery: number; memoryMinImportance: number;
  timeAwareness: boolean; timezone: string; maxTurnSteps: number; workspaceRoot: string | null;
  theme: string; language: string; telemetry: boolean; showReasoning: boolean;
  knowledge?: KnowledgeSettings;
  capabilities?: CapabilitySettings;
  network?: NetworkSettings;
  plugins?: PluginSettings;
}

/** 插件设置：信任的市场仓库公钥（一行一个 32 字节 hex；空 = 不强制签名）。 */
export interface PluginSettings {
  /** 当前密钥：新包用，签名必须验过。 */
  trustedKeys?: string[];
  /** 已退役密钥：旧包还能装，命中时提示重签。 */
  retiredKeys?: string[];
  /** 收藏的插件源：`http(s)://…` 或绝对路径；顺序即下拉框顺序。 */
  marketRepos?: string[];
  /** 自动升级策略：只做建议，落盘要人点确认。 */
  autoUpgrade?: AutoUpgradeSettings;
}
export interface MessageHit {
  messageId: string; sessionId: string; sessionTitle: string; seq: number; role: string;
  snippet: string; createdAt: IsoUtc; blockRef?: string;
}
export interface ExportJson { session: Session; messages: Message[]; exportedAt: IsoUtc }
export interface UploadedFile { id: string; name: string; size: number; mime: string; url: string }
type ChatModelRef = { providerId: string; modelId: string };
export type ChatEvent =
  | { type: 'turnStarted'; turnId: string; traceId?: string | null; sessionId: string; userMessage: Message | null; assistantMessageId: string }
  | { type: 'turnQueued'; turnId: string; sessionId: string; position: number }
  | { type: 'routeChosen'; turnId: string; step: number; phase?: string; fromProviderId?: string | null; fromModelId?: string | null; degraded?: boolean; providerId: string; modelId: string; reason: string; candidates: string[] }
  | { type: 'attemptFailed'; turnId: string; step: number; providerId: string; modelId: string; kind: string; message: string; retryable: boolean; switchable: boolean; retryInMs: number | null; retryIndex?: number; delayMs?: number | null; reason?: string; nextProviderId: string | null; nextModelId: string | null }
  | { type: 'budgetNotice'; turnId: string; scope: string; percent: number; metric?: string; used?: number; reserved?: number; limit?: number | null; action: string; message: string }
  | { type: 'routeChanged'; turnId: string; step: number; phase: string; from?: ChatModelRef | null; to: ChatModelRef; reason: string; degraded: boolean }
  | { type: 'retryScheduled'; turnId: string; step: number; providerId: string; retryIndex: number; delayMs: number; reason: string }
  | { type: 'budgetWarning'; turnId: string; scope: string; metric: string; used: number; reserved: number; limit: number; action: string }
  | { type: 'streamInterrupted'; turnId: string; messageId: string; step: number; reason: string; partial: boolean }
  | { type: 'messageCreated'; message: Message }
  | { type: 'messageUpdated'; message: Message }
  | { type: 'reasoningDelta'; messageId: string; delta: string }
  | { type: 'textDelta'; messageId: string; delta: string }
  | { type: 'toolCallDelta'; messageId: string; index: number; id: string; name: string; argumentsDelta: string }
  | { type: 'usage'; messageId: string; usage: Usage }
  | { type: 'toolStarted'; callId: string; name: string; arguments: Json }
  | { type: 'toolFinished'; callId: string; name: string; content: string; isError: boolean; durationMs: number; truncated: boolean; display?: Json }
  | { type: 'approvalRequired'; request: ApprovalRequest }
  | { type: 'approvalResolved'; approvalId: string; decision: ApprovalDecision }
  | { type: 'blockCreated'; block: ContextBlock }
  | { type: 'contextUpdated'; usedTokens: number; contextWindow: number; blocks: number }
  | { type: 'sessionUpdated'; session: Session }
  | { type: 'turnFinished'; traceId?: string | null; sessionId: string; messageId: string; status: TurnStatus; usage: Usage | null; error: string | null; steps: number }
  | { type: 'error'; message: string; code: string }
  | { type: 'heartbeat' };

// Request shapes; omit unchanged PATCH fields.
export type Theme = 'dark' | 'light';
export type TurnFinished = Extract<ChatEvent, { type: 'turnFinished' }>;
export type ApprovalInputDecision = 'allow' | 'deny' | 'always_allow';
export type ExportFormat = 'json' | 'markdown';
export type ProviderInput = Partial<Pick<Provider, 'id' | 'name' | 'kind' | 'baseUrl' | 'apiKey' | 'headers' | 'enabled'>> & {
  models?: (Pick<ModelSpec, 'id' | 'displayName'> & Partial<ModelSpec>)[];
};
export type PersonaInput = Partial<Omit<Persona, 'isDefault' | 'isBuiltin' | 'createdAt' | 'updatedAt'>>;
/**
 * `presetId` 只在新建时认：后端按预设把人设/模型/工具落好，并把 id 记进 `session.meta.presetId`。
 * `skills` 是本会话的技能白名单：名字形如 `^[a-z0-9][a-z0-9_-]{0,63}$`、最多 32 项、按字母序提交；
 * 非空写进 `session.meta.skills`，传 `[]` **移除**该键（= 不限技能）。
 */
export type SessionInput = Partial<Pick<Session, 'title' | 'personaId' | 'providerId' | 'modelId' | 'workspaceDir' | 'systemPromptOverride' | 'pinned'>> & { archived?: boolean; presetId?: string | null; skills?: string[] };
export type MemoryInput = Partial<Pick<MemoryItem, 'id' | 'content' | 'scope' | 'scopeRef' | 'kind' | 'tags' | 'importance' | 'sourceSessionId' | 'sourceMessageId' | 'expiresAt'>>;
export interface CompactInput { focus?: string; keepRecent?: number }
export interface CompactResult { block: CompactBlock; context: ContextStatus }
export interface DecompressResult { blockRef: string; restored: number; context: ContextStatus }
export interface ContextResult { query: string; count: number; results: ContextHit[] }
export interface BlockDetails { block: ContextBlock; messages: Message[] }
export interface ToolCallInput { sessionId?: string; arguments?: Json }
export interface ToolCallResult { content: string; isError: boolean; display: Json }
export interface ProviderTestResult { ok: boolean; latencyMs: number; message: string }
/** 提供商远程模型列表里的一项；容量为 null 表示上游没给。 */
export interface DiscoveredModel {
  id: string; displayName: string; contextWindow: number | null; maxOutput: number | null; ownedBy: string | null;
  modality?: ModelModality;
}
export interface DiscoverModelsResult { providerId: string | null; count: number; models: DiscoveredModel[] }
/** 拉取模型列表的请求体：可覆盖基址与密钥，便于「还没保存」时先看清单。 */
export interface DiscoverModelsInput { kind?: ProviderKind; name?: string; baseUrl?: string; apiKey?: string }
export interface ApprovalResult { ok: boolean; resolved: boolean; id: string; decision: ApprovalDecision; note: string | null }

/**
 * 收件箱给的一次裁决调用：后端算好的方法 / 路径 / 请求体，界面原样发出去。
 *
 * 0.53.0 起两种来源都走 `POST /api/approvals/resolve`，body 里带 `id` 与 `decision`；
 * 前端不再按 `source` 拼请求，也不再拼 `/api` 前缀之外的东西。
 */
export interface InboxCall {
  method: string;
  /** 带 `/api` 前缀的完整路径，例如 `/api/approvals/resolve`。 */
  path: string;
  body: Record<string, unknown>;
}

/**
 * 收件箱里的一条：工具审批或插件页面动作。
 *
 * 两种来源原本在两个页面各自排队，这里统一成一行——`source` 只用来展示，
 * 按钮该往哪发由后端在 `resolve` 里算好（`allow` / `deny` 各一次调用）。
 */
export interface InboxItem {
  source: 'tool' | 'page';
  /** 工具审批是 `ApprovalRequest.id`；页面动作是一次性确认号。 */
  id: string;
  /** 工具审批：`工具名 · reason`；页面动作：`插件页面动作：{page}`。 */
  title: string;
  /** `工具名` 或 `插件:工具`。 */
  subject: string;
  sessionId: string | null;
  /** 会话被删掉或本来就没带，就回 null。 */
  sessionTitle: string | null;
  createdAt: IsoUtc;
  /** 页面动作才有寿命；工具审批没有到期时间，是 null。 */
  expiresAt: IsoUtc | null;
  /** 距离作废还有多久（毫秒）；null 表示不自动过期。 */
  remainingMs: number | null;
  /** 参数摘要：已脱敏、最多 200 字符（密钥是 `••••`）。 */
  detail: string;
  /**
   * 允许 / 拒绝各一次现成的调用（0.53.0 起统一是 `POST /api/approvals/resolve`，
   * body 为 `{id, decision}`）。界面只按 `method` / `path` / `body` 原样发送。
   */
  resolve: { allow: InboxCall; deny: InboxCall };
  /**
   * 只有显式 `?include=request` 才出现：原始工具审批请求。
   *
   * 聊天页的审批弹窗要 `preview`（两阶段写入的 diff）与 `arguments` 才能渲染，
   * 而默认的 `detail` 是脱敏摘要——所以兜底轮询单独要这一份，审计页不请求它。
   */
  request?: ApprovalRequest;
}

/**
 * `GET /api/approvals/inbox`：按 `createdAt` 升序，`counts` 按来源分开数。
 *
 * 0.56.0 起这是读待确认的**唯一**入口：旧的 `GET /api/approvals`（0.55.0 的
 * 兼容壳，曾带过 `deprecated` / `replacement` 迁移信号）已删除，现在回 404。
 */
export interface InboxResponse {
  items: InboxItem[];
  counts: { tool: number; page: number };
  /** 请求的过滤来源；省略时后端按 `all` 处理。 */
  source?: 'all' | 'tool' | 'page';
}

/**
 * `POST /api/approvals/resolve-batch`：一次裁决多条待确认。
 *
 * 为什么 HTTP 是 200 却可能「有失败的」：批量不是事务。一条过期、一条已被别处
 * 处理掉，都不该让另外 18 条白跑一次——所以每条的结果单独回，界面按 `id` 合并回去。
 * 只有**请求本身**不合法（`ids` 为空、超过 200 条、`note` 给在 allow 上）才是 4xx。
 */
export interface InboxBatchRow {
  id: string;
  ok: boolean;
  /** 成功时后端会说是哪一类：工具审批还是页面动作。 */
  source?: 'tool' | 'page';
  decision?: 'allow' | 'deny';
  /** 失败原因码：`not_found` / `gone` / `bad_request` / `internal`。 */
  code?: string;
  error?: string;
}
export interface InboxBatchSummary {
  total: number;
  ok: number;
  failed: number;
  /** 失败按原因码分组，界面用它把「过期 2 条、已处理 1 条」说清楚。 */
  byCode: Record<string, number>;
}
export interface InboxBatchResult { results: InboxBatchRow[]; summary: InboxBatchSummary }
export interface MessageDeletion { ok: boolean; deleted: number; fromSeq: number }
export interface CancelResult { ok: boolean; cancelled: boolean }

// ---------------------------------------------------------------- 技能（Skills）
/** 技能清单项。`name` 同时是磁盘上的目录名：`<root>/<name>/SKILL.md`。 */
export interface SkillSummary {
  name: string; description: string; enabled: boolean; bytes: number;
  /** 文件 mtime 的 RFC3339 时间。 */
  updatedAt: string; path: string;
  /** 解析期间的软问题（frontmatter 名不一致、`enabled` 值不认识等）。 */
  warnings: string[];
  /**
   * 描述「太短」：后端按 `description` trim 之后**少于 12 个字符**判 true（空串必然 true）。
   *
   * 为什么要这个字段：`skill_write` 只拒**空**描述（400），1–11 个字的短描述照样能存下来，
   * 于是技能库会长期留着「存在、但模型看不出何时该用」的条目。判据留在后端一处——
   * 前端只管把布尔翻成一句人话，不自己数字符（否则两边对「太短」会各有一套口径）。
   * 旧后端没有该字段，统一按 `false` 处理。
   */
  thinDescription?: boolean;
  /**
   * 描述的字符数（0.88.0 后端起下发）：`description` **trim 后**按字符（码点）数，
   * 与 [`SkillSummary.thinDescription`] 由后端同一次 trim 得出，不会出现「12 字但太短」的矛盾。
   *
   * 这是**磁盘上那份 SKILL.md** 的数，不是编辑器里的实时草稿——用户还在打字时后端没有结论，
   * 所以 `SkillEditor` 自己数（见那里的 `descChars` / `descContentChars`），口径与这里对齐。
   * 旧后端没有该字段，按 `undefined` 处理。
   */
  descriptionChars?: number;
}
/** `GET /api/skills` 的返回；`root` 是技能库所在目录。 */
export interface SkillListResult { items: SkillSummary[]; root: string }
/** 单个技能全文：摘要 + 原始 frontmatter 键值 + 去掉 frontmatter 的正文。 */
export interface SkillDetail { summary: SkillSummary; frontmatter: Record<string, string>; body: string }
/** 保存请求体；`body` 不含 frontmatter，`allowedTools` 为空表示不限制。 */
export interface SkillSaveInput { description?: string; body: string; enabled?: boolean; allowedTools?: string }
export interface SkillSaveResult { skill: SkillDetail; notice: string }
export interface SkillToggleResult { skill: SkillDetail; notice: string }
export interface SkillDeleted { deleted: string }

/**
 * 检索命中：`lines` 是正文里命中的那几行（最多 3 条，超长截断），前端只负责高亮。
 *
 * 为什么高亮词由前端算、而不是后端直接给带标记的 HTML：后端只回纯文本，
 * 页面拿到命中行后仍要按「查询里真实出现过的子串」自己标 `<mark>`——
 * 命中可能是 token 命中（例如「构建流程」拆出的双字），直接整行染色会把
 * 不存在的子串也点亮。
 */
export interface SkillSearchHit {
  name: string;
  description: string;
  enabled: boolean;
  /** 命中分：命中 token 各计一次、稀有词加权、名字/说明命中再加权。 */
  score: number;
  lines: string[];
}
/** `GET /api/skills/search` 的返回；`partial` 表示还有更多命中没放进 `hits`。 */
export interface SkillSearchResult {
  query: string;
  /** 命中的技能总数（可能大于 `hits.length`）。 */
  total: number;
  /** 本次比对过的技能篇数（索引里的全部文档）。 */
  scanned: number;
  /** 本次因指纹变化而重读的篇数；重读缓存命中时为 0。 */
  refreshed: number;
  partial: boolean;
  hits: SkillSearchHit[];
}
/** `GET /api/skills/index` 的返回：索引规模与上次刷新的重读篇数。 */
export interface SkillIndexStats {
  docs: number;
  tokens: number;
  postings: number;
  droppedDocs: number;
  droppedTokens: number;
  refreshed: number;
}

// ---------------------------------------------------------------- 技能使用台账（Skill usage）
/**
 * 台账里的一行：某个技能在窗口内被挑中 / 检索到 / 真正读过的次数。
 *
 * 三个计数分得开是有意义的：`searched` 只说明它出现在检索结果里（可能是噪声），
 * `picked` 说明提示词真的挑中了它，`read` 说明模型还把它读了——只有后两者算「用上」。
 */
export interface SkillUsageRow {
  /** 技能名（与 `SkillSummary.name` 同一个口径）。 */
  skill: string;
  /** 被提示词挑中的次数。 */
  picked: number;
  /** 出现在检索结果里的次数。 */
  searched: number;
  /** 被 `skill_read` 真正读过的次数。 */
  read: number;
  /**
   * 窗口内被**白名单挡掉**的次数：这一轮它本来要进 `<runtime_state>` 技能清单，
   * 却被会话 / 预设的技能白名单过滤掉，根本没机会进提示词（0.89.0）。
   *
   * 和 `picked` 是同一段漏斗的**入口之前**：`blocked` 说明「有人想要它、被配置挡了」，
   * `picked` 说明「真的进了清单」。所以它**不算进 `unread`/`gap`**——`gap` 的语义始终是
   * 「挑中了没读」，把没进清单的次数混进去，`gap` 就不再是那条可解释的漏斗。
   *
   * 可选：0.89.0 之前的后端没有这个字段，前端按 `0` 处理（显示成 `—`）。
   */
  blocked?: number;
  /**
   * 派生列：`max(picked - read, 0)`，即「被挑中、但正文一次都没取过」的次数。
   *
   * 不进库：每一次读窗口都由后端现算（`crates/lumen-store/src/skill_usage.rs` 的 `unread_of`），
   * 所以它永远和同一行的 `picked`/`read` 自洽。负数只可能来自被直改过的库，后端已就地压成 0。
   */
  unread: number;
  /** 窗口内最后一次被用到的时刻（UTC RFC3339）。 */
  lastAt: IsoUtc;
  /**
   * 这个技能**第一次**被提示词装配看见的时刻（UTC RFC3339）；从没登记过时是 `null`。
   *
   * 复盘条用它把「新来的」和「一直被跳过的」分开：落在窗口内的算 newcomer（还没来得及读），
   * 窗口之前就存在的算 stale（存在挺久却一直跳过）。升级前就有的老技能没有登记时刻，
   * 后端会先把它们当 newcomer（一次性的偏差），下一次写入就补上了真值。
   */
  firstSeenAt?: string | null;
}
/**
 * 复盘名单里的一条：被挑中过、却一次都没读过的技能。
 *
 * 语义上等于 `items` 里 `unread > 0` 的那几行，只是换了排序（`gap` 降序、同分名字升序），
 * 并且最多 20 条——「先看哪 20 个」和「总共有几个」（`totals.gaps`）是两个问题。
 */
export interface SkillUsageGap {
  skill: string;
  /** 窗口里被挑中的次数（原样带出，方便人读「挑中 3 读 0」）。 */
  picked: number;
  /** 窗口里真正读过正文的次数。 */
  read: number;
  /** `picked - read`，恒 `> 0`（等于同一技能的 `SkillUsageRow.unread`）。 */
  gap: number;
  /**
   * 这一条为什么还没被读：
   * - `newcomer`：首次被提示词装配看见的时刻落在窗口内（或从没登记过），是「还没轮到」；
   * - `stale`：窗口之前就存在、一直被跳过。
   *
   * 两组在页面上分开列——同一个数字，处置完全不同（一个只要等，一个得看）。
   */
  kind: 'newcomer' | 'stale';
  /**
   * 这个技能的说明是不是短于 12 字（与 [`SkillSummary.thinDescription`] **同一把尺子**，
   * 由后端 `SkillStore::list()` 一次算好，前端不再自己数一遍字数）。
   *
   * 它是同一个缺口数字的**已知原因**：说明只有四个字，模型没足够信息判断该不该用它，
   * 漏读就不奇怪——所以复盘条给这类 chip 加一个「描述短」标记，而不是只报个数字。
   * 技能库里查不到这个技能（只有台账、没有目录）时为 `false`：不知道 ≠ 描述有问题。
   */
  thinDescription: boolean;
}
/**
 * 台账合计：`skills` 是窗口内出现过的技能篇数（`items.length`），
 * `gaps` 是 `unread > 0` 的技能总数（**不受** `gaps` 数组的 20 条截断影响），
 * `newcomers` 是这些 gap 里 `kind === "newcomer"` 的全量个数（同样不受 20 条截断影响）。
 */
export interface SkillUsageTotals {
  picked: number; searched: number; read: number; skills: number; gaps: number;
  /**
   * 窗口内被技能白名单挡掉的次数合计（0.89.0）：各行 `blocked` 之和。
   *
   * **不进 `gaps`**：`gaps` 只数「挑中了没读」的技能，被挡掉的技能连清单都没进，
   * 两者混一起，「一共有几个技能被冷落」就没法解释了。
   *
   * 可选：旧后端没有这个字段，前端按 `0` 处理（于是「挡掉」那一列的解释也不显示）。
   */
  blocked?: number;
  /** gap 里「窗口内首次被看见」的个数；`gaps - newcomers` 就是「一直被跳过」的个数。 */
  newcomers: number;
  /**
   * gap 里描述太短的条数：**全量**（和 `gaps` 一样在 20 条截断之前算）。
   *
   * 它是「有多少缺口本来靠改一句话就能少一半」的分母；数组里的 `thinDescription`
   * 只回答「先看哪几颗 chip」，两者口径不同，别拿数组里的薄条数当这个数用。
   */
  thinGaps: number;
}
/**
 * 台账查询选项：`days` 与 `thinOnly` 都可省。
 *
 * `thinOnly` 为真时服务端只把 `gaps` 换成「薄缺口」名单（描述太短的那几颗），
 * `items` 与 `totals` 一律不筛——全量分母要在筛选态下继续可读，所以它是视图开关，不是过滤器。
 */
export interface SkillUsageOptions {
  /** 统计窗口（1–365 天，缺省 7）。 */
  days?: number;
  /** 名单只留 `thinDescription === true` 的 gap；缺省 `false`。 */
  thinOnly?: boolean;
  /**
   * 一页取几条 `gaps`（1–200，缺省按视图：`thinOnly` 真 50、假 20）。
   *
   * 只切 `gaps`：`items` 与 `totals` 不随分页变——全量分母在翻页途中必须稳。
   * 服务端对越界值报 400（「limit 必须是 1–200 的整数」），不静默夹取：
   * 静默夹取会让前端以为「我要 500 拿到了 200」，翻页边界永远对不上。
   */
  limit?: number;
  /**
   * 从头跳过几条 `gaps`（≥0，缺省 0）。
   *
   * 传空串也算错（400「offset 必须是 ≥0 的整数」）：分页参数缺省和「明确给了个空值」
   * 是两件事，把后者当 0 会让「URL 里参数丢了」这种事故看起来一切正常。
   */
  offset?: number;
}
/**
 * `GET /api/skills/usage?days=7` 的返回。
 *
 * 只读：台账由程序在挑技能 / 检索 / 读技能时写入，没有面向用户的写入口。
 * `items` 按 `picked + searched + read` 降序、再按 `skill` 升序；没被用过的技能不出现在里面。
 * `gaps` 只含 `unread > 0` 的技能（空窗口时是 `[]`，不是 `null`）。
 */
export interface SkillUsageSummary {
  days: number;
  /** 窗口起点（按 UTC 日期截断），只用于展示。 */
  since: string;
  items: SkillUsageRow[];
  /** 复盘名单：`gap` 降序、同分名字升序，最多 20 条；`thinOnly` 时只剩薄条。 */
  gaps: SkillUsageGap[];
  totals: SkillUsageTotals;
  /**
   * 服务端回显的筛选意图：客户端据此确认「服务端真的按我说的筛了」，
   * 而不是把不认识的查询参数静默忽略掉（那样页面会把全量名单当成薄名单展示）。
   * 旧后端没有这个字段，读的时候按 `false` 处理。
   */
  thinOnly?: boolean;
  /**
   * 该视图 `gaps` 的**总条数**（分页不分页都是这个数）：`matched − offset` 就是还剩多少没取。
   *
   * 它和 `totals` 的分工：`totals` 是全量分母（筛选/分页都不动它），`matched` 是「这一屏视图
   * 一共有几条」，翻页按钮上的「还有 N 条」只能用它算——拿 `totals` 减会多减掉被筛掉的那些。
   * 旧后端没有这个字段（`undefined`），读的时候按「不知道还有多少」处理。
   */
  matched?: number;
  /** 后面还有没有下一页（`offset + gaps.length < matched`）。旧后端缺失 → 按「没有」处理。 */
  hasMore?: boolean;
  /** 服务端回显的页大小（缺省值也算回显：薄视图 50、全量视图 20）。 */
  limit?: number;
  /** 服务端回显的起始下标。 */
  offset?: number;
}

// ---------------------------------------------------------------- 候选技能（Skill drafts）
/**
 * 候选技能：模型在任务里用 `skill_draft` 沉淀的经验草稿。
 *
 * 与 [`SkillSummary`] 的区别：草稿不在技能目录里、不进提示词，只在 `/skills` 页等人 review；
 * 采纳（promote）之后才会真的写成 `SKILL.md`。采纳权只在人这边——模型没有采纳工具。
 */
export interface SkillDraftSummary {
  name: string;
  description: string;
  /** 谁提议的：`session:<id>`（模型在某个会话里沉淀）或其它来源标签。 */
  proposedBy: string;
  /** 提议时间的 UTC RFC3339；界面按本地时区展示。 */
  proposedAt: string;
  /** 提出这条草稿的会话 id；磁盘上没有来源时为 null。 */
  sourceSession: string | null;
  bytes: number;
  updatedAt: string;
  /** 距最后一次改动（按 `updatedAt` 算）的整天数；未来时间按 0 算。 */
  ageDays: number;
  /** 沉睡分档，由 `ageDays` 派生：`< 7` / `7–29` / `>= 30` 天。 */
  bucket: DraftBucket;
  /** 与技能同口径的软问题（名字不规范、正文可疑等）。 */
  warnings: string[];
  /**
   * 与 [`SkillSummary.thinDescription`] **同一个判据**（后端算 `description` trim 后 < 12 字符）。
   * 候选采纳后会变成技能，所以两处判据必须一致，不能各算一遍。旧后端没有该字段，按 `false` 处理。
   */
  thinDescription?: boolean;
  /** 与 [`SkillSummary.descriptionChars`] 同口径（`trim` 后按字符数）；旧后端按 `undefined` 处理。 */
  descriptionChars?: number;
}

/**
 * 候选技能的分档：`fresh`（`< 7` 天）/ `stale`（`7–29` 天）/ `sleeping`（`>= 30` 天）。
 *
 * 分档只由后端算（`ageDays` 是后端按 `updatedAt` 取整的整天数），前端拿 `bucket` 直接筛，
 * 免得两边对「几天算陈旧」各有一套口径。
 */
export type DraftBucket = 'fresh' | 'stale' | 'sleeping';

/** `GET /api/skills/drafts` 的返回；候选上限 200。`bucket` 传了就只回那一档。 */
export interface SkillDraftListResult { count: number; items: SkillDraftSummary[] }

/**
 * 批量清理候选的回执（`POST /api/skills/drafts/purge`）。
 *
 * `dryRun: true` 时只算不删：`deleted` 恒为 0，`names` 就是要删的那批；
 * `matched` 与 `deleted` 分开是为了让「预览里有、真删时没了」这种并发差异看得见。
 */
export interface DraftPurgeReport { matched: number; deleted: number; names: string[] }
/** 单条候选全文：摘要 + 未渲染的 Markdown 原文。 */
export interface SkillDraftDetail extends SkillDraftSummary { body: string }
/** 新增候选用；`proposedBy` 缺省由后端按来源补。 */
export interface SkillDraftInput {
  name: string;
  description?: string;
  body: string;
  sourceSession?: string;
  proposedBy?: string;
}
/** 采纳结果：`skill` 与 `GET /api/skills/{name}` 同形状，`promoted` 恒为 true。 */
export interface SkillDraftPromoteResult { skill: SkillDetail; promoted: true }
/** 丢弃结果。 */
export interface SkillDraftDeleted { deleted: true; name: string }

/* ------------------------------------------------------------------ 会话定时任务 */
/**
 * 一条会话定时任务（`GET /api/session-schedules`）。
 *
 * 与后端 `lumen_store::SessionSchedule` 一一对应（camelCase）。两点容易误读：
 * - `nextRunAt` 是**排期**，不是「已经跑过」；`POST …/{id}/run` 只把它拉到当下，
 *   `runs` 与 `lastRunAt` 仍然停在上一轮——它们只有服务端 tick 真正跑完才动。
 * - `lastError` 非空表示上一轮失败，正文原样来自执行侧，界面不做截断加工。
 * - `pausedReason` 非空表示这次 `enabled: false` 是**系统按的**（调度器连续 5 轮没产出），
 *   不是人按的：界面状态写「已自动暂停」、行下给出原因，并把「启用」换成「恢复运行」。
 */
export interface SessionSchedule {
  id: string;
  sessionId: string;
  name: string;
  prompt: string;
  everySecs: number;
  enabled: boolean;
  lastRunAt: IsoUtc | null;
  nextRunAt: IsoUtc;
  lastError: string | null;
  runs: number;
  /** 上一轮真正落到会话里的那条 assistant 消息；没跑过或没落库时为 `null`。 */
  lastMessageId?: string | null;
  /** 上一轮的结论摘要，服务端已截到 200 字（末尾可能带 `…`）；没结果时为 `null`。 */
  lastSummary?: string | null;
  /**
   * 自动暂停的原因（调度器写的整句人话）。非空 ⇒ `enabled` 为 `false` 且是系统按的。
   *
   * 旧数据 / 手按的停用没有这个字段，所以是可选且可为 `null`；判定一律用
   * `!!pausedReason?.trim()`，不要把 `undefined` 和空串当成两种状态。
   */
  pausedReason?: string | null;
  /**
   * 被「恢复运行」救回来的时刻（`POST …/{id}/resume` 写）。
   *
   * 非空表示**这一轮还没跑**：调度器跑完恢复后的第一轮就把它清回 `null`，
   * 同时给那一轮记一条带 `verdict` 的运行历史。所以界面上它是「还没发生」，
   * 不是状态——状态仍是「启用」，这行小字只在旁边说明「对比马上就来了」。
   * 旧数据 / 没恢复过没有这个字段，判定一律用 `!!recoveredAt`。
   */
  recoveredAt?: IsoUtc | null;
  createdAt: IsoUtc;
  updatedAt: IsoUtc;
}
/** `POST /api/session-schedules` 的请求体；`enabled` 缺省由后端补 `true`。 */
export interface NewSessionSchedule {
  sessionId: string;
  name: string;
  prompt: string;
  everySecs: number;
  enabled?: boolean;
}
/** `PATCH /api/session-schedules/{id}`：字段缺省即「不动」，不是「改成空」。 */
export interface SessionSchedulePatch {
  name?: string;
  prompt?: string;
  everySecs?: number;
  enabled?: boolean;
}

/**
 * 一轮执行的结局。
 *
 * `empty` 是**成功但没产出**：回合跑完了，模型什么也没吐（或只吐了空白），
 * 所以既不该算 `ok`（它没东西可看），也不该算 `failed`（它没出错）——
 * 界面上单独给一个「空产出」档，运维一眼能分出「坏了」和「白跑了」。
 */
export type ScheduleRunOutcome = 'ok' | 'empty' | 'failed';

/**
 * 一轮执行「停在哪」。
 *
 * 与 `outcome` 正交：`outcome` 说这轮算不算成功，停因说它为什么停下。
 * `text` 是正常给出回答；`tools` 是只调了工具没落文本；`max_steps` 是步数用完前没给出回答；
 * `empty` 是跑完了但什么也没产出；`canceled` 被取消；`error` 是执行侧报错。
 */
export type ScheduleStopReason = 'text' | 'tools' | 'max_steps' | 'empty' | 'canceled' | 'error';

/**
 * 「恢复之后这一轮变好了没有」。
 *
 * 只对**恢复后的第一次运行**有意义：服务端拿恢复前那几轮当基线，比这一轮的结局
 * 与产出，给 `better` / `same` / `worse` 三档。它说「和以前比」，不是「这一轮本身好不好」——
 * 同一轮可能 `outcome: 'empty'` 却因为基线更糟而是 `better`，两个维度不要互相解释。
 */
export type ScheduleRunVerdict = 'better' | 'same' | 'worse';

/**
 * 一轮执行记录（`GET /api/session-schedules/{id}/runs`）。
 *
 * `steps` 是这一轮实际走了几步（失败的一轮是 0）；
 * `stopReason` 是停下时的原因，旧数据没有这个字段时按 `null` 处理（界面只显示 `N 步`）。
 * `messageId` 只在这一轮把结论真落进会话时才有（有它界面才能「跳到那条消息」）；
 * `error` 只在 `outcome === 'failed'` 时有，正文原样来自执行侧，界面只做两行截断。
 */
export interface ScheduleRun {
  id: string;
  scheduleId: string;
  ranAt: IsoUtc;
  outcome: ScheduleRunOutcome;
  steps: number;
  stopReason?: ScheduleStopReason | null;
  messageId?: string | null;
  error?: string | null;
  /**
   * 恢复后的第一次运行才有值：和恢复前的基线比是 `better` / `same` / `worse`。
   *
   * 其余行（以及没恢复过的任务的全部行）都是 `null` / 缺省——界面按「没有就不渲染」处理，
   * 不要补一个「还是一样」：没量过和量过一样是两件事。
   */
  verdict?: ScheduleRunVerdict | null;
  /** 基线一共几轮（恢复之前那几轮）。缺省 / `null` ⇒ 界面上不写「N 轮」那半句。 */
  baselineRuns?: number | null;
  /** 基线里有几轮算正常。缺省 / `null` ⇒ 不写「其中 M 轮正常」，只保留轮数。 */
  baselineOk?: number | null;
}

/**
 * 一页运行历史。**`count` 是总数，`items` 只是最近 `limit` 条**（后端按 `ranAt` 倒序截断）：
 * 两者不等时界面必须自己把差数说出来，别让人把一页当全部。
 */
export interface ScheduleRunsPage {
  count: number;
  items: ScheduleRun[];
}

/**
 * 一次「恢复之后」的对比结论（`GET /api/session-schedules/{id}/attempts` 的一行）。
 *
 * 与 `ScheduleRun` 的区别是「只留回答这个问题的那几个字段」：这一页要画的是
 * 「恢复过几次、每次结果如何」，所以形状是**结论**而不是整轮记录——
 * `outcome` / `steps` / `stopReason` 只是给 `title` 补上下文（那一轮到底跑成了什么样），
 * 界面不拿它们做第二套判断。
 *
 * `baselineRuns` / `baselineOk` 是服务端算好的基线：前端**不自己算**（它看不到恢复前的历史），
 * 只负责显示。`baselineRuns === 0` 表示没有可比基线，界面上就不写「和恢复前 N 轮比」。
 */
export interface RecoveryAttempt {
  ranAt: IsoUtc;
  verdict: ScheduleRunVerdict;
  baselineRuns: number;
  baselineOk: number;
  stopReason: string | null;
  steps: number;
  outcome: string;
  /**
   * 这一轮用的是第几版提示词（`versions` 的下标，0 起）。
   *
   * `null` / 缺省 = 服务端不知道（0.105.0 之前的历史、或者这一轮不是恢复触发的）——
   * 界面上就不补「第 N 版」这句话，绝不猜一个数字出来。
   */
  promptIndex?: number | null;
}

/**
 * 一版提示词在恢复这条路上的战绩（同一次 `attempts` 响应的 `versions` 的一项）。
 *
 * 与 `RecoveryTrend` 的四个计数不同，这里是**按版本**切的：`index` 0 起、由旧到新，
 * 最后一版的提示词就是此刻正在用的那一版（`replacedAt === null`）。
 * `versions` 一定覆盖**全部**版本，不受 `limit` 影响——时间线只画最近几颗圆点，
 * 但「我到底试过几版、哪一版真的变好过」是整条链路的问题，截断就没意义了。
 *
 * `preview` 是服务端截好的一行预览（界面不再自己切，中英文混排切出来两边不一样）；
 * `prompt` 是全文，只给「回到这一版」那一次回退用。
 */
/**
 * 两版提示词之间的一行差异（0.107.0）。
 *
 * 由服务端算好：`added` = 这一版新加的行，`removed` = 上一版还有、这一版没了的行。
 * 前端不自己拿两版全文做 diff——两边切行口径不一致时，用户会在页面上看到一段
 * 和别处对不上的「改动」，而且长提示词在浏览器里算会把列表卡住。
 */
export interface PromptDiffLine {
  kind: 'added' | 'removed';
  /** 原始行内容（已按行切好，不含行尾换行符）。前端只负责画和滚，不再截断。 */
  text: string;
}

export interface PromptVersion {
  index: number;
  preview: string;
  prompt: string;
  /** 这一版从什么时候开始被用（第一版可能没有，服务端给 `null`）。 */
  since: IsoUtc | null;
  /** 被下一版换掉的时间；正在用的那一版是 `null`。 */
  replacedAt: IsoUtc | null;
  attempts: number;
  better: number;
  same: number;
  worse: number;
  /**
   * 这一版相对**上一版**的行级改动（0.107.0）。
   *
   * 空数组有两种来源，界面必须分得清：最早那一版没有「上一版」（`index === 0`），
   * 以及这一版和上一版的文字一模一样（多半是「回退到某一版」写回去的）。
   * 前者说「没有上一版可对比」，后者说「与上一版相同」——把前者说成后者是撒谎。
   */
  diff: PromptDiffLine[];
  /**
   * `diff` 被服务端截断过（只给前 40 行变化）。
   *
   * 一版重写整段提示词时行数可能上百，全给会把这个列表撑成一篇文档；
   * 截断后界面要在尾行说清楚「只显示前 40 行变化」，不能让人以为就改了这些。
   */
  diffTruncated: boolean;
}

/**
 * 恢复的趋势（同一次 `attempts` 响应里的 `trend`）。
 *
 * 四个计数是**全量**而不是这一页的：`limit` 只截明细（`items`），
 * 说「恢复过 5 次、其中 4 次更差」时不能只数最近 10 条。
 * `advice` 是后端给的一句话结论，界面**原样显示**——不要在前端再拼一句，
 * 两处口径迟早会漂。`latest` 是最近一次，没有历史时是 `null`。
 */
export interface RecoveryTrend {
  attempts: number;
  improving: number;
  regressing: number;
  stuck: number;
  latest: RecoveryAttempt | null;
  advice: string;
}

/**
 * `GET /api/session-schedules/{id}/attempts` 的响应。
 *
 * `items` 按 `ranAt` 倒序（最新在前，与 `runs` 同一口径）；时间线要「由旧到新」，
 * 由界面自己翻转——后端只管一件事：给出事实的顺序。
 */
export interface RecoveryAttemptsPage {
  items: RecoveryAttempt[];
  trend: RecoveryTrend;
  /**
   * 这个任务用过的**全部**提示词版本（0 起、由旧到新，最后一版是当前提示词）。
   *
   * 只有一版的任务（从没改过提示词）也照样给一条，界面据此决定画不画版本块：
   * `versions.length >= 2` 才画——一版的任务没有「哪一版变好过」可看。
   */
  versions: PromptVersion[];
}

/**
 * 一版曾经的提示词（`rescue.previousPrompts` 的一项）。
 *
 * 只在「回退上一版」这条路上用：`replacedAt` 是它被换掉的时间，界面用它说
 * 「这是 12-03 那版」。最多 5 条、**不含当前提示词**——回退到一个和现在一样的版本
 * 是空操作，后端已经把这种条目滤掉了。
 */
export interface SchedulePrompt {
  prompt: string;
  replacedAt: IsoUtc;
}

/**
 * 救急里的一条运行记录。
 *
 * 与 `ScheduleRun` 同一形状，差别只有两处，都是为了「只读一屏就说清发生了什么」：
 * - 不带 `id` / `scheduleId`：救急已经挂在某个任务上了，一屏里不需要每行再自报家门
 *   （后端这一屏省略了它们，所以这两个字段在这里是可选的）；
 * - 多一个 `summary`：这一轮真正落进会话的结论摘要（服务端已截断），失败或空产出时为 `null`。
 */
export interface ScheduleRescueRun extends Omit<ScheduleRun, 'id' | 'scheduleId'> {
  id?: string;
  scheduleId?: string;
  summary?: string | null;
}

/** 停因分布的一项：`reason` 是机器值，`label` 是人话，`count` 是这几轮里出现几次。 */
export interface ScheduleRescueStopReason {
  reason: ScheduleStopReason;
  label: string;
  count: number;
}

/**
 * 诊断：`headline` 一句话说结论，`detail` 补上下文，`stopReasons` 是这几轮的停因分布。
 *
 * 三者都不为空——救急浮层的第一屏就靠它们，缺一项会让「为什么停了」说不完整。
 * 没有暂停、也没有历史时 `headline` 就是「这个任务没有被自动暂停」，`stopReasons` 为空数组。
 */
export interface ScheduleRescueDiagnosis {
  headline: string;
  detail: string;
  stopReasons: ScheduleRescueStopReason[];
}

/**
 * `GET /api/session-schedules/{id}/rescue`：一条被自动暂停的任务的「救急包」。
 *
 * 只读快照：改提示词与恢复是两个既有动词（`PATCH …/{id}` 与 `POST …/{id}/resume`），
 * 这里不给它们开新入口，免得「救急」变成第三条写路径。
 * 未暂停的任务也返回 200（`headline` 会说「这个任务没有被自动暂停」）；任务不存在是 404。
 */
export interface ScheduleRescue {
  schedule: SessionSchedule;
  /** 自动暂停的原因原文；没有暂停记录时为 `null`。 */
  pausedReason?: string | null;
  /** 最近几轮（最多 5 条，按 `ranAt` 倒序）。 */
  runs: ScheduleRescueRun[];
  diagnosis: ScheduleRescueDiagnosis;
  /** 可以试的办法，纯文本（可能带反引号，界面原样显示，不渲染 Markdown）。 */
  suggestions: string[];
  /** 可编辑的提示词草稿：原提示词 +（必要时）一行「收敛条件：…」。 */
  draftPrompt: string;
  /** 原提示词里已经有「收敛条件：」，所以草稿没有再加——界面要说出来，别让人以为漏了。 */
  alreadyHasClause: boolean;
  /**
   * 更早的几版提示词（最多 5 条，按换掉的时间倒序，**不含当前提示词**）。
   *
   * 只有「回退上一版」用得到：`previousPrompts[0]` 就是上一版。缺省 / 空数组表示
   * 「没有更早的提示词可回退」——这时界面给一句 toast，不弹一个空对话框。
   */
  previousPrompts?: SchedulePrompt[];
}

/* ------------------------------------------------------------------ 跨任务透视（0.108.0） */
/**
 * 一个停因桶（`GET /api/session-schedules/insights` 的 `byStopReason` 一项）。
 *
 * 与 `ScheduleRescueStopReason` 的区别：那个是**一条任务**最近几轮的停因分布（只数次数），
 * 这个是**全部任务**这段时间的一个停因堆——除了次数，还带着这堆里三种结局各几轮、
 * 恢复后更好/一样/更差各几轮，好让页顶那张卡说清「整体死在哪」。
 *
 * `reason === null` 是 0.100.0 之前的轮次：那时还没有 `stopReason` 这个字段，
 * 后端把它们单独归一堆并给一句人话 `label`（界面上必须显示，不能静默丢掉——
 * 「9 轮里有 1 轮没记录」和「只有 8 轮」是两个事实）。
 * `advice` 是**这堆该怎么办**的一句话，治得好（改提示词就能改）的堆给 `null`，
 * 界面按「没有就不渲染」处理。
 */
export interface StopReasonBucket {
  reason: ScheduleStopReason | null;
  /** 停因的人话（`reason === null` 时是「没记录」那类的说明），由后端给，界面原样显示。 */
  label: string;
  /** 落进这一堆的轮次数（= `ok + empty + failed`）。 */
  runs: number;
  ok: number;
  empty: number;
  failed: number;
  /** 这一堆里「恢复后」带 verdict 的那几轮：`better + same + worse <= runs`。 */
  better: number;
  same: number;
  worse: number;
  /** 这堆该怎么办；`null` = 没有额外建议（多半是「改提示词就能治」的那类）。 */
  advice: string | null;
}

/**
 * 透视卡里「该动手」的一条任务（`byStopReason` 旁边那块名单的一项，0.109.0）。
 *
 * 0.108.0 只说了「撞到步数上限占 41%」，读的人没法动手；这里把百分比落回到具体任务上：
 * 哪几条任务贡献了这些轮次、里面几轮失败、几轮没产出、现在还开没开。
 *
 * 只有 `max_steps` 一种停因会进名单（它是唯一「改容量就能解决、与措辞无关」的停因），
 * 所以 `lastLabel` 目前恒为「撞到步数上限」——仍由后端按行上的停因现算，将来放宽筛选不会说谎。
 * 名单为空是正常结果（没有集中的容量问题），不是错误。
 */
export interface InsightTarget {
  scheduleId: string;
  /** 任务名（界面原样显示，点它跳到下面那一行）。 */
  name: string;
  /** 这条任务在窗口内「撞到步数上限」的轮数（只数这些轮，不是它的全部轮次）。 */
  runs: number;
  /** 其中 `outcome === failed` 的轮数。 */
  failed: number;
  /** 其中 `outcome === empty` 的轮数（没报错，但没产出）。 */
  empty: number;
  /** 该停因最后一次出现时的停因标签（中文，用作行内副文案）。 */
  lastLabel: string;
  /** 是否仍启用；已停用的任务不进名单（后端已筛过，这里留着让人看清为什么没动）。 */
  enabled: boolean;
  /**
   * 窗口内最近一条「撞到步数上限那轮」的 assistant 消息 id（0.111.0）。
   *
   * 给「看那一轮」那个入口当锚点：跳过去就能看见那一轮把步数花在哪些工具上。
   * `null` = 那条消息已经不在窗口里（或被删了），此时界面**不渲染**这个链接——
   * 一个指向不存在消息的链接比没有链接更糟。
   */
  lastMessageId: string | null;
}

/* ---------------------------------------------- 提高上限之后的回访（0.110.0） */
/**
 * 一次「容量变更」的回访结论（`ScheduleInsights.capacity`）。
 *
 * 0.109.0 的透视卡只能说「该动手的是容量」，说不出**上一次动手到底有没有用**。后端在保存
 * `max_turn_steps` 的那一刻写一条变更记录，之后只回看**变更前撞过步数上限**的那批任务
 * 在变更之后的轮次：
 *
 * - `runs === 0` ⇒ `pending`：改完还没跑过，任何结论都是编的（刚改完的默认态就是这个）；
 * - `stillMaxSteps === 0` ⇒ `worked`：那批任务再没撞过上限；
 * - 其余 ⇒ `no-effect`：还在撞，问题多半不在步数。
 *
 * `fromValue === null` 表示变更前没有可读的上限（旧记录），界面别把它写成 0 步。
 */
export type CapacityVerdict = 'pending' | 'worked' | 'no-effect';

export interface CapacityFollowup {
  /** 那次变更发生的时间（UTC ISO）：`runs` 只数它之后的轮次。 */
  changedAt: IsoUtc;
  /** 改了哪个字段（目前只有 `max_turn_steps`，后端按列名给）。 */
  field: string;
  /** 变更前的值；旧记录可能没有。 */
  fromValue: number | null;
  /** 变更后的值。 */
  toValue: number;
  /** 那批任务在变更之后一共跑了几轮。 */
  runs: number;
  /** 其中**仍然**撞到步数上限的轮数。 */
  stillMaxSteps: number;
  /** 后端算好的结论——界面不重算（口径只该有一份）。 */
  verdict: CapacityVerdict;
  /**
   * **连续**「调高上限但没用」的次数（0.111.0）：一次没用可能只是那一轮恰好更长，
   * 连着两次才是「步数不是瓶颈」。后端只在真的连续时才给 `>= 2`，单次没用给 1。
   * 判定同样在后端——界面只读这个数，不自己数历史记录。
   */
  noEffectStreak: number;
  /**
   * 连续 `>= 2` 次没用之后，后端给出的那句建议（正文，界面**原样**显示，0.111.0）。
   * 其余情况为 `null`：此时不渲染那块 `[data-capacity-streak]`。
   * 不在界面上重写这句话——同一件事两种说法，用户只会以为产品有两个脑子。
   */
  advice: string | null;
}

/**
 * `GET /api/session-schedules/insights?days=30`：跨任务的透视。
 *
 * 回答的是**页面级**的问题——「我这些定时任务整体在哪儿失败、哪些失败是改提示词治不好的」，
 * 与 `scheduleAttempts`（一条任务的恢复战绩）互补：这里只给结论，动作仍然留在下面的任务行里。
 * `runs === 0` 表示这段时间一条任务都没跑过，界面给空态而不是一张空表。
 */
export interface ScheduleInsights {
  /** 实际生效的窗口天数（后端会把越界的 `days` 夹回来，界面显示它而不是本地那个期望值）。 */
  days: number;
  /** 窗口起点（UTC ISO）：`ranAt < since` 的轮次不算在内。 */
  since: IsoUtc;
  /** 窗口内的总轮次。 */
  runs: number;
  /** 窗口内真正跑过的任务数（不是任务总数：没跑过的任务不进这张卡）。 */
  tasks: number;
  /** 按停因分好的桶，轮次多的在前。 */
  byStopReason: StopReasonBucket[];
  /**
   * 该动手的具体任务（0.109.0）：只看 `max_steps`、只看启用中的任务、窗口内至少 2 轮，
   * 轮数降序、最多 5 条。空数组是正常结果——界面就不画这块名单。
   */
  targets: InsightTarget[];
  /**
   * 上一次「提高步数上限」的回访（0.110.0）：`null` = 没有可回看的变更（没改过 / 记录读不到），
   * 界面就不画那一块。有值时按 `verdict` 三态说一句「有没有用」。
   */
  capacity: CapacityFollowup | null;
  /** 全局结论（可能为空数组，界面空则不渲染这块）。 */
  advice: string[];
}
