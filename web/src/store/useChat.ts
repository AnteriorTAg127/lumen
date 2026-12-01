import { useCallback, useEffect, useRef, useState } from 'react';
import { api, ApiError } from '../lib/api';
import type { ApprovalRequest, ChatBody, ChatEvent, ContextStatus, Json, Message, Session, ToolLog, Usage } from '../lib/types';

export type LiveTool = ToolLog & { ownerId: string; index: number; approvalId?: string; hasStarted?: boolean };
export type TurnDiagnostic = Extract<ChatEvent, { type: 'routeChosen' | 'attemptFailed' | 'budgetNotice' | 'routeChanged' | 'retryScheduled' | 'budgetWarning' | 'streamInterrupted' }>;
type TurnFinished = Extract<ChatEvent, { type: 'turnFinished' }>;
type ChatState = {
  messages: Message[]; tools: LiveTool[]; loading: boolean; streaming: boolean; ownTurn: boolean; recovering: boolean;
  stopping: boolean; error: string; failure: string; context?: ContextStatus; contextRevision: number;
  activeTraceId?: string; queuePosition?: number; traceRevision: number;
  traceByMessage: Record<string, string>; diagnostics: TurnDiagnostic[];
  usage?: Usage | null; lastStatus?: TurnFinished['status']; regenerateId?: string;
};
const empty: ChatState = { messages: [], tools: [], loading: false, streaming: false, ownTurn: false, recovering: false, stopping: false, error: '', failure: '', contextRevision: 0, traceRevision: 0, traceByMessage: {}, diagnostics: [] };
const pending = (m: Message) => m.status === 'pending' || m.status === 'streaming';
const bySeq = (a: Message, b: Message) => a.seq - b.seq;
const upsertMessage = (items: Message[], message: Message) => items.some(m => m.id === message.id) ? items.map(m => m.id === message.id ? message : m) : [...items, message].sort(bySeq);
export const errorText = (error: unknown) => error instanceof Error ? error.message : '操作失败，请重试';
function parseArguments(raw: string): Json { try { return JSON.parse(raw) as Json; } catch { return raw; } }
const now = () => new Date().toISOString();
const liveTool = (ownerId: string, index: number, callId: string, name: string, args: Json): LiveTool => ({
  id: `${ownerId}:${index}`, ownerId, index, callId, name, args, result: null,
  status: 'pending', isError: false, startedAt: now(), finishedAt: null, durationMs: null,
});
const putTool = (tools: LiveTool[], tool: LiveTool) => tools.some(t => t.id === tool.id) ? tools.map(t => t.id === tool.id ? tool : t) : [...tools, tool];
/** IDs can repeat across rounds or steps. Prefer a pending/running call in the current assistant step. */
function findTool(state: ChatState, callId: string, owners: Set<string>, name?: string) {
  return [...state.tools].reverse().find(t => owners.has(t.ownerId) && t.callId === callId && (!name || !t.name || t.name === name) && ['pending', 'running', 'approval'].includes(t.status));
}

export function foldChatEvent(state: ChatState, event: ChatEvent, owners: Set<string>): ChatState {
  switch (event.type) {
    case 'turnQueued': return { ...state, queuePosition: event.position, traceRevision: state.traceRevision + 1 };
    case 'turnStarted': {
      const traceId = event.traceId || undefined;
      if (event.assistantMessageId) owners.add(event.assistantMessageId);
      return { ...state, activeTraceId: traceId, queuePosition: undefined, traceRevision: state.traceRevision + 1,
        traceByMessage: event.assistantMessageId && traceId ? { ...state.traceByMessage, [event.assistantMessageId]: traceId } : state.traceByMessage,
        messages: event.userMessage ? upsertMessage(state.messages, event.userMessage) : state.messages, usage: undefined };
    }
    case 'routeChosen': case 'attemptFailed': case 'budgetNotice': case 'routeChanged':
    case 'retryScheduled': case 'budgetWarning': case 'streamInterrupted':
      return { ...state, diagnostics: [...state.diagnostics.slice(-19), event] };
    case 'messageCreated': case 'messageUpdated': {
      const { message } = event;
      if (message.role === 'assistant') owners.add(message.id);
      const tools = message.role === 'assistant' ? message.toolCalls.reduce((logs, call, index) => {
        const prior = logs.find(t => t.ownerId === message.id && t.index === index);
        const log = prior ?? liveTool(message.id, index, call.id, call.name, parseArguments(call.arguments));
        return putTool(logs, { ...log, callId: call.id || log.callId, name: call.name || log.name, args: call.arguments ? parseArguments(call.arguments) : log.args });
      }, state.tools) : state.tools;
      const traceByMessage = message.role === 'assistant' && state.activeTraceId && !state.traceByMessage[message.id]
        ? { ...state.traceByMessage, [message.id]: state.activeTraceId } : state.traceByMessage;
      return { ...state, tools, traceByMessage, messages: upsertMessage(state.messages, message) };
    }
    case 'textDelta': case 'reasoningDelta': return { ...state, messages: state.messages.map(message => {
      if (message.id !== event.messageId) return message;
      const type = event.type === 'textDelta' ? 'text' : 'reasoning';
      const parts = [...message.parts]; const last = parts.at(-1);
      if (last?.type === type) parts[parts.length - 1] = { type, text: last.text + event.delta };
      else parts.push({ type, text: event.delta });
      return { ...message, parts, status: 'streaming' };
    }) };
    case 'toolCallDelta': {
      const { messageId, index } = event;
      const prior = state.tools.find(t => t.ownerId === messageId && t.index === index);
      const previous = typeof prior?.args === 'string' ? prior.args : '';
      const next = prior ?? liveTool(messageId, index, event.id, event.name, '');
      return { ...state, tools: putTool(state.tools, { ...next, callId: event.id || next.callId, name: event.name || next.name, args: previous + event.argumentsDelta }) };
    }
    case 'approvalRequired': {
      const tool = findTool(state, event.request.callId, owners, event.request.tool);
      return tool ? { ...state, tools: putTool(state.tools, { ...tool, approvalId: event.request.id, status: 'approval', args: event.request.arguments }) } : state;
    }
    case 'approvalResolved': {
      const tool = state.tools.find(t => t.approvalId === event.approvalId && owners.has(t.ownerId) && t.status === 'approval');
      if (!tool) return state;
      return { ...state, tools: putTool(state.tools, { ...tool, approvalId: undefined, status: event.decision !== 'deny' && tool.hasStarted ? 'running' : 'pending' }) };
    }
    case 'toolStarted': case 'toolFinished': {
      const ownerId = [...owners].at(-1);
      if (!ownerId) return state;
      const prior = findTool(state, event.callId, owners, event.name);
      const nextIndex = Math.max(-1, ...state.tools.filter(t => t.ownerId === ownerId).map(t => t.index)) + 1;
      const tool = prior ?? liveTool(ownerId, nextIndex, event.callId, event.name, null);
      const started = event.type === 'toolStarted';
      const updated: LiveTool = started ? { ...tool, hasStarted: true, status: tool.approvalId ? 'approval' : 'running', args: event.arguments, startedAt: now() } : {
        ...tool, callId: event.callId, name: event.name, status: event.isError ? 'error' : 'complete', isError: event.isError,
        result: event.content, display: event.display, finishedAt: now(), durationMs: event.durationMs,
      };
      return { ...state, tools: putTool(state.tools, updated) };
    }
    case 'usage': return { ...state, messages: state.messages.map(m => m.id === event.messageId ? { ...m, usage: event.usage } : m) };
    case 'contextUpdated': case 'blockCreated': return { ...state, contextRevision: state.contextRevision + 1 };
    case 'turnFinished': {
      const traceId = event.traceId || state.activeTraceId;
      const messageId = event.messageId || [...owners].at(-1);
      return { ...state, activeTraceId: traceId, queuePosition: undefined, traceRevision: state.traceRevision + 1,
        traceByMessage: traceId && messageId ? { ...state.traceByMessage, [messageId]: traceId } : state.traceByMessage,
        usage: event.usage, lastStatus: event.status,
        failure: event.error ?? (event.status === 'error' ? state.failure || '生成未完成' : ''),
        regenerateId: messageId,
      };
    }
    case 'error': return { ...state, failure: event.message };
    default: return state;
  }
}

type Operation = { controller: AbortController; owners: Set<string>; started: boolean; cancelRequested: boolean; cancelSent: boolean; terminal: boolean };

/**
 * 审批同步模式：
 * - `stream`：有回合 SSE 通道开着，新增/移除/字段都由事件推送，轮询只是补 id 的兜底；
 * - `poll`：没有事件通道了（回合已结束或别处发起的审批），只剩 10 秒一次的 id 兜底；
 * - `idle`：本地没有待确认、也没有事件通道，不轮询。
 */
export type ApprovalsSync = 'stream' | 'poll' | 'idle';

/** 轮询兜底间隔。SSE 已经是「新增/内容」唯一来源，10 秒只为对一遍 id。 */
const APPROVAL_POLL_MS = 10_000;

/** 超过这个时长的待确认视为过期（后端 TTL 600 秒，读侧留一半余量防陈旧快照）。 */
const APPROVAL_MAX_AGE_MS = 300_000;

/**
 * 合并同 id 的审批：本地那条（通常来自 SSE，字段最全）优先，`incoming` 只补本地缺的字段。
 * 只补缺不覆盖，所以轮询回来的一份「少了 `preview`」的快照不会把 diff 降级成裸 JSON；
 * 反过来 SSE 少了 `preview`，下一轮轮询会把 `preview`/`arguments` 填进来。
 * 没有可填的字段时返回原对象，保持引用不变——正在输入的确认框不会被每秒重建。
 */
function fillApprovalGaps(local: ApprovalRequest, incoming: ApprovalRequest): ApprovalRequest {
  const merged: Record<string, unknown> = { ...local };
  let changed = false;
  for (const key of Object.keys(incoming) as (keyof ApprovalRequest)[]) {
    if (incoming[key] === undefined || incoming[key] === null) continue;
    if (merged[key] !== undefined && merged[key] !== null) continue;
    merged[key] = incoming[key];
    changed = true;
  }
  return changed ? (merged as unknown as ApprovalRequest) : local;
}

export function useChat(sessionId: string | undefined, onSession: (value: Session) => void, authRevision: number) {
  const [states, setStates] = useState<Record<string, ChatState>>({});
  const stateRef = useRef(states);
  const operations = useRef(new Map<string, Operation>());
  const mutations = useRef(new Set<string>());
  const reads = useRef(new Map<string, number>());
  const contextReads = useRef(new Map<string, number>());
  const mounted = useRef(true);
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);
  const [openStreams, setOpenStreams] = useState(0);
  const streamCount = useRef(0);
  const ignoredApprovals = useRef(new Map<string, number>());
  const currentApprovals = useRef<ApprovalRequest[]>([]);
  const approvalsPoll = useRef(0);
  const apply = useCallback((id: string, next: (state: ChatState) => ChatState) => {
    if (!mounted.current) return;
    const current = stateRef.current;
    const value = next(current[id] ?? empty);
    if (value !== current[id]) { const merged = { ...current, [id]: value }; stateRef.current = merged; setStates(merged); }
  }, []);
  const updateApprovals = useCallback((update: (items: ApprovalRequest[]) => ApprovalRequest[]) => {
    if (!mounted.current) return;
    currentApprovals.current = update(currentApprovals.current);
    setApprovals(currentApprovals.current);
  }, []);
  /**
   * 轮询兜底：只对一遍 id。
   *
   * 1. 本地有、服务端没有 → 清掉（已裁决 / 过期 / 在别处撤销）；
   * 2. 服务端有、本地没有 → 用这次拿到的完整 request 补进来；
   * 3. 两边都有 → 保留本地那份（SSE 推的），只补它缺的字段。
   *
   * 拉取途中才由 SSE 推进来的新条目不在 `known` 里，快照没看见它们也不能删。
   */
  const syncApprovals = useCallback(async () => {
    const ticket = ++approvalsPoll.current;
    const known = new Set(currentApprovals.current.map(item => item.id));
    let items: ApprovalRequest[];
    try { items = await api.approvals(); }
    catch { return; }  // 断流/后端忙：SSE 已经给了什么就留什么，别把本地清空。
    if (ticket !== approvalsPoll.current) return;  // 只认最新一次拉取，旧快照不许回滚
    const stamp = Date.now();
    for (const [id, expiry] of ignoredApprovals.current) if (stamp > expiry) ignoredApprovals.current.delete(id);
    const inbox = new Map<string, ApprovalRequest>();
    for (const item of items) {
      if (ignoredApprovals.current.has(item.id)) continue;
      const created = Date.parse(item.createdAt);
      if (!Number.isNaN(created) && stamp - created > APPROVAL_MAX_AGE_MS) continue;
      inbox.set(item.id, item);
    }
    updateApprovals(current => {
      const next: ApprovalRequest[] = [];
      let changed = false;
      for (const local of current) {
        const remote = inbox.get(local.id);
        if (!remote) {
          // 拉取前就在本地的旧条目：服务端确实没有它了，清掉。
          if (known.has(local.id)) { changed = true; continue; }
          // 快照发出之后才推来的：快照不算数，留着。
          next.push(local);
          continue;
        }
        inbox.delete(local.id);
        const merged = fillApprovalGaps(local, remote);
        if (merged !== local) changed = true;
        next.push(merged);
      }
      for (const remote of inbox.values()) { next.push(remote); changed = true; }
      return changed || next.length !== current.length ? next : current;
    });
  }, [updateApprovals]);
  const hideApproval = useCallback((id: string) => {
    // 墓碑：隐藏后 6 分钟内的轮询结果不许把它再补回来（裁决 POST 与收件箱之间有时间差）。
    ignoredApprovals.current.set(id, Date.now() + 360_000);
    updateApprovals(items => items.filter(item => item.id !== id));
  }, [updateApprovals]);
  /** 打开/关闭一路回合 SSE 时记一笔，`approvalsSync` 与「要不要轮询」都看它。 */
  const markStream = useCallback((delta: number) => {
    streamCount.current = Math.max(0, streamCount.current + delta);
    if (mounted.current) setOpenStreams(streamCount.current);
  }, []);
  const refreshContext = useCallback(async (id: string) => {
    const version = (contextReads.current.get(id) ?? 0) + 1;
    contextReads.current.set(id, version);
    try { const context = await api.context(id); if (contextReads.current.get(id) === version) apply(id, state => ({ ...state, context })); }
    catch { /* Inspector can independently retry. */ }
  }, [apply]);
  const refreshMessages = useCallback(async (id: string) => {
    const version = (reads.current.get(id) ?? 0) + 1;
    reads.current.set(id, version);
    const messages = (await api.messages(id, false)).sort(bySeq);
    const serverBusy = messages.some(pending);
    if (reads.current.get(id) === version) apply(id, state => {
      // Do not replace current deltas with a lagging GET snapshot during a readable stream.
      if (operations.current.has(id) && !operations.current.get(id)?.terminal) return state;
      return { ...state, messages, usage: state.usage === undefined ? [...messages].reverse().find(m => m.usage)?.usage : state.usage,
        streaming: serverBusy, recovering: serverBusy && state.recovering, stopping: serverBusy && state.stopping, error: '', loading: false };
    });
    return serverBusy;
  }, [apply]);
  const reload = useCallback(async (id: string, foreground = true) => {
    if (foreground) apply(id, state => ({ ...state, loading: !state.messages.length, error: '' }));
    void refreshContext(id);
    try { await refreshMessages(id); }
    catch (error) { apply(id, state => ({ ...state, loading: false, error: errorText(error) })); }
  }, [apply, refreshContext, refreshMessages]);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; operations.current.forEach(op => op.controller.abort()); operations.current.clear(); };
  }, []);
  useEffect(() => {
    // 进页面先核一次 id：刷新后把还在等确认的那几条恢复出来（这是唯一允许「整表拉」的时刻）。
    void syncApprovals();
    const timer = setInterval(() => {
      // 没有待确认、也没有开着的回合流 = 没人可能在等确认：不发请求。
      // 回合流开着时保留这 10 秒一跳，专门补 SSE 丢事件的 id（否则丢了就再也补不回来）。
      if (!currentApprovals.current.length && !streamCount.current) return;
      if (document.hidden && !streamCount.current) return;
      void syncApprovals();
    }, APPROVAL_POLL_MS);
    return () => clearInterval(timer);
  }, [authRevision, syncApprovals]);
  useEffect(() => {
    if (!sessionId) return;
    void reload(sessionId);
  }, [sessionId, authRevision, reload]);
  useEffect(() => {
    if (!sessionId) return;
    const timer = setInterval(() => {
      if (operations.current.has(sessionId) || mutations.current.has(sessionId)) return;
      if (stateRef.current[sessionId]?.streaming || stateRef.current[sessionId]?.recovering) void reload(sessionId, false);
    }, 2_000);
    return () => clearInterval(timer);
  }, [sessionId, reload]);

  const cancel = useCallback(async (id: string, operation?: Operation, waitForStart = false) => {
    if (operation) {
      operation.cancelRequested = true;
      if (operation.cancelSent || operation.terminal) return;
    } else if (stateRef.current[id]?.stopping) return;
    apply(id, s => ({ ...s, stopping: true }));
    if (operation && waitForStart && !operation.started) return;
    if (operation) operation.cancelSent = true;
    try {
      const result = await api.cancel(id);
      if (!operation && !result.cancelled) void reload(id, false);
      void syncApprovals();
    } catch (error) {
      if (operation) { operation.cancelSent = false; operation.cancelRequested = false; }
      apply(id, s => ({ ...s, stopping: false, failure: `停止请求未完成：${errorText(error)}` }));
    }
  }, [apply, syncApprovals, reload]);

  const run = useCallback(async (id: string, body: ChatBody, regenerate = false) => {
    const current = stateRef.current[id];
    if (operations.current.has(id) || mutations.current.has(id) || current?.loading || current?.streaming || current?.recovering || current?.error) return false;
    const operation: Operation = { controller: new AbortController(), owners: new Set(), started: false, cancelRequested: false, cancelSent: false, terminal: false };
    operations.current.set(id, operation);
    // 这一路 SSE 就是从此刻起「审批新增/内容」的来源。
    markStream(1);
    apply(id, s => ({ ...s, ownTurn: true, streaming: true, stopping: false, failure: '', regenerateId: undefined, lastStatus: undefined, activeTraceId: undefined, queuePosition: undefined, diagnostics: [] }));
    let watchdog: ReturnType<typeof setTimeout>;
    const watch = () => { clearTimeout(watchdog); watchdog = setTimeout(() => operation.controller.abort('stream timeout'), 90_000); };
    watch();
    let knownRejection = false;
    let conflict = false;
    const regenerateSeq = regenerate ? current?.messages.find(message => message.id === body.messageId)?.seq : undefined;
    try {
      const submit = regenerate ? api.regenerate : api.send;
      await submit(id, body, event => {
        watch();
        if (event.type === 'turnQueued') operation.started = true;
        if (event.type === 'turnStarted') { operation.started = true; if (event.assistantMessageId) operation.owners.add(event.assistantMessageId); }
        if ((event.type === 'messageCreated' || event.type === 'messageUpdated') && event.message.role === 'assistant') operation.owners.add(event.message.id);
        if (event.type === 'turnFinished') operation.terminal = true;
        // Membership is captured synchronously here; a later render must not observe a subsequent step.
        const owners = new Set(operation.owners);
        if (event.type === 'sessionUpdated') onSession(event.session);
        if (event.type === 'approvalRequired') {
          // 事件是新增/内容的来源：同 id 已经在本地就只补缺字段，绝不用新的一份顶掉第一次的完整 request。
          const request = event.request;
          updateApprovals(items => items.some(item => item.id === request.id)
            ? items.map(item => (item.id === request.id ? fillApprovalGaps(item, request) : item))
            : [...items, request]);
        }
        if (event.type === 'approvalResolved') hideApproval(event.approvalId);
        if (event.type === 'contextUpdated' || event.type === 'blockCreated') void refreshContext(id);
        apply(id, s => {
          if (event.type !== 'turnStarted' || regenerateSeq === undefined) return foldChatEvent(s, event, owners);
          const messages = s.messages.filter(message => message.seq < regenerateSeq);
          const retained = new Set(messages.map(message => message.id));
          return foldChatEvent({ ...s, messages, tools: s.tools.filter(tool => retained.has(tool.ownerId)), traceByMessage: Object.fromEntries(Object.entries(s.traceByMessage).filter(([messageId]) => retained.has(messageId))) }, event, owners);
        });
        if (operation.started && operation.cancelRequested && !operation.cancelSent && !operation.terminal) void cancel(id, operation);
      }, operation.controller.signal);
    } catch (error) {
      if (!mounted.current) return true;
      // HTTP client rejection is definite; network loss or invalid/truncated SSE may already be persisted.
      knownRejection = error instanceof ApiError && error.status >= 400 && error.status < 500;
      conflict = error instanceof ApiError && error.status === 409;
      apply(id, s => ({ ...s, failure: knownRejection ? errorText(error) : '流式连接已中断，正在重新读取会话记录。',
        recovering: !knownRejection || conflict, regenerateId: regenerate && knownRejection ? body.messageId ?? undefined : undefined,
      }));
    } finally {
      clearTimeout(watchdog!);
      markStream(-1);
      if (mounted.current) {
        if (operation.terminal) {
          for (const claim of currentApprovals.current) if (claim.sessionId === id) hideApproval(claim.id);
        }
        // Keep the lock while reconciling so Enter cannot submit a second POST before the GET settles.
        operation.terminal = true;
        if (!knownRejection || conflict) {
          try {
            if (!conflict && stateRef.current[id]?.recovering) await new Promise(resolve => setTimeout(resolve, 250));
            const serverBusy = await refreshMessages(id);
            if (!serverBusy && stateRef.current[id]?.recovering) apply(id, s => ({ ...s, recovering: false, failure: conflict ? s.failure : '流式连接已中断，已重新读取会话记录。' }));
          } catch (error) { apply(id, s => ({ ...s, recovering: true, error: errorText(error) })); }
          void refreshContext(id);
          void api.session(id).then(onSession).catch(() => undefined);
          void syncApprovals();
        }
        operations.current.delete(id);
        apply(id, s => ({ ...s, ownTurn: false, queuePosition: undefined, streaming: knownRejection && !conflict ? false : s.streaming, stopping: s.recovering || s.streaming ? s.stopping : false }));
      }
    }
    return !knownRejection;
  }, [apply, cancel, hideApproval, markStream, onSession, syncApprovals, refreshContext, refreshMessages, updateApprovals]);

  const remove = useCallback(async (id: string, messageId: string) => {
    if (operations.current.has(id) || mutations.current.has(id) || stateRef.current[id]?.streaming || stateRef.current[id]?.recovering) return;
    mutations.current.add(id);
    try {
      const result = await api.deleteMessage(id, messageId);
      apply(id, s => {
        const ids = new Set(s.messages.filter(m => m.seq < result.fromSeq).map(m => m.id));
        return { ...s, messages: s.messages.filter(m => ids.has(m.id)), tools: s.tools.filter(t => ids.has(t.ownerId)), traceByMessage: Object.fromEntries(Object.entries(s.traceByMessage).filter(([messageId]) => ids.has(messageId))), usage: undefined, failure: '', regenerateId: undefined };
      });
      await reload(id, false);
      void api.session(id).then(onSession).catch(() => undefined);
    } finally { mutations.current.delete(id); }
  }, [apply, onSession, reload]);
  const setContext = (id: string, context: ContextStatus) => {
    contextReads.current.set(id, (contextReads.current.get(id) ?? 0) + 1);
    apply(id, s => ({ ...s, context }));
  };
  const state = (sessionId && states[sessionId]) || (sessionId ? { ...empty, loading: true } : empty);
  // 派生而不是另存一份 state：通道开着就是事件驱动，只剩本地待确认就是轮询兜底，都没有就是空闲。
  const approvalsSync: ApprovalsSync = openStreams > 0 ? 'stream' : approvals.length ? 'poll' : 'idle';
  return { ...state, approvals, approvalsSync, hideApproval, syncApprovals,
    // 旧名字留着（App 的 onResolved、停止流程都按它调用），语义已经是「对一遍 id」而不是整表替换。
    refreshApprovals: syncApprovals, run, remove, reload, refreshMessages, setContext, stop: (id: string) => cancel(id, operations.current.get(id), true),
    isBusy: (id: string) => operations.current.has(id) || mutations.current.has(id) || !!stateRef.current[id]?.streaming || !!stateRef.current[id]?.recovering,
  };
}
export type ChatController = ReturnType<typeof useChat>;
