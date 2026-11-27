import { clone, date, db, makeId, persist } from './mock-data';
import type { CompactInput, CompactResult, ContextBlock, ContextResult, ContextStatus, Session, SessionStats, StatsPoint, StatsReport } from './types';

export function requireSession(id: string): Session {
  const session = db.sessions.find(item => item.id === id);
  if (!session) throw new Error('找不到此会话');
  return session;
}
export const blockRef = (block: ContextBlock) => `b${block.ordinal}`;
export function context(id: string): ContextStatus {
  const session = requireSession(id);
  const messages = db.messages[id] ?? [];
  const visible = messages.filter(message => !message.foldedBlockId);
  const active = (db.blocks[id] ?? []).filter(block => block.active);
  const persona = db.personas.find(item => item.id === session.personaId);
  const system = 1184;
  const messageTokens = visible.reduce((n, message) => n + message.tokenEstimate, id === 'welcome' ? 2576 : 0);
  const blockTokens = active.reduce((n, block) => n + block.tokenEstimate, 0);
  const total = system + messageTokens + blockTokens;
  const model = db.providers.find(provider => provider.id === session.providerId)?.models.find(model => model.id === session.modelId);
  const contextWindow = model?.contextWindow ?? 32768;
  return { sessionId: id, contextWindow,
    tokens: { system, messages: messageTokens, blocks: blockTokens, total, percent: total / contextWindow * 100 },
    messages: { total: messages.length, visible: visible.length, folded: messages.length - visible.length },
    blocks: active.map(block => ({ ref: blockRef(block), level: block.level, startSeq: block.startSeq, endSeq: block.endSeq,
      summary: block.summary, tokens: block.tokenEstimate, createdAt: block.createdAt })),
    autoCompact: { enabled: persona?.autoCompact ?? true, threshold: db.settings.autoCompactThreshold, keepRecent: db.settings.compactKeepRecent },
    memory: { count: db.settings.memoryEnabled ? db.memory.filter(item => item.scope === 'global' || item.scopeRef === id).length : 0 },
  };
}
const textOf = (message: (typeof db.messages)[string][number]) => message.parts.map(part => 'text' in part ? part.text : part.name ?? '').join(' ');
export function compact(id: string, options: CompactInput): CompactResult {
  requireSession(id);
  const visible = (db.messages[id] ?? []).filter(message => !message.foldedBlockId);
  const end = Math.max(0, visible.length - (options.keepRecent ?? db.settings.compactKeepRecent));
  const originals = visible.slice(0, end);
  if (!originals.length) throw new Error('没有可折叠的消息；请减少保留条数');
  const blocks = db.blocks[id] ??= [];
  const summary = [options.focus ? `关注点：${options.focus}` : '## 会话摘要', ...originals.map(message => `- ${message.role}：${textOf(message).slice(0, 120)}`)].join('\n');
  const block: ContextBlock = { id: makeId(), sessionId: id, ordinal: Math.max(0, ...blocks.map(item => item.ordinal)) + 1, level: 1,
    title: options.focus || '会话摘要', summary, startSeq: originals[0].seq, endSeq: originals[originals.length - 1].seq,
    tokenEstimate: summary.length, sourceCount: originals.length, parentBlockId: null, active: true, origin: 'manual', createdAt: date(), updatedAt: date() };
  blocks.push(block);
  for (const message of originals) message.foldedBlockId = block.id;
  persist('blocks', db.blocks); persist('messages', db.messages);
  const { tokenEstimate: tokens, parentBlockId: _parent, updatedAt: _updated, ...fields } = block;
  return { block: { ...clone(fields), ref: blockRef(block), tokens }, context: context(id) };
}
export function decompress(id: string, ref: string) {
  requireSession(id);
  const block = (db.blocks[id] ?? []).find(item => item.id === ref || blockRef(item) === ref);
  if (!block) throw new Error('找不到摘要块');
  const restored = (db.messages[id] ?? []).filter(message => message.foldedBlockId === block.id);
  for (const message of restored) message.foldedBlockId = null;
  db.blocks[id] = db.blocks[id].filter(item => item !== block);
  persist('blocks', db.blocks); persist('messages', db.messages);
  return { blockRef: blockRef(block), restored: restored.length, context: context(id) };
}
export function searchContext(id: string, query: string): ContextResult {
  requireSession(id);
  const lower = query.trim().toLowerCase();
  if (!lower) return { query, count: 0, results: [] };
  const results: ContextResult['results'] = [];
  for (const block of db.blocks[id] ?? []) {
    if (`${blockRef(block)} ${block.summary}`.toLowerCase().includes(lower)) results.push({ type: 'block', ref: blockRef(block),
      seq: block.startSeq, endSeq: block.endSeq, sessionId: id, snippet: block.summary });
  }
  for (const message of db.messages[id] ?? []) {
    const snippet = textOf(message);
    if (snippet.toLowerCase().includes(lower)) results.push({ type: 'message', ref: `m${String(message.seq).padStart(5, '0')}`, seq: message.seq, sessionId: id, snippet });
  }
  return { query, count: results.length, results };
}
export function stats(days: number): StatsReport {
  const timeline: StatsPoint[] = Array.from({ length: days }, (_, index) => {
    const promptTokens = 2800 + ((index * 733 + index * index * 131) % 5800) + index * 120;
    return { date: date(days - 1 - index).slice(0, 10), promptTokens, cachedTokens: Math.round(promptTokens * .689),
      completionTokens: Math.round(promptTokens * .27), costUsd: promptTokens * .000003, requests: 2 + (index % 4) };
  });
  const totals = timeline.reduce((sum, point) => ({ requests: sum.requests + point.requests, promptTokens: sum.promptTokens + point.promptTokens,
    completionTokens: sum.completionTokens + point.completionTokens, cachedTokens: sum.cachedTokens + point.cachedTokens, costUsd: sum.costUsd + point.costUsd,
  }), { requests: 0, promptTokens: 0, completionTokens: 0, cachedTokens: 0, costUsd: 0 });
  return { ...totals, timeline, cacheWriteTokens: Math.round(totals.cachedTokens * .08), cacheHitRate: .689, avgTokensPerSec: 46.3,
    byModel: [{ providerId: 'prov_mock', modelId: 'lumen-mock', ...totals }] };
}
export function sessionStats(id: string, days: number): SessionStats {
  const current = context(id);
  const total: SessionStats = {
    sessionId: id, requests: 0, promptTokens: 0, cachedTokens: 0, cacheWriteTokens: 0, completionTokens: 0, reasoningTokens: 0,
    costUsd: 0, cacheHitRate: 0, avgTtftMs: 0, avgTokensPerSec: 0, contextTokens: current.tokens.total,
    contextWindow: current.contextWindow, contextUsage: current.tokens.percent / 100,
    timeline: Array.from({ length: days }, (_, index) => ({ date: date(days - 1 - index).slice(0, 10), promptTokens: 0, cachedTokens: 0, completionTokens: 0, costUsd: 0, requests: 0 })),
  };
  for (const message of db.messages[id] ?? []) {
    const usage = message.usage;
    if (!usage) continue;
    total.requests++; total.promptTokens += usage.promptTokens; total.cachedTokens += usage.cachedTokens; total.completionTokens += usage.completionTokens;
    total.cacheWriteTokens += usage.cacheWriteTokens; total.reasoningTokens += usage.reasoningTokens; total.costUsd += usage.costUsd;
    total.avgTokensPerSec += usage.tokensPerSec ?? 0; total.avgTtftMs += usage.ttftMs ?? 0;
    const point = total.timeline.find(row => row.date === message.createdAt.slice(0, 10));
    if (point) { point.requests++; point.promptTokens += usage.promptTokens; point.cachedTokens += usage.cachedTokens; point.completionTokens += usage.completionTokens; point.costUsd += usage.costUsd; }
  }
  if (total.promptTokens) total.cacheHitRate = total.cachedTokens / total.promptTokens;
  if (total.requests) { total.avgTokensPerSec /= total.requests; total.avgTtftMs /= total.requests; }
  return total;
}
