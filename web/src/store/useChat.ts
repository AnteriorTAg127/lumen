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

export function useChat(sessionId: string | undefined, onSession: (value: Session) => void, authRevision: number) {
  const [states, setStates] = useState<Record<string, ChatState>>({});
  const stateRef = useRef(states);
  const operations = useRef(new Map<string, Operation>());
  const mutations = useRef(new Set<string>());
  const reads = useRef(new Map<string, number>());
  const contextReads = useRef(new Map<string, number>());
  const mounted = useRef(true);
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);
  const ignoredApprovals = useRef(new Map<string, number>());
  const currentApprovals = useRef<ApprovalRequest[]>([]);
  const approvalsRead = useRef(0);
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
  const refreshApprovals = useCallback(async () => {
    const request = ++approvalsRead.current;
    try {
      const items = await api.approvals();
      if (request !== approvalsRead.current) return;
      const stamp = Date.now();
      for (const [id, expiry] of ignoredApprovals.current) if (stamp > expiry) ignoredApprovals.current.delete(id);
      updateApprovals(() => items.filter(item => !ignoredApprovals.current.has(item.id) && (Number.isNaN(Date.parse(item.createdAt)) || stamp - Date.parse(item.createdAt) <= 300_000)));
    } catch { /* Keep any request already surfaced by SSE. */ }
  }, [updateApprovals]);
  const hideApproval = useCallback((id: string) => {
    approvalsRead.current++;
    ignoredApprovals.current.set(id, Date.now() + 360_000);
    updateApprovals(items => items.filter(item => item.id !== id));
  }, [updateApprovals]);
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
    void refreshApprovals();
    const timer = setInterval(() => { if (!document.hidden || operations.current.size) void refreshApprovals(); }, 3_000);
    return () => clearInterval(timer);
  }, [authRevision, refreshApprovals]);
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
      void refreshApprovals();
    } catch (error) {
      if (operation) { operation.cancelSent = false; operation.cancelRequested = false; }
      apply(id, s => ({ ...s, stopping: false, failure: `停止请求未完成：${errorText(error)}` }));
    }
  }, [apply, refreshApprovals, reload]);

  const run = useCallback(async (id: string, body: ChatBody, regenerate = false) => {
    const current = stateRef.current[id];
    if (operations.current.has(id) || mutations.current.has(id) || current?.loading || current?.streaming || current?.recovering || current?.error) return false;
    const operation: Operation = { controller: new AbortController(), owners: new Set(), started: false, cancelRequested: false, cancelSent: false, terminal: false };
    operations.current.set(id, operation);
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
          approvalsRead.current++;
          updateApprovals(items => [...items.filter(item => item.id !== event.request.id), event.request]);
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
          void refreshApprovals();
        }
        operations.current.delete(id);
        apply(id, s => ({ ...s, ownTurn: false, queuePosition: undefined, streaming: knownRejection && !conflict ? false : s.streaming, stopping: s.recovering || s.streaming ? s.stopping : false }));
      }
    }
    return !knownRejection;
  }, [apply, cancel, hideApproval, onSession, refreshApprovals, refreshContext, refreshMessages, updateApprovals]);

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
  return { ...state, approvals, hideApproval, refreshApprovals, run, remove, reload, refreshMessages, setContext, stop: (id: string) => cancel(id, operations.current.get(id), true),
    isBusy: (id: string) => operations.current.has(id) || mutations.current.has(id) || !!stateRef.current[id]?.streaming || !!stateRef.current[id]?.recovering,
  };
}
export type ChatController = ReturnType<typeof useChat>;
