import { ApiError } from './api';
import { builtinTools, clone, date, db, makeId, makeMemory, makeModel, makePersona, makePlugin, makeSession, persist } from './mock-data';
import { compact, context, decompress, requireSession, searchContext, sessionStats, stats } from './mock-context';
import { mockApprovals, mockCancel, mockLogs, mockResolve, mockStream } from './mock-turn';
import type { SessionSchedule, NewSessionSchedule, SessionSchedulePatch, ScheduleRun, ScheduleRunOutcome, ScheduleRunVerdict, ScheduleRunsPage, ScheduleRescue, ScheduleRescueRun, ScheduleStopReason, ScheduleInsights, InsightTarget, CapacityVerdict, StopReasonBucket, RecoveryAttempt, RecoveryAttemptsPage, RecoveryTrend, PromptVersion, PromptDiffLine, SchedulePrompt, InboxBatchResult, InboxBatchRow, InboxCall, InboxResponse, AppSettings, ApprovalAuditBucket, ApprovalAuditEvent, ApprovalAuditMetaView, ApprovalAuditPage, ApprovalAuditRollup, BlockDetails, PluginBundle, PluginCommandInfo, PluginCommandsView, PluginConfigDiff, PluginConfigDiffRow, PluginConfigHistory, PluginConfigRollback, PluginConfigVersion, PluginConfigVersionView, PluginGrantEvent, PluginGrantEvents, PluginGrantList, PluginGrantResult, PluginGrants, PluginGraph, PluginLogCounts, PluginLogCleared, PluginLogEntry, PluginLogList, PluginLogOrphan, PluginLogSession, PluginLogSessionSummary, PluginLogSessionsView, PluginStats, PluginStatsDaily, PluginStatsHistory, PluginStatsList, PluginStatsReset, HookCallCleared, HookCallEntry, HookCallList, PluginHookCall, PluginHookCallsView, PluginHookDetail, PluginHookTryInput, PluginHookTryResult, PluginInfo, PluginLintReport, PluginPageActionConfirmResult, PluginPageActionResponse, PageActionCancelResult, PendingPageActions, Json, AgentPreset, PresetApplied, PresetChange, PresetDownload, PresetExport, PresetExportSkill, PresetImport, PresetImportOptions, PresetImported, PresetInput, PresetSkillConflict, PresetList, PresetPreview, PresetSaved, PresetUndo, NetworkProbe, NetworkStatus, ChatBody, ChatEvent, Deleted, ExportFormat, MemoryHit, MemoryInput, MarketHealth, MarketPlan, MarketRepoList, MarketTrust, MarketUpgradeItem, MarketUpgradeReport, MarketUpgradeSkip, UpgradeAppliedItem, UpgradeFailedItem, UpgradePlan, UpgradePlanApplyReport, UpgradePlanItem, Message, MessageHit, Meta, ModelRow, Persona, PersonaInput, Provider, ProviderInput, ProviderKind, Session, SessionInput, DraftBucket, DraftPurgeReport, SkillDetail, SkillDraftDeleted, SkillDraftDetail, SkillDraftInput, SkillDraftListResult, SkillDraftPromoteResult, SkillDraftSummary, SkillListResult, SkillIndexStats, SkillSearchResult, SkillSummary, SkillUsageRow, SkillSaveInput, SkillSaveResult, SkillToggleResult, SkillDeleted, SkillUsageSummary, ToolCallInput, ToolCallResult, UploadedFile } from './types';

/**
 * 演示库的全局步数上限（0.109.0）：**钉在 8 步**。
 *
 * `initialSettings` 里是 12（0.96 时代的老默认），但透视卡那块「提高一档」需要一个真台阶：
 * 8 → 12 正好一档，按钮文案、浮层里的「现在 8 步 → 12 步」与 e2e 断言都按这个数写。
 * 只在演示库（`?demo=1`）覆盖；真后端那一路读 `/api/settings`，不经过这里。
 * 每次载入都钉一次——演示态刷新即回种子，验「提高一档」的人不必先手清 localStorage。
 */
const DEMO_MAX_TURN_STEPS = 8;
if (db.settings.maxTurnSteps !== DEMO_MAX_TURN_STEPS) {
  db.settings = { ...db.settings, maxTurnSteps: DEMO_MAX_TURN_STEPS };
}

/** 版本差：只比 major/minor/patch 三段数字，够用来判「在不在通道里」。 */
const driftOf = (installed: string, available: string): 'patch' | 'minor' | 'major' | null => {
  const parts = (value: string) => value.split('.').map(part => Number.parseInt(part.replace(/\D.*$/, ''), 10) || 0);
  const from = parts(installed);
  const to = parts(available);
  if (to[0] !== from[0]) return 'major';
  if (to[1] !== from[1]) return 'minor';
  if (to[2] !== from[2]) return 'patch';
  return null;
};

/** 插件设置深合并：`plugins` 一层 + `autoUpgrade` 再一层（只改通道时别把开关冲掉）。 */
const mergePluginSettings = (current: AppSettings['plugins'], patch: NonNullable<AppSettings['plugins']>) => {
  const merged: NonNullable<AppSettings['plugins']> = { ...(current ?? {}), ...patch };
  if (patch.autoUpgrade) {
    const fallback = { enabled: false, channel: 'patch' as const, trustRequired: true };
    merged.autoUpgrade = { ...(current?.autoUpgrade ?? fallback), ...patch.autoUpgrade };
  } else if (current?.autoUpgrade) {
    merged.autoUpgrade = current.autoUpgrade;
  }
  return merged;
};

const deleted = (id: string): Deleted => ({ ok: true, deleted: id });
const files = new Map<string, File>();
/** 演示模式下已裁决的收件箱条目：拒绝 / 允许后就从下一次 GET 里消失。 */
const inboxResolved = new Set<string>();
/** 演示页面动作的寿命起点：只定一次，过期后不再复活（和后端的一次性令牌一致）。 */
let mockPageExpiresAt = 0;
/**
 * 演示收件箱里可能出现的两个 id：批量裁决要判「这个 id 认识吗」。
 *
 * 与 `approvalsInbox` 里现搭的两条同源；导出成常量只是为了让离线批量分支不用把
 * 整个 `InboxItem` 再拼一遍（拼出来的 `resolve` 调用对批量分支毫无用处）。
 */
const INBOX_SEED_IDS = ['apr_mock_tool', 'pa_mock_page'] as const;
const find = <T extends { id: string }>(items: T[], id: string, label: string) => {
  const result = items.find(item => item.id === id);
  if (!result) throw new Error(`找不到${label}`);
  return result;
};
/** 演示插件页面能用的动作：本插件工具，最多 8 个（和后端 `MAX_PAGE_ACTIONS` 一致）。 */
const mockPageActions = (plugin: PluginInfo) =>
  plugin.tools.slice(0, 8).map(tool => tool.name);
/** 其中需要宿主二次确认的非只读工具；与清单的 `confirm` 同义。 */
const mockPageConfirm = (plugin: PluginInfo) =>
  plugin.tools.filter(tool => !tool.readOnly).slice(0, 8).map(tool => tool.name);
/** 演示模式的待确认令牌：只存在内存里，刷新页面即失效（和真后端一致）。 */
const mockPageApprovals = new Map<string, { plugin: string; page: string; tool: string; args: Record<string, unknown>; created: number }>();
/** 演示模式下的令牌寿命，与后端 `PAGE_APPROVAL_TTL` 对齐。 */
const MOCK_PAGE_APPROVAL_TTL_MS = 120_000;
/**
 * 演示模式下「已经裁决过」的令牌：真后端把它落库了（迁移 v15），重启也不忘；
 * 这里只记 id，够区分「没发过 / 已裁决 / 已过期」三种失败——它们在前端是三条不同文案。
 */
const mockPageResolved = new Set<string>();
const MOCK_PAGE_APPROVAL_MAX = 50;
/** 演示模式的种子只放一次：撤掉之后列表就该真的变空，而不是下一轮又冒出来一条。 */
let mockPageSeeded = false;
/** 演示模式里的配置历史：内存留档，够驱动「历史版本」那块 UI。 */
type MockPluginVersion = PluginConfigVersion & { values: Record<string, unknown> };
const pluginHistory = new Map<string, MockPluginVersion[]>();
const maskedSecret = '••••';
const maskPluginValues = (values: Record<string, unknown>) =>
  Object.fromEntries(Object.entries(values).map(([key, value]) => [key, key === 'api_key' ? maskedSecret : value]));
function recordPluginVersion(id: string, values: Record<string, unknown>) {
  const versions = pluginHistory.get(id) ?? [];
  const previous = versions[0]?.values ?? {};
  const keys = Object.keys(values).sort();
  const changed = versions.length === 0 ? keys : keys.filter(key => JSON.stringify(previous[key]) !== JSON.stringify(values[key]));
  const file = `${new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z')}-${(Date.now() % 0xffffff).toString(16).padStart(6, '0')}.json`;
  versions.unshift({ savedAt: date(), file, keys, changed, values: clone(values) });
  pluginHistory.set(id, versions.slice(0, 20));
}
function requirePluginVersion(id: string, file: string): MockPluginVersion {
  find(db.plugins, id, '插件');
  const version = (pluginHistory.get(id) ?? []).find(item => item.file === file);
  if (!version) throw new Error(`没有历史版本 ${file}`);
  return version;
}
const textOf = (message: Message) => message.parts.map(part => 'text' in part ? part.text : part.name ?? '').join(' ');
function sessionSnapshot(session: Session): Session {
  const messages = db.messages[session.id] ?? [];
  return { ...clone(session), messageCount: messages.length, lastMessageAt: messages.at(-1)?.createdAt ?? null, lastMessagePreview: messages.at(-1) ? textOf(messages[messages.length - 1]).slice(0, 120) : null };
}
function applySessionInput(session: Session, input: SessionInput) {
  const { archived, title, personaId, providerId, modelId, systemPromptOverride, workspaceDir, pinned, skills } = input;
  if (title?.trim()) session.title = title.trim().slice(0, 120);
  if (personaId?.trim()) session.personaId = personaId.trim();
  if (providerId?.trim()) session.providerId = providerId.trim();
  if (modelId?.trim()) session.modelId = modelId.trim();
  if (systemPromptOverride !== null && systemPromptOverride !== undefined) session.systemPromptOverride = systemPromptOverride;
  if (workspaceDir !== null && workspaceDir !== undefined) session.workspaceDir = workspaceDir.trim() || db.settings.workspaceRoot;
  if (typeof archived === 'boolean') session.status = archived ? 'archived' : 'active';
  if (typeof pinned === 'boolean') session.pinned = pinned;
  // 技能白名单：与后端同一套归一口径（去重、按字母序、最多 32 项）。`[]` 是「移除该键」而不是空数组，
  // 这样「不限技能」和「一个技能都不给」在 meta 上长得一样——后端就是这么定的。
  if (skills !== undefined) {
    const next = [...new Set(skills.map(name => name.trim()).filter(Boolean))]
      .slice(0, 32).sort((left, right) => left.localeCompare(right));
    const meta: Record<string, Json> = session.meta && typeof session.meta === 'object' && !Array.isArray(session.meta)
      ? { ...(session.meta as Record<string, Json>) }
      : {};
    if (next.length) meta.skills = next; else delete meta.skills;
    session.meta = meta;
  }
}
function saveProvider(input: ProviderInput, id = input.id ?? makeId('prov_'), isUpdate = false): Provider {
  const current = isUpdate ? find(db.providers, id, '提供商') : db.providers.find(item => item.id === id);
  const kind = input.kind ?? current?.kind ?? 'open_ai';
  const bases: Record<ProviderKind, string> = { open_ai: 'https://api.openai.com/v1', anthropic: 'https://api.anthropic.com', gemini: 'https://generativelanguage.googleapis.com/v1beta', minimax: 'https://api.minimax.io/v1', jev: 'https://jevapi.net/api/v1', mock: 'mock://local' };
  const models = input.models ? input.models.filter(model => model.id.trim()).map(model => makeModel({ ...model, id: model.id.trim(), displayName: model.displayName.trim() || model.id.trim() })) : current?.models;
  if (!models?.length) throw new Error('至少保留一个有效的模型');
  const key = input.apiKey?.trim();
  const entry: Provider = {
    id, name: input.name?.trim() || current?.name || `${kind} 提供商`, kind, models,
    baseUrl: input.baseUrl?.trim().replace(/\/+$/, '') || current?.baseUrl || bases[kind],
    apiKey: key ? (key.length <= 4 ? '••••' : `••••••••${key.slice(-4)}`) : current?.apiKey ?? null,
    headers: input.headers ?? current?.headers ?? {}, enabled: input.enabled ?? current?.enabled ?? true,
    createdAt: current?.createdAt ?? date(), updatedAt: date(),
  };
  db.providers = [...db.providers.filter(item => item.id !== id), clone(entry)];
  persist('providers', db.providers);
  return clone(entry);
}
/** 演示模式的人设落库辅助：新建/更新共用，`isUpdate` 时先确认 id 存在。 */
function savePersona(input: PersonaInput, id = input.id ?? makeId('persona_'), isUpdate = false) {
  const current = isUpdate ? find(db.personas, id, '人设') : db.personas.find(item => item.id === id);
  const name = input.name?.trim() || current?.name;
  if (!name) throw new Error('请填写人设名称');
  const entry = { ...(current ?? makePersona(id, name, input.systemPrompt ?? '')), ...clone(input), id, name, updatedAt: date() };
  db.personas = [...db.personas.filter(item => item.id !== id), entry];
  persist('personas', db.personas);
  return clone(entry);
}
/**
 * 演示模式的会话预设：内存数组，增删改都改这一份（刷新页面回到这两条种子，和后端「重启即种子」一致）。
 * 形状对齐 `AgentPreset`；`providerId` / `modelId` 留 null = 跟随会话。
 */
let presetRows: AgentPreset[] = [
  {
    id: 'preset_review', name: '代码审查', description: '工具白名单 + 低温度，专门挑毛病。',
    systemPrompt: '你是严格的代码审查者：先给结论，再按严重程度列出问题，每条都给出可执行的修改建议。',
    providerId: null, modelId: null,
    temperature: 0.3, topP: 0.95, maxTokens: 8192,
    approval: 'ask', allowedTools: ['time_now'], skills: ['code-review'], memoryScope: 'session',
    timeAwareness: true, autoCompact: true,
    promptTemplate: null, workspaceDir: null,
    useCount: 4, lastUsedAt: '2026-11-30T09:12:00.000Z',
    createdAt: date(), updatedAt: date(),
  },
  {
    id: 'preset_copy', name: '产品文案', description: '高温度 + 工具不限，用来打磨措辞。',
    systemPrompt: '你是产品文案编辑：给三个不同语气的版本，并标注各自适合的场景。',
    providerId: null, modelId: null,
    temperature: 0.8, topP: 1, maxTokens: 4096,
    approval: 'auto', allowedTools: [], skills: [], memoryScope: 'off',
    timeAwareness: false, autoCompact: false,
    promptTemplate: null, workspaceDir: null,
    useCount: 0, lastUsedAt: null,
    createdAt: date(), updatedAt: date(),
  },
];
/**
 * 演示用的「描述都够长」开关（0.87.0，只服务 e2e 的负向断言）。
 *
 * 为什么开关必须在 mock 里、而不是页面上：`thinDescription` 的真判据（`description` trim 后
 * 少于 12 个字符）只在后端算一份，页面只负责把布尔翻成人话。要验「一条薄技能都没有」时的
 * 顶栏文案，能改的只能是「后端会回什么」——也就是这里手写的演示布尔；页面上不许有
 * 「自己把 short 当 thick」的分支，否则那两个判据当场分家。
 *
 * 两种拨法，都只影响**下一次** `GET /api/skills`（以及台账里的薄标记）：
 * - 打开 `/skills?demo=1&thin=none`：URL 开关，给人手动看空结论；
 * - e2e 里 `window.__lumenThinSuppressed = true` 再让页面重取一次清单：不用导航，
 *   所以能在同一个页组里先看正向、再看负向（页面本身不新增任何状态）。
 */
const thinSuppressed = (): boolean => {
  if (typeof window === 'undefined') return false;
  if ((window as { __lumenThinSuppressed?: boolean }).__lumenThinSuppressed === true) return true;
  return new URLSearchParams(window.location.search).get('thin') === 'none';
};
/** 演示里的「这颗技能描述算不算短」：种子上手写的布尔 + 上面那个演示开关，仍不是字符数判据。 */
/** 演示技能的详情形状：正文就是种子里的 `content`，frontmatter 只回 `name` / `description`。 */
const skillDetailOf = (row: MockSkillRow): SkillDetail => ({
  summary: clone({ ...row, content: undefined, thinDescription: thinOf(row) } as unknown as SkillSummary),
  frontmatter: { name: row.name, description: row.description },
  body: row.content,
});
/** 描述缺省时的回落：与后端一致取正文第一行（去掉 markdown 标题符号）。 */
const firstLine = (body: string): string => (body.split('\n').find(line => line.trim().length > 0) ?? '').replace(/^#+\s*/, '');
const thinOf = (row: { thinDescription?: boolean }): boolean =>
  row.thinDescription === true && !thinSuppressed();
/**
 * 演示模式的技能库：真后端读的是磁盘上的 `SKILL.md`，离线没有可回放的副本，
 * 这里给几条只读种子，让「会话预设」的技能白名单在 mock 下也能点（技能页同样受益）。
 * `content` 是正文（`SKILL.md` 原文）：只在「连同技能一起导出」与导入落盘时用，
 * `GET /api/skills` 的列表响应里不带它。
 *
 * `thinDescription` 是**手写的演示值**，不改判据：真判据（`description` trim 后 < 12 字符）
 * 只在后端算，这里直接给布尔，免得 mock 里出现第二套「几个字算短」的口径。
 * 手写的布尔必须和同一行的 `description` 自洽（演示里看得见那行字），所以两条薄技能
 * （`doc-draft` 的「起草文档」、`quick-note` 的「随手记」）说明都只有四个字：
 * 这也正是复盘条上「描述短」标记要解释的那类条目。
 */
type MockSkillRow = SkillSummary & { content: string };
let skillRows: MockSkillRow[] = [
  {
    name: 'code-review', description: '按严重程度挑代码问题，每条给可执行建议。', enabled: true, bytes: 640,
    updatedAt: date(), path: '/mock/skills/code-review/SKILL.md', warnings: [],
    thinDescription: false,
    content: '按严重程度挑代码问题：先给结论，再按 P0/P1/P2 列出问题，每条都给出可执行的修改建议。',
  },
  {
    // 演示「被挑中却没读过 + 描述太短」：四个字的说明，模型看不出该不该用它 —— 于是它
    // 进了复盘名单（`kind` 还是 newcomer，见下面的 `MOCK_USAGE_NEWCOMER_HINTS`）。
    // 说明必须和 `thinDescription: true` 自洽（演示里这行字是给人看得见的）。
    name: 'doc-draft', description: '起草文档', enabled: true, bytes: 512,
    updatedAt: date(), path: '/mock/skills/doc-draft/SKILL.md', warnings: [],
    thinDescription: true,
    content: '起草文档：先列三级结构，再逐节写正文；润色时保留原意，只改措辞与顺序。',
  },
  {
    // 演示「描述太短」：3 个字，模型看不出什么时候该挑它——这正是列表里要提示的那类条目。
    name: 'quick-note', description: '随手记', enabled: true, bytes: 288,
    updatedAt: date(), path: '/mock/skills/quick-note/SKILL.md', warnings: [],
    thinDescription: true,
    content: '随手记：把用户临时交代的事记成一行，带上负责人和截止时间，回报时逐条对账。',
  },
];

/**
 * 演示翻页用的薄缺口：60 条「描述太短、被挑中却一次没读」的种子技能。
 *
 * 为什么要这么多：真后端把薄缺口名单按页切（缺省一页 50），而演示里原来只有两条薄技能——
 * 「还有 N 条 · 再取 50」在 demo 下永远不会出现，翻页这条路径等于没得看。60 条正好跨过
 * 一页（第一页 50、第二页 10）：`matched = 60`、`hasMore` 先真后假，演示能走完一次完整翻页。
 *
 * 为什么也塞进 `skillRows`（而不是只活在台账里）：chip 点了要走和左栏同一个 `select` →
 * `readSkill(name)`，技能库里没有这个名字会当场弹「读不到」。它们只能是**真的技能**，
 * 只是描述短得没法让模型判断该不该用——这正是复盘条要解释的那类条目。
 * `thinDescription` 仍是手写的演示布尔（判据在后端），和这里的五个字说明自洽。
 */
const MOCK_THIN_PAGE_COUNT = 60;
const MOCK_THIN_PAGE_PREFIX = 'demo-thin-';
skillRows = [
  ...skillRows,
  ...Array.from({ length: MOCK_THIN_PAGE_COUNT }, (_, index): MockSkillRow => {
    const name = `${MOCK_THIN_PAGE_PREFIX}${String(index + 1).padStart(2, '0')}`;
    return {
      name, description: '演示薄缺口', enabled: true, bytes: 256,
      updatedAt: date(), path: `/mock/skills/${name}/SKILL.md`, warnings: [],
      thinDescription: true,
      content: '演示用技能：只用来演示复盘条的分页，不参与任何真实流程。',
    };
  }),
];

/**
 * 检索索引的离线替身，规则与 `crates/lumen-store/src/skill_index.rs` 逐条对齐：
 *
 * - 中日韩按「单字 + 相邻双字」切，拉丁/数字整词小写（单字符词丢弃）；
 * - 查询里只要有双字/整词，就把单字全丢掉（「关键词」不会命中「关键字」）；
 * - AND 语义，命中分 = 每个 token 计 1（df ≤ 3 的稀有词计 2）+ 名字/说明命中每题 3；
 * - 命中行最多 3 条、每行截 160 字符，只回纯文本，高亮由页面按查询子串自己算。
 *
 * 演示模式没有磁盘可读，每次按当前 `skillRows` 重建索引；`refreshed` 恒 0
 * （真后端也只有指纹变了的篇才算重读）。
 */
const MOCK_HIT_LINES = 3;
const MOCK_HIT_LINE_CHARS = 160;
const MOCK_RARE_DF = 3;
const MOCK_FIELD_WEIGHT = 3;

/** 中日韩统一表意文字 + 假名 + 谚文：这些文字没有空格分词，只能按字切。 */
const CJK_RANGES: ReadonlyArray<readonly [number, number]> = [
  [0x3040, 0x30ff], [0x3400, 0x4dbf], [0x4e00, 0x9fff],
  [0xf900, 0xfaff], [0xac00, 0xd7af], [0x20000, 0x2fa1f],
];
const isCjkCode = (code: number): boolean => CJK_RANGES.some(([from, to]) => code >= from && code <= to);
const isWordChar = (ch: string): boolean => /[\p{L}\p{N}]/u.test(ch);

/** 把一段文本切成检索用的 token。 */
function tokenizeText(text: string): string[] {
  const out: string[] = [];
  let word = '';
  let lastCjk: string | undefined;
  const flush = (): void => {
    // 长度 < 2 的单字母/单数字噪声太大，直接丢。
    if ([...word].length >= 2) out.push(word);
    word = '';
  };
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    const lower = ch.toLowerCase();
    if (isCjkCode(code)) {
      flush();
      out.push(lower);
      if (lastCjk !== undefined) out.push(lastCjk + lower);
      lastCjk = lower;
    } else if (isWordChar(ch)) {
      lastCjk = undefined;
      word += lower;
    } else {
      flush();
      lastCjk = undefined;
    }
  }
  flush();
  return out;
}

/** 去重（保留首次出现顺序），打分与命中行才稳定。 */
function uniqueTokens(text: string): string[] {
  return [...new Set(tokenizeText(text))];
}

/** 单个中日韩字符。 */
function isSingleCjk(token: string): boolean {
  const chars = [...token];
  return chars.length === 1 && isCjkCode(chars[0].codePointAt(0) ?? 0);
}

/** 查询 token：有双字/整词时丢掉单字，只查单字时才退回单字。 */
function queryTokensOf(text: string): string[] {
  const all = uniqueTokens(text);
  const strong = all.filter(token => !isSingleCjk(token));
  return strong.length > 0 ? strong : all;
}

const clipHitLine = (line: string): string => {
  const chars = [...line];
  return chars.length > MOCK_HIT_LINE_CHARS ? `${chars.slice(0, MOCK_HIT_LINE_CHARS).join('')}…` : line;
};

interface MockSkillDoc {
  name: string;
  description: string;
  enabled: boolean;
  tokens: string[];
  fieldTokens: string[];
  lines: string[];
}

interface MockSkillIndex {
  key: string;
  docs: MockSkillDoc[];
  postings: Map<string, number[]>;
}

let mockSkillIndexCache: MockSkillIndex | undefined;

/**
 * 按当前技能行建表；`name:bytes:updatedAt` 没变就复用上次的表（与后端指纹同一口径）。
 * 行被改过（保存/导入）时 key 变化，自动重建。
 */
function mockSkillIndexNow(): MockSkillIndex {
  const key = skillRows.map(row => `${row.name}:${row.bytes}:${row.updatedAt}`).sort().join('|');
  if (mockSkillIndexCache?.key === key) return mockSkillIndexCache;
  const docs = [...skillRows]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map(row => ({
      name: row.name,
      description: row.description,
      enabled: row.enabled,
      tokens: uniqueTokens(row.content),
      fieldTokens: uniqueTokens(`${row.name} ${row.description}`),
      lines: row.content.split('\n').map(line => line.trim()).filter(line => line.length > 0),
    }));
  const postings = new Map<string, number[]>();
  docs.forEach((doc, index) => {
    // 字段 token 也进倒排：只出现在名字里的词同样要搜得到，查询侧再按字段命中加权。
    for (const token of [...doc.fieldTokens, ...doc.tokens]) {
      const list = postings.get(token) ?? [];
      if (list[list.length - 1] !== index) list.push(index);
      postings.set(token, list);
    }
  });
  mockSkillIndexCache = { key, docs, postings };
  return mockSkillIndexCache;
}

/** `GET /api/skills/search` 的离线替身：形状与打分口径都对齐后端。 */
function mockSkillSearch(input: string, limit = 10): SkillSearchResult {
  const queryText = input.trim();
  if (!queryText) throw new ApiError(400, 'q 不能为空');
  const clamped = Math.min(50, Math.max(1, Math.trunc(limit) || 10));
  const index = mockSkillIndexNow();
  const tokens = queryTokensOf(queryText);
  const scanned = index.docs.length;
  const empty: SkillSearchResult = { query: queryText, total: 0, scanned, refreshed: 0, partial: false, hits: [] };
  if (tokens.length === 0) return empty;
  const lists = tokens.map(token => index.postings.get(token));
  // 任何一个 token 全库都没有 → 不可能有命中（AND 语义）。
  if (lists.some(list => !list)) return empty;
  const postings = lists as number[][];
  const shortest = postings.reduce((best, list, at) => (list.length < postings[best].length ? at : best), 0);
  const lower = queryText.toLowerCase();
  const ranked: Array<{ doc: MockSkillDoc; score: number }> = [];
  for (const docIndex of postings[shortest]) {
    if (!postings.every(list => list.includes(docIndex))) continue;
    const doc = index.docs[docIndex];
    let score = 0;
    tokens.forEach((token, at) => { score += postings[at].length <= MOCK_RARE_DF ? 2 : 1; });
    // 名字/说明命中再加权：字段命中比正文命中更说明「这篇讲的就是它」。
    for (const token of tokens) if (doc.fieldTokens.includes(token)) score += MOCK_FIELD_WEIGHT;
    ranked.push({ doc, score });
  }
  ranked.sort((a, b) => b.score - a.score || a.doc.name.localeCompare(b.doc.name));
  const hits = ranked.slice(0, clamped).map(({ doc, score }) => ({
    name: doc.name,
    description: doc.description,
    enabled: doc.enabled,
    score,
    lines: doc.lines
      .filter(line => {
        const lowerLine = line.toLowerCase();
        return lowerLine.includes(lower) || tokens.some(token => lowerLine.includes(token));
      })
      .slice(0, MOCK_HIT_LINES)
      .map(clipHitLine),
  }));
  return clone({ query: queryText, total: ranked.length, scanned, refreshed: 0, partial: ranked.length > hits.length, hits });
}

/** `GET /api/skills/index` 的离线替身：按当前技能行算一篇合理的索引规模。 */
function mockSkillIndexStats(): SkillIndexStats {
  const index = mockSkillIndexNow();
  let postings = 0;
  for (const list of index.postings.values()) postings += list.length;
  return {
    docs: index.docs.length,
    tokens: index.postings.size,
    postings,
    droppedDocs: 0,
    droppedTokens: 0,
    refreshed: 0,
  };
}

/**
 * 演示台账的「从没被用上」规则：名字升序后每三条跳过一条。
 *
 * 演示里有三条种子技能（`code-review` / `doc-draft` / `quick-note`），升序第三条
 * （`quick-note`）因此不进台账——它就是「存在但没被用上」的演示条目；其余两条进 items，
 * 一条 newcomer（`doc-draft`）、一条 stale（`code-review`），复盘条两组都分得出来。
 * 注意：跳过的条目也不进复盘名单，所以「描述短」（`quick-note`）与
 * 「描述短 + 被冷落」（`doc-draft`）在演示里是两回事，`totals.thinGaps` 只数后者。
 */
const MOCK_USAGE_UNUSED_EVERY = 3;
/** 演示台账的「冷落」规则：用过的技能里每三条挑一条记成「一次都没读过」，保证复盘条不是空态。 */
const MOCK_USAGE_COLD_EVERY = 3;
/**
 * 演示台账的「新来的」规则：名字里带这些片段的技能（`doc-draft`）算窗口内首次被看见，
 * 其余算窗口之前就存在。按名字取而不是按下标取，是因为 items 会按计数重排、下标不稳。
 */
const MOCK_USAGE_NEWCOMER_HINTS = ['draft', 'new'];
/** 「新来的」首次被看见落在窗口里的位置：6 小时前（任何 `days ≥ 1` 都在窗口内）。 */
const MOCK_USAGE_NEWCOMER_AGE_HOURS = 6;
/** 「一直被跳过」的首次被看见时刻：窗口起点再往前 30 天，任何 `days` 都算窗口之前。 */
const MOCK_USAGE_STALE_BACK_DAYS = 30;
/** 复盘名单的长度上限（与后端 `SKILL_USAGE_GAPS_MAX` 同一个数：数组截断，不影响 totals.gaps）。 */
const MOCK_USAGE_GAPS_MAX = 20;
/**
 * 薄视图一页的缺省条数（与后端 `SKILL_USAGE_THIN_GAPS_MAX` 同一个数：50）。
 *
 * 0.86.0 起这不是「数组上限」而是「页大小」：`limit` 可以显式给到 200，`offset` 往后翻，
 * 所以演示里的 60 条薄缺口能分两页看完（50 + 10）。
 */
const MOCK_USAGE_THIN_PAGE = 50;
/**
 * 演示台账里「被白名单挡掉」的次数（0.89.0）：按名字钉几个 > 0 的行，其余为 0。
 *
 * 为什么必须有几个 > 0：这一列在 0 时显示 `—`（不写 `0`），所以**没有正数就看不出这一列存在**；
 * 演示要能同时看到「有数字」「是 `—`」两种形态，hint 也才有东西可解释。
 * 为什么按名字而不是按散列：`blocked` 是配置（会话/预设白名单）的后果，不是用量散列的一部分；
 * 散列推导会得出「每个技能都被挡过一点」的假象，反而解释不了「为什么只有这几条有数字」。
 * 名字必须是**会进 items 的**技能（`skillRows` 里真有的名字）：台账只列「用过的」名字，
 * 凭空造一个不会出现在 items 里；被「每三条跳一条」跳过的名字（如 `quick-note`）同理不会出现，
 * 钉在它上面的数字既看不见也不进 `totals.blocked`——`totals.blocked` 一律由 items 求和得出。
 */
const MOCK_USAGE_BLOCKED: Record<string, number> = { 'doc-draft': 3, 'code-review': 1 };


/**
 * `GET /api/skills/usage` 的离线替身：从当前演示技能列表推导，不写死假数字。
 *
 * 与后端同构的几点：没被用过的技能**不出现在 items 里**；`totals` 是 items 的求和
 * （`skills` 即用过的那几条）；`unread = max(picked - read, 0)` 是派生列；
 * `gaps` 由同一批 items 现算（过滤 `unread > 0` → 按 `gap` 降序、同分薄的在前、再按名字升序 → 截 20），
 * `totals.gaps` / `totals.newcomers` / `totals.thinGaps` 数的是截断前的全量，和
 * `crates/lumen-store/src/skill_usage.rs` 的 `gaps_from` 逐条对齐。计数由技能名的散列推导，
 * 所以同一个技能每次回放的数字稳定，只是随 `days` 略增。
 *
 * `kind` 与后端同一判据：`firstSeenAt` 落在窗口内 → `newcomer`（还没轮到），否则 `stale`（一直被跳过）。
 * 演示里至少有一条 newcomer（名字带 `draft`/`new` 的那条），所以复盘条两组都非空。
 * `thinDescription` 不在这里重算判据：直接从技能种子上手写的布尔搬过来（同一把尺子在后端），
 * 所以 `doc-draft`（「起草文档」，四个字）既是 newcomer gap，也带「描述短」标记。
 *
 * `thinOnly`（0.85.0）与后端同一口径：**只换名单，不动分母**——`gaps` 只留
 * `thinDescription === true` 的那几条（截断上限仍是 20），`items` 与 `totals` 原样返回
 * （`totals.gaps` / `newcomers` / `thinGaps` 都是全量，筛选态下继续当分母用），
 * 并在响应里回显 `thinOnly`，让前端能确认自己拿到的是筛过的视图。
 *
 * `limit` / `offset`（0.86.0）与后端同一套分页语义：**先筛（薄）→ 排序 → 再切片**，
 * 所以第 2 页的条目和第 1 页不会重样、也不会因为「先截断再筛」而漏掉；`totals` 仍是全量，
 * `matched` 才是「这一屏视图一共几条」，`hasMore` 由 `offset + gaps.length < matched` 算。
 * 越界值不静默夹取：`limit` 不在 1–200、`offset` 不是 ≥0 的整数都按 400 抛，
 * 与真后端同文案——演示模式下也能提前撞出前端拼接的错误。
 *
 * `blocked`（0.89.0）只在 `MOCK_USAGE_BLOCKED` 钉过的两行上 > 0，`totals.blocked` 由 items 求和：
 * 演示里既有「有数字」的行，也有显示 `—` 的行，页面那两种形态都看得见。
 */
function mockSkillUsage(
  days = 7,
  { thinOnly = false, limit, offset }: { thinOnly?: boolean; limit?: number; offset?: number } = {},
): SkillUsageSummary {
  if (!Number.isInteger(days) || days < 1 || days > 365) {
    throw new ApiError(400, 'days 必须是 1–365 的整数', 'bad_request');
  }
  if (limit !== undefined && (!Number.isInteger(limit) || limit < 1 || limit > 200)) {
    throw new ApiError(400, 'limit 必须是 1–200 的整数', 'bad_request');
  }
  if (offset !== undefined && (!Number.isInteger(offset) || offset < 0)) {
    throw new ApiError(400, 'offset 必须是 ≥0 的整数', 'bad_request');
  }
  const now = Date.now();
  const sinceMs = now - (days - 1) * 86_400_000;
  const since = new Date(sinceMs).toISOString().slice(0, 10);
  const newcomerAt = new Date(now - MOCK_USAGE_NEWCOMER_AGE_HOURS * 3_600_000).toISOString();
  const staleAt = new Date(sinceMs - MOCK_USAGE_STALE_BACK_DAYS * 86_400_000).toISOString();
  const rows: SkillUsageRow[] = [];
  // 只数「真正进了台账」的行：被跳过的条目不参与冷落分档，否则空档会跟着技能总数漂移。
  let used = 0;
  [...skillRows]
    .sort((left, right) => left.name.localeCompare(right.name))
    .forEach((row, index) => {
      // 分页演示的那 60 条不受「每三条跳一条」影响：它们是这一页的素材，少一条就凑不满两页。
      const paging = row.name.startsWith(MOCK_THIN_PAGE_PREFIX);
      if (!paging && index % MOCK_USAGE_UNUSED_EVERY === MOCK_USAGE_UNUSED_EVERY - 1) return;
      let seed = 7;
      for (const ch of row.name) seed = (seed * 31 + (ch.codePointAt(0) ?? 0)) % 1_000_003;
      const picked = 1 + (seed % 3) + Math.floor(days / 7);
      const searched = picked + 2 + (seed % 4) + Math.floor(days / 7);
      // 新来的：刚被装配看见，本来就没轮到读，read 恒 0 —— 这是「还没轮到」，不是「冷落」。
      const newcomer = MOCK_USAGE_NEWCOMER_HINTS.some(hint => row.name.toLowerCase().includes(hint));
      // read 恒 ≤ picked：读过的一定先被挑中过。冷落档整条 read = 0，演示里才有一个真缺口。
      // 分页演示的那 60 条也固定 read = 0：翻页素材必须条条都是缺口，否则第二页会缩水。
      const cold = paging || newcomer || used % MOCK_USAGE_COLD_EVERY === 0;
      const read = cold ? 0 : 1 + (seed % picked);
      const ageHours = 1 + (seed % Math.max(1, Math.floor(days * 20)));
      used += 1;
      rows.push({
        skill: row.name,
        picked,
        searched,
        read,
        // 0.89.0：被白名单挡掉的次数单独一列，既不进 `unread` 也不进 `gap`——
        // 它发生在「进清单」之前，混进「挑中了没读」会让那个漏斗再也解释不清。
        blocked: MOCK_USAGE_BLOCKED[row.name] ?? 0,
        unread: Math.max(picked - read, 0),
        lastAt: new Date(Math.max(sinceMs, now - ageHours * 3_600_000)).toISOString(),
        firstSeenAt: newcomer ? newcomerAt : staleAt,
      });
    });
  const items = rows.sort((left, right) =>
    (right.picked + right.searched + right.read) - (left.picked + left.searched + left.read)
    || left.skill.localeCompare(right.skill));
  // 复盘：和主表同一批行，先记住全量再截断——`totals.gaps` 回答「有几个」，数组回答「先看哪几个」。
  // `kind` 与后端同一个判据：首次被看见落在窗口内（含从没登记过、`firstSeenAt` 为空）→ newcomer。
  // `thinDescription` 也不在这里算判据：照抄技能种子上那个手写的布尔（判据在后端），
  // 台账里有、技能库里没有的名字按 `false`（「不知道」不等于「描述有问题」）。
  const thinNames = new Set(skillRows.filter(row => thinOf(row)).map(row => row.name));
  const allGaps = items
    .filter(item => item.unread > 0)
    .map(item => ({
      skill: item.skill, picked: item.picked, read: item.read, gap: item.unread,
      kind: (item.firstSeenAt && Date.parse(item.firstSeenAt) >= sinceMs ? 'newcomer' : 'stale') as 'newcomer' | 'stale',
      thinDescription: thinNames.has(item.skill),
    }))
    // 排序与后端 `gaps_from` 一致：`gap` 降序 → 同分描述薄的在前 → 名字升序。
    .sort((left, right) => right.gap - left.gap
      || Number(right.thinDescription) - Number(left.thinDescription)
      || left.skill.localeCompare(right.skill));
  // 先筛再截断：薄条可能排在 20 条之外（gap 小的那些），先截断会把它们直接丢掉——
  // 这正是 0.85.0 修的那个「被截断在组内几颗之外」的缺口。0.86.0 起「截断」变成「分页」：
  // 同一个顺序上按 `offset/limit` 切片，`matched` 记下这一屏一共几条，供翻页用。
  const viewGaps = thinOnly ? allGaps.filter(gap => gap.thinDescription) : allGaps;
  const pageLimit = limit ?? (thinOnly ? MOCK_USAGE_THIN_PAGE : MOCK_USAGE_GAPS_MAX);
  const pageOffset = offset ?? 0;
  const gaps = viewGaps.slice(pageOffset, pageOffset + pageLimit);
  const sum = items.reduce(
    (acc, item) => ({
      picked: acc.picked + item.picked,
      searched: acc.searched + item.searched,
      read: acc.read + item.read,
      // 挡掉不进 `gap`（`allGaps` 仍只由 `unread > 0` 算），但要在 totals 里给出全量：
      // 页面用它决定「挡掉」那一列的解释要不要显示，0 时整句不出现。
      blocked: acc.blocked + (item.blocked ?? 0),
      skills: acc.skills + 1,
    }),
    { picked: 0, searched: 0, read: 0, blocked: 0, skills: 0 },
  );
  const totals = {
    ...sum,
    gaps: allGaps.length,
    newcomers: allGaps.filter(gap => gap.kind === 'newcomer').length,
    // 与 `totals.gaps` 同口径：截断前的全量（数组里的薄条数只回答「先看哪几颗」）。
    thinGaps: allGaps.filter(gap => gap.thinDescription).length,
  };
  return clone({
    days, thinOnly, since, items, gaps, totals,
    // 分页三件套与页参数一起回显：前端不自己算边界（`offset + 本页条数` 才是它已经拿到的前缀长度）。
    matched: viewGaps.length,
    hasMore: pageOffset + gaps.length < viewGaps.length,
    limit: pageLimit,
    offset: pageOffset,
  });
}
/**
 * 演示模式的候选技能（draft）：真后端把它们存在 `<data_dir>/skills/_drafts/<name>.md`，
 * 这里用一张内存 Map 同构地回放。种子 1–2 条，`proposedAt` 必须是过去的时间——
 * 界面会把它渲染成「来自会话 · MM-DD HH:mm」，用未来时间当种子会露馅。
 *
 * `body` 只在「查看 / 采纳」时用，列表响应里不带它（和真后端的 `DraftSummary` 一致）。
 *
 * `thinDescription` 同样是手写的演示值（判据在后端，见 `SkillSummary` 的注释）：
 * `old-build-notes` 的描述故意只有 9 个字，用来演示候选列表里的「描述太短」提示。
 */
type MockSkillDraftRow = Omit<SkillDraftSummary, 'ageDays' | 'bucket'> & { body: string };
const DRAFT_LIMIT = 200;
const DRAFT_NAME_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const hoursAgo = (hours: number) => new Date(Date.now() - hours * 3_600_000).toISOString();
const draftBytes = (body: string) => new TextEncoder().encode(body).length;
/** 分档阈值（天）：与后端同一口径，`< 7` 新鲜 / `7–29` 陈旧 / `>= 30` 沉睡。 */
const DRAFT_STALE_DAYS = 7;
const DRAFT_SLEEPING_DAYS = 30;
/**
 * 距最后一次改动的整天数：按 `updatedAt` 向下取整（真后端就是这么算 `ageDays` 的）。
 * 未来时间（时钟跑偏）不出现负数，夹成 0。
 */
const draftAgeDays = (row: MockSkillDraftRow): number =>
  Math.max(0, Math.floor((Date.now() - Date.parse(row.updatedAt)) / 86_400_000));
const draftBucket = (ageDays: number): DraftBucket =>
  ageDays < DRAFT_STALE_DAYS ? 'fresh' : ageDays < DRAFT_SLEEPING_DAYS ? 'stale' : 'sleeping';
const seedDraft = (row: Omit<MockSkillDraftRow, 'bytes' | 'updatedAt' | 'warnings'>): MockSkillDraftRow => ({
  ...row, bytes: draftBytes(row.body), updatedAt: row.proposedAt, warnings: [],
});
const skillDraftRows: Map<string, MockSkillDraftRow> = new Map([
  ['release-checklist', seedDraft({
    name: 'release-checklist',
    thinDescription: false,
    description: '发版前按顺序过一遍：版本号、变更日志、回归、回滚点。',
    proposedBy: 'session:s_demo',
    proposedAt: hoursAgo(15),
    sourceSession: 's_demo',
    body: `# 发版检查清单

## 顺序
1. 版本号与 tag 对得上（\`package.json\` / \`Cargo.toml\` / 关于页）。
2. 变更日志按「新增 / 修复 / 破坏性变更」归类，破坏性变更给迁移动作。
3. 跑一遍冒烟：健康检查、登录、主流程、错误路径。
4. 记下回滚点（镜像 tag + 数据迁移方向），写进发布单。

## 约束
- 每一步都要有可核对的证据（链接、命令输出、截图）。
- 没有证据的步骤不算过。`,
  })],
  ['incident-triage', seedDraft({
    name: 'incident-triage',
    thinDescription: false,
    description: '线上故障先定影响面再定位：止血、通报、复盘三段。',
    proposedBy: 'session:s_demo',
    proposedAt: hoursAgo(3),
    sourceSession: 's_demo',
    body: `# 线上故障分诊

## 止血
- 先确认影响面：哪些用户、哪些接口、是否还在扩大。
- 有开关就先关，别一边查一边流血。

## 通报
- 每 15 分钟同步一次：已确认事实、正在做什么、下一次同步时间。

## 复盘
- 时间线按分钟记；根因写「机制」而不是「谁」。`,
  })],
  // 分档的另外两档各放一条种子：界面上四个 chip 的计数才有对比（10.5 天 → 陈旧，45 天 → 沉睡）。
  ['windows-path-quirks', seedDraft({
    name: 'windows-path-quirks',
    thinDescription: false,
    description: 'Windows 上路径与换行的一串坑：加引号、长路径、CRLF。',
    proposedBy: 'session:s_demo',
    proposedAt: hoursAgo(10.5 * 24),
    sourceSession: 's_demo',
    body: `# Windows 路径坑

- 含空格的路径一律加引号，别指望 shell 帮你兜。
- \`\\\\?\\\` 长路径前缀只在同一个卷内有效。
- 文本比较前先归一 CRLF，否则 diff 会全是噪声。`,
  })],
  ['old-build-notes', seedDraft({
    name: 'old-build-notes',
    // 9 个字：模型很难从中判断「什么时候该用」，正是要在候选列表里提示的那类条目。
    thinDescription: true,
    description: '构建笔记（待复核）',
    proposedBy: 'session:s_demo',
    proposedAt: hoursAgo(45 * 24),
    sourceSession: 's_demo',
    body: `# 构建笔记（待复核）

- 交叉编译前先清 \`target/\`，否则旧产物会被当成本次结果。
- 报错先看第一条，后面的多半是连锁反应。`,
  })],
]);
/** 候选摘要（列表不带正文）：`ageDays` / `bucket` 在读的时候按 `updatedAt` 现算，不存副本。 */
const draftSummary = (row: MockSkillDraftRow): SkillDraftSummary => {
  const { body: _body, ...rest } = row;
  const ageDays = draftAgeDays(row);
  return clone({ ...rest, ageDays, bucket: draftBucket(ageDays) });
};
const findDraft = (name: string): MockSkillDraftRow => {
  const row = skillDraftRows.get(name);
  if (!row) throw new ApiError(404, `找不到候选技能：${name}`);
  return row;
};
/** 把候选真落成技能：写进演示技能库（等价真后端的 `SKILL.md` 落盘）。 */
const draftToSkill = (row: MockSkillDraftRow) => {
  const summary: SkillSummary = {
    name: row.name, description: row.description, enabled: true, bytes: row.bytes,
    updatedAt: date(), path: `/mock/skills/${row.name}/SKILL.md`, warnings: [...row.warnings],
    // 判据在后端，演示里只搬运候选上那个手写的布尔，不重新数字符。
    thinDescription: row.thinDescription,
  };
  const content = row.body;
  const existing = skillRows.find(item => item.name === row.name);
  if (existing) Object.assign(existing, { description: summary.description, enabled: true, bytes: summary.bytes, updatedAt: summary.updatedAt, warnings: summary.warnings, thinDescription: summary.thinDescription, content });
  else skillRows = [...skillRows, { ...summary, content }];
  const skill: SkillDetail = {
    summary: clone(summary),
    frontmatter: { name: row.name, description: row.description },
    body: row.body,
  };
  return skill;
};
/** 预设名 trim 后 1–40 字符；后端是准的，这里只是先把明显不合规的挡住。 */
const presetName = (value: string) => value.trim().slice(0, 40);
function savePreset(input: PresetInput, id = makeId('preset_'), isUpdate = false): PresetSaved {
  const current = isUpdate ? find(presetRows, id, '预设') : undefined;
  const name = presetName(input.name ?? current?.name ?? '');
  if (!name) throw new Error('请填写预设名称');
  if (presetRows.some(item => item.id !== id && item.name === name)) throw new Error(`预设名称「${name}」已被占用`);
  const base: AgentPreset = current ?? {
    id, name, description: null, systemPrompt: '', providerId: null, modelId: null,
    temperature: 0.7, topP: 1, maxTokens: 4096, approval: 'ask', allowedTools: [], skills: [],
    memoryScope: 'session', timeAwareness: true, autoCompact: true,
    promptTemplate: null, workspaceDir: null, createdAt: date(), updatedAt: date(),
  };
  const allowedTools = [...new Set((input.allowedTools ?? base.allowedTools).map(tool => tool.trim()).filter(Boolean))].slice(0, 64);
  // 技能白名单：与后端同一套归一化（去重、最多 32 项），前端按钮按字母序提交，这里也排一次。
  const skills = [...new Set((input.skills ?? base.skills ?? []).map(name => name.trim()).filter(Boolean))]
    .slice(0, 32).sort((left, right) => left.localeCompare(right));
  const entry: AgentPreset = { ...base, ...clone(input), id, name, allowedTools, skills,
    useCount: current?.useCount ?? 0, lastUsedAt: current?.lastUsedAt ?? null, updatedAt: date() };
  presetRows = [entry, ...presetRows.filter(item => item.id !== id)];
  return clone({ preset: entry, notice: `${isUpdate ? '已更新' : '已保存'}预设「${name}」` });
}
/**
 * 撤销上次套用：只回退一步。快照在 `applyPresetMock` 里写进 `meta.presetUndo`，
 * 这里按 `before` 还原被预设碰过的字段，并清掉 `presetId` / `presetAppliedAt` / `presetUndo`。
 * 与后端一致：没有快照就是「没有可撤销的套用」。
 */
function undoPresetMock(sessionId: string): PresetUndo {
  const session = sessionSnapshot(requireSession(sessionId));
  const meta = session.meta && typeof session.meta === 'object' && !Array.isArray(session.meta)
    ? { ...(session.meta as Record<string, Json>) } : {};
  const undo = meta.presetUndo as Record<string, Json> | undefined;
  if (!undo || typeof undo !== 'object') throw new Error('这个会话没有可撤销的预设套用');
  const before = (undo.before ?? {}) as Record<string, Json>;
  const restored: string[] = [];
  const asText = (value: Json | undefined) => (typeof value === 'string' && value.trim() ? value : null);
  if ('personaId' in before) { const next = asText(before.personaId); if (session.personaId !== next) { session.personaId = next; restored.push('人设'); } }
  if ('providerId' in before) { const next = asText(before.providerId); if (session.providerId !== next) { session.providerId = next; restored.push('供应商'); } }
  if ('modelId' in before) { const next = asText(before.modelId); if (session.modelId !== next) { session.modelId = next; restored.push('模型'); } }
  if ('workspaceDir' in before) { const next = asText(before.workspaceDir); if (session.workspaceDir !== next) { session.workspaceDir = next; restored.push('工作区'); } }
  const skills = Array.isArray(before.skills) ? (before.skills as Json[]).map(String) : null;
  if (Array.isArray(meta.skills) || skills) restored.push('技能白名单');
  if (skills) meta.skills = skills; else delete meta.skills;
  delete meta.presetId; delete meta.presetName; delete meta.presetAppliedAt; delete meta.presetUndo;
  session.meta = meta;
  db.sessions = db.sessions.map(item => item.id === session.id ? session : item);
  persist('sessions', db.sessions);
  const name = typeof undo.presetName === 'string' ? undo.presetName : '上次套用';
  return clone({
    session: sessionSnapshot(session),
    restored,
    notice: restored.length ? `已撤销「${name}」：${restored.join('、')}` : `已撤销「${name}」：配置已回到原样`,
  });
}
/** 套用预设：把预设变成会话的人设，并把 `meta.presetId` 记到会话上（会话头据此显示徽标）。 */
function applyPresetMock(sessionId: string, presetId: string): PresetApplied {
  const session = sessionSnapshot(requireSession(sessionId));
  const preset = find(presetRows, presetId, '预设');
  // 快照必须在任何赋值之前取：撤销要还原的是「套用前」的会话。
  const originalMeta = session.meta && typeof session.meta === 'object' && !Array.isArray(session.meta)
    ? session.meta as Record<string, Json> : {};
  const originalPersona = db.personas.find(item => item.id === session.personaId);
  const before = {
    personaId: session.personaId ?? null,
    providerId: session.providerId ?? null,
    modelId: session.modelId ?? null,
    workspaceDir: session.workspaceDir ?? null,
    promptTemplate: (originalMeta.promptTemplate as Json) ?? null,
    skills: Array.isArray(originalMeta.skills) ? (originalMeta.skills as Json[]) : null,
    personaAllowedTools: originalPersona ? [...originalPersona.allowedTools] : null,
  };
  const persona: Persona = {
    ...makePersona(`persona_${preset.id}`, preset.name, preset.systemPrompt),
    description: preset.description ?? null,
    temperature: preset.temperature, topP: preset.topP, maxTokens: preset.maxTokens,
    approval: preset.approval, allowedTools: [...preset.allowedTools],
    memoryScope: preset.memoryScope, timeAwareness: preset.timeAwareness, autoCompact: preset.autoCompact,
  };
  db.personas = [...db.personas.filter(item => item.id !== persona.id), persona];
  persist('personas', db.personas);
  session.personaId = persona.id;
  if (preset.providerId) session.providerId = preset.providerId;
  if (preset.modelId) session.modelId = preset.modelId;
  if (preset.workspaceDir) session.workspaceDir = preset.workspaceDir;
  const meta = session.meta && typeof session.meta === 'object' && !Array.isArray(session.meta)
    ? session.meta as Record<string, Json> : {};
  // 留底：撤销只回退这一步，所以每次套用都覆盖上一份快照（与后端同语义）。
  session.meta = {
    ...meta,
    presetId: preset.id,
    presetName: preset.name,
    skills: [...(preset.skills ?? [])],
    presetUndo: { at: new Date().toISOString(), presetId: preset.id, presetName: preset.name, before },
  };
  db.sessions = db.sessions.map(item => item.id === session.id ? session : item);
  persist('sessions', db.sessions);
  // 计数是「被真正套用过几次」的历史事实：预览与撤销都不动它（与后端一致）。
  presetRows = presetRows.map(item => item.id === preset.id
    ? { ...item, useCount: (item.useCount ?? 0) + 1, lastUsedAt: new Date().toISOString() }
    : item);
  return clone({ session: sessionSnapshot(session), persona, notice: `已套用预设「${preset.name}」` });
}
/**
 * 预览套用：只算差异，**不动 `db`** —— 与后端 `GET /api/sessions/{id}/preset/{presetId}/preview` 同一个语义。
 * 逐条给出 人设 / 模型 / 技能白名单 的 `before → after`，会话本来就等于这套配置时 `changes` 为空。
 */
function previewPresetMock(sessionId: string, presetId: string): PresetPreview {
  const session = requireSession(sessionId);
  const preset = find(presetRows, presetId, '预设');
  const meta = session.meta && typeof session.meta === 'object' && !Array.isArray(session.meta)
    ? session.meta as Record<string, Json> : {};
  const currentSkills = Array.isArray(meta.skills) ? (meta.skills as Json[]).map(String) : [];
  // 套用会落到会话上的值，必须和 applyPresetMock 里的赋值完全一致，否则预览和结果会打架。
  const personaId = `persona_${preset.id}`;
  const afterProvider = preset.providerId || session.providerId;
  const afterModel = preset.modelId || session.modelId;
  const afterSkills = [...(preset.skills ?? [])];
  const modelText = (providerId: string | null | undefined, modelId: string | null | undefined) =>
    providerId && modelId ? `${providerId}/${modelId}` : modelId ?? providerId ?? null;
  const sameSkills = currentSkills.length === afterSkills.length
    && [...currentSkills].sort().every((name, index) => name === [...afterSkills].sort()[index]);
  const changes: PresetChange[] = [];
  const applied: string[] = [];
  if (session.personaId !== personaId) {
    changes.push({ field: 'personaId', label: '人设', before: session.personaId ?? null, after: personaId });
    applied.push('人设');
  }
  const beforeModel = modelText(session.providerId, session.modelId);
  const nextModel = modelText(afterProvider, afterModel);
  if (beforeModel !== nextModel) {
    changes.push({ field: 'modelId', label: '模型', before: beforeModel, after: nextModel });
    applied.push(`模型 ${nextModel ?? '跟随会话'}`);
  }
  if (!sameSkills) {
    changes.push({ field: 'skills', label: '技能白名单', before: currentSkills, after: afterSkills });
    applied.push(`技能白名单 ${afterSkills.length} 项`);
  }
  const notice = applied.length
    ? `将套用「${preset.name}」：${applied.join('、')}`
    : `将套用「${preset.name}」：和当前会话一致，不会改动任何东西`;
  return clone({ notice, applied, changes, persona: { id: personaId, name: preset.name } });
}
/** 「原名 副本」「原名 副本 2」…：和契约同一套命名；名字上限 40 字符，先收窄词干再加后缀。 */
function copyName(name: string): string {
  const stem = name.trim().slice(0, 34).trim();
  let candidate = `${stem} 副本`;
  for (let index = 2; presetRows.some(item => item.name === candidate); index += 1) candidate = `${stem} 副本 ${index}`;
  return candidate.slice(0, 40);
}
/** 复制预设：换新 id、清时间戳，正文一字不动。 */
function duplicatePresetMock(id: string): PresetSaved {
  const source = find(presetRows, id, '预设');
  const entry: AgentPreset = { ...clone(source), id: makeId('preset_'), name: copyName(source.name), useCount: 0, lastUsedAt: null, createdAt: date(), updatedAt: date() };
  presetRows = [entry, ...presetRows];
  return clone({ preset: entry, notice: `已复制为「${entry.name}」` });
}
/** 技能重名时的「换一个名字」：`<name>-2`、`<name>-3`…，上限 64 字符（与后端名字规则同宽）。 */
function skillCopyName(name: string, taken: (candidate: string) => boolean): string {
  const stem = name.slice(0, 58);
  let candidate = `${stem}-2`;
  for (let index = 3; taken(candidate); index += 1) candidate = `${stem}-${index}`;
  return candidate.slice(0, 64);
}
/** 导出：JSON 文件体对齐 `lumen-preset/1`；带技能时升级成 `/2`，正文取自技能种子。 */
function exportPresetMock(id: string, options: { withSkills?: boolean } = {}): PresetDownload {
  const preset = clone(find(presetRows, id, '预设'));
  // 导出的是「配方」不是本机这一行：id、时间戳、使用计数跨机分享没有意义，与后端一致地抹掉。
  const recipe: Partial<AgentPreset> = { ...preset };
  delete recipe.id; delete recipe.createdAt; delete recipe.updatedAt; delete recipe.useCount; delete recipe.lastUsedAt;
  const slug = preset.name.trim().toLowerCase().replace(/[^a-z0-9\u4e00-\u9fa5]+/g, '-').replace(/^-+|-+$/g, '');
  const filename = `lumen-preset-${slug || preset.id}.json`;
  if (!options.withSkills) {
    const plain: PresetExport = { format: 'lumen-preset/1', exportedAt: date(), preset: recipe };
    return { blob: new Blob([JSON.stringify(plain, null, 2)], { type: 'application/json' }), filename };
  }
  const names = preset.skills ?? [];
  // 找得到正文的技能进 `skills`，本机不存在的名字进 `skillsOmitted`（与后端一致：导出不猜正文）。
  const skills: PresetExportSkill[] = names.flatMap(name => {
    const row = skillRows.find(item => item.name === name);
    return row ? [{ name, content: row.content }] : [];
  });
  const omitted = names.filter(name => !skillRows.some(item => item.name === name));
  const payload: PresetExport = {
    format: 'lumen-preset/2', exportedAt: date(), preset: recipe, skills,
    ...(omitted.length ? { skillsOmitted: omitted } : {}),
  };
  return { blob: new Blob([JSON.stringify(payload, null, 2)], { type: 'application/json' }), filename };
}
/**
 * 导入：文件里的 `preset.id` / 时间戳不用，重名时按 `renameOnConflict` 改名或报冲突（演示模式直接改名）。
 * `/2` 文件带着技能正文：按 `skillConflict`（缺省 rename）落进演示技能库，
 * 改名结果同步回预设的 `skills`，跳过的不动正文。
 */
function importPresetMock(payload: PresetImport, options: PresetImportOptions = {}): PresetImported {
  if (!payload || typeof payload !== 'object' || !payload.preset || typeof payload.preset !== 'object') throw new Error('导入文件缺少 preset 对象');
  const format = payload.format || 'lumen-preset/1';
  if (format !== 'lumen-preset/1' && format !== 'lumen-preset/2') {
    throw new Error(`不支持的预设格式「${format}」，需要 lumen-preset/1 或 lumen-preset/2`);
  }
  const input: PresetInput = { ...payload.preset };
  const name = presetName(input.name ?? '');
  if (!name) throw new Error('导入的预设没有名字');
  const conflict = presetRows.some(item => item.name === name);
  if (conflict && !options.renameOnConflict) throw new Error(`预设名称「${name}」已被占用`);
  const finalName = conflict ? copyName(name) : name;
  const policy: PresetSkillConflict = options.skillConflict ?? 'rename';
  const counts = { imported: 0, renamed: 0, skipped: 0, overwritten: 0, ignored: 0, names: [] as string[] };
  const renamed = new Map<string, string>();
  let presetSkills = [...(input.skills ?? [])];
  const allowed = new Set(presetSkills);
  const seen = new Set<string>();
  const incoming = format === 'lumen-preset/2' && Array.isArray(payload.skills) ? payload.skills : [];
  for (const entry of incoming) {
    const skillName = typeof entry?.name === 'string' ? entry.name.trim() : '';
    const content = typeof entry?.content === 'string' ? entry.content : '';
    // 与后端同一套校验：名字合法、正文非空；白名单外与重复条目只计数，不落地。
    if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(skillName)) throw new Error(`技能名不合法：${skillName || '（空）'}`);
    if (!content.trim()) throw new Error(`技能「${skillName}」的正文为空`);
    if (!seen.add(skillName) || !allowed.has(skillName)) { counts.ignored += 1; continue; }
    const existing = skillRows.find(item => item.name === skillName);
    if (!existing) {
      skillRows = [...skillRows, {
        name: skillName, description: `随预设「${finalName}」导入`, enabled: true, bytes: content.length,
        updatedAt: date(), path: `/mock/skills/${skillName}/SKILL.md`, warnings: [], content,
      }];
      counts.imported += 1; counts.names.push(skillName);
      if (!presetSkills.includes(skillName)) presetSkills.push(skillName);
      continue;
    }
    if (policy === 'skip') { counts.skipped += 1; continue; }
    if (policy === 'overwrite') {
      skillRows = skillRows.map(item => item.name === skillName
        ? { ...item, content, bytes: content.length, updatedAt: date() } : item);
      counts.overwritten += 1; counts.names.push(skillName);
      continue;
    }
    // rename：换一个没被占用的名字，并把预设里对旧名字的引用一起改掉。
    const next = skillCopyName(skillName, candidate => skillRows.some(item => item.name === candidate));
    skillRows = [...skillRows, {
      name: next, description: existing.description, enabled: true, bytes: content.length,
      updatedAt: date(), path: `/mock/skills/${next}/SKILL.md`, warnings: [], content,
    }];
    renamed.set(skillName, next);
    counts.renamed += 1; counts.names.push(next);
  }
  if (renamed.size) presetSkills = presetSkills.map(item => renamed.get(item) ?? item);
  const saved = savePreset({ ...input, name: finalName, skills: presetSkills });
  const details = [
    counts.renamed ? `${counts.renamed} 项重命名` : '',
    counts.overwritten ? `${counts.overwritten} 项覆盖` : '',
    counts.skipped ? `${counts.skipped} 项跳过` : '',
  ].filter(Boolean).join('、');
  const landed = counts.imported + counts.renamed + counts.overwritten;
  const skillText = landed ? `与 ${landed} 项技能` : counts.skipped ? '，技能全部跳过' : '';
  const prefix = conflict ? `已重命名为「${saved.preset.name}」并导入` : `已导入预设「${saved.preset.name}」`;
  return clone({
    preset: saved.preset,
    notice: `${prefix}${skillText}${details ? `（${details}）` : ''}`,
    renamed: conflict,
    // 契约里响应恒带 `skills`（`/1` 文件就是四个 0 + 空 names），前端不必分叉。
    skills: counts,
  });
}
function saveMemory(input: MemoryInput, id = input.id ?? makeId('mem_'), isUpdate = false) {
  const current = isUpdate ? find(db.memory, id, '记忆') : db.memory.find(item => item.id === id);
  const content = input.content?.trim() ?? current?.content;
  if (!content) throw new Error('请填写记忆内容');
  const item = { ...(current ?? makeMemory(content)), ...clone(input), id, content, updatedAt: date() };
  db.memory = [item, ...db.memory.filter(entry => entry.id !== id)];
  persist('memory', db.memory);
  return clone(item);
}
const tools = () => [...clone(builtinTools), ...db.plugins.filter(plugin => plugin.enabled).flatMap(plugin => clone(plugin.tools))];
/** 离线演示：hello 插件声明了 tool.before，设置页能直接看到「工具调用前」徽标。 */
const demoPluginHooks: Record<string, string[]> = { hello: ['tool.before'] };
/** 离线演示：钩子的声明面（description / kind / reads / writes），形状对齐 `GET /api/plugins` 的 hookDetails。 */
export const demoPluginHookDetails: Record<string, PluginHookDetail[]> = {
  hello: [{
    name: 'tool.before',
    title: '工具调用前',
    kind: 'gate',
    description: '每次工具调用前看一眼工具名与参数，命中只读白名单以外的写操作就拒绝。',
    reads: ['tool.name', 'tool.args', 'session.id'],
    writes: [],
    enforced: true,
  }],
};
/** 离线演示：清单里的 permissions 是能力白名单数组（见 crates/lumen-store/src/plugins.rs），mock 种子数据里是 {}，这里归一。 */
const demoPluginPermissions: Record<string, string[]> = { hello: ['kv', 'log'] };
/**
 * 离线演示：加载期「声明与实际不符」的告警（形状对齐 `PluginInfo.warnings`）。
 *
 * 线上由宿主按清单 + 目录现算（`crates/lumen-plugins/src/host.rs` 的 `load_warnings`），
 * 演示模式没有真清单，这里给 hello 一条，好让插件页的「加载警告」区块有内容可看。
 */
const demoPluginWarnings: Record<string, string[]> = {
  hello: ['目录里有未声明的文件 `hello.old.wasm`：宿主不会加载它，界面里也看不到（打包漏了？删掉或写进清单）'],
};
/** 老数据没有 hooks / permissions / warnings 字段：这里补齐成线上契约的形状（数组，永不为 null）。 */
const normalizePlugin = <T extends PluginInfo>(plugin: T): T => ({
  ...plugin,
  hooks: plugin.hooks ?? demoPluginHooks[plugin.id] ?? [],
  hookDetails: plugin.hookDetails ?? demoPluginHookDetails[plugin.id] ?? [],
  permissions: Array.isArray(plugin.permissions) ? plugin.permissions : demoPluginPermissions[plugin.id] ?? [],
  warnings: plugin.warnings ?? demoPluginWarnings[plugin.id] ?? [],
});
/**
 * 演示模式的能力授权：内存里记「显式授予」与「显式撤销」两组。
 *
 * 语义对齐后端（`crates/lumen-api/src/plugin_grants.rs`）：常规能力（`kv`/`log`/`time`）
 * 默认授予、风险能力（`http`）默认不授予；撤销过的常规能力不会被「默认」补回来。
 */
const DEFAULT_CAPABILITIES = new Set(['kv', 'log', 'time']);
type MockGrantState = { granted: Set<string>; revoked: Set<string>; events: PluginGrantEvent[] };
const pluginGrantState = new Map<string, MockGrantState>();
const grantState = (id: string): MockGrantState => {
  const existing = pluginGrantState.get(id);
  if (existing) return existing;
  const created: MockGrantState = { granted: new Set(), revoked: new Set(), events: [] };
  pluginGrantState.set(id, created);
  return created;
};
const declaredOf = (plugin: PluginInfo): string[] => {
  const raw = plugin.permissions;
  return Array.isArray(raw) ? raw.filter((item): item is string => typeof item === 'string' && item.trim() !== '') : [];
};
const grantsOf = (id: string): PluginGrants => {
  const plugin = normalizePlugin(clone(find(db.plugins, id, '插件')));
  const declared = declaredOf(plugin);
  const state = grantState(id);
  // 常规能力的默认授予在这里「懒落库」：读一次就补一条 auto 事件，和后端首次加载一致。
  for (const capability of declared) {
    if (DEFAULT_CAPABILITIES.has(capability) && !state.granted.has(capability) && !state.revoked.has(capability)) {
      state.granted.add(capability);
      state.events.unshift({ id: state.events.length + 1, pluginId: id, capability, action: 'auto', at: date(), note: '默认授予' });
    }
  }
  const granted = declared.filter(capability => state.granted.has(capability));
  return { id, declared, granted, pending: declared.filter(capability => !granted.includes(capability)) };
};
/** 列表/详情都要看到闸门的结果：pending 非空就是 blocked，别显示成「已加载」。 */
const withGrantStatus = <T extends PluginInfo>(plugin: T): T => {
  const view = grantsOf(plugin.id);
  const status = view.pending.length ? 'blocked' : plugin.enabled ? (plugin.status === 'blocked' ? 'loaded' : plugin.status) : 'disabled';
  return { ...plugin, status };
};

/** 演示用的指令清单：只从启用中的插件里取，按名字排序（与后端一致）。 */
const demoPluginCommands: Record<string, Omit<PluginCommandInfo, 'plugin'>[]> = {
  hello: [{ name: 'hello', description: '打个招呼', tool: 'hello_greet' }],
};


/** 版本比较：mock 只需要「够不够」，不实现完整 semver。 */
function mockVersionAtLeast(version: string, floor: string): boolean {
  const left = version.split('.').map(part => Number.parseInt(part, 10) || 0);
  const right = floor.split('.').map(part => Number.parseInt(part, 10) || 0);
  for (let index = 0; index < Math.max(left.length, right.length, 3); index += 1) {
    const diff = (left[index] ?? 0) - (right[index] ?? 0);
    if (diff !== 0) return diff > 0;
  }
  return true;
}

/** 约束判定与后端同一套口径：`*` / `>=x.y.z` / `=x.y.z`。 */
function mockSatisfies(version: string, constraint: string): boolean {
  const raw = constraint.trim();
  if (!raw || raw === '*') return true;
  if (raw.startsWith('>=')) return mockVersionAtLeast(version, raw.slice(2).trim());
  if (raw.startsWith('=')) return version === raw.slice(1).trim();
  return true;
}

/**
 * 离线演示的依赖图：照 `PluginInfo.manifest.dependencies` 自己算一遍。
 *
 * 真算法在 `crates/lumen-plugins/src/registry.rs`（Tarjan 求环），这里只求**形状一致**：
 * 节点字典序、边是 `[依赖方, 被依赖方]`、`order` 按深度分层、环给闭环路径。
 */
function mockPluginGraph(): PluginGraph {
  const rows = clone(db.plugins).map(normalizePlugin);
  const declared = (row: PluginInfo): Record<string, string> => {
    const raw = (row.manifest as Record<string, unknown> | undefined)?.dependencies;
    if (!raw || typeof raw !== 'object') return {};
    return Object.fromEntries(
      Object.entries(raw as Record<string, unknown>)
        .filter(([, value]) => typeof value === 'string')
        .map(([key, value]) => [key, value as string]),
    );
  };
  const versions = new Map(rows.map(row => [row.id, row.version]));
  const nodes = [...versions.keys()].sort((left, right) => left.localeCompare(right));
  const edges: [string, string][] = [];
  const missing: [string, string][] = [];
  const adjacency = new Map<string, string[]>(nodes.map(id => [id, []]));
  for (const row of rows) {
    for (const [key, constraint] of Object.entries(declared(row))) {
      const label = `${key} ${constraint.trim()}`;
      if (key === row.id) { edges.push([row.id, key]); continue; } // 自依赖：进边，环单独算
      const version = versions.get(key);
      if (!version || !mockSatisfies(version, constraint)) { missing.push([row.id, label]); continue; }
      edges.push([row.id, key]);
      adjacency.get(row.id)?.push(key);
    }
  }
  edges.sort((left, right) => left[0].localeCompare(right[0]) || left[1].localeCompare(right[1]));
  missing.sort((left, right) => left[0].localeCompare(right[0]) || left[1].localeCompare(right[1]));

  // 环：自依赖各算一条，其余用 DFS 找回边（节点很少，够用）。
  const cycles: string[][] = nodes.filter(id => edges.some(([from, to]) => from === id && to === id)).map(id => [id, id]);
  const state = new Map<string, 1 | 2>();
  const stack: string[] = [];
  const walk = (id: string) => {
    state.set(id, 1);
    stack.push(id);
    for (const next of adjacency.get(id) ?? []) {
      if (state.get(next) === 1) {
        const at = stack.lastIndexOf(next);
        if (at >= 0) cycles.push([...stack.slice(at), next]);
      } else if (!state.has(next)) {
        walk(next);
      }
    }
    stack.pop();
    state.set(id, 2);
  };
  for (const id of nodes) if (!state.has(id)) walk(id);
  const cyclic = new Set(cycles.flat());

  // 分层：没有可满足依赖的在第 0 层，其余是「依赖里最深的 +1」；环上的插件不进 order。
  const depth = new Map<string, number>();
  for (let round = 0; round < nodes.length; round += 1) {
    for (const id of nodes) {
      if (cyclic.has(id)) continue;
      const targets = (adjacency.get(id) ?? []).filter(target => !cyclic.has(target));
      const level = targets.length === 0 ? 0 : Math.max(...targets.map(target => depth.get(target) ?? 0)) + 1;
      depth.set(id, Math.min(level, nodes.length));
    }
  }
  const order = nodes
    .filter(id => !cyclic.has(id))
    .sort((left, right) => (depth.get(left) ?? 0) - (depth.get(right) ?? 0) || left.localeCompare(right));
  cycles.sort((left, right) => left.join(' → ').localeCompare(right.join(' → ')));
  return { nodes, edges, order, cycles, missing };
}

/** `meta` 的离线派生：与 `lumen_store::audit::AuditMetaView` 的规则保持一致。 */
const metaViewOf = (meta: string | null): ApprovalAuditMetaView => {
  const view: ApprovalAuditMetaView = {
    tool: null, argumentsPreview: null, callId: null, mode: null, approvalId: null,
    capability: null, pluginId: null, grantedAtNote: null, rawKeys: [], rawInvalid: false,
  };
  if (!meta?.trim()) return view;
  let parsed: unknown;
  try { parsed = JSON.parse(meta); } catch { view.rawInvalid = true; return view; }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    view.rawInvalid = true;
    return view;
  }
  const map = parsed as Record<string, unknown>;
  const bad = new Set<string>();
  const text = (key: string): string | null => {
    const value = map[key];
    if (typeof value === 'string') return value;
    if (value !== undefined) bad.add(key);
    return null;
  };
  view.tool = text('tool');
  view.callId = text('callId');
  view.mode = text('mode');
  view.approvalId = text('approvalId');
  view.capability = text('capability');
  view.pluginId = text('pluginId');
  const source = text('source');
  if (source) view.grantedAtNote = source === 'api' ? '页面授权' : source === 'cli' ? 'CLI 授权' : source === 'auto' ? '默认授予' : source;
  if ('arguments' in map) {
    const raw = JSON.stringify(map.arguments) ?? 'null';
    const chars = Array.from(raw);
    view.argumentsPreview = chars.length > 120 ? `${chars.slice(0, 120).join('')}…` : raw;
  } else if (typeof map.argumentsBytes === 'number') {
    view.argumentsPreview = `{…} ${map.argumentsBytes} 字节${map.argumentsTruncated === true ? '（已截断）' : ''}`;
  } else if (map.argumentsBytes !== undefined) {
    bad.add('argumentsBytes');
  }
  if (map.argumentsTruncated !== undefined && typeof map.argumentsTruncated !== 'boolean') bad.add('argumentsTruncated');
  const known = new Set(['tool', 'arguments', 'callId', 'mode', 'approvalId', 'capability', 'pluginId', 'source', 'argumentsBytes', 'argumentsTruncated']);
  for (const key of Object.keys(map)) if (!known.has(key)) bad.add(key);
  view.rawKeys = [...bad].sort();
  return view;
};

/** 演示模式的工具审批样例：页面至少能看到一条绿、一条红。 */
const mockAuditToolSeed = (): ApprovalAuditEvent[] => {
  const session = db.sessions[0];
  const sessionId = session?.id ?? null;
  const shellMeta = JSON.stringify({
    tool: 'shell', callId: 'call-demo-1', approvalId: 'apr-demo-1', mode: 'ask',
    argumentsBytes: 24, arguments: { cmd: 'echo lumen' },
  });
  const writeMeta = JSON.stringify({ tool: 'fs_write', callId: 'call-demo-2', mode: 'ask', argumentsBytes: 2048, argumentsTruncated: true });
  return [
    { id: 2, kind: 'tool', subject: 'shell', action: 'deny', actor: 'user', at: date(), sessionId,
      sessionTitle: session?.title ?? null, note: '拒绝（演示数据）', meta: shellMeta, metaView: metaViewOf(shellMeta) },
    { id: 1, kind: 'tool', subject: 'fs_write', action: 'allow', actor: 'user', at: date(), sessionId,
      sessionTitle: session?.title ?? null, note: '允许一次（演示数据）', meta: writeMeta, metaView: metaViewOf(writeMeta) },
  ];
};

/** 演示模式的全部审计事件：工具审批样例 + 插件授权镜像，按时间倒序。 */
const allAuditEvents = (): ApprovalAuditEvent[] => {
  const events: ApprovalAuditEvent[] = [...mockAuditToolSeed()];
  for (const [pluginId, state] of pluginGrantState) {
    for (const event of state.events) {
      const meta = JSON.stringify({ pluginId, capability: event.capability, source: event.action === 'auto' ? 'auto' : 'api' });
      events.push({
        id: event.id, kind: 'plugin', subject: `${pluginId}:${event.capability}`, action: event.action,
        actor: event.action === 'auto' ? 'system' : 'user', at: event.at, sessionId: null, sessionTitle: null,
        note: event.action === 'auto' ? '默认授予' : '页面授权',
        meta, metaView: metaViewOf(meta),
      });
    }
  }
  return events.sort((a, b) => b.at.localeCompare(a.at) || b.id - a.id);
};

type AuditQueryOptions = { kind?: 'tool' | 'plugin'; action?: string; sessionId?: string; subject?: string; since?: string };

/** `/audit` 与 `/audit/page` 共用的过滤：字段之间是 AND。 */
const filteredAudit = (options: AuditQueryOptions): ApprovalAuditEvent[] => allAuditEvents()
  .filter(event => !options.kind || event.kind === options.kind)
  .filter(event => !options.action || event.action === options.action)
  .filter(event => !options.sessionId || event.sessionId === options.sessionId)
  .filter(event => !options.subject || event.subject === options.subject)
  .filter(event => !options.since || event.at >= options.since);

const bucketTotal = (bucket: ApprovalAuditBucket): number =>
  bucket.allow + bucket.deny + bucket.always + bucket.grant + bucket.revoke + bucket.auto;

/** 会话里最近的工具调用：与后端 `recent_tool_calls` 同规则（倒序、按工具名去重）。 */
function mockHookCalls(sessionId: string, limit: number): PluginHookCall[] {
  const calls: PluginHookCall[] = [];
  for (const message of [...(db.messages[sessionId] ?? [])].reverse()) {
    for (const call of [...message.toolCalls].reverse()) {
      if (calls.some(item => item.tool === call.name) || calls.length >= limit) continue;
      calls.push({
        tool: call.name,
        callId: call.id,
        messageSeq: message.seq,
        at: message.createdAt,
        preview: redactMock(call.arguments || '{}').slice(0, 300),
      });
    }
  }
  return calls;
}

/** mock 里的脱敏只需要「别把演示用的密钥原样打出来」：与后端同名的三条规则各来一份。 */
function redactMock(text: string): string {
  return text
    .replace(/sk-[A-Za-z0-9_-]{4,}/g, 'sk-••••')
    .replace(/((?:api[_-]?key|access[_-]?token|key|token)=)[^&\s"'<>,}\]]+/gi, '$1••••');
}

/**
 * 演示模式里的插件日志：内存留档，够驱动详情区的「日志」卡片。
 *
 * 真机上这些行是宿主动笔写的（插件调 `host_call("log")`，宿主裁剪到每插件 2000 条），
 * mock 只给一个演示插件塞几种等级，让筛选 chips 有东西可切。
 */
const pluginLogStore = new Map<string, PluginLogEntry[]>([[
  'hello',
  [
    { id: 'log-demo-4', pluginId: 'hello', level: 'error', message: '钩子 tool.before 返回的不是 JSON 对象，已按原参数放行', at: new Date(Date.now() - 42_000).toISOString(), sessionId: 'welcome' },
    { id: 'log-demo-3', pluginId: 'hello', level: 'warn', message: 'kv 写入被拒：value 超过 64 KB 上限', at: new Date(Date.now() - 96_000).toISOString(), sessionId: 'welcome' },
    { id: 'log-demo-2', pluginId: 'hello', level: 'info', message: '插件已加载：1 个工具、0 个页面', at: new Date(Date.now() - 3_600_000).toISOString(), sessionId: 'architecture' },
    { id: 'log-demo-1', pluginId: 'hello', level: 'debug', message: 'kv 读取 miss：prefs.theme', at: new Date(Date.now() - 3_660_000).toISOString(), sessionId: null },
  ],
]]);

/**
 * 演示用的运行时台账：**进程内**数据（后端那份也在宿主内存里、重启清零），
 * 所以这里同样是一份 Map——清零就是把键删掉，不走 `persist`。
 *
 * 数字特意造得「像跑过一阵」：有失败、有超时、有被拦下来的钩子，
 * 好让界面上的四个计数与「最后一次错误」都不是空的。
 */
const pluginStatsStore = new Map<string, PluginStats>([
  ['hello', {
    id: 'hello',
    calls: 42, failures: 3, hookRuns: 128, hookDenials: 4, timeouts: 1,
    avgMs: 12.35, maxMs: 340.5,
    lastError: '钩子 tool.before 返回的不是 JSON 对象，已按原参数放行',
    lastErrorAt: new Date(Date.now() - 42_000).toISOString(),
    lastCallAt: new Date(Date.now() - 12_000).toISOString(),
  }],
]);

/**
 * 演示用的钩子调用记录：同样只活在内存里（后端那份也在宿主进程内存，重启清零），
 * 清空就是删键。三条覆盖 allow / deny / timeout，`payloadKeys` 只放键名——
 * 和真后端一样，载荷内容一个字都不留（里面有用户文本与工具参数）。
 */
const hookLogStore = new Map<string, HookCallEntry[]>([
  ['hello', [
    {
      id: 3, plugin: 'hello', point: 'tool.before', verdict: 'deny',
      micros: 812, ms: 0.81, at: new Date(Date.now() - 8_000).toISOString(),
      sessionId: 'welcome', tool: 'write_file',
      note: '写文件前先停下：这个工具会改工作区，演示里一律拦',
      payloadKeys: ['arguments', 'hook', 'sessionId', 'tool'], payloadBytes: 96,
    },
    {
      id: 2, plugin: 'hello', point: 'tool.after', verdict: 'allow',
      micros: 240, ms: 0.24, at: new Date(Date.now() - 8_400).toISOString(),
      sessionId: 'welcome', tool: 'time_now',
      note: null,
      payloadKeys: ['hook', 'result', 'sessionId', 'tool'], payloadBytes: 210,
    },
    {
      id: 1, plugin: 'hello', point: 'turn.after', verdict: 'timeout',
      micros: 5_000_000, ms: 5000, at: new Date(Date.now() - 96_000).toISOString(),
      sessionId: 'architecture', tool: null,
      note: '钩子 5s 内没有返回，宿主放弃等待并按放行继续',
      payloadKeys: ['hook', 'sessionId', 'transcript'], payloadBytes: 4_812,
    },
  ]],
]);

/**
 * 按天台账的演示数据：`hello` 最近三天（旧的在前）。
 *
 * 日期按「今天往回数」算，所以哪天打开界面都能看到「昨天」——这正是这块的意义：
 * 重启之后趋势还在。数字往下走成今天那行，和内存台账对得上。
 */
const pluginStatsHistoryRows: PluginStatsDaily[] = (() => {
  const dayAt = (offset: number) => new Date(Date.now() - offset * 86_400_000);
  const row = (
    offset: number,
    calls: number, failures: number, hookRuns: number, hookDenials: number, timeouts: number,
    avgMs: number, maxMs: number, lastError: string | null,
  ): PluginStatsDaily => ({
    pluginId: 'hello',
    day: dayAt(offset).toISOString().slice(0, 10),
    calls, failures, hookRuns, hookDenials, timeouts, avgMs, maxMs, lastError,
    updatedAt: dayAt(offset).toISOString(),
  });
  return [
    row(2, 12, 2, 40, 1, 1, 14.2, 312.5, '钩子 tool.before 超时（5 s），已按原参数放行'),
    row(1, 31, 1, 96, 2, 0, 11.08, 180.4, '插件调用了没声明的工具 kv.get'),
    row(0, 42, 3, 128, 4, 1, 12.35, 340.5, '钩子 tool.before 返回的不是 JSON 对象，已按原参数放行'),
  ];
})();

/** 找插件 + 取它的日志（`find` 不存在就抛「找不到插件」，与后端 404 对齐）。 */
function pluginLogsOf(id: string): PluginLogEntry[] {
  find(db.plugins, id, '插件');
  return pluginLogStore.get(id) ?? [];
}

/** 时间范围：`at >= since`（两边都是 UTC ISO 串，直接字典序比较）；省略等于不筛。 */
function sinceLogs(entries: PluginLogEntry[], since?: string): PluginLogEntry[] {
  return since ? entries.filter(entry => entry.at >= since) : entries;
}

/**
 * 汇总日志里出现过的会话：最近活跃的在前，最多 20 个；标题从演示会话里查，
 * 查不到（会话已删）就回落到 id 前 12 位——与后端 `plugin_log_sessions` 同口径。
 */
function pluginLogSessions(entries: PluginLogEntry[]): PluginLogSession[] {
  const buckets = new Map<string, { count: number; latest: string }>();
  for (const entry of entries) {
    if (!entry.sessionId) continue;
    const bucket = buckets.get(entry.sessionId);
    if (bucket) {
      bucket.count += 1;
      if (entry.at > bucket.latest) bucket.latest = entry.at;
    } else buckets.set(entry.sessionId, { count: 1, latest: entry.at });
  }
  return [...buckets.entries()]
    .sort((left, right) => right[1].latest.localeCompare(left[1].latest) || left[0].localeCompare(right[0]))
    .slice(0, 20)
    .map(([id, bucket]) => ({
      id,
      count: bucket.count,
      title: db.sessions.find(session => session.id === id)?.title || id.slice(0, 12),
    }));
}

/** 未归属回合（`sessionId` 为空）的条数：与后端 `orphan` 同口径。 */
function pluginLogOrphan(entries: PluginLogEntry[]): PluginLogOrphan {
  const orphan: PluginLogOrphan = { total: 0, warn: 0, error: 0 };
  for (const entry of entries) {
    if (entry.sessionId) continue;
    orphan.total += 1;
    if (entry.level === 'warn') orphan.warn += 1;
    else if (entry.level === 'error') orphan.error += 1;
  }
  return orphan;
}

/**
 * 按会话汇总：最近活跃的在前，最多 20 个；标题从演示会话里查，查不到就回落到
 * id 前 12 位——与后端 `plugin_log_sessions` 同口径。
 */
function pluginLogSessionSummaries(entries: PluginLogEntry[]): PluginLogSessionSummary[] {
  const buckets = new Map<string, PluginLogSessionSummary>();
  for (const entry of entries) {
    const sessionId = entry.sessionId;
    if (!sessionId) continue;
    const bucket = buckets.get(sessionId);
    if (bucket) {
      bucket.total += 1;
      if (entry.level === 'warn') bucket.warn += 1;
      else if (entry.level === 'error') bucket.error += 1;
      if (entry.at < bucket.firstAt) bucket.firstAt = entry.at;
      if (entry.at > bucket.lastAt) bucket.lastAt = entry.at;
      continue;
    }
    buckets.set(sessionId, {
      sessionId,
      title: db.sessions.find(session => session.id === sessionId)?.title || sessionId.slice(0, 12),
      total: 1,
      warn: entry.level === 'warn' ? 1 : 0,
      error: entry.level === 'error' ? 1 : 0,
      firstAt: entry.at,
      lastAt: entry.at,
    });
  }
  return [...buckets.values()]
    .sort((left, right) => right.lastAt.localeCompare(left.lastAt) || left.sessionId.localeCompare(right.sessionId))
    .slice(0, 20);
}


/* ------------------------------------------------------------ 会话定时任务（演示） */
/**
 * 演示用的定时任务：三条刚好覆盖界面的三种「停/开」形态——人开着的（晨间摘要）、
 * 人按停的（周报，`pausedReason` 为空）、**系统按停的**（访谈：`enabled: false` +
 * `pausedReason`，状态写「已自动暂停」，操作列给「恢复运行」而不是「启用」）。
 *
 * 访谈那条同时保留 `lastError`：自动暂停是「连续 5 轮没产出」的止损，不等于最后那次
 * 执行没出错——两件事都要看得见，所以红字与原因块并存（行上先红字、再原因块）。
 *
 * 时间线在模块加载时算一次（`now + everySecs`），和真后端「创建不立刻跑」一致；
 * 之后所有写路径都只是在这个数组上改，不做持久化——演示库刷新即回到这三条，
 * 和 `?demo=1` 的「临时工作区」语义一致。
 *
 * 最近结果也刻意覆盖三种状态：没有结果（周报）/ 一段短结果（晨间摘要）/
 * 服务端截到 200 字满的结果（访谈，且带 lastMessageId，能走「到对话里看这条」）。
 */
const scheduleSeeds = (): SessionSchedule[] => {
  const now = Date.now();
  const at = (offsetSecs: number) => new Date(now + offsetSecs * 1000).toISOString();
  const created = new Date(now - 3 * 86_400_000).toISOString();
  return [
    {
      id: 'sched_demo_digest', sessionId: 'welcome', name: '工作台晨间摘要',
      prompt: '用三句话总结工作台里最近的进展，并列出今天最值得做的一件事。',
      everySecs: 600, enabled: true, lastRunAt: at(-600), nextRunAt: at(600), lastError: null,
      lastSummary: '三条进展：会话侧栏支持折叠；定时任务列表补了失败档位；插件页日志能按级别过滤。',
      lastMessageId: null,
      runs: 12, createdAt: created, updatedAt: at(-600),
    },
    {
      id: 'sched_demo_weekly', sessionId: 'weekly', name: '周报骨架',
      prompt: '按「本周交付 / 观察到的问题 / 下周优先级」给我一份周报草稿。',
      everySecs: 3600, enabled: false, lastRunAt: at(-7200), nextRunAt: at(2400), lastError: null,
      lastSummary: null,
      lastMessageId: null,
      runs: 3, createdAt: created, updatedAt: at(-7200),
    },
    {
      id: 'sched_demo_interview', sessionId: 'research', name: '访谈摘要回灌',
      // 当前是 v3：v2 里那行「失败的用例单独列。」被改成下面这句（0.107.0 的演示差异里
      // 因此有一条 removed + 一条 added）。按行写，别并成一行——行级 diff 只看整行。
      prompt: '把最近一轮访谈记录里的阻力点提炼成三条主题。\n失败的用例单独列，并给复现命令。',
      // 系统按停：`enabled` 是 false，但排期没停——`resumeSchedule` **不改** `next_run_at`
      // （和后端同一口径），所以这里仍留着一个未来的 `nextRunAt`：恢复后它按原节奏被领走。
      // 演示数据不把它造成「已经过期」，是假库的取舍：过期行会永远排在列表最前，
      // 把「新建 60 秒的任务排到最前」那条排序证据顶掉。
      everySecs: 1800, enabled: false, lastRunAt: at(-1800), nextRunAt: at(300),
      lastError: '提供商没有返回响应：mock 流在 30 秒内没有送出任何事件（演示数据，不是真跑）',
      pausedReason: '连续 5 轮没有产出（最近一次停在撞到步数上限），已自动暂停；改好提示词或调高步数上限后在页面上点「恢复」',
      lastSummary: '这一轮按阻力点把访谈记录重新归并了一遍：第一类是排期信息不够明确，用户不知道下一次到底什么时候跑；第二类是结果散在会话里，回头找不到上一次输出；第三类是失败之后没有可见的证据，重试像在碰运气。建议先把最近结果放进列表，再补一条跳转到原消息的入口，最后把失败原因留在原地看着下一轮是否真的修好。另外两位受访者都提到，如果列表能直接摘出结论，就不必每次点进会话翻记录；他们愿意接受摘要被截断，但希望悬停…',
      lastMessageId: 'msg_demo_interview_summary',
      runs: 7, createdAt: created, updatedAt: at(-1800),
    },
  ];
};
const sessionSchedules: SessionSchedule[] = scheduleSeeds();
/**
 * 演示库本来没有「定时任务写进来的消息」：这里把 research 会话的两条种子消息钉成固定 id。
 * user 那条挂上定时任务的来源 `meta`（聊天页据此显示「定时任务 · 早报」徽标），
 * assistant 那条对上 `sched_demo_interview` 的 `lastMessageId`——这样 `?message=` 定位
 * 和 `/schedules` 的「到对话里看这条」在 `?demo=1` 下都真能跳到东西，不靠临时后端。
 */
const seedScheduledMessages = () => {
  const messages = db.messages['research'];
  if (!messages) return;
  const question = messages.find(message => message.role === 'user');
  if (question) {
    question.id = 'msg_demo_schedule_digest';
    question.meta = { scheduleId: 'sched_demo_digest', scheduleName: '早报' };
  }
  const answer = messages.find(message => message.role === 'assistant');
  if (answer) answer.id = 'msg_demo_interview_summary';
  // welcome 会话的 assistant 消息给晨间摘要的某一轮当落点：这样演示里的「看这条」不是死链，
  // 点进去真能定位到一条消息（否则 `messageId` 只能写 null，界面那条入口就永远不出现）。
  const digestAnswer = db.messages['welcome']?.find(message => message.role === 'assistant');
  if (digestAnswer) digestAnswer.id = 'msg_demo_digest_run';
};
seedScheduledMessages();

/* ------------------------------------------------------------ 定时任务的运行历史（演示） */
/** 晨间摘要那轮的落点消息（`seedScheduledMessages` 钉住的 welcome 会话 assistant 消息）。 */
const DIGEST_RUN_MESSAGE = 'msg_demo_digest_run';

/**
 * 一轮演示运行记录。`ranAt` 由「多少分钟以前」现算，越新的排在前面，与真后端 `ran_at DESC` 同序。
 *
 * `steps` / `stopReason` 是 0.100.0 的新字段：演示数据必须把这六种停因里最值得解释的几种
 * 都铺出来，界面才不会只在真实失败里才看得到「停在哪」。
 */
/**
 * 恢复相关的种子行多带一个 `promptIndex`（0.106.0）：它是「这一轮用的是第几版提示词」，
 * 只活在演示数据里——真后端的 `ScheduleRun` 不带这个字段，`attempts` 响应才带。
 * 所以这里用局部交叉类型，不去污染 `ScheduleRun`。
 */
type RecoveryRunSeed = ScheduleRun & { promptIndex?: number | null };

const demoRun = (
  id: string,
  minutes: number,
  outcome: ScheduleRunOutcome,
  steps: number,
  stopReason: ScheduleRun['stopReason'],
  extra: Partial<RecoveryRunSeed> = {},
): RecoveryRunSeed => ({
  id,
  scheduleId: 'sched_demo_digest',
  ranAt: new Date(Date.now() - minutes * 60_000).toISOString(),
  outcome,
  steps,
  stopReason,
  ...extra,
});

/**
 * 晨间摘要的 8 轮历史：**4 成功 / 3 空产出 / 1 失败**，三种结局都出现在列表里。
 *
 * 步数与停因按「像真的」铺：成功的两条 2/3 步正常回答，空产出那条 1 步只调了工具
 *（跑完了但没落文本），失败那条 0 步报错。0.100.0 之后那几轮都补了 `text`，不留下 `未知` 占位；
 * 最老的那一轮（`run_demo_digest_1`）**故意留 `null`**：它代表 0.100.0 之前跑出来的历史，
 * 那时还没有 `stopReason` 这个字段——跨任务透视里它必须单独成一桶（「没记录」），
 * 少算一轮比多显示一行更糟。
 *
 * 0.109.0 起再往前补两轮 `max_steps`（`run_demo_digest_cap1` 6 步 / `run_demo_digest_cap2`
 * 8 步，都是空产出）：透视卡的「该动手的是容量」名单要有**启用中**的任务可指，而演示里
 * 唯一真撞上限的访谈摘要是系统按停的（`enabled: false`），按后端规则不进名单。这两轮
 * 属于同一条任务、同一种停因，不是编出来的跨任务数据——`scheduleInsightsMock` 的
 * `targets` 就是从这些行现算的。
 * 放在队尾（更早的分钟数）是为了不动上面六轮的顺序证据：列表仍按 `ranAt` 倒序，
 * 头六条与 0.108.0 一模一样（`run_demo_digest_6` 依然是「最新那一轮」）。
 *
 * 只有一条成功带 `messageId`（其余几轮「跑成功但没落库」，界面上不该出现「看这条」），
 * 失败那条带真实错误文案——界面的两行截断与 `title` 全文都靠它验。
 *
 * 最新那一轮（`run_demo_digest_6`）是**这个任务被恢复后的第一次运行**：带
 * `verdict: 'better'` + 基线 `baselineRuns: 5 / baselineOk: 0`。恢复前 5 轮一轮都没正常过，
 * 这一轮 2 步给出正常回答 ⇒ 变好了。其余 5 条**都不带** `verdict`（服务端只给恢复后第一轮标），
 * 界面上「没有就不渲染」这条口径就靠同一张列表里的第二行验。
 */
const digestRuns = (): RecoveryRunSeed[] => [
  demoRun('run_demo_digest_6', 10, 'ok', 2, 'text', {
    messageId: DIGEST_RUN_MESSAGE,
    verdict: 'better',
    baselineRuns: 5,
    baselineOk: 0,
    // 这一轮用的是当前这版（这个任务只改过一次提示词 ⇒ 版本下标 1），
    // 不过它只有 1 次恢复、不够时间线门槛，版本块在界面上不渲染——留着是为了数据自洽。
    promptIndex: 1,
  }),
  demoRun('run_demo_digest_5', 25, 'ok', 3, 'text'),
  demoRun('run_demo_digest_4', 40, 'empty', 1, 'tools'),
  demoRun('run_demo_digest_3', 55, 'ok', 4, 'text'),
  demoRun('run_demo_digest_2', 70, 'failed', 0, 'error', {
    // 故意给一条长错误：行上只露两行（`-webkit-line-clamp: 2`），全文在 `title` 里——
    // 演示数据要有「截断」这件事，否则 e2e 只能证明这里有一条红字。
    error: '提供商没有返回响应：mock 流在 30 秒内没有送出任何事件（演示数据，不是真跑）。'
      + '这一轮被记成 failed，任务本身没停，下一轮照常排期；错误全文留在 title 里，'
      + '行上只露两行，想看完整的话把鼠标放上去。',
  }),
  demoRun('run_demo_digest_1', 85, 'ok', 3, null),
  // 0.109.0：更早的两次撞上限。结局是 `empty`（跑完了、没落文本），`failed = 0`——
  // 透视卡的名单正好用它们验「0 的那一段不写」。
  demoRun('run_demo_digest_cap2', 100, 'empty', 8, 'max_steps'),
  demoRun('run_demo_digest_cap1', 115, 'empty', 6, 'max_steps'),
];

/**
 * 访谈摘要回灌的 3 轮历史：**三次恢复，三种结论各一次**（better / same / worse）。
 *
 * 六种停因里 `max_steps` 最需要解释——它不是失败，但必须有人去调 `max_turn_steps`
 * 或改提示词。只把它留在类型里、演示里看不到，等于没做这个功能。
 *
 * 最新那一条同时是那行「已自动暂停」的证据：原因块里的「最近一次停在撞到步数上限」
 * 指的就是这里的 8 步 `max_steps`。
 *
 * 0.106.0 起每一轮多带一个 `promptIndex`（0/1/2）：这个任务换过三版提示词，
 * 三次恢复正好各用一版——第一版（0）+ 0 轮正常基线 ⇒ `better`，
 * 第二版（1）+ 1 轮正常基线 ⇒ `same`，第三版（2）+ 0 轮正常 ⇒ 又是 `worse`。
 * 时间线上「圆点 → 第几版」的对应、版本块的战绩（v1 一胜、v2 平、v3 一负）、
 * 以及 v1 行那颗「回到这一版」按钮，全都只靠这三条数字；改这里等于改整块演示。
 *
 * 最新一条仍是 `worse`（趋势 regressing、建议里带「回退」），
 * 所以「回退上一版提示词」那颗按钮在演示里依然可见。和晨间摘要那条唯一一次 `better`
 *（不够门槛、不出时间线）分处两个任务，两种形态都能断言。
 */
const interviewRuns = (): RecoveryRunSeed[] => [
  demoRun('run_demo_interview_3', 30, 'empty', 8, 'max_steps', {
    scheduleId: 'sched_demo_interview',
    verdict: 'worse',
    baselineRuns: 5,
    baselineOk: 0,
    promptIndex: 2,
  }),
  demoRun('run_demo_interview_2', 95, 'empty', 6, 'max_steps', {
    scheduleId: 'sched_demo_interview',
    verdict: 'same',
    baselineRuns: 5,
    baselineOk: 1,
    promptIndex: 1,
  }),
  demoRun('run_demo_interview_1', 180, 'ok', 4, 'text', {
    scheduleId: 'sched_demo_interview',
    verdict: 'better',
    baselineRuns: 5,
    baselineOk: 0,
    promptIndex: 0,
  }),
];

/**
 * 每行「更早的几版提示词」，按换掉的时间**倒序**（`[0]` 就是上一版）。
 *
 * 演示库只给访谈摘要铺两版（更早的长版本 + 「每条一行」那版），加上当前 `prompt`
 * 正好三版；两版都**不等于**当前 `prompt`——后端同样会把和当前一样的那条滤掉（回退到
 * 和现在一样的版本是空操作，弹一个「确认回退」的浮层只会让人以为坏了）。晨间摘要只留一版，
 * 用来验「回退只取 `[0]`」与「没有 `[0]` 就走 toast」两条分支里的第一条。
 *
 * 写路径也会往里记：`patchSessionSchedule` 改提示词时把**旧的那一版**插到队首，
 * 所以「回退 → 再打开救急」看到的 `previousPrompts[0]` 就是刚被换掉的那一版，
 * 和真后端同一套语义（演示模式刷新即回种子，这份历史也只活在当前页面）。
 */
const promptHistory: Record<string, SchedulePrompt[]> = {
  // 两版已换掉的提示词，由新到旧 ⇒ 版本链是 v1 → v2 → 当前的 v3。
  // 三版刻意写成「一次只动一点」，好让「看改了什么」真有东西可看：
  //   v1 只有一句；v2 补一行「失败的用例单独列」（一条 added）；
  //   v3 把那行改成「失败的用例单独列，并给复现命令。」（一条 removed + 一条 added）。
  // 提示词是按行写的，演示数据也按行写——行内改字会让「改成哪几句」读不出来。
  sched_demo_interview: [
    {
      prompt: '把最近一轮访谈记录里的阻力点提炼成三条主题。\n每条一行，失败的用例单独列。',
      replacedAt: new Date(Date.now() - 26 * 3_600_000).toISOString(),
    },
    {
      prompt: '把最近一轮访谈记录里的阻力点提炼成三条主题。',
      replacedAt: new Date(Date.now() - 3 * 86_400_000).toISOString(),
    },
  ],
  sched_demo_digest: [
    {
      prompt: '用三句话总结工作台里最近的进展。',
      replacedAt: new Date(Date.now() - 5 * 86_400_000).toISOString(),
    },
  ],
};

/** 版本预览按一行切：真后端切好给 `preview`，演示这边照同一套口径自己切一段。 */
// 和后端同一个口径：首行压平空白后按字符截到 60，多出的补「…」（`preview_version_schema` 里写着 60）。
const VERSION_PREVIEW_MAX = 60;
const previewOf = (prompt: string) => {
  const oneLine = prompt.replace(/\s+/g, ' ').trim();
  const chars = [...oneLine];
  return chars.length > VERSION_PREVIEW_MAX ? `${chars.slice(0, VERSION_PREVIEW_MAX).join('')}…` : oneLine;
};

/**
 * 一版差异最多给多少行（0.107.0）。和后端同一个口径：超过就只给前 40 行、
 * 把 `diffTruncated` 置真，让界面说「只显示前 40 行变化」而不是假装改得少。
 */
const DIFF_LINE_LIMIT = 40;

/**
 * 两版提示词的**行级**差异（0.107.0）。
 *
 * 真算，不硬编码：先用最长公共子序列（LCS）把两版的行对齐，再从左上往右下走一遍，
 * 对不上的那一步看「丢 a 的这行 / 丢 b 的这行」哪边还能留下更长的公共子序列，
 * 相等时先记 `removed`（读起来是「先去掉旧句、再补新句」）。走完把剩下的一侧收尾。
 *
 * 只做行级不做字符级：提示词是按行写的，行内改一个字整行进出反而更难读；
 * 也给不出「改了哪几句」这个粒度。演示这边必须和后端同口径，否则页面上看到的
 * 「改了什么」在真后端接上之后会变样。
 */
const diffLinesOf = (before: string, after: string): { diff: PromptDiffLine[]; truncated: boolean } => {
  const a = before.split('\n');
  const b = after.split('\n');
  // 比较用 trim_end 后的行（和真后端同一口径）：编辑器自动去掉行尾空格不算改稿，
  // 但 diff 里给出的 `text` 是**原行**——差异忽略尾随空格，回退不忽略。
  const aKeys = a.map(line => line.trimEnd());
  const bKeys = b.map(line => line.trimEnd());
  const n = a.length;
  const m = b.length;
  // dp[i][j] = a[i..] 与 b[j..] 的 LCS 长度，从右下往左上填。
  const dp: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i -= 1) {
    for (let j = m - 1; j >= 0; j -= 1) {
      dp[i][j] = aKeys[i] === bKeys[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }
  const lines: PromptDiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (aKeys[i] === bKeys[j]) { i += 1; j += 1; continue; }  // 一样的行不算改动，直接跳过
    // 同分处优先走「删」：一段被重写时，红色行永远排在绿色行上面，读起来是「先拿走旧的、再放进新的」。
    if (dp[i + 1][j] >= dp[i][j + 1]) { lines.push({ kind: 'removed', text: a[i] }); i += 1; }
    else { lines.push({ kind: 'added', text: b[j] }); j += 1; }
  }
  while (i < n) { lines.push({ kind: 'removed', text: a[i] }); i += 1; }
  while (j < m) { lines.push({ kind: 'added', text: b[j] }); j += 1; }
  return { diff: lines.slice(0, DIFF_LINE_LIMIT), truncated: lines.length > DIFF_LINE_LIMIT };
};

/**
 * 一个任务**用过的全部提示词版本**，由旧到新，最后一版就是当前 `prompt`。
 *
 * 只有一份真相：`promptHistory`（已换掉的那几版，倒序）+ 当前 `prompt`。0.106.0 的
 * `attempts.versions` 就是从这里派生的，所以 `patchSessionSchedule` 往 `promptHistory`
 * 队首插一条之后，版本列表自己就多出一版——不用再维护第二份历史（两份迟早会漂）。
 *
 * 访谈摘要正好三版：v1 是最早那版长提示词、v2 是「每条一行」那版、v3 是当前这版；
 * 三次恢复各用一版（`promptIndex` 0/1/2），版本块的战绩因此是一胜一平一负。
 * `since` 用「上一版被换掉的时间」倒推，第一版没有更早的记录 ⇒ `null`。
 *
 * 0.107.0 起每版还带 `diff`/`diffTruncated`：拿它和它**前一版**的全文现算（见 `diffLinesOf`），
 * 不是手写的。所以往 `promptHistory` 里加一版、或者改一句种子提示词，页面上「改了什么」
 * 自己就跟着变——这正是要验的那条链路。
 */
const promptVersionsOf = (id: string): PromptVersion[] => {
  const schedule = requireSchedule(id);
  const history = promptHistory[id] ?? [];
  const rows: { prompt: string; since: string | null; replacedAt: string | null }[] = [
    ...[...history].reverse().map((entry, index, list) => ({
      prompt: entry.prompt,
      since: index === 0 ? null : list[index - 1].replacedAt,
      replacedAt: entry.replacedAt,
    })),
    {
      prompt: schedule.prompt,
      since: history[0]?.replacedAt ?? null,
      replacedAt: null,
    },
  ];
  return rows.map((row, index) => {
    // 最早那一版没有「上一版」：空数组 + diffTruncated=false。界面靠 `index === 0`
    // 把它和「与上一版相同」分开说——这两件事在数据上都是空 diff，在话上完全不是。
    const compared = index === 0 ? { diff: [] as PromptDiffLine[], truncated: false } : diffLinesOf(rows[index - 1].prompt, row.prompt);
    return {
      index,
      preview: previewOf(row.prompt),
      prompt: row.prompt,
      since: row.since,
      replacedAt: row.replacedAt,
      attempts: 0,
      better: 0,
      same: 0,
      worse: 0,
      diff: compared.diff,
      diffTruncated: compared.truncated,
    };
  });
};

/**
 * `GET /api/session-schedules/{id}/runs` 的演示版。
 *
 * 三件事和真后端对齐：
 * - 任务不存在是 `ApiError(404)`（`requireSchedule` 就抛这个），不是空列表；
 * - `limit` 夹在 1–200（后端同样拒越界，这里只夹不报错，够演示用）；
 * - `count` 是总数、`items` 是截断后的一页——**两者本来就可能不等**，界面得自己补「还有多少」。
 *
 * 除晨间摘要与访谈摘要外都返回空历史：界面「还没有跑过」的那种空态需要有地方能看见。
 */
const scheduleRunsMock = (id: string, limit = 20): ScheduleRunsPage => {
  requireSchedule(id);
  const all = id === 'sched_demo_digest' ? digestRuns() : id === 'sched_demo_interview' ? interviewRuns() : [];
  const size = Math.min(Math.max(Math.trunc(limit) || 20, 1), 200);
  return clone({ count: all.length, items: all.slice(0, size) });
};

/**
 * 建议那一句话：**只给「在变差」的情况**，其余一律空串。
 *
 * 这是后端的口径在演示里的替身：趋势没坏到需要回退时，界面上不该多出一句
 * 「一切正常」的噪音——`advice` 空着就整块不渲染（时间线只剩圆点）。
 * 所以晨间摘要那条只有 1 次 `better`，`advice` 是 ''，界面上就看不到建议段落。
 */
const scheduleAdvice = (trend: Omit<RecoveryTrend, 'advice'>): string => {
  if (trend.regressing > 0) {
    return `恢复过 ${trend.attempts} 次，其中 ${trend.regressing} 次更差：提示词这条线没修好。`
      + '先回退上一版提示词，下一轮会给出新的对比；还不行就只改一小处，别一次换掉整段。';
  }
  if (trend.stuck >= 2) return `恢复过 ${trend.attempts} 次，结果都一样：把提示词里的收敛条件再收窄一点。`;
  return '';
};

/**
 * `GET /api/session-schedules/{id}/attempts` 的演示版。
 *
 * **按执行记录里带 `verdict` 的那几行现算**，不另存一份：演示库只认「恢复后第一次运行」
 * 才有 verdict 这一条事实（见 `ScheduleRun.verdict` 的注释），这里就不再造第三份真相——
 * 换一行种子，时间线跟着换。
 *
 * 三处与题目（以及真后端）对齐：
 * - `attempts` 计入**全量**，`items` 只截 `limit`（1–200，默认 10）：界面靠前者决定
 *   「恢复过几次」，靠后者画圆点；
 * - `latest` 是最近一次（`items[0]`，与 `runs` 同一倒序），没有恢复记录时是 `null`；
 * - `advice` 原样给后端那句话（这里给演示版的替身，见 `scheduleAdvice`），
 *   界面**不再拼第二句**——两处口径一定会漂。
 */
const scheduleAttemptsMock = (id: string, limit = 10): RecoveryAttemptsPage => {
  requireSchedule(id);
  const all = id === 'sched_demo_digest' ? digestRuns() : id === 'sched_demo_interview' ? interviewRuns() : [];
  const attempts: RecoveryAttempt[] = all
    .filter(run => run.verdict === 'better' || run.verdict === 'same' || run.verdict === 'worse')
    .map(run => ({
      ranAt: run.ranAt,
      verdict: run.verdict as ScheduleRunVerdict,
      // 旧数据可能缺基线：缺就当 0（界面据此不写「和恢复前 N 轮比」），不编一个数字。
      baselineRuns: run.baselineRuns ?? 0,
      baselineOk: run.baselineOk ?? 0,
      stopReason: run.stopReason ?? null,
      steps: run.steps,
      outcome: run.outcome,
      // 缺就留 `null`：界面据此不补「第 N 版」（猜一个数字比不写更糟）。
      promptIndex: run.promptIndex ?? null,
    }));
  const size = Math.min(Math.max(Math.trunc(limit) || 10, 1), 200);
  const trend: Omit<RecoveryTrend, 'advice'> = {
    attempts: attempts.length,
    improving: attempts.filter(attempt => attempt.verdict === 'better').length,
    regressing: attempts.filter(attempt => attempt.verdict === 'worse').length,
    stuck: attempts.filter(attempt => attempt.verdict === 'same').length,
    latest: attempts[0] ?? null,
  };
  // 版本战绩按 `promptIndex` 现算：`versions` 覆盖**全部**版本（不受 `limit` 影响），
  // 越界的下标直接丢掉（服务端换了版本链而历史还留着旧编号时，界面不该凭空多出一行）。
  const versions = promptVersionsOf(id);
  for (const attempt of attempts) {
    const index = attempt.promptIndex;
    if (typeof index !== 'number' || !versions[index]) continue;
    const row = versions[index];
    row.attempts += 1;
    row[attempt.verdict] += 1;
  }
  return clone({
    items: attempts.slice(0, size),
    trend: { ...trend, advice: scheduleAdvice(trend) },
    versions,
  });
};

/** 与后端 store 同一套校验（`SCHEDULE_*` 常量），演示模式报错文案也照抄。 */
const SCHEDULE_EVERY_MIN = 60;
const SCHEDULE_EVERY_MAX = 2_592_000;
const scheduleName = (raw: string) => {
  const name = raw.trim();
  if (!name) throw new Error('name 不能为空');
  if ([...name].length > 80) throw new Error(`name 最多 80 个字符（当前 ${[...name].length} 个）`);
  return name;
};
const schedulePrompt = (raw: string) => {
  const prompt = raw.trim();
  if (!prompt) throw new Error('prompt 不能为空');
  if ([...prompt].length > 8000) throw new Error(`prompt 最多 8000 个字符（当前 ${[...prompt].length} 个）`);
  return prompt;
};
const scheduleEvery = (value: number) => {
  if (!Number.isInteger(value) || value < SCHEDULE_EVERY_MIN || value > SCHEDULE_EVERY_MAX) {
    throw new Error('everySecs 必须在 60 到 2592000 之间（秒）');
  }
  return value;
};
/** 列表顺序与后端一致：`next_run_at ASC, id ASC`。 */
const sortedSchedules = (items: SessionSchedule[]) =>
  [...items].sort((left, right) => left.nextRunAt.localeCompare(right.nextRunAt) || left.id.localeCompare(right.id));
const requireSchedule = (id: string) => {
  const schedule = sessionSchedules.find(item => item.id === id);
  // 与后端同一口径：任务不存在是 404（`ApiError`），不是空列表 / 空诊断——调用方靠状态码区分
  // 「这条任务没了」和「这条任务跑过 0 轮」。
  if (!schedule) throw new ApiError(404, `定时任务 ${id} 不存在`);
  return schedule;
};

/* ------------------------------------------------------------ 救急（演示） */
/**
 * 停因的中文标签。**只在这份演示数据里用**：界面那份在 `SchedulesPage.tsx` 的
 * `STOP_REASON_TEXT`，后端会在 `diagnosis.stopReasons[].label` 里直接给中文，
 * 所以这表只服务 demo，不进共享模块。
 */
const rescueStopLabel: Record<ScheduleStopReason, string> = {
  text: '正常回答',
  tools: '只调了工具',
  max_steps: '撞到步数上限',
  empty: '没产出',
  canceled: '被取消',
  error: '出错',
};

/** 草稿追加的那一行的前缀：原提示词里已经有它就不再追加（`alreadyHasClause`）。 */
const RESCUE_CLAUSE = '收敛条件：';

/**
 * 每种停因的「怎么办」：**纯文本、允许带反引号**（界面原样显示，不渲染 Markdown——
 * 建议是给人看的句子，渲染成 Markdown 反而会把 `max_turn_steps` 变成一个代码块、
 * 把一句整话拆成几段）。
 */
const rescueSuggestions: Record<ScheduleStopReason, string[]> = {
  max_steps: [
    '把 `max_turn_steps` 调高到 16 再跑一轮：撞上限说明它在细节里打转，不是坏了。',
    '在提示词里先要结论再要细节——「先用三句话给出主题，再补证据」，别让它一路翻原始记录。',
    '如果调高步数还是撞上限，把这条任务拆成两条：一条只提炼主题，一条只写摘要。',
  ],
  tools: [
    '提示词里明确「先写一段结论，再调工具」：只调工具不落文本，等于这一轮白跑。',
    '让它在工具调用之后补一句总结，否则下一轮拿着空结果继续跑。',
  ],
  empty: [
    '在提示词里点明必须输出什么：「至少给出三条主题，每条一句话」。',
    '检查目标会话是不是被别的任务灌满了：上下文太挤，结论也会被挤成空白。',
    '确认提示词没有反问句——定时任务没有人回它，问句只会换来沉默。',
  ],
  error: [
    '先看最近一轮的错误原文：提供商超时和参数错误要改的地方不一样。',
    '把提示词缩短一半再跑一轮，长提示词更容易撞上上游的输入长度限制。',
  ],
  canceled: [
    '这一轮是被取消的，不是失败：先确认是不是有人手动停了它，再决定要不要恢复。',
    '如果反复被取消，把它挪到负载低的时段（间隔拉长到一小时以上）。',
  ],
  text: [
    '最近几轮是正常回答：如果还想要更稳定的产出，可以在提示词里固定输出格式。',
  ],
};

/** 每种停因在草稿末尾追加的那句「收敛条件」：一句能直接粘进提示词的话。 */
const rescueClause: Record<ScheduleStopReason, string> = {
  max_steps: '先用三步给出结论，再补细节；第六步前必须给出最终回答，不要再翻原始记录。',
  tools: '先写一段结论文本，再调工具；调完工具必须补一句总结。',
  empty: '必须输出一段至少三条的结论，只调工具或只写空白都算没完成。',
  error: '出错就先写清哪一步失败，再重试一次；两次都失败就直接给出已有结论。',
  canceled: '每一轮都要落一段结论，跑不完就先给已经拿到的部分。',
  text: '输出固定成「三条主题 + 每条一句证据」，不要加开场白。',
};

/** 一轮记录归到哪个停因：旧数据没有 `stopReason` 时按结局兜底，别让分布里出现空洞。 */
const rescueReasonOf = (run: ScheduleRun): ScheduleStopReason =>
  run.stopReason ?? (run.outcome === 'failed' ? 'error' : run.outcome === 'empty' ? 'empty' : 'text');

/** 停因分布：次数多的在前，同次数按停因名排（顺序稳定，e2e 才能断言）。 */
const rescueStopReasons = (runs: ScheduleRun[]) => {
  const counts = new Map<ScheduleStopReason, number>();
  for (const run of runs) {
    const reason = rescueReasonOf(run);
    counts.set(reason, (counts.get(reason) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([reason, count]) => ({ reason, label: rescueStopLabel[reason], count }))
    .sort((left, right) => right.count - left.count || left.reason.localeCompare(right.reason));
};

/**
 * `GET /api/session-schedules/{id}/rescue` 的演示版。
 *
 * **按这一行自己的历史现算，不写死一段文案**：没有历史就没有诊断（headline 说
 * 「这个任务没有被自动暂停」）；有历史就按最常见的停因拼 headline、suggestions 与草稿末尾那句
 * 「收敛条件」——换了种子数据，这里给出的建议跟着换。
 *
 * 与后端对齐的三点：任务不存在抛 `ApiError(404)`；未暂停也正常返回（headline 换一句）；
 * `runs` 只给最近 5 轮（`ranAt` 倒序），每轮补一个 `summary`（只有最新那轮拿得到，
 * 因为演示库只存了 `lastSummary`）。
 *
 * 0.105.0 起多带 `previousPrompts`：**再滤掉和当前提示词重复的那一条**（回退到和现在
 * 一样的版本是空操作），最多 5 条、按换掉的时间倒序——`[0]` 就是「上一版」。
 */
const scheduleRescueMock = (id: string): ScheduleRescue => {
  const schedule = requireSchedule(id);
  const pausedReason = (schedule.pausedReason ?? '').trim();
  const paused = pausedReason.length > 0;
  const previousPrompts = (promptHistory[id] ?? [])
    .filter(entry => entry.prompt.trim() !== schedule.prompt.trim())
    .slice(0, 5);
  const all = id === 'sched_demo_digest' ? digestRuns() : id === 'sched_demo_interview' ? interviewRuns() : [];
  const latest = all.slice(0, 5);
  const runs: ScheduleRescueRun[] = latest.map((run, index) => ({
    ranAt: run.ranAt,
    outcome: run.outcome,
    steps: run.steps,
    stopReason: run.stopReason ?? null,
    error: run.error ?? null,
    // 只有最新那轮能拿到摘要：演示库只有 `lastSummary`，更早的几轮没有落库文本。
    summary: index === 0 ? ((schedule.lastSummary ?? '').trim() || null) : null,
  }));

  const reasons = rescueStopReasons(latest);
  const top = reasons[0];
  const prompt = schedule.prompt.trim();
  const alreadyHasClause = prompt.includes(RESCUE_CLAUSE);

  if (!top) {
    // 没有历史：不编造诊断。停因分布为空，草稿就是原提示词（除非它自己已经带了收敛条件）。
    return clone({
      schedule,
      pausedReason: pausedReason || null,
      runs: [],
      diagnosis: {
        headline: '这个任务没有被自动暂停',
        detail: paused
          ? `暂停原因原文：${pausedReason}。但最近没有可读的执行记录，停因分布要等跑过一轮之后才有。`
          : '没有暂停记录，也没有可用的运行记录：跑过一轮之后，这里才会给出停因分布与建议。',
        stopReasons: [],
      },
      suggestions: [],
      draftPrompt: prompt,
      alreadyHasClause,
      previousPrompts,
    } satisfies ScheduleRescue);
  }

  const label = top.label;
  const headline = paused
    ? `最近 ${latest.length} 轮里有 ${top.count} 轮停在「${label}」，调度器已自动暂停`
    : `任务还开着，但最近 ${latest.length} 轮里有 ${top.count} 轮停在「${label}」`;
  const detail = paused
    ? `暂停原因原文：${pausedReason}。下面按最近 ${latest.length} 轮的停因分布拆开看，改完提示词再恢复，下一轮才不会又停在同一处。`
    : `这条任务没有被自动暂停；下面按最近 ${latest.length} 轮的停因分布给出建议，可以先按草稿改一轮试试。`;
  const suggestions = [...rescueSuggestions[top.reason]];
  if (latest.length > 1 && reasons.length > 1) {
    suggestions.push(`另外 ${latest.length - top.count} 轮的停因不是「${label}」，改提示词时把那条也带上。`);
  }
  const clause = `${RESCUE_CLAUSE}${rescueClause[top.reason]}`;

  return clone({
    schedule,
    pausedReason: pausedReason || null,
    runs,
    diagnosis: {
      headline,
      detail,
      stopReasons: reasons,
    },
    suggestions,
    // 已经带了就不重复追加：提示词里两行「收敛条件」只会互相打脸。
    draftPrompt: alreadyHasClause ? prompt : `${prompt}\n\n${clause}`,
    alreadyHasClause,
    previousPrompts,
  } satisfies ScheduleRescue);
};

/* ------------------------------------------------------------ 跨任务透视（0.108.0，演示） */
/** 演示里的窗口天数：与页面上的三档一致；其余值夹进 1–90（后端同样把越界值夹回来）。 */
const insightsDaysOf = (days: number): number => {
  const span = Number.isFinite(days) ? Math.trunc(days) : 30;
  return Math.min(Math.max(span || 30, 1), 90);
};

/** 一条任务在演示库里的运行历史（没有历史的种子任务回空数组，与 `runs` 字段无关）。 */
const scheduleRunsOf = (id: string): ScheduleRun[] =>
  id === 'sched_demo_digest' ? digestRuns() : id === 'sched_demo_interview' ? interviewRuns() : [];

/**
 * 没记录停因的那一桶：`reason` 是 `null`，即 0.100.0 之前跑出来的轮次（那时候还没有
 * `stopReason` 这个字段）。它必须看得见——「9 轮里有 1 轮没记录」和「只有 8 轮」是两个事实。
 */
const INSIGHTS_UNTAGGED_LABEL = '没记录停因（0.100.0 之前的历史）';

/** 桶的稳定次序：轮次多的在前，同轮次按这个顺序排（不靠 Map 的插入序，e2e 才好断言）。 */
const INSIGHTS_REASON_ORDER: (ScheduleStopReason | null)[] = ['text', 'max_steps', 'tools', 'empty', 'error', 'canceled', null];

/**
 * 「该动手」名单的门槛与上限（0.109.0，与后端同值）：撞到上限 **2 轮**才算反复，
 * 名单最多 **5 条**——再多就不是「该动手的几条」，而是一份任务清单了。
 */
const INSIGHT_TARGET_MIN_RUNS = 2;
const INSIGHT_TARGET_MAX = 5;

/**
 * 每种停因「该改提示词还是改执行参数」。这张卡只想说后半句，所以提示词治得好的那几种给 `null`：
 * 只调工具、没产出、被取消都是提示词能拉住的事，不需要额外一句说明。
 */
const insightsAdviceOf = (reason: ScheduleStopReason | null): string | null => {
  if (reason === 'max_steps') return '步数上限是执行侧参数，改提示词治不好：先把 `max_turn_steps` 调到 16，还撞就把任务拆成两条。';
  if (reason === 'error') return '超时、参数这类错误改提示词也治不好：先看错误原文，再决定要不要重跑。';
  if (reason === null) return '这些轮次没有停因记录，只能从结局看：它们不参与「该改哪里」的判断，也不算失败。';
  return null;
};

/**
 * 变更回访的演示态（0.110.0）：**一条记录**，和种子里的运行历史分开存。
 *
 * 演进顺序就是真实用户那一步：8 步时晨间摘要撞了两次上限（种子里的 `run_demo_digest_cap2`
 * 8 步 / `cap1` 6 步），人把上限提到 12；变更之后那批任务又跑了 3 轮，其中 1 轮**仍然**撞了
 * 上限 ⇒ `no-effect`。这 3 轮不往种子运行历史里补：补了会把「8 条历史」和名单的「2 轮」
 * 一起改掉，而回访记录本来就是后端在保存设置那一刻单独写的一条，不是从轮次表里反推的。
 *
 * 三态由 `capacityVerdictOf` 从同一组数字推（口径与后端一致，界面不重算）：
 * `runs === 0` ⇒ `pending`；`stillMaxSteps === 0` ⇒ `worked`；否则 `no-effect`。
 * 演示默认落 `no-effect`；`confirmRaise` 走 `updateSettings` 之后这份记录被改写成
 * `pending`（真实后端也正是「保存设置的那一刻写一条」，刚改完本来就还没跑过）。
 * 0.111.0 起还带 `noEffectStreak`/`advice`：演示默认「连续第 2 次调高都没用」，
 * 所以透视卡会直接说「步数不是瓶颈」；一旦改写回 `pending`，这两个字段一起归零/撤掉。
 * 这条记录只在内存里（刷新回到默认那条 no-effect），跟 `db.settings` 的持久化是两件事。
 */
type CapacityState = {
  changedAt: string;
  fromValue: number | null;
  toValue: number;
  runs: number;
  stillMaxSteps: number;
  /**
   * 连续「调高上限但没用」的次数（0.111.0）：判定在后端，演示只是把后端那份数字摆在这里。
   * 一次没用可能只是那一轮恰好更长，连着两次才是「步数不是瓶颈」。
   */
  noEffectStreak: number;
  /** 连续 `>= 2` 次没用时后端给的那句话；其余情况为 `null`（界面此时不出 `[data-capacity-streak]`）。 */
  advice: string | null;
};

const capacityVerdictOf = (state: CapacityState): CapacityVerdict =>
  (state.runs === 0 ? 'pending' : state.stillMaxSteps === 0 ? 'worked' : 'no-effect');

/**
 * 演示用的「后端同款文案」（0.111.0）：后端在 `noEffectStreak >= 2` 时把这句话放进
 * `CapacityFollowup.advice`，界面**原样**显示，不自己再拼一套。改这句话时改这里一处。
 */
const CAPACITY_STREAK_ADVICE =
  '连续 2 次调高步数上限都没用：步数不是瓶颈，去那一轮看看它把步花在哪些工具上。';

/** 演示默认：8 → 12 之后又跑了 3 轮，其中 1 轮还在撞上限，而且这已经是连续第 2 次调高没用。 */
let capacityFollowup: CapacityState = {
  changedAt: new Date(Date.now() - 90 * 60_000).toISOString(),
  fromValue: DEMO_MAX_TURN_STEPS,
  toValue: 12,
  runs: 3,
  stillMaxSteps: 1,
  noEffectStreak: 2,
  advice: CAPACITY_STREAK_ADVICE,
};

/**
 * 名单里「看那一轮」的锚点（0.111.0）：窗口内最近一条**撞到步数上限那轮**的 assistant 消息 id。
 *
 * 演示里只有 `sched_demo_digest` 的那条回答在种子中真实存在（`DIGEST_RUN_MESSAGE`，就长在
 * `welcome` 会话里，`?session=welcome&message=…` 能落到那条消息上）；其余任务没有可定位的消息，
 * 给 `null`——界面此时**不渲染**链接，一个指向不存在消息的链接比没有链接更糟。
 */
const lastCapacityMessageOf = (scheduleId: string): string | null =>
  (scheduleId === 'sched_demo_digest' ? DIGEST_RUN_MESSAGE : null);

/**
 * `GET /api/session-schedules/insights?days=30` 的演示版：**按种子里的运行历史现算**，
 * 不另存一份统计——换一行种子，这张卡跟着换。
 *
 * 归堆口径与后端一致：按 `stopReason` 分组，`null`（0.100.0 之前的历史）单独一桶；
 * `outcome` 数成功/空产出/失败，带 `verdict` 的轮再数「恢复后 更好/一样/更差」。
 * `ranAt < since` 的行不算——演示的行都在两小时内，三档数字一样是**对的**（窗口没切掉东西）。
 *
 * 演示模式（`?demo=1`）没有网络请求，要验「切了档真的重新取了一次」只能由这里留痕：
 * 每次请求的 `days` 追加进 `window.__lumenInsightsDays`（与 0.87.0 的
 * `window.__lumenThinSuppressed` 同一个套路：只给 e2e 读，页面不读它）。
 */
const scheduleInsightsMock = (days = 30): ScheduleInsights => {
  const span = insightsDaysOf(days);
  const since = Date.now() - span * 86_400_000;
  const buckets = new Map<ScheduleStopReason | null, StopReasonBucket>();
  const tasks = new Set<string>();
  let runs = 0;
  for (const schedule of sessionSchedules) {
    for (const run of scheduleRunsOf(schedule.id)) {
      if (Date.parse(run.ranAt) < since) continue;
      const reason = run.stopReason ?? null;
      const bucket = buckets.get(reason) ?? {
        reason,
        label: reason ? rescueStopLabel[reason] : INSIGHTS_UNTAGGED_LABEL,
        runs: 0, ok: 0, empty: 0, failed: 0, better: 0, same: 0, worse: 0,
        advice: insightsAdviceOf(reason),
      };
      bucket.runs += 1;
      bucket[run.outcome] += 1;
      if (run.verdict) bucket[run.verdict] += 1;
      buckets.set(reason, bucket);
      tasks.add(schedule.id);
      runs += 1;
    }
  }
  const rank = (reason: ScheduleStopReason | null) => {
    const at = INSIGHTS_REASON_ORDER.indexOf(reason);
    return at < 0 ? INSIGHTS_REASON_ORDER.length : at;
  };
  const byStopReason = [...buckets.values()]
    .sort((left, right) => right.runs - left.runs || rank(left.reason) - rank(right.reason));

  // 全局结论也只从桶里推：更差多于更好的那几堆，就是「改提示词治不好」的那几堆。
  const regressing = byStopReason.filter(bucket => bucket.worse > bucket.better);
  const advice: string[] = [];
  if (regressing.length > 0) {
    advice.push(`${regressing.map(bucket => bucket.label).join('、')}：恢复后更差的比变好的多——改提示词没有把这类救回来，先动执行参数或把任务拆小。`);
  }
  if (byStopReason.some(bucket => bucket.reason === null)) {
    advice.push('有轮次没留下停因记录（0.100.0 之前的历史），它们不进上面的判断。');
  }
  if (advice.length === 0) {
    advice.push('这段时间的定时任务都在提示词能治的范围里：失败与空产出都能靠改提示词收敛。');
  }

  /**
   * 「该动手」名单（0.109.0）：与后端 `aggregate_insight_targets` 同一口径——
   * ① 只收 `max_steps`（唯一「改容量就能解决、与措辞无关」的停因）；
   * ② 窗口内该停因至少 `INSIGHT_TARGET_MIN_RUNS`（2）轮，1 次算偶发；
   * ③ 只看启用中的任务（已自动暂停的不在名单里，改它也没意义）；
   * ④ 轮数降序、名字升序、id 升序，最多 `INSIGHT_TARGET_MAX`（5）条。
   * 空数组是正常结果：没有集中的容量问题，界面就不画这块。
   */
  const targets: InsightTarget[] = [];
  for (const schedule of sessionSchedules) {
    if (!schedule.enabled) continue;
    const capacityRuns = scheduleRunsOf(schedule.id)
      .filter(run => Date.parse(run.ranAt) >= since && run.stopReason === 'max_steps');
    if (capacityRuns.length < INSIGHT_TARGET_MIN_RUNS) continue;
    targets.push({
      scheduleId: schedule.id,
      name: schedule.name,
      runs: capacityRuns.length,
      failed: capacityRuns.filter(run => run.outcome === 'failed').length,
      empty: capacityRuns.filter(run => run.outcome === 'empty').length,
      lastLabel: rescueStopLabel.max_steps,
      enabled: schedule.enabled,
      lastMessageId: lastCapacityMessageOf(schedule.id),
    });
  }
  targets.sort((left, right) => right.runs - left.runs
    || left.name.localeCompare(right.name)
    || left.scheduleId.localeCompare(right.scheduleId));
  targets.splice(INSIGHT_TARGET_MAX);

  if (typeof window !== 'undefined') {
    const store = window as { __lumenInsightsDays?: number[] };
    (store.__lumenInsightsDays ??= []).push(span);
  }

  return clone({
    days: span,
    since: new Date(since).toISOString(),
    runs,
    tasks: tasks.size,
    byStopReason,
    targets,
    capacity: {
      changedAt: capacityFollowup.changedAt,
      field: 'max_turn_steps',
      fromValue: capacityFollowup.fromValue,
      toValue: capacityFollowup.toValue,
      runs: capacityFollowup.runs,
      stillMaxSteps: capacityFollowup.stillMaxSteps,
      verdict: capacityVerdictOf(capacityFollowup),
      noEffectStreak: capacityFollowup.noEffectStreak,
      // 与后端同一条规矩：`advice` 只在连续 `>= 2` 次没用时才有值。
      advice: capacityFollowup.noEffectStreak >= 2 ? capacityFollowup.advice : null,
    },
    advice,
  } satisfies ScheduleInsights);
};

export const mock = {
  meta: (): Meta => ({ name: 'lumen', version: '0.1.0 (Mock)', features: { wasmPlugins: true, contextManagement: true },
    counts: { sessions: db.sessions.length, memories: db.memory.length, plugins: db.plugins.length, providers: db.providers.length }, toolCount: tools().length }),
  sessions: (includeArchived: boolean) => db.sessions.filter(session => includeArchived || session.status === 'active').map(sessionSnapshot),
  session: (id: string) => sessionSnapshot(requireSession(id)),
  createSession: (input: SessionInput) => {
    // `presetId` 不在 Session 本体上：建好后按「套用预设」那条路把人设与 `meta.presetId` 落上。
    const { presetId, ...rest } = input;
    const session = makeSession(makeId('s_'), '新对话', db.settings);
    applySessionInput(session, rest);
    db.sessions.unshift(session); persist('sessions', db.sessions);
    if (presetId) applyPresetMock(session.id, presetId);
    return sessionSnapshot(db.sessions.find(item => item.id === session.id) ?? session);
  },
  updateSession: (id: string, input: SessionInput) => {
    const session = requireSession(id);
    applySessionInput(session, input); session.updatedAt = date(); persist('sessions', db.sessions);
    return sessionSnapshot(session);
  },
  deleteSession: (id: string) => {
    db.sessions = db.sessions.filter(item => item.id !== id);
    delete db.messages[id]; delete db.blocks[id];
    persist('sessions', db.sessions); persist('messages', db.messages); persist('blocks', db.blocks);
    return deleted(id);
  },
  forkSession: (id: string, uptoSeq?: number) => {
    const original = requireSession(id);
    const messages = (db.messages[id] ?? []).filter(message => uptoSeq === undefined || message.seq <= uptoSeq);
    const fork = { ...clone(original), id: makeId('s_'), title: `${original.title} · 分支`, pinned: false, status: 'active' as const,
      parentSessionId: id, forkedFromSeq: messages.at(-1)?.seq ?? null, updatedAt: date(), createdAt: date() };
    db.messages[fork.id] = messages.map(message => ({ ...clone(message), id: makeId(), sessionId: fork.id, foldedBlockId: null }));
    db.sessions.unshift(fork); persist('sessions', db.sessions); persist('messages', db.messages);
    return sessionSnapshot(fork);
  },
  search: (q: string): MessageHit[] => db.sessions.flatMap(session => (db.messages[session.id] ?? []).flatMap(message => {
    const snippet = textOf(message);
    return snippet.toLowerCase().includes(q.toLowerCase()) ? [{ messageId: message.id, sessionId: session.id, sessionTitle: session.title,
      seq: message.seq, role: message.role, snippet: snippet.slice(0, 220), createdAt: message.createdAt }] : [];
  })),
  exportSession: (id: string, format: ExportFormat) => {
    const session = sessionSnapshot(requireSession(id));
    const messages = db.messages[id] ?? [];
    return format === 'json' ? new Blob([JSON.stringify({ session, messages, exportedAt: date() }, null, 2)], { type: 'application/json' })
      : new Blob([`# ${session.title}\n\n${messages.map(message => `## ${message.role}\n\n${textOf(message)}`).join('\n\n')}`], { type: 'text/markdown' });
  },
  messages: (id: string, visibleOnly: boolean) => { requireSession(id); return clone((db.messages[id] ?? []).filter(message => !visibleOnly || !message.foldedBlockId)); },
  stream: (id: string, input: ChatBody, emit: (event: ChatEvent) => void, signal?: AbortSignal) => mockStream(requireSession(id), input, emit, context, signal),
  deleteMessage: (id: string, messageId: string) => {
    requireSession(id);
    const messages = db.messages[id] ?? [];
    const goal = find(messages, messageId, '消息');
    if (goal.foldedBlockId && goal.role === 'user') throw new Error('请先展开折叠的用户消息');
    const removed = messages.splice(messages.indexOf(goal)).length;
    persist('messages', db.messages);
    return { ok: true, deleted: removed, fromSeq: goal.seq };
  },
  uploadFile: (file: File): UploadedFile => {
    if (!file.size) throw new Error('空文件无法上传');
    if (file.size > 64 * 1024 * 1024) throw new Error('单个文件不能超过 64 MiB');
    const id = `${makeId('f_')}${file.name.match(/\.[a-z0-9]{1,12}$/i)?.[0] ?? ''}`;
    files.set(id, file);
    return { id, mime: file.type || 'application/octet-stream', name: file.name, size: file.size, url: `/api/files/${id}` };
  },
  downloadFile: (id: string) => {
    const file = files.get(id);
    if (!file) throw new Error('演示附件仅在当前页面有效');
    return file;
  },
  context, compact, decompress, searchContext,
  blocks: (id: string, activeOnly: boolean) => { requireSession(id); return clone((db.blocks[id] ?? []).filter(block => !activeOnly || block.active)); },
  block: (id: string): BlockDetails => {
    const block = find(Object.values(db.blocks).flat(), id, '摘要块');
    return clone({ block, messages: (db.messages[block.sessionId] ?? []).filter(message => message.foldedBlockId === block.id) });
  },
  systemPrompt: (id: string) => {
    const session = requireSession(id);
    return { prompt: session.systemPromptOverride ?? db.personas.find(persona => persona.id === session.personaId)?.systemPrompt ?? '' };
  },
  tools,
  callTool: (name: string, input: ToolCallInput): ToolCallResult => {
    const tool = tools().find(item => item.name === name);
    if (!tool) throw new Error('未找到该工具');
    if (input.sessionId) requireSession(input.sessionId);
    if (name === 'time_now') return { content: `当前时间：${new Date().toLocaleString('zh-CN')}`, isError: false, display: { iso: date() } };
    if (tool.source.type === 'plugin') {
      const args = input.arguments;
      const value = args && !Array.isArray(args) && typeof args === 'object' ? args.name : null;
      return typeof value === 'string' && value.trim() ? { content: `你好，${value}！`, isError: false, display: null }
        : { content: '请填写 name 参数', isError: true, display: null };
    }
    return { content: 'README.md\nsrc\ndocs', isError: false, display: null };
  },
  toolLogs: mockLogs, stats, sessionStats, cancel: mockCancel, approvals: mockApprovals, decideApproval: mockResolve,
  /**
   * 待确认收件箱：演示模式给一条工具审批 + 一条页面动作，形状与 0.53.0 契约一致
   * （`resolve.allow / resolve.deny` 都是现成的 `{method, path, body}`）。
   * 页面动作带 119 秒寿命，让倒计时与过期态在离线演示里也能看见。
   */
  approvalsInbox: (): InboxResponse => {
    const now = Date.now();
    const call = (id: string, decision: 'allow' | 'deny'): InboxCall => ({
      method: 'POST',
      path: '/api/approvals/resolve',
      body: { id, decision },
    });
    const stamp = (at: number) => new Date(at).toISOString();
    const toolId = 'apr_mock_tool';
    const pageId = 'pa_mock_page';
    const pageExpiresAt = mockPageExpiresAt || (mockPageExpiresAt = now + 119_000);
    const pageRemaining = Math.max(0, pageExpiresAt - now);
    const items = [
      {
        source: 'tool' as const,
        id: toolId,
        title: 'fs_write · 写入演示文件',
        subject: 'fs_write',
        sessionId: 's_mock',
        sessionTitle: '离线演示会话',
        createdAt: stamp(now - 42_000),
        expiresAt: null,
        remainingMs: null,
        detail: '{"path":"/tmp/lumen-demo.md","bytes":42}',
        resolve: { allow: call(toolId, 'allow'), deny: call(toolId, 'deny') },
      },
      {
        source: 'page' as const,
        id: pageId,
        title: '插件页面动作：示例页面',
        subject: 'hello:hello_counter',
        sessionId: 's_mock',
        sessionTitle: '离线演示会话',
        createdAt: stamp(pageExpiresAt - 120_000),
        expiresAt: stamp(pageExpiresAt),
        remainingMs: pageRemaining,
        detail: '{"note":"演示条目：拒绝后从表里消失，重新载入页面会再出现"}',
        resolve: { allow: call(pageId, 'allow'), deny: call(pageId, 'deny') },
      },
    ].filter(item => !inboxResolved.has(item.id) && (item.remainingMs == null || item.remainingMs > 0));
    return {
      items,
      counts: {
        tool: items.filter(item => item.source === 'tool').length,
        page: items.filter(item => item.source === 'page').length,
      },
    };
  },
  /** 离线裁决：只把条目记成已处理，下一次 GET 就不再返回它。 */
  inboxResolve: (call: InboxCall) => {
    const id = call.body?.id;
    if (typeof id === 'string' && id) inboxResolved.add(id);
    return { ok: true, id: typeof id === 'string' ? id : null };
  },
  /**
   * 离线批量裁决：把能处理的记成已处理，处理不了的照后端语义回一条失败。
   *
   * 演示态的「处理不了」只有一种：id 根本不在收件箱里（`not_found`）。过期项这里
   * 不模拟——离线模式没有真实 TTL，假装回 `gone` 只会让界面出现解释不了的灰行。
   */
  inboxResolveBatch: (ids: string[], decision: 'allow' | 'deny'): InboxBatchResult => {
    const known = new Set<string>(INBOX_SEED_IDS);
    const results: InboxBatchRow[] = ids.map(id => {
      if (!known.has(id)) return { id, ok: false, code: 'not_found', error: `待确认 ${id} 不存在或已处理` };
      inboxResolved.add(id);
      return { id, ok: true, source: id.startsWith('pa_') ? 'page' : 'tool', decision };
    });
    const failed = results.filter(row => !row.ok);
    return {
      results,
      summary: {
        total: results.length,
        ok: results.length - failed.length,
        failed: failed.length,
        byCode: failed.reduce<Record<string, number>>((acc, row) => {
          const code = row.code ?? 'internal';
          acc[code] = (acc[code] ?? 0) + 1;
          return acc;
        }, {}),
      },
    };
  },
  /** 统一审批日志：插件授权来自演示状态，工具审批给两条固定样例。 */
  audit: (options: AuditQueryOptions & { limit?: number } = {}): ApprovalAuditEvent[] =>
    filteredAudit(options).slice(0, options.limit ?? 100),
  /** 离线游标分页：游标是上一页最后一条的 id，按演示数组的位置续读。 */
  auditPage: (options: AuditQueryOptions & { limit?: number; cursor?: number } = {}): ApprovalAuditPage => {
    const all = filteredAudit(options);
    const limit = Math.max(1, Math.min(options.limit ?? 100, 500));
    const start = options.cursor == null
      ? 0
      : Math.max(0, all.findIndex(event => event.id === options.cursor) + 1);
    const items = all.slice(start, start + limit);
    const nextCursor = start + limit < all.length ? items[items.length - 1]?.id ?? null : null;
    return { items, nextCursor, total: all.length };
  },
  /** 导出离线副本：和线上一样带 BOM、CRLF、5000 条上限与截断标记。 */
  auditExport: (options: { kind?: 'tool' | 'plugin'; action?: string; sessionId?: string; subject?: string; since?: string } = {}, format: 'json' | 'csv' = 'json'): { blob: Blob; truncated: boolean } => {
    const all = filteredAudit(options);
    const items = all.slice(0, 5000);
    const truncated = all.length > 5000;
    if (format === 'json') {
      const filter = { kind: options.kind ?? null, action: options.action ?? null, subject: options.subject ?? null, sessionId: options.sessionId ?? null, since: options.since ?? null };
      return { blob: new Blob([JSON.stringify({ generatedAt: date(), filter, items }, null, 2)], { type: 'application/json' }), truncated };
    }
    const escaping = (value: string) => /[",\r\n]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
    const lines = ['\uFEFFat,kind,subject,action,actor,sessionId,note'];
    for (const item of items) lines.push([item.at, item.kind, item.subject, item.action, item.actor, item.sessionId ?? '', item.note ?? ''].map(escaping).join(','));
    return { blob: new Blob([`${lines.join('\r\n')}\r\n`], { type: 'text/csv;charset=utf-8' }), truncated };
  },
  /** 聚合视图的离线版：和 `lumen-store::audit_rollup` 同样的形状与排序。 */
  auditSummary: (options: { kind?: 'tool' | 'plugin'; subject?: string; sessionId?: string; since?: string; days?: number } = {}): ApprovalAuditRollup => {
    const events = allAuditEvents()
      .filter(event => !options.kind || event.kind === options.kind)
      .filter(event => !options.sessionId || event.sessionId === options.sessionId)
      .filter(event => !options.subject || event.subject === options.subject)
      .filter(event => !options.since || event.at >= options.since);
    const buckets = new Map<string, ApprovalAuditBucket>();
    for (const event of events) {
      const bucket = buckets.get(event.subject) ?? {
        subject: event.subject, kind: event.kind, allow: 0, deny: 0, always: 0,
        grant: 0, revoke: 0, auto: 0, lastAt: event.at,
      };
      bucket[event.action] += 1;
      if (event.at > bucket.lastAt) bucket.lastAt = event.at;
      buckets.set(event.subject, bucket);
    }
    const bySubject = [...buckets.values()]
      .sort((left, right) => bucketTotal(right) - bucketTotal(left) || left.subject.localeCompare(right.subject))
      .slice(0, 100);
    const today = new Date();
    const start = options.since ? new Date(`${options.since.slice(0, 10)}T00:00:00Z`) : null;
    const span = start && !Number.isNaN(start.getTime())
      ? Math.min(90, Math.floor((Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate()) - start.getTime()) / 86_400_000) + 1)
      : Math.min(90, Math.max(1, options.days ?? 14));
    const days = Math.max(1, span);
    const byDay = Array.from({ length: days }, (_, index) => {
      const point = new Date(Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate() - (days - 1 - index)));
      const day = point.toISOString().slice(0, 10);
      const rows = events.filter(event => event.at.slice(0, 10) === day);
      return { day, count: rows.length, deny: rows.filter(event => event.action === 'deny').length };
    });
    const at = events.map(event => event.at).sort();
    return {
      bySubject,
      byDay,
      totals: {
        total: events.length,
        allow: events.filter(event => event.action === 'allow').length,
        deny: events.filter(event => event.action === 'deny').length,
        always: events.filter(event => event.action === 'always').length,
        grant: events.filter(event => event.action === 'grant').length,
        revoke: events.filter(event => event.action === 'revoke').length,
        auto: events.filter(event => event.action === 'auto').length,
        firstAt: at[0] ?? null,
        lastAt: at.at(-1) ?? null,
      },
    };
  },
  memories: () => clone(db.memory),
  createMemory: (input: MemoryInput) => saveMemory(input),
  updateMemory: (id: string, input: MemoryInput) => saveMemory(input, id, true),
  deleteMemory: (id: string) => { db.memory = db.memory.filter(item => item.id !== id); persist('memory', db.memory); return deleted(id); },
  searchMemory: (q: string, sid?: string): MemoryHit[] => {
    const results = db.memory.filter(item => (!sid || item.scope !== 'session' || item.scopeRef === sid) && `${item.content} ${item.tags.join(' ')}`.toLowerCase().includes(q.toLowerCase()));
    const hits = results.map(item => ({ ...clone(item), score: 1 + item.importance }));
    for (const item of results) { item.hitCount++; item.lastHitAt = date(); }
    persist('memory', db.memory);
    return hits;
  },
  providers: () => clone(db.providers),
  createProvider: (input: ProviderInput) => saveProvider(input),
  updateProvider: (id: string, input: ProviderInput) => saveProvider(input, id, true),
  deleteProvider: (id: string) => { db.providers = db.providers.filter(item => item.id !== id); persist('providers', db.providers); return deleted(id); },
  testProvider: (id: string) => {
    const ok = find(db.providers, id, '提供商').kind === 'mock';
    return { ok, latencyMs: 0, message: ok ? '演示提供商可用' : '浏览器演示模式未连接外部提供商' };
  },
  models: (): ModelRow[] => db.providers.flatMap(provider => provider.models.map(spec => ({ providerId: provider.id, providerName: provider.name, enabled: provider.enabled, kind: provider.kind, spec: clone(spec) }))),
  personas: () => clone(db.personas),
  createPersona: (input: PersonaInput) => savePersona(input),
  updatePersona: (id: string, input: PersonaInput) => savePersona(input, id, true),
  deletePersona: (id: string) => {
    if (db.personas.find(item => item.id === id)?.isBuiltin) throw new Error('内置人设不可删除');
    db.personas = db.personas.filter(item => item.id !== id); persist('personas', db.personas); return deleted(id);
  },
  setDefaultPersona: (id: string) => {
    find(db.personas, id, '人设');
    db.personas = db.personas.map(item => ({ ...item, isDefault: item.id === id })); persist('personas', db.personas);
    return { ok: true, defaultPersonaId: id };
  },
  /** 技能清单：`GET /api/skills` 的离线替身，形状对齐 `{ items, root }`；筛选口径与后端一致。 */
  /**
   * 技能详情：`GET /api/skills/{name}` 的离线替身。
   *
   * 为什么必须有：`?demo=1` 是「离线演示」，页面里每个读都要能被 mock 接住。技能页
   * 选中一条就会 `readSkill`，而演示里的种子技能在真后端根本不存在 —— 漏了这一条，
   * 控制台会留一个 `GET /api/skills/code-review 404`，把「无 console 错误」那类门禁
   * 搞红，而且看的人会以为页面坏了。
   */
  readSkill: (name: string): SkillDetail => {
    const row = skillRows.find(item => item.name === name);
    if (!row) throw new ApiError(404, `技能库里没有 ${name}`);
    return clone(skillDetailOf(row));
  },
  /** `PUT /api/skills/{name}`：描述缺省时后端按正文首行回落，这里照做，免得两处口径不同。 */
  saveSkill: (name: string, input: SkillSaveInput): SkillSaveResult => {
    const body = input.body;
    const description = (input.description ?? firstLine(body)).trim();
    const existing = skillRows.find(item => item.name === name);
    const bytes = new TextEncoder().encode(body).length;
    const row: MockSkillRow = existing
      ? Object.assign(existing, { description, bytes, updatedAt: date(), thinDescription: description.length === 0 || description.trim().length < 12, content: body })
      : { name, description, enabled: input.enabled ?? true, bytes, updatedAt: date(),
          path: `/mock/skills/${name}/SKILL.md`, warnings: [],
          thinDescription: description.length === 0 || description.trim().length < 12, content: body };
    if (!existing) skillRows = [...skillRows, row];
    return clone({ skill: skillDetailOf(row), notice: `${existing ? '已保存' : '已创建'}技能「${name}」` });
  },
  /** `PATCH /api/skills/{name}`：只切启用位。 */
  toggleSkill: (name: string, enabled: boolean): SkillToggleResult => {
    const row = skillRows.find(item => item.name === name);
    if (!row) throw new ApiError(404, `技能库里没有 ${name}`);
    row.enabled = enabled;
    row.updatedAt = date();
    return clone({ skill: skillDetailOf(row), notice: enabled ? `已启用「${name}」` : `已停用「${name}」` });
  },
  /** `DELETE /api/skills/{name}`。 */
  deleteSkill: (name: string): SkillDeleted => {
    const before = skillRows.length;
    skillRows = skillRows.filter(item => item.name !== name);
    if (skillRows.length === before) throw new ApiError(404, `技能库里没有 ${name}`);
    return clone({ deleted: name });
  },
  skills: (input: { query?: string; enabledOnly?: boolean } = {}): SkillListResult => {
    const needle = input.query?.trim().toLowerCase() ?? '';
    const items = skillRows.filter(item => (!input.enabledOnly || item.enabled)
      && (!needle || item.name.toLowerCase().includes(needle) || item.description.toLowerCase().includes(needle)))
      // 列表响应不带正文（真后端只给 bytes），正文只在导出 / 导入时用。
      .map(({ content: _content, ...rest }) => ({ ...rest, thinDescription: thinOf(rest) }));
    return clone({ items, root: '/mock/skills' });
  },
  /** 检索与索引体检：与 `GET /api/skills/search` / `/index` 同构，规则见上面的 tokenize 实现。 */
  searchSkills: (q: string, limit?: number): SkillSearchResult => mockSkillSearch(q, limit),
  skillIndex: (): SkillIndexStats => mockSkillIndexStats(),
  /** 使用台账：`GET /api/skills/usage` 的离线替身，没被用过的技能不出现在 items 里。 */
  /**
   * 使用台账。`thinOnly` 只筛 `gaps`（薄缺口名单），`items` / `totals` 不筛，
   * 与真后端 `?thinOnly=1` 一模一样；`limit` / `offset` 也只切 `gaps`（先筛 → 排序 → 切片），
   * 所以演示模式下这个开关和翻页的行为可以直接拿去验收。
   */
  skillUsage: (days?: number, options?: { thinOnly?: boolean; limit?: number; offset?: number }): SkillUsageSummary =>
    mockSkillUsage(days, options),
  // ------------------------------------------------------------ 候选技能（draft）
  skillDrafts: (bucket?: DraftBucket): SkillDraftListResult => {
    // 与真后端一致：新的在前（proposedAt 降序），列表不带正文；`bucket` 只看那一档。
    const items = [...skillDraftRows.values()]
      .sort((a, b) => b.proposedAt.localeCompare(a.proposedAt))
      .map(draftSummary)
      .filter(item => !bucket || item.bucket === bucket);
    return clone({ count: items.length, items });
  },
  /**
   * 批量清理：`ageDays >= olderThanDays` 命中，`dryRun` 只算不删。
   *
   * 名字按 `ageDays` 降序（最老的在前），和后端「先删最老的」同一顺序；
   * `deleted` 在 `dryRun` 下恒为 0，界面据此区分「预览」与「真删」。
   */
  purgeSkillDrafts: (olderThanDays: number, dryRun = false): DraftPurgeReport => {
    if (!Number.isInteger(olderThanDays) || olderThanDays <= 0 || olderThanDays > 3650) {
      throw new ApiError(400, 'olderThanDays 需要 1–3650 的整数');
    }
    const matched = [...skillDraftRows.values()]
      .map(row => ({ row, ageDays: draftAgeDays(row) }))
      .filter(entry => entry.ageDays >= olderThanDays)
      .sort((a, b) => b.ageDays - a.ageDays || a.row.name.localeCompare(b.row.name));
    if (!dryRun) for (const entry of matched) skillDraftRows.delete(entry.row.name);
    return clone({
      matched: matched.length,
      deleted: dryRun ? 0 : matched.length,
      names: matched.map(entry => entry.row.name),
    });
  },
  skillDraft: (name: string): SkillDraftDetail => {
    // 明细 = 摘要（含现算的 ageDays/bucket）+ 正文：年龄不在行里存副本，读的时候才算。
    const row = findDraft(name);
    return clone({ ...draftSummary(row), body: row.body });
  },
  saveSkillDraft: (input: SkillDraftInput): SkillDraftSummary => {
    const name = input.name.trim();
    if (!DRAFT_NAME_RE.test(name)) throw new ApiError(400, `候选技能名不合法：${name || '（空）'}（要 ^[a-z0-9][a-z0-9_-]{0,63}$）`);
    const body = input.body ?? '';
    if (!body.trim()) throw new ApiError(400, '草稿正文不能为空');
    if (!skillDraftRows.has(name) && skillDraftRows.size >= DRAFT_LIMIT) {
      throw new ApiError(409, `候选技能最多 ${DRAFT_LIMIT} 条，先采纳或丢弃一些`);
    }
    const now = new Date().toISOString();
    const previous = skillDraftRows.get(name);
    const row: MockSkillDraftRow = {
      name,
      description: input.description?.trim() ?? '',
      // 重提议同一名字时不改「谁提的 / 何时提的」，只换正文——和真后端保留 proposedAt 一致。
      proposedBy: previous?.proposedBy ?? input.proposedBy?.trim() ?? 'session:s_demo',
      proposedAt: previous?.proposedAt ?? now,
      sourceSession: previous?.sourceSession ?? input.sourceSession?.trim() ?? null,
      bytes: draftBytes(body),
      updatedAt: now,
      warnings: previous?.warnings ?? [],
      // `thinDescription` 故意不在这里算：判据在后端，mock 只搬运种子上手写的布尔，
      // 新写入的候选留空（前端按 false 处理），免得演示端出现第二套「几个字算短」。
      body,
    };
    skillDraftRows.set(name, row);
    // 与真后端一致：创建/重提回摘要，正文要单独 GET（列表响应也不带正文）。
    return clone(draftSummary(row));
  },
  promoteSkillDraft: (name: string, overwrite = false): SkillDraftPromoteResult => {
    const draft = findDraft(name);
    if (skillRows.some(item => item.name === name) && !overwrite) {
      // 演示模式的文案与真后端 409 的语义逐字对齐：界面靠这句话决定要不要弹「覆盖」确认。
      throw new ApiError(409, `技能已存在：${name}（要用 overwrite 覆盖）`);
    }
    const skill = draftToSkill(draft);
    skillDraftRows.delete(name);
    return clone({ skill, promoted: true as const });
  },
  deleteSkillDraft: (name: string): SkillDraftDeleted => {
    findDraft(name);
    skillDraftRows.delete(name);
    return clone({ deleted: true as const, name });
  },
  /** 会话预设：列表带条数，形状对齐 `GET /api/presets` 的 `{ items, count }`。 */
  presets: (): PresetList => clone({ items: presetRows, count: presetRows.length }),
  preset: (id: string): AgentPreset => clone(find(presetRows, id, '预设')),
  createPreset: (input: PresetInput) => savePreset(input),
  updatePreset: (id: string, patch: PresetInput) => savePreset(patch, id, true),
  deletePreset: (id: string) => {
    find(presetRows, id, '预设');
    presetRows = presetRows.filter(item => item.id !== id);
    return deleted(id);
  },
  previewPreset: (sessionId: string, presetId: string) => previewPresetMock(sessionId, presetId),
  applyPreset: (sessionId: string, presetId: string) => applyPresetMock(sessionId, presetId),
  undoPreset: (sessionId: string) => undoPresetMock(sessionId),
  duplicatePreset: (id: string) => duplicatePresetMock(id),
  exportPreset: (id: string, options: { withSkills?: boolean } = {}) => exportPresetMock(id, options),
  importPreset: (payload: PresetImport, options: PresetImportOptions = {}) => importPresetMock(payload, options),
  settings: () => clone(db.settings),
  updateSettings: (input: Partial<AppSettings>) => {
    const patch = clone(input);
    // 0.110.0：改 `max_turn_steps` 就是一次容量变更——真后端在保存设置的这一刻写一条回访记录
    //（`changedAt` = 现在，`runs/stillMaxSteps` = 0），所以演示里也在这儿把记录改写，
    // 刚改完必然是 `pending`：谁也没跑过，这时候给 worked 就是编结论。
    const nextSteps = patch.maxTurnSteps;
    if (typeof nextSteps === 'number' && nextSteps !== db.settings.maxTurnSteps) {
      capacityFollowup = {
        changedAt: new Date().toISOString(),
        fromValue: db.settings.maxTurnSteps,
        toValue: nextSteps,
        runs: 0,
        stillMaxSteps: 0,
        // 刚改完的这一刻没有「连续结论」：连续计数归零、建议撤掉（0.111.0）。
        noEffectStreak: 0,
        advice: null,
      };
    }
    // 与后端一致：plugins 是深合并，只改 marketRepos 时别把信任公钥冲掉。
    db.settings = {
      ...db.settings,
      ...patch,
      plugins: patch.plugins ? mergePluginSettings(db.settings.plugins, patch.plugins) : db.settings.plugins,
    };
    persist('settings', db.settings); return clone(db.settings);
  },
  network: (): NetworkStatus => {
    const net = db.settings.network ?? {};
    const proxy = (net.proxy ?? '').trim();
    return {
      proxy,
      noProxy: net.noProxy ?? '',
      connectTimeoutSecs: net.connectTimeoutSecs ?? 20,
      description: proxy ? `代理 ${proxy}` : '直连（跟随环境变量）',
      usesProxy: Boolean(proxy),
      envProxy: null,
      defaultProbeUrl: 'https://api.minimax.io/v1/models',
    };
  },
  testNetwork: (url?: string): NetworkProbe => ({
    ok: true,
    status: 401,
    latencyMs: 620,
    url: url?.trim() || 'https://api.minimax.io/v1/models',
    description: db.settings.network?.proxy ? `代理 ${db.settings.network.proxy}` : '直连（跟随环境变量）',
    usesProxy: Boolean(db.settings.network?.proxy),
    detail: '链路已通（上游返回鉴权失败，属正常：只验证连通性）',
  }),
  commands: (): PluginCommandsView => ({
    items: db.plugins.filter(plugin => plugin.enabled)
      .flatMap(plugin => (demoPluginCommands[plugin.id] ?? []).map(item => ({ ...item, plugin: plugin.id })))
      .sort((left, right) => left.name.localeCompare(right.name)),
    pluginAvailable: true,
  }),
  plugins: () => clone(db.plugins).map(normalizePlugin).map(withGrantStatus),
  plugin: (id: string) => withGrantStatus(normalizePlugin(clone(find(db.plugins, id, '插件')))),
  installPlugin: (path: string) => {
    const id = path.trim().split(/[\\/]+/).filter(Boolean).at(-1)?.replace(/\.wasm$/i, '');
    if (!id) throw new Error('请填写插件安装路径');
    const item = makePlugin(id, path, true);
    db.plugins = [...db.plugins.filter(entry => entry.id !== id), item]; persist('plugins', db.plugins); return normalizePlugin(clone(item));
  },
  enablePlugin: (id: string, enabled: boolean) => {
    const item = find(db.plugins, id, '插件');
    Object.assign(item, { enabled, status: enabled ? 'loaded' : 'disabled', updatedAt: date() });
    persist('plugins', db.plugins); return normalizePlugin(clone(item));
  },
  deletePlugin: (id: string) => { db.plugins = db.plugins.filter(item => item.id !== id); persist('plugins', db.plugins); return deleted(id); },
  marketIndex: (repo: string) => {
    // 演示仓库固定一把钥匙的 keyId；信任与否取决于设置里填没填公钥。
    // 只有退役钥匙时模拟「这批包是旧密钥签的」：能装，但要打标重签。
    const keyId = 'a1b2c3d4e5f60718';
    const activeKeys = db.settings.plugins?.trustedKeys ?? [];
    const retiredKeys = db.settings.plugins?.retiredKeys ?? [];
    const enforced = activeKeys.length > 0;
    const trust: MarketTrust = enforced ? 'active' : retiredKeys.length > 0 ? 'retired' : 'unverified';
    const signature = {
      signed: true,
      keyId,
      trusted: trust !== 'unverified',
      verified: trust !== 'unverified',
      enforced,
      trust,
      trustKeyPrefix: keyId.slice(0, 8),
      label: trust === 'active'
        ? `已签名 · keyId ${keyId.slice(0, 8)}…（可信）`
        : trust === 'retired'
          ? `已签名 · keyId ${keyId.slice(0, 8)}…（旧密钥，建议重签）`
          : `已签名 · keyId ${keyId.slice(0, 8)}…（未强制校验）`,
      detail: trust === 'active'
        ? '已签名且通过信任校验'
        : trust === 'retired'
          ? `旧密钥签名：keyId ${keyId.slice(0, 8)}…（建议用新密钥重签后重新索引）`
          : '已签名（信任列表为空，未强制校验）',
    };
    // 仓库里的 hello 是 0.2.0，本机装的是 0.1.0 时就能演示「全部升级」。
    const helloVersion = db.plugins.find(item => item.id === 'hello')?.version ?? null;
    return clone({
      repo,
      name: 'demo-registry',
      generatedAt: date(),
      currentVersion: '0.13.0',
      signature,
      plugins: [
        { id: 'hello', name: '问候插件', version: '0.2.0', description: '演示插件', author: 'lumen', permissions: ['log'], tools: 1, pages: [], hooks: ['tool.before'], hookDetails: demoPluginHookDetails.hello, minLumen: null, sha256: '', path: 'hello', installed: helloVersion !== null, installedVersion: helloVersion, hasUpdate: helloVersion !== null && helloVersion !== '0.2.0', compatible: true, signed: true, trust, trustKeyPrefix: signature.trustKeyPrefix, dependencies: {} as Record<string, string>, missingDependencies: [] },
        { id: 'needy', name: '缺依赖演示', version: '0.3.0', description: '依赖 base-tools，但本机没装', author: 'lumen', permissions: [], tools: 0, pages: [], hooks: [], minLumen: null, sha256: '', path: 'needy', installed: false, installedVersion: null, hasUpdate: false, compatible: true, signed: true, trust, trustKeyPrefix: signature.trustKeyPrefix, dependencies: { 'base-tools': '>=0.2.0' }, missingDependencies: ['base-tools >=0.2.0（当前未安装）'] },
        { id: 'future', name: '未来插件', version: '9.0.0', description: '需要更新的宿主机', author: 'lumen', permissions: [], tools: 0, pages: [], hooks: [], minLumen: '99.0.0', sha256: '', path: 'future', installed: false, installedVersion: null, hasUpdate: false, compatible: false, signed: true, trust, trustKeyPrefix: signature.trustKeyPrefix, dependencies: {} as Record<string, string>, missingDependencies: [] },
      ],
    });
  },
  marketRepos: (): MarketRepoList => {
    const repos = db.settings.plugins?.marketRepos ?? [];
    // 演示模式没有真索引：只有第一个源可读；签名档位跟设置里的信任公钥走（与 marketIndex 同一口径）。
    const enforced = (db.settings.plugins?.trustedKeys ?? []).length > 0;
    const retiredOnly = (db.settings.plugins?.retiredKeys ?? []).length > 0;
    const trust: MarketTrust = enforced ? 'active' : retiredOnly ? 'retired' : 'unverified';
    return {
      repos: repos.map((url, index) => {
        const remote = /^https?:\/\//i.test(url);
        const reachable = index === 0;
        const tail = url.replace(/\/+$/, '').split('/').filter(Boolean).pop() ?? url;
        return {
          url,
          kind: (remote ? 'remote' : 'local') as 'remote' | 'local',
          name: index === 0 ? 'demo-registry' : tail,
          reachable,
          plugins: reachable ? 3 : 0,
          error: reachable ? null : '演示模式：只有第一个仓库可读',
          signed: reachable,
          trust: reachable ? trust : null,
          generatedAt: reachable ? date() : null,
          stale: false,
          entryIssues: reachable ? 1 : 0,
        };
      }),
    };
  },
  /** 巡检：演示数据直接由 marketRepos 派生，summary 口径与后端一致（unsigned 只数可达的源）。 */
  marketHealth: (): MarketHealth => {
    const repos = mock.marketRepos().repos;
    return {
      checkedAt: date(),
      repos,
      summary: {
        total: repos.length,
        reachable: repos.filter(repo => repo.reachable).length,
        stale: repos.filter(repo => repo.stale).length,
        unsigned: repos.filter(repo => repo.reachable && !repo.signed).length,
        trusted: repos.filter(repo => repo.trust === 'active' || repo.trust === 'retired').length,
      },
    };
  },
  pluginGrants: (): PluginGrantList => ({
    items: db.plugins.map(plugin => ({ ...grantsOf(plugin.id), status: withGrantStatus(normalizePlugin(clone(plugin))).status })),
  }),
  pluginGrant: (id: string) => grantsOf(id),
  setPluginGrant: (id: string, capability: string, grant: boolean): PluginGrantResult => {
    const plugin = normalizePlugin(clone(find(db.plugins, id, '插件')));
    const declared = declaredOf(plugin);
    if (!declared.includes(capability)) throw new Error(`插件 \`${id}\` 没有声明能力 \`${capability}\`，不能授权`);
    const state = grantState(id);
    const changed = grant ? !state.granted.has(capability) : state.granted.has(capability);
    if (grant) { state.granted.add(capability); state.revoked.delete(capability); }
    else { state.granted.delete(capability); state.revoked.add(capability); }
    if (changed) {
      const action = grant ? 'grant' : 'revoke';
      state.events.unshift({ id: state.events.length + 1, pluginId: id, capability, action, at: date(), note: 'demo' });
    }
    const grants = grantsOf(id);
    const updated = withGrantStatus(normalizePlugin(clone(plugin)));
    const row = find(db.plugins, id, '插件');
    Object.assign(row, { status: updated.status, updatedAt: date() });
    persist('plugins', db.plugins);
    return { id, plugin: updated, grants };
  },
  pluginGrantEvents: (id: string): PluginGrantEvents => {
    find(db.plugins, id, '插件');
    return { id, events: clone(grantState(id).events.slice(0, 50)) };
  },
  pluginLogs: (id: string, limit = 200, sessionId?: string, since?: string): PluginLogList => {
    const entries = sinceLogs(pluginLogsOf(id), since);
    const sessions = pluginLogSessions(entries);
    const filtered = sessionId ? entries.filter(entry => entry.sessionId === sessionId) : entries;
    const cap = Math.max(1, Math.min(500, Math.trunc(limit) || 200));
    return {
      id,
      entries: clone(filtered.slice(0, cap)),
      total: filtered.length,
      sessions: clone(sessions),
    };
  },
  pluginLogSessions: (id: string, since?: string): PluginLogSessionsView => {
    const entries = sinceLogs(pluginLogsOf(id), since);
    return {
      id,
      sessions: clone(pluginLogSessionSummaries(entries)),
      orphan: pluginLogOrphan(entries),
    };
  },
  clearPluginLogs: (id: string): PluginLogCleared => {
    pluginLogsOf(id);
    const removed = (pluginLogStore.get(id) ?? []).length;
    pluginLogStore.set(id, []);
    return { id, removed };
  },
  pluginLogCounts: (since?: string): PluginLogCounts => {
    const counts: Record<string, number> = {};
    for (const [id, entries] of pluginLogStore) {
      const visible = sinceLogs(entries, since).length;
      if (visible) counts[id] = visible;
    }
    return { counts };
  },
  /** 最近 N 次钩子回调：新的在前，`point` 省略 = 全部，`limit` 与后端同口径夹到 1–200。 */
  hookLog: (id: string, point?: string, limit = 50): HookCallList => ({
    plugin: id,
    items: clone((hookLogStore.get(id) ?? [])
      .filter(entry => !point || entry.point === point)
      .sort((left, right) => right.id - left.id)
      .slice(0, Math.min(Math.max(Math.trunc(limit), 1), 200))),
    capacity: 500,
  }),
  /** 清空是幂等的：本来就没有记录也回 `cleared: 0`（后端不校验插件是否存在）。 */
  clearHookLog: (id: string): HookCallCleared => {
    const cleared = (hookLogStore.get(id) ?? []).length;
    hookLogStore.delete(id);
    return { id, cleared };
  },
  /** 运行时台账：没有记录的插件不出现（与后端一致）。 */
  pluginStats: (): PluginStatsList => ({
    plugins: [...pluginStatsStore.values()].sort((left, right) => left.id.localeCompare(right.id)),
  }),
  /** 清零是幂等的：本来就没有记录也返回 ok（后端不校验插件是否存在）。 */
  resetPluginStats: (id: string): PluginStatsReset => {
    pluginStatsStore.delete(id);
    return { ok: true, id };
  },
  /** 按天台账：窗口按后端口径夹在 1..90 天；`plugin` 省略等于全部插件。 */
  pluginStatsHistory: (days = 14, plugin?: string): PluginStatsHistory => {
    const window = Math.min(90, Math.max(1, Math.trunc(days) || 1));
    const from = new Date(Date.now() - (window - 1) * 86_400_000).toISOString().slice(0, 10);
    const rows = pluginStatsHistoryRows
      .filter(row => row.day >= from && (!plugin || row.pluginId === plugin))
      .sort((left, right) =>
        left.day.localeCompare(right.day) || left.pluginId.localeCompare(right.pluginId));
    return { days: window, rows };
  },
  pluginGraph: (): PluginGraph => mockPluginGraph(),
  installOrder: () => {
    // mock 没有真仓库：按 id 字典序给一个稳定顺序（真实顺序由后端拓扑排序算）。
    const order = db.plugins.map(item => item.id).sort((left, right) => left.localeCompare(right));
    return { order, missing: [] as string[], errors: [] as string[] };
  },
  marketInstall: (repo: string, id: string, upgrade = false, withDependencies = false) => {
    const entry = find(db.plugins, id, '插件');
    const upgradedFrom = upgrade ? entry.version : null;
    const version = upgrade ? '0.2.0' : entry.version;
    const retiredOnly = (db.settings.plugins?.trustedKeys ?? []).length === 0
      && (db.settings.plugins?.retiredKeys ?? []).length > 0;
    Object.assign(entry, { version, path: `${repo}/${id}`, updatedAt: date() });
    persist('plugins', db.plugins);
    // 带依赖安装：mock 里没有真仓库，按计划里的顺序回一份「装了什么」
    const plan = withDependencies ? mock.marketPlan(repo, id) : undefined;
    return normalizePlugin(clone({
      ...entry,
      upgradedFrom,
      signatureWarning: retiredOnly ? '旧密钥签名：…（建议用新密钥重签后重新索引）' : null,
      ...(withDependencies ? { installed: plan!.order, already: plan!.already } : {}),
    }));
  },
  /** 带依赖安装的预演：按演示仓库里的 `dependencies` 走一遍闭包（缺的落进 blocked）。 */
  marketPlan: (repo: string, id: string): MarketPlan => {
    const market = mock.marketIndex(repo);
    const byId = new Map(market.plugins.map(entry => [entry.id, entry]));
    const root = byId.get(id);
    if (!root) throw new Error(`仓库里没有插件 \`${id}\``);
    const order: string[] = [];
    const already: string[] = [];
    const seen = new Set<string>();
    const missing: { plugin: string; requirement: string }[] = [];
    const visit = (entry: (typeof market.plugins)[number]) => {
      if (seen.has(entry.id)) return;
      seen.add(entry.id);
      for (const [dep, constraint] of Object.entries(entry.dependencies ?? {})) {
        const found = byId.get(dep);
        if (!found) { missing.push({ plugin: entry.id, requirement: `${dep} ${constraint}` }); continue; }
        if (found.installed) { if (!already.includes(dep)) already.push(dep); continue; }
        visit(found);
      }
      order.push(entry.id);
    };
    visit(root);
    const install = order
      .map(dep => byId.get(dep))
      .filter((item): item is (typeof market.plugins)[number] => Boolean(item))
      .map(item => ({ id: item.id, name: item.name, version: item.version, description: item.description, permissions: item.permissions, tools: item.tools, minLumen: item.minLumen, compatible: item.compatible, sha256: item.sha256, path: item.path, dependencies: item.dependencies ?? {} }));
    const reason = missing.length
      ? missing.map(item => `插件 \`${item.plugin}\` 需要 \`${item.requirement}\`，仓库里没有`).join('；')
      : null;
    return {
      repo,
      id,
      order,
      already,
      install,
      blocked: { versionIssues: [], missing, reason },
    };
  },
  /** 一键升级：dryRun 只算不装；真跑时只把演示插件的版本推到仓库版本，跳过项给具体理由。 */
  marketUpgradeAll: (repo: string, dryRun = false): MarketUpgradeReport => {
    const market = mock.marketIndex(repo);
    const upgraded: MarketUpgradeItem[] = [];
    const skipped: MarketUpgradeSkip[] = [];
    for (const entry of market.plugins) {
      if (!entry.installed || !entry.hasUpdate) continue;
      if (!entry.compatible) { skipped.push({ id: entry.id, reason: `需要 Lumen ≥ ${entry.minLumen ?? '?'}（当前 ${market.currentVersion}）` }); continue; }
      if (market.signature?.enforced && !market.signature.trusted) { skipped.push({ id: entry.id, reason: '签名不可信，不自动升级' }); continue; }
      if ((entry.missingDependencies ?? []).length > 0) { skipped.push({ id: entry.id, reason: `缺依赖：${entry.missingDependencies!.join('、')}` }); continue; }
      const row = db.plugins.find(item => item.id === entry.id);
      const fromVersion = row?.version ?? entry.installedVersion ?? null;
      if (!dryRun && row) { Object.assign(row, { version: entry.version, updatedAt: date() }); persist('plugins', db.plugins); }
      upgraded.push({ id: entry.id, ok: true, fromVersion, toVersion: entry.version, error: null });
    }
    return { repo: market.repo, dryRun, upgraded, skipped, summary: { candidates: upgraded.length, upgraded: upgraded.length, skipped: skipped.length, failed: 0 } };
  },
  /** 按策略算一份计划：判定顺序与后端一致（最新 → 通道 → 签名 → 依赖 → 可升），最后把 blocked 传给下游。 */
  marketUpgradePlan: (repo?: string): UpgradePlan => {
    const target = repo?.trim() || (db.settings.plugins?.marketRepos ?? [])[0]?.trim() || '';
    if (!target) throw new Error('还没有收藏插件仓库：先加一个插件源，或者带上 repo 参数');
    const market = mock.marketIndex(target);
    const policy = db.settings.plugins?.autoUpgrade ?? { enabled: false, channel: 'patch' as const, trustRequired: true };
    const trust = market.signature?.trust ?? 'unverified';
    const items: UpgradePlanItem[] = [];
    for (const entry of market.plugins) {
      const installed = entry.installedVersion;
      if (!entry.installed || !installed) continue;
      const drift = entry.hasUpdate ? driftOf(installed, entry.version) : null;
      const push = (action: UpgradePlanItem['action'], reason: string) => items.push({
        id: entry.id, installedVersion: installed, availableVersion: entry.version, action, reason,
      });
      if (!drift) { push('skip', '已是最新'); continue; }
      if (drift === 'major') { push('skip', '超出通道（major）'); continue; }
      if (drift === 'minor' && policy.channel === 'patch') { push('skip', '超出通道（minor）'); continue; }
      if (policy.trustRequired && trust !== 'active') { push('blocked', '未签名，策略要求可信'); continue; }
      if ((entry.missingDependencies ?? []).length > 0) { push('blocked', `依赖缺失：${entry.missingDependencies!.join('、')}`); continue; }
      if (!entry.compatible) { push('skip', `需要 Lumen ≥ ${entry.minLumen ?? '?'}（当前 ${market.currentVersion}）`); continue; }
      push('upgrade', drift === 'patch' ? '补丁版本' : '次版本');
    }
    const blockedIds = new Set(items.filter(item => item.action === 'blocked').map(item => item.id));
    const deps = new Map(market.plugins.map(entry => [entry.id, Object.keys(entry.dependencies ?? {})]));
    // 依赖被挡住的条目不能先装：一轮轮往下传，直到没有变化（计划条目有限，必然收敛）。
    for (let pass = 0; pass < items.length + 1; pass += 1) {
      let changed = false;
      for (const item of items) {
        if (item.action !== 'upgrade') continue;
        const blocked = (deps.get(item.id) ?? []).filter(dep => blockedIds.has(dep));
        if (blocked.length === 0) continue;
        item.action = 'blocked';
        item.reason = `需要先升依赖 ${blocked.join('、')}`;
        blockedIds.add(item.id);
        changed = true;
      }
      if (!changed) break;
    }
    return {
      repo: market.repo, channel: policy.channel, enabled: policy.enabled, items,
      upgradable: items.filter(item => item.action === 'upgrade').length,
      blocked: items.filter(item => item.action === 'blocked').length,
    };
  },
  /** 执行计划：只装 `upgrade` 的条目（mock 里就是推演示插件的版本号）。 */
  marketUpgradePlanApply: (repo: string, dryRun = false): UpgradePlanApplyReport => {
    const plan = mock.marketUpgradePlan(repo);
    const applied: UpgradeAppliedItem[] = [];
    const failed: UpgradeFailedItem[] = [];
    const planned = plan.items.filter(item => item.action === 'upgrade');
    for (const item of planned) {
      const row = db.plugins.find(entry => entry.id === item.id);
      if (!row) { failed.push({ id: item.id, error: '本机没有这个插件' }); continue; }
      if (!dryRun) { Object.assign(row, { version: item.availableVersion, updatedAt: date() }); persist('plugins', db.plugins); }
      applied.push({ id: item.id, from: item.installedVersion, to: item.availableVersion });
    }
    return { applied, failed, skipped: plan.items.length - planned.length };
  },
  exportPlugins: async (secrets = false) => ({
    format: 'lumen-plugins/1',
    exportedAt: new Date().toISOString(),
    lumen: 'mock',
    plugins: (await db.plugins).map(plugin => ({
      id: plugin.id,
      version: plugin.version,
      enabled: plugin.enabled,
      minLumen: null,
      config: secrets ? { demo: 'mock' } : {},
      redacted: secrets ? [] : ['api_key'],
    })),
  }),
  importPlugins: async (bundle: PluginBundle, dryRun = false) => ({
    dryRun,
    applied: bundle.plugins.map(plugin => ({ id: plugin.id, enabled: plugin.enabled, configKeys: Object.keys(plugin.config) })),
    skipped: [],
  }),
  pluginPages: (id: string) => {
    const plugin = find(db.plugins, id, '插件');
    return clone({ id, pages: [{ name: 'overview', title: '概览', entry: 'page.html', actions: mockPageActions(plugin), confirm: mockPageConfirm(plugin) }] });
  },
  /**
   * 页面动作：只读工具直接回结果；非只读工具回 202 形状的确认令牌，不执行。
   * 错误文案与后端保持一致。
   */
  pluginPageAction: (id: string, page: string, tool: string, args?: Record<string, unknown>, _sessionId?: string): PluginPageActionResponse => {
    const plugin = find(db.plugins, id, '插件');
    if (page !== 'overview') throw new Error(`插件 \`${id}\` 没有页面 \`${page}\``);
    if (!mockPageActions(plugin).includes(tool)) throw new Error(`页面 \`${page}\` 没有声明动作 \`${tool}\``);
    const declared = plugin.tools.find(item => item.name === tool);
    if (!declared) throw new Error(`插件 \`${id}\` 没有工具 \`${tool}\``);
    if (!declared.readOnly) {
      const approvalId = `pa_${makeId()}`;
      const pendingArgs = args ?? {};
      mockPageApprovals.set(approvalId, { plugin: id, page, tool, args: pendingArgs, created: Date.now() });
      return clone({
        needsApproval: true, approvalId, plugin: id, page, tool, args: pendingArgs as Json,
        spec: { name: declared.name, description: declared.description }, expiresInSec: 120,
      });
    }
    return clone({ plugin: id, page, tool, ok: true, content: '你好，世界！（演示数据，未调用真实插件）', isError: false });
  },
  /** 确认/取消演示动作：一次性令牌，错配或重放直接报错。 */
  pluginPageActionConfirm: (id: string, page: string, tool: string, approvalId: string, approve: boolean): PluginPageActionConfirmResult => {
    if (mockPageResolved.has(approvalId)) throw new Error('这条待确认已经裁决过，令牌已作废');
    const pending = mockPageApprovals.get(approvalId);
    if (!pending || pending.plugin !== id || pending.page !== page || pending.tool !== tool) {
      throw new Error('确认令牌不存在或已被使用');
    }
    if (Date.now() - pending.created >= MOCK_PAGE_APPROVAL_TTL_MS) {
      mockPageApprovals.delete(approvalId);
      mockPageResolved.add(approvalId);
      throw new Error('这条待确认已过期（有效期 120 秒），请重新发起');
    }
    mockPageApprovals.delete(approvalId);
    mockPageResolved.add(approvalId);
    if (!approve) return { ok: false, cancelled: true };
    const plugin = find(db.plugins, id, '插件');
    const declared = plugin.tools.find(item => item.name === tool);
    if (!declared) throw new Error(`插件 \`${id}\` 没有工具 \`${tool}\``);
    return clone({ plugin: id, page, tool, ok: true, content: `已执行 ${tool}（演示数据，未调用真实插件）`, isError: false });
  },
  /**
   * 宿主侧账本（演示）：内存里那几条令牌，外加一条种子——演示模式打开插件页就该看得见横幅。
   * 口径跟后端一致：最老的在前，过期项仍留着但 `remainingMs` 不低于 0。
   */
  pendingPageActions: (): PendingPageActions => {
    if (!mockPageSeeded && mockPageApprovals.size === 0) {
      const owner = db.plugins.find(item => item.tools.some(tool => !tool.readOnly));
      mockPageApprovals.set(`pa_${makeId()}`, {
        plugin: owner?.id ?? 'hello',
        page: 'overview',
        tool: owner?.tools.find(tool => !tool.readOnly)?.name ?? 'hello_counter',
        args: {},
        created: Date.now() - 42_000,
      });
      mockPageSeeded = true;
    }
    const now = Date.now();
    const items = [...mockPageApprovals.entries()]
      .map(([id, entry]) => {
        const ageMs = Math.max(0, now - entry.created);
        return {
          id,
          plugin: entry.plugin,
          page: entry.page,
          tool: entry.tool,
          sessionId: null,
          ageMs,
          remainingMs: Math.max(0, MOCK_PAGE_APPROVAL_TTL_MS - ageMs),
        };
      })
      .sort((left, right) => right.ageMs - left.ageMs);
    return clone({ ttlMs: MOCK_PAGE_APPROVAL_TTL_MS, max: MOCK_PAGE_APPROVAL_MAX, items });
  },
  /** 撤回（演示）：令牌一次性，撤完就没了；文案跟真接口一样，方便对着看 404/410。 */
  cancelPageAction: (id: string, _note?: string): PageActionCancelResult => {
    if (mockPageResolved.has(id)) throw new Error('确认号不存在或已处理');
    const entry = mockPageApprovals.get(id);
    if (!entry) throw new Error('确认号不存在或已处理');
    if (Date.now() - entry.created >= MOCK_PAGE_APPROVAL_TTL_MS) {
      mockPageApprovals.delete(id);
      mockPageResolved.add(id);
      throw new Error('确认号已过期');
    }
    mockPageApprovals.delete(id);
    mockPageResolved.add(id);
    return { ok: true, id, cancelled: true };
  },
  pluginConfig: (id: string) => {
    find(db.plugins, id, '插件');
    const saved = db.pluginConfig?.[id] ?? {};
    // 和真接口一样：9 种 kind 的元数据都给齐（null 表示没声明上限），secret 不回显。
    const empty = { options: [] as string[], min: null, max: null, maxChars: null, maxBytes: null };
    const values: Record<string, unknown> = { mode: 'fast' };
    for (const [key, value] of Object.entries(saved)) if (key !== 'api_key') values[key] = value;
    return clone({
      id,
      fields: [
        { ...empty, key: 'api_key', kind: 'string' as const, label: 'API Key', description: '密钥只保存在本机，读接口不回显。', default: '', secret: true, hasValue: false },
        { ...empty, key: 'mode', kind: 'select' as const, label: '模式', description: null, default: 'fast', options: ['fast', 'thorough'], secret: false, hasValue: true },
        { ...empty, key: 'prompt', kind: 'text' as const, label: '提示词', description: '支持换行，整段提示不用挤成一行。', default: '', maxChars: 8000, secret: false, hasValue: false },
        { ...empty, key: 'retries', kind: 'int' as const, label: '重试次数', description: null, default: 1, min: 1, max: 5, secret: false, hasValue: false },
        { ...empty, key: 'ratio', kind: 'float' as const, label: '采样比例', description: null, default: 0.5, min: 0, max: 1, secret: false, hasValue: false },
        { ...empty, key: 'hosts', kind: 'json' as const, label: '主机映射', description: '对象或数组，序列化后不超过 16 KiB。', default: {}, maxBytes: 16384, secret: false, hasValue: false },
        { ...empty, key: 'template', kind: 'file' as const, label: '模板文件', description: '相对插件目录的路径，文件必须真实存在。', default: '', secret: false, hasValue: false },
      ],
      values,
    });
  },
  savePluginConfig: (id: string, values: Record<string, unknown>) => {
    find(db.plugins, id, '插件');
    const merged = { ...(db.pluginConfig?.[id] ?? {}), ...values };
    db.pluginConfig = { ...(db.pluginConfig ?? {}), [id]: merged };
    recordPluginVersion(id, merged);
    return clone({ id, values });
  },
  pluginConfigHistory: (id: string): PluginConfigHistory => {
    find(db.plugins, id, '插件');
    return clone({
      id,
      versions: (pluginHistory.get(id) ?? []).map(({ savedAt, file, keys, changed }) => ({ savedAt, file, keys, changed })),
    });
  },
  pluginConfigDiff: (id: string, file: string, against = 'current'): PluginConfigDiff => {
    const version = requirePluginVersion(id, file);
    // 方向恒按时间：before 取较早的一侧，after 取较晚的一侧。
    let older: Record<string, unknown>;
    let newer: Record<string, unknown>;
    if (against === 'current') {
      older = version.values;
      newer = { mode: 'fast', ...(db.pluginConfig?.[id] ?? {}) };
    } else {
      const peer = requirePluginVersion(id, against);
      const versionFirst = version.savedAt <= peer.savedAt;
      older = versionFirst ? version.values : peer.values;
      newer = versionFirst ? peer.values : version.values;
    }
    const before = maskPluginValues(older);
    const after = maskPluginValues(newer);
    const changes: PluginConfigDiffRow[] = [];
    const unchanged: string[] = [];
    for (const key of [...new Set([...Object.keys(before), ...Object.keys(after)])].sort()) {
      const secret = key === 'api_key';
      const left = key in before ? before[key] : null;
      const right = key in after ? after[key] : null;
      if (left === null || right === null || JSON.stringify(left) !== JSON.stringify(right)) {
        changes.push({ key, before: left, after: right, secret });
      } else unchanged.push(key);
    }
    return clone({ file, other: against, changes, unchanged });
  },
  pluginConfigVersion: (id: string, file: string): PluginConfigVersionView => {
    const version = requirePluginVersion(id, file);
    return clone({ id, file, savedAt: version.savedAt, values: maskPluginValues(version.values) });
  },
  rollbackPluginConfig: (id: string, file: string): PluginConfigRollback => {
    const version = requirePluginVersion(id, file);
    const values = clone(version.values);
    db.pluginConfig = { ...(db.pluginConfig ?? {}), [id]: values };
    recordPluginVersion(id, values);
    const savedAt = pluginHistory.get(id)?.[0]?.savedAt ?? version.savedAt;
    return clone({ id, values: maskPluginValues(values), savedAt });
  },
  validatePlugin: (dir: string) => {
    const name = dir.trim().split(/[\\/]+/).filter(Boolean).at(-1);
    if (!name) throw new Error('请填写插件目录');
    const plugin = db.plugins.find(item => item.id === name);
    const report: PluginLintReport = {
      ok: true,
      id: name,
      version: plugin?.version ?? '0.1.0',
      toolCount: plugin?.tools.length ?? 1,
      pageCount: 1,
      configCount: 2,
      // 演示一条最常见的警告：清单声明了 wasm，目录里却没有那个文件。
      issues: [{ level: 'warning', field: 'wasm', message: `wasm 文件 \`${name}.wasm\` 不存在（打包时漏了？）` }],
    };
    return clone(report);
  },
  /** 离线演示：不执行 wasm，按钩子点给一个稳定的 allow / deny 结果。 */
  tryPluginHook: (id: string, point: string, input: PluginHookTryInput = {}): PluginHookTryResult => {
    const hooks = normalizePlugin(clone(find(db.plugins, id, '插件'))).hooks ?? [];
    if (!hooks.includes(point)) throw new Error(`插件 \`${id}\` 没有声明钩子 \`${point}\``);
    const source: PluginHookTryResult['source'] = input.payload !== undefined ? 'payload' : input.fromSessionId ? 'session' : 'default';
    const sessionCall = input.fromSessionId ? mockHookCalls(input.fromSessionId, 5).find(call => !input.toolName || call.tool === input.toolName) : undefined;
    if (input.fromSessionId && !sessionCall) throw new Error('没有找到最近的工具调用：先在对话里真跑一次再来取样');
    const payload = input.payload ?? (point.startsWith('turn.')
      ? { hook: point, sessionId: input.fromSessionId ?? 'cli', userText: 'hello' }
      : {
          hook: point,
          tool: sessionCall?.tool ?? 'time_now',
          arguments: sessionCall ? JSON.parse(sessionCall.preview) as Json : {},
          sessionId: input.fromSessionId ?? 'cli',
        });
    const allowed = point !== 'tool.before';
    const reason = allowed ? null : `mock：${source === 'payload' ? '手填 JSON' : source === 'session' ? '会话里的真实调用' : '默认载荷'} 命中 before 钩子`;
    const note = source === 'session'
      ? `会话 ${(input.fromSessionId ?? '').slice(0, 8)} · 工具 ${sessionCall?.tool ?? ''} · 消息 m${String(sessionCall?.messageSeq ?? 0).padStart(5, '0')}`
      : source === 'payload' ? '手填 JSON（mock 不回显原文，只给结构）' : '默认载荷：写死的 time_now / 空参数';
    return clone({
      plugin: id,
      point,
      allowed,
      deniedBy: allowed ? null : id,
      reason,
      latencyMs: 3,
      raw: JSON.stringify(allowed ? { action: 'allow' } : { action: 'deny', reason }),
      error: null,
      source,
      payloadPreview: redactMock(JSON.stringify(payload)).slice(0, 2000),
      payloadNote: note,
    });
  },
  /** 离线演示：从本地会话消息里挑工具调用，按工具名去重后取最近几次。 */
  pluginHookCalls: (sessionId: string, limit = 5): PluginHookCallsView => {
    requireSession(sessionId);
    return clone({ sessionId, calls: mockHookCalls(sessionId, limit) });
  },

  /* ---------------------------------------------------------- 会话定时任务 */
  sessionSchedules: (session?: string) => {
    const needle = session?.trim();
    const items = needle ? sessionSchedules.filter(item => item.sessionId === needle) : sessionSchedules;
    return clone({ items: sortedSchedules(items), count: items.length });
  },
  /** 与后端同一条时间语义：`nextRunAt = now + everySecs`（新建不立刻跑）。 */
  createSessionSchedule: (input: NewSessionSchedule): SessionSchedule => {
    requireSession(input.sessionId);
    const now = new Date().toISOString();
    const everySecs = scheduleEvery(input.everySecs);
    const schedule: SessionSchedule = {
      id: makeId('sched_'), sessionId: input.sessionId.trim(), name: scheduleName(input.name),
      prompt: schedulePrompt(input.prompt), everySecs, enabled: input.enabled ?? true,
      lastRunAt: null, nextRunAt: new Date(Date.now() + everySecs * 1000).toISOString(),
      lastError: null, runs: 0, createdAt: now, updatedAt: now,
    };
    sessionSchedules.push(schedule);
    return clone(schedule);
  },
  /**
   * 改文案不动节奏；只有「改 everySecs」或「从禁用切回启用」才把下一次推到
   * `now + everySecs`——与 store 的 `every_changed || reenabled` 一条规则。
   */
  patchSessionSchedule: (id: string, patch: SessionSchedulePatch): SessionSchedule => {
    const current = requireSchedule(id);
    const everySecs = patch.everySecs === undefined ? current.everySecs : scheduleEvery(patch.everySecs);
    const enabled = patch.enabled ?? current.enabled;
    const shift = (everySecs !== current.everySecs) || (!current.enabled && enabled);
    const now = new Date().toISOString();
    const next: SessionSchedule = {
      ...current,
      name: patch.name === undefined ? current.name : scheduleName(patch.name),
      prompt: patch.prompt === undefined ? current.prompt : schedulePrompt(patch.prompt),
      everySecs, enabled,
      nextRunAt: shift ? new Date(Date.now() + everySecs * 1000).toISOString() : current.nextRunAt,
      updatedAt: now,
    };
    // 改提示词 = 把旧的那一版记进历史（队首就是「上一版」），回退按钮才拿得到它。
    // 新提示词和旧的完全一样时不记：空操作不该在历史里多出一条。
    if (next.prompt !== current.prompt) {
      promptHistory[id] = [{ prompt: current.prompt, replacedAt: now }, ...(promptHistory[id] ?? [])].slice(0, 5);
    }
    sessionSchedules.splice(sessionSchedules.indexOf(current), 1, next);
    return clone(next);
  },
  deleteSessionSchedule: (id: string): Deleted => {
    const current = requireSchedule(id);
    sessionSchedules.splice(sessionSchedules.indexOf(current), 1);
    return deleted(id);
  },
  /**
   * 恢复被系统自动暂停的任务：`enabled: true` + `pausedReason: null` + `recoveredAt: now`。
   *
   * 与 `patchSessionSchedule({ enabled: true })` 的分工照抄后端的两个动词：
   * 人按停的用 PATCH 开回来，系统按停的用这个把原因一并清掉——否则行上会留着
   * 「已自动暂停」而状态是「启用」。**不改 `nextRunAt`**（真后端同样只改这两列）：
   * 暂停多发生在一串失败之后，那个时刻通常已经过去，恢复后的下一轮 tick 就会领走它。
   *
   * `recoveredAt` 是「对比还没出来」的证据：界面上它只在那行状态旁挂一句小字，
   * 真后端在调度器跑完恢复后第一轮时清回 `null` 并给那一轮写 `verdict`。
   * 演示模式没有 tick，所以它会一直留着——刷新即回种子，正好和「只活在当前会话」对上。
   */
  resumeSchedule: (id: string): SessionSchedule => {
    const current = requireSchedule(id);
    const next: SessionSchedule = {
      ...current,
      enabled: true,
      pausedReason: null,
      recoveredAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    };
    sessionSchedules.splice(sessionSchedules.indexOf(current), 1, next);
    return clone(next);
  },
  /** 只置到期：`nextRunAt = now`，`runs` / `lastRunAt` 不动（真跑是 tick 的事）。 */
  runSessionSchedule: (id: string) => {
    const current = requireSchedule(id);
    const schedule: SessionSchedule = { ...current, nextRunAt: new Date().toISOString(), updatedAt: new Date().toISOString() };
    sessionSchedules.splice(sessionSchedules.indexOf(current), 1, schedule);
    return clone({ due: true, schedule });
  },
  /** 恢复后的对比结论与趋势：按执行记录里带 verdict 的那几行现算（任务不存在照旧 404）。 */
  scheduleAttemptsMock,
  /** 运行历史：只有晨间摘要那 6 轮，其余任务空数组（任务不存在照旧 404）。 */
  scheduleRunsMock,
  /** 救急包：按这一行自己的暂停原因与运行历史现算（任务不存在照旧 404）。 */
  scheduleRescueMock,
  /** 跨任务透视：把演示库里每条任务的运行历史按停因归堆（现算，不存第二份统计）。 */
  scheduleInsightsMock,
};
