import type { AppSettings, ContextBlock, MemoryItem, Message, ModelSpec, Persona, PluginInfo, Provider, Session, ToolSpec, Usage } from './types';

export const date = (offset = 0) => new Date(Date.now() - offset * 86_400_000).toISOString();
export const makeId = (prefix = '') => `${prefix}${globalThis.crypto?.randomUUID?.().replaceAll('-', '') ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`}`;
export const clone = <T,>(value: T): T => structuredClone(value);
export const demoRequested = new URLSearchParams(window.location.search).get('demo') === '1';
const storage = (key: string) => `lumen_mock_v2_${key}`;
export function persist(key: string, value: unknown) {
  if (demoRequested) return; // The fixed preview runs in an ephemeral mock workspace.
  try { localStorage.setItem(storage(key), JSON.stringify(value)); } catch { /* Keep the in-memory copy. */ }
}
export function restore<T>(key: string, fallback: T): T {
  if (!demoRequested) {
    try { const value = localStorage.getItem(storage(key)); if (value !== null) return JSON.parse(value) as T; } catch { /* Demo works without storage. */ }
  }
  return clone(fallback);
}

export function makeModel(input: Pick<ModelSpec, 'id' | 'displayName'> & Partial<ModelSpec>): ModelSpec {
  return {
    contextWindow: 128000, maxOutput: 8192, priceIn: 0, priceOut: 0, priceCacheRead: 0, priceCacheWrite: 0,
    supportsTools: true, supportsVision: false, supportsCache: false, reasoning: false, streamUsage: true,
    ...input,
  };
}
export function makePersona(id: string, name: string, systemPrompt: string): Persona {
  return { id, name, systemPrompt, description: null, avatar: null, color: null, providerId: null, modelId: null,
    temperature: .7, topP: 1, maxTokens: 4096, approval: 'auto', allowedTools: [], memoryScope: 'session',
    timeAwareness: true, autoCompact: true, isDefault: false, isBuiltin: false, createdAt: date(), updatedAt: date() };
}
export const initialSettings: AppSettings = {
  defaultProviderId: 'prov_mock', defaultModelId: 'lumen-mock', defaultPersonaId: 'persona_default', autoCompactThreshold: .72,
  compactKeepRecent: 12, memoryEnabled: true, memoryAutoExtract: false, memoryExtractEvery: 4, memoryMinImportance: 0.45, timeAwareness: true, timezone: 'Asia/Shanghai', maxTurnSteps: 12,
  workspaceRoot: null, theme: 'dark', language: 'zh-CN', telemetry: false, showReasoning: true,
  // 演示模式预置一个本地插件源，市场面板的下拉框一打开就有东西可选。
  plugins: { trustedKeys: [], retiredKeys: [], marketRepos: ['/demo/plugin-repo'],
    // 自动升级默认关着：策略只是建议，打开后按钮才变「按策略预览」。
    autoUpgrade: { enabled: false, channel: 'patch', trustRequired: true } },
  capabilities: {
    decision: null, image: { providerId: 'prov_minimax', modelId: 'MiniMax-H3-Image' },
    audio: { providerId: 'prov_minimax', modelId: 'speech-2.8-hd' }, music: { providerId: 'prov_minimax', modelId: 'music-3.0' },
    video: { providerId: 'prov_minimax', modelId: 'MiniMax-H3' }, embedding: null, rerank: null,
  },
};
export function makeSession(id: string, title: string, settings = initialSettings, stamp = date()): Session {
  return { id, title, personaId: settings.defaultPersonaId, providerId: settings.defaultProviderId, modelId: settings.defaultModelId,
    systemPromptOverride: null, workspaceDir: settings.workspaceRoot, status: 'active', pinned: false, parentSessionId: null, forkedFromSeq: null,
    messageCount: 0, lastMessagePreview: null, createdAt: stamp, updatedAt: stamp, lastMessageAt: null, meta: null };
}
export function makeMessage(sessionId: string, seq: number, role: Message['role'], text = ''): Message {
  return { id: makeId(), sessionId, seq, role, parts: text ? [{ type: 'text', text }] : [], toolCalls: [], toolCallId: null, name: null, status: 'complete',
    model: null, usage: null, error: null, foldedBlockId: null, tokenEstimate: text.length, createdAt: date(), updatedAt: date(), meta: null };
}
export function makeMemory(content: string, scope = 'global', scopeRef: string | null = null): MemoryItem {
  return { id: makeId('mem_'), scope, scopeRef, kind: 'fact', content, tags: [], importance: .5, sourceSessionId: null, sourceMessageId: null,
    hitCount: 0, lastHitAt: null, createdAt: date(), updatedAt: date(), expiresAt: null };
}
const providers: Provider[] = [
  { id: 'prov_mock', name: 'Lumen 演示', kind: 'mock', enabled: true, baseUrl: 'mock://local', apiKey: null, headers: {}, createdAt: date(), updatedAt: date(),
    models: [makeModel({ id: 'lumen-mock', displayName: 'Lumen Mock 1.0', contextWindow: 32768, supportsVision: true, supportsCache: true, reasoning: true }),
      makeModel({ id: 'lumen-mini', displayName: 'Lumen Mini', contextWindow: 16384, reasoning: true })] },
  { id: 'prov_gateway', name: '远程模型网关', kind: 'mock', enabled: true, baseUrl: 'mock://gateway', apiKey: null, headers: {}, createdAt: date(), updatedAt: date(),
    models: [makeModel({ id: 'gateway-pro', displayName: 'Gateway Pro' })] },
  { id: 'prov_backup', name: '备用模型网关', kind: 'mock', enabled: true, baseUrl: 'mock://backup', apiKey: null, headers: {}, createdAt: date(), updatedAt: date(),
    models: [makeModel({ id: 'gateway-mini', displayName: 'Gateway Mini' })] },
  // MiniMax 演示：对话 + 图像 / 视频 / 语音 / 音乐各一个，方便看「能力模型」各槽位的下拉。
  { id: 'prov_minimax', name: 'MiniMax', kind: 'minimax', enabled: true, baseUrl: 'https://api.minimax.io/v1', apiKey: null, headers: {}, createdAt: date(), updatedAt: date(),
    models: [
      makeModel({ id: 'MiniMax-M3.1-Flash', displayName: 'MiniMax M3.1 Flash', contextWindow: 1000000, modality: 'chat' }),
      makeModel({ id: 'MiniMax-H3-Image', displayName: 'MiniMax H3 Image', supportsTools: false, supportsVision: false, modality: 'image' }),
      makeModel({ id: 'MiniMax-H3', displayName: 'MiniMax H3 Video', supportsTools: false, supportsVision: false, modality: 'video' }),
      makeModel({ id: 'speech-2.8-hd', displayName: 'MiniMax Speech 2.8 HD', supportsTools: false, supportsVision: false, modality: 'audio' }),
      makeModel({ id: 'music-3.0', displayName: 'MiniMax Music 3.0', supportsTools: false, supportsVision: false, modality: 'music' }),
    ] },
];
const sessions = [
  { ...makeSession('welcome', '探索 Lumen'), pinned: true },
  { ...makeSession('architecture', '前端架构梳理'), pinned: true },
  makeSession('weekly', '产品周报草稿'), makeSession('types', 'TypeScript 类型笔记', initialSettings, date(1)),
  makeSession('research', '用户访谈摘要', initialSettings, date(1)), makeSession('workflow', '自动化工作流', initialSettings, date(5)),
];
const examples: Record<string, [string, string]> = {
  welcome: ['工作台需要保留哪些设计约定？', '保留三栏布局、可见的上下文用量，以及独立的工具审批流程。'],
  architecture: ['帮我梳理前端项目的目录结构。', '建议让**页面负责组织、组件负责呈现、数据层负责通信**。\n\n- `pages/`：页面和布局\n- `components/`：可重复使用的界面\n- `lib/`：API、流式解析与格式化'],
  weekly: ['给我一个清晰的产品周报结构。', '周报可以分为**本周交付**、**观察到的问题**与**下周优先级**。'],
  types: ['用例子解释 TypeScript 的可辨识联合。', '用固定字面量区分结果：\n\n```typescript\ntype Result = { status: "ok"; data: string }\n  | { status: "error"; message: string };\n```'],
  research: ['如何从访谈记录中提炼主题？', '先按具体场景标注，再聚合同类阻力，最后区分直接引语和仍需验证的推断。'],
  workflow: ['如何拆分一个自动化任务？', '把流程写成「输入 → 验证 → 执行 → 记录」。'],
};
const block: ContextBlock = {
  id: 'demo-block', sessionId: 'welcome', ordinal: 1, level: 1, title: '工作台设计约定', startSeq: 1, endSeq: 2, sourceCount: 2,
  summary: '记录了工作台设计的目标、视觉方向和关键交互约定。重点保留三栏布局、上下文用量与审批模式。',
  tokenEstimate: 840, parentBlockId: null, active: true, origin: 'auto', createdAt: date(1), updatedAt: date(1),
};
export const demoUsage: Usage = {
  promptTokens: 4892, completionTokens: 586, cachedTokens: 3456, cacheWriteTokens: 88, reasoningTokens: 140,
  totalTokens: 5478, costUsd: .0024, ttftMs: 312, durationMs: 13730, tokensPerSec: 42.7,
};
const messages = Object.fromEntries(Object.entries(examples).map(([id, [question, answer]]) => {
  const stamp = sessions.find(s => s.id === id)?.updatedAt ?? date();
  const user = { ...makeMessage(id, 1, 'user', question), createdAt: stamp, updatedAt: stamp };
  const response = { ...makeMessage(id, 2, 'assistant', answer), createdAt: stamp, updatedAt: stamp };
  if (id === 'welcome') user.foldedBlockId = response.foldedBlockId = block.id;
  else { response.parts.unshift({ type: 'reasoning', text: '先识别问题的目标，再给出可执行且简明的答案。' }); response.usage = demoUsage; }
  return [id, [user, response]];
}));
export const builtinTools: ToolSpec[] = [
  { name: 'time_now', description: '返回当前时间与工作台时区。', readOnly: true, dangerous: false, source: { type: 'builtin' }, parameters: { type: 'object', properties: {} } },
  { name: 'demo_preview', description: '生成虚拟工作区目录预览；演示审批交互。', readOnly: false, dangerous: true, source: { type: 'builtin' }, parameters: { type: 'object', properties: { path: { type: 'string' } } } },
];
export function makePlugin(id: string, path: string, enabled: boolean): PluginInfo {
  return { id, name: id === 'hello' ? 'Hello 插件' : id, version: '0.1.0', path, enabled, kind: 'wasm',
    description: '浏览器内演示插件，不加载服务器文件。', author: null, permissions: {}, manifest: {}, status: enabled ? 'loaded' : 'disabled',
    lastError: null, installedAt: date(), updatedAt: date(), tools: [{ name: `${id}_greet`, description: '向指定名字打招呼', parameters: {
      type: 'object', properties: { name: { type: 'string' } }, required: ['name'],
    }, readOnly: true, dangerous: false, source: { type: 'plugin', pluginId: id, pluginName: id === 'hello' ? 'Hello 插件' : id } }] };
}
export const db = {
  sessions: restore('sessions', sessions),
  messages: restore<Record<string, Message[]>>('messages', messages),
  blocks: restore<Record<string, ContextBlock[]>>('blocks', { welcome: [block] }),
  providers: restore('providers', providers),
  personas: restore('personas', [
    { ...makePersona('persona_default', 'Lumen', '清晰、务实地回答问题。'), isDefault: true, isBuiltin: true },
    makePersona('persona_editor', '编辑顾问', '按读者、目标和结构提供编辑意见。'),
  ]),
  memory: restore('memory', [makeMemory('优先提供结构清晰、有示例的回答。'), makeMemory('当前工作台使用冷紫与青色作为强调色。', 'session', 'welcome')]),
  plugins: restore('plugins', [makePlugin('hello', 'plugins/hello', true)]),
  settings: restore('settings', initialSettings),
  pluginConfig: restore<Record<string, Record<string, unknown>>>('pluginConfig', {}),
};
