import { clone, date, db, demoUsage, makeId, makeMessage, persist } from './mock-data';
import type { ApprovalDecision, ApprovalInputDecision, ApprovalRequest, ApprovalResult, ChatBody, ChatEvent, CommittedFileDiff, ContentPart, ContextStatus, FileDiff, Message, Session, ToolLog, TurnFinished } from './types';

const active = new Map<string, AbortController>();
const waiting = new Map<string, { request: ApprovalRequest; settle: (decision: ApprovalDecision) => void }>();
const always = new Set<string>();
const logs = new Map<string, ToolLog[]>();

export const mockApprovals = () => [...waiting.values()].map(({ request }) => clone(request));
export function mockResolve(id: string, input: ApprovalInputDecision): ApprovalResult {
  const pending = waiting.get(id);
  if (!pending) throw new Error('找不到待处理的审批');
  const decision = input === 'allow' ? 'approve' : input;
  pending.settle(decision);
  return { ok: true, resolved: true, id, decision, note: null };
}
export function mockCancel(id: string) {
  const controller = active.get(id);
  controller?.abort();
  return { ok: true, cancelled: Boolean(controller) };
}
export const mockLogs = (sessionId: string) => clone(logs.get(sessionId) ?? []);

function pause(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const timer = setTimeout(() => { signal.removeEventListener('abort', stop); resolve(); }, ms);
    function stop() { clearTimeout(timer); reject(signal.reason); }
    signal.addEventListener('abort', stop, { once: true });
  });
}
function approval(request: ApprovalRequest, emit: (event: ChatEvent) => void, signal: AbortSignal): Promise<ApprovalDecision> {
  return new Promise<ApprovalDecision>((resolve, reject) => {
    signal.throwIfAborted();
    function cleanup() { waiting.delete(request.id); signal.removeEventListener('abort', interrupt); }
    function interrupt() { cleanup(); reject(signal.reason); }
    signal.addEventListener('abort', interrupt, { once: true });
    waiting.set(request.id, { request, settle: decision => { cleanup(); resolve(decision); } });
    emit({ type: 'approvalRequired', request });
  });
}
const demoPath = 'notes/weekly.md';
const demoContent = '# 本周工作记录\n\n- 状态：已完成审批流程验证\n- 交付：写文件前显示差异，批准后提交\n- 下周：补充回归用例\n';
function demoWriteDiff(): FileDiff {
  return {
    stageId: makeId('stage_'), path: demoPath, added: 2, removed: 1, baseHash: 'd482e7fed9b0184a', expiresAt: Date.now() + 30 * 60_000,
    diff: [`--- a/${demoPath}`, `+++ b/${demoPath}`, '@@ -1,4 +1,5 @@', ' # 本周工作记录', ' ', '- 状态：待验证审批流程', '+ 状态：已完成审批流程验证', '+ 交付：写文件前显示差异，批准后提交', ' - 下周：补充回归用例'].join('\n'),
  };
}
const normalizeParts = (parts: ChatBody['parts']): ContentPart[] => (parts ?? []).map(part => {
  if (part.type === 'image') return { ...part, name: part.name ?? null };
  if (part.type === 'file') return { ...part, size: part.size ?? 0, extracted_text: part.extracted_text ?? null };
  return { ...part };
});

export async function mockStream(session: Session, input: ChatBody, emit: (event: ChatEvent) => void, context: (id: string) => ContextStatus, external?: AbortSignal): Promise<TurnFinished> {
  const id = session.id;
  if (active.has(id)) throw new Error('会话正在生成');
  const controller = new AbortController();
  const signal = external ? AbortSignal.any([external, controller.signal]) : controller.signal;
  signal.throwIfAborted();
  const messages = db.messages[id] ??= [];
  let prompt = input.text?.trim() ?? '';
  let user: Message | null = null;
  let targetIndex = -1;
  if (input.messageId) {
    targetIndex = messages.findIndex(message => message.id === input.messageId && message.role === 'assistant');
    if (targetIndex < 0) throw new Error('找不到待重新生成的助手消息');
    prompt = messages.slice(0, targetIndex).reverse().find(message => message.role === 'user')?.parts.map(part => 'text' in part ? part.text : '').join(' ') ?? '';
  } else {
    const parts = normalizeParts(input.parts);
    if (!prompt && !parts.length) throw new Error('请输入消息或添加附件');
    user = makeMessage(id, (messages.at(-1)?.seq ?? 0) + 1, 'user', prompt);
    user.parts.push(...parts);
  }
  active.set(id, controller);
  const traceId = makeId('trace_');
  const providerId = input.providerId ?? session.providerId ?? 'mock';
  const modelId = input.modelId ?? session.modelId ?? 'lumen-mock';
  const assistant = makeMessage(id, (targetIndex >= 0 ? messages[targetIndex].seq : (user?.seq ?? 0) + 1), 'assistant');
  assistant.model = input.modelId ?? session.modelId;
  assistant.status = 'streaming';
  assistant.meta = { traceId };
  let started = false;
  let recordTrace: typeof import('./mock-cost').recordMockTrace | undefined;
  let response = assistant;
  let steps = 1;
  let status: TurnFinished['status'] = 'complete';
  let error: string | null = null;
  let interrupted = false;
  let usage: TurnFinished['usage'] = null;
  async function type(partType: 'text' | 'reasoning', text: string) {
    const part = { type: partType, text: '' };
    response.parts.push(part);
    for (const line of text.match(/[\s\S]{1,6}/gu) ?? []) {
      await pause(24, signal);
      part.text += line;
      emit({ type: partType === 'text' ? 'textDelta' : 'reasoningDelta', messageId: response.id, delta: line });
    }
  }
  try {
    recordTrace = (await import('./mock-cost')).recordMockTrace;
    recordTrace(id, traceId, 'queued');
    emit({ type: 'turnQueued', turnId: traceId, sessionId: id, position: 1 });
    // Record queue cancellation even when no assistant has been shown yet.
    await pause(180, signal);
    recordTrace(id, traceId, 'running');
    started = true;
    if (targetIndex >= 0) messages.splice(targetIndex);
    if (user) {
      messages.push(user);
      if (session.title === '新对话' && prompt) session.title = Array.from(prompt).slice(0, 22).join('');
    }
    messages.push(assistant);
    emit({ type: 'turnStarted', turnId: traceId, traceId, sessionId: id, userMessage: clone(user), assistantMessageId: assistant.id });
    if (user) emit({ type: 'messageCreated', message: clone(user) });
    emit({ type: 'messageCreated', message: clone(assistant) });
    emit({ type: 'routeChosen', turnId: traceId, step: 0, providerId, modelId, phase: 'initial', degraded: false, reason: '浏览器演示', candidates: [`${providerId}/${modelId}`] });
    if (/预算|budget/iu.test(prompt)) emit({ type: 'budgetNotice', turnId: traceId, scope: 'session', percent: 82, metric: 'tokens', used: 810, reserved: 10, limit: 1000, action: 'warn', message: '演示会话已达到预算预警水位。' });
    if (/重试|retry/iu.test(prompt)) {
      emit({ type: 'attemptFailed', turnId: traceId, step: 0, providerId, modelId, kind: 'rate_limit', message: '演示上游暂时繁忙。', retryable: true, switchable: false, retryInMs: 350, retryIndex: 1, delayMs: 350, reason: 'rate_limit', nextProviderId: null, nextModelId: null });
      await pause(350, signal);
    }
    await type('reasoning', '先识别当前任务的目标和限制，再给出可以马上使用的结构。');
    const useTool = /工具|审批|项目|文件|tool|现在几点|时间/i.test(prompt);
    const isWrite = /(?:写|编辑|修改).*文件|\bfs_(?:edit|write)\b/iu.test(prompt);
    let toolResult = '';
    if (useTool || isWrite) {
      const isTime = !isWrite && /现在几点|时间|time_now/iu.test(prompt);
      const name = isWrite ? 'fs_write' : isTime ? 'time_now' : 'demo_preview';
      const args = isWrite ? { path: demoPath, content: demoContent } : isTime ? {} : { path: '.' };
      const call = { id: makeId('call_'), name, arguments: JSON.stringify(args) };
      assistant.toolCalls = [call];
      emit({ type: 'toolCallDelta', messageId: assistant.id, index: 0, id: call.id, name, argumentsDelta: call.arguments });
      assistant.status = 'complete';
      emit({ type: 'messageUpdated', message: clone(assistant) });
      const persona = db.personas.find(item => item.id === (input.personaId ?? session.personaId));
      const mode = input.approvalMode && input.approvalMode !== 'auto' ? input.approvalMode : (persona?.approval ?? 'auto');
      const key = `${id}:${name}`;
      let approved = mode !== 'read_only' || isTime;
      const startedAt = date();
      const start = () => emit({ type: 'toolStarted', callId: call.id, name, arguments: JSON.parse(call.arguments) });
      const preview = isWrite && approved ? demoWriteDiff() : undefined;
      if (preview) start();
      if (mode === 'ask' && !isTime && !always.has(key)) {
        const request: ApprovalRequest = { id: makeId(), sessionId: id, callId: call.id, tool: name, arguments: JSON.parse(call.arguments),
          reason: preview ? '变更已暂存，批准后才会写入工作区。' : '在浏览器内生成虚拟工作区预览。', createdAt: date(), preview };
        const decision = await approval(request, emit, signal);
        approved = decision !== 'deny';
        if (decision === 'always_allow') always.add(key);
        emit({ type: 'approvalResolved', approvalId: request.id, decision });
      }
      if (approved) { if (!preview) start(); await pause(240, signal); }
      const conflict = !!preview && approved && /冲突/u.test(prompt);
      const isError = !approved || conflict;
      let display: CommittedFileDiff | undefined;
      if (preview && !isError) {
        const { stageId, path, added, removed, diff, baseHash } = preview;
        display = { kind: 'committed', stageId, path, added, removed, diff, baseHash };
      }
      toolResult = !approved ? '本轮未执行该工具。' : conflict ? `提交冲突：${demoPath} 已变更。` : display ? `已写入 ${display.path}（演示）。` : isTime ? `当前时间：${new Date().toLocaleString('zh-CN')}` : '演示工作区返回了 `README.md`、`src` 与 `docs`。';
      const tool = { ...makeMessage(id, assistant.seq + 1, 'tool', toolResult), name, toolCallId: call.id };
      messages.push(tool);
      emit({ type: 'messageCreated', message: clone(tool) });
      const durationMs = approved ? 240 : 0;
      emit({ type: 'toolFinished', callId: call.id, name, content: toolResult, isError, durationMs, truncated: false, display });
      logs.set(id, [{ id: makeId(), callId: call.id, name, args: JSON.parse(call.arguments), result: toolResult,
        isError, status: isError ? 'error' : 'ok', startedAt, finishedAt: date(), durationMs, display }, ...(logs.get(id) ?? [])]);
      response = { ...makeMessage(id, tool.seq + 1, 'assistant'), status: 'streaming', model: assistant.model, meta: { traceId } };
      messages.push(response);
      steps = 2;
      emit({ type: 'messageCreated', message: clone(response) });
    }
    const text = toolResult || (/代码|typescript/iu.test(prompt)
      ? '下面用 TypeScript 表达这个例子：\n\n```typescript\ntype Task = { title: string; done: boolean };\nconst pending = (tasks: Task[]) => tasks.filter(task => !task.done);\n```\n\n从一组最小输入开始验证。'
      : '可以，我们先把任务拆成一个清晰的起点。\n\n1. **明确结果**：写出最终需要交付什么。\n2. **整理输入**：只保留影响判断的信息。\n3. **小步验证**：先完成最小版本，再根据反馈细化。\n\n这是浏览器演示模式的流式回复。');
    if (/流中断|\bstream[-_ ]interrupted\b/iu.test(prompt)) {
      await type('text', Array.from(text).slice(0, 25).join(''));
      status = 'error';
      error = '演示流已中断，已保留部分输出。';
      interrupted = true;
    } else {
      await type('text', text);
      response.usage = usage = clone(demoUsage);
    }
  } catch (failure) {
    if (signal.aborted) status = 'canceled';
    else {
      status = 'error'; error = failure instanceof Error ? failure.message : '演示流发生错误';
      emit({ type: 'error', message: error, code: 'internal_error' });
    }
  } finally {
    active.delete(id);
    recordTrace?.(id, traceId, status);
    if (started) {
      response.status = status === 'canceled' ? 'cancelled' : status;
      response.error = error;
      response.updatedAt = date();
      response.tokenEstimate = response.parts.reduce((n, part) => n + ('text' in part ? part.text.length : 0), 0);
      session.updatedAt = response.updatedAt;
      persist('messages', db.messages);
      persist('sessions', db.sessions);
    }
  }
  const finished: TurnFinished = { type: 'turnFinished', traceId: recordTrace ? traceId : undefined, sessionId: id, messageId: started ? response.id : '', status, usage, error, steps: started ? steps : 0 };
  if (!started) { emit(finished); return finished; }
  emit({ type: 'messageUpdated', message: clone(response) });
  if (interrupted) emit({ type: 'streamInterrupted', turnId: traceId, messageId: response.id, step: steps - 1, reason: '演示上游中断', partial: true });
  if (usage) emit({ type: 'usage', messageId: response.id, usage });
  const details = context(id);
  emit({ type: 'contextUpdated', usedTokens: details.tokens.total, contextWindow: details.contextWindow, blocks: details.blocks.length });
  emit({ type: 'sessionUpdated', session: { ...clone(session), messageCount: messages.length, lastMessageAt: response.createdAt,
    lastMessagePreview: response.parts.find(part => part.type === 'text')?.text.slice(0, 120) ?? null } });
  emit(finished);
  return finished;
}
