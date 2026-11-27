import { ArrowDown, ArrowUp, ChevronDown, CircleAlert, FileText, Layers3, LockKeyhole, PanelRight, Paperclip, RotateCcw, Shield, Square, X } from 'lucide-react';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Inspector } from '../components/Inspector';
import { MessageView, type MessageTool } from '../components/MessageView';
import { Modal } from '../components/Modal';
import { Welcome } from '../components/Welcome';
import { api } from '../lib/api';
import type { AppSettings, ApprovalMode, ChatBody, ContentPartInput, Message, ModelRow, Persona, Session } from '../lib/types';
import { errorText, type ChatController, type LiveTool, type TurnDiagnostic } from '../store/useChat';

const modes: { id: ApprovalMode; name: string }[] = [{ id: 'auto', name: '自动' }, { id: 'ask', name: '询问审批' }, { id: 'read_only', name: '只读' }];
const inlineImage = /^image\/(?:png|jpeg|gif|webp)$/i;
const inlineLimit = 1_150_000;
const modeOf = (): ApprovalMode => { const saved = localStorage.getItem('lumen_approval_mode'); return modes.find(m => m.id === saved)?.id ?? 'auto'; };
export const modelKey = (providerId: string, modelId: string) => JSON.stringify([providerId, modelId]);
const toDataUri = (file: File) => new Promise<string>((resolve, reject) => {
  const reader = new FileReader(); reader.onerror = () => reject(new Error(`读取失败：${file.name}`));
  reader.onload = () => resolve(String(reader.result)); reader.readAsDataURL(file);
});
export function saveDownload(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a'); link.href = url; link.download = name.replace(/[\\/:*?"<>|]/g, '_');
  document.body.append(link); link.click(); link.remove(); setTimeout(() => URL.revokeObjectURL(url), 1500);
}
function associate(messages: Message[], liveTools: LiveTool[]) {
  const owned = new Map<string, MessageTool[]>();
  const represented = new Map<number, number>();
  const liveByOwner = new Map<string, LiveTool[]>();
  for (const log of liveTools) { const list = liveByOwner.get(log.ownerId) ?? []; list.push(log); liveByOwner.set(log.ownerId, list); }
  let current: Message | undefined;
  for (const m of messages) {
    if (m.role === 'user') current = undefined;
    if (m.role === 'assistant') {
      current = m;
      const live = liveByOwner.get(m.id) ?? [];
      const tools: MessageTool[] = m.toolCalls.map((call, index) => ({ call, live: live.find(item => item.index === index) }));
      for (const item of live) if (item.index >= m.toolCalls.length) tools.push({ call: { id: item.callId, name: item.name, arguments: '' }, live: item });
      owned.set(m.id, tools);
    }
    if (m.role === 'tool' && m.toolCallId && current && current.foldedBlockId === m.foldedBlockId) {
      const tool = owned.get(current.id)?.find(t => !t.output && ((t.call.id || t.live?.callId) === m.toolCallId) && (!m.name || m.name === t.call.name || m.name === t.live?.name));
      if (tool) { tool.output = m; represented.set(m.seq, current.seq); }
    }
  }
  return { owned, represented };
}

function diagnosticText(event: TurnDiagnostic): string {
  switch (event.type) {
    case 'routeChosen': return `${event.degraded ? '降级' : event.fromProviderId ? '换路' : '选路'}：${event.providerId} / ${event.modelId} · ${event.reason}`;
    case 'routeChanged': return `${event.degraded ? '降级' : '换路'}：${event.to.providerId} / ${event.to.modelId} · ${event.reason}`;
    case 'attemptFailed': {
      const delay = event.delayMs ?? event.retryInMs;
      const next = delay != null ? `；${delay} ms 后重试` : event.nextProviderId ? `；切换到 ${event.nextProviderId}${event.nextModelId ? ` / ${event.nextModelId}` : ''}` : '';
      return `${event.providerId} / ${event.modelId}：${event.message}${next}`;
    }
    case 'retryScheduled': return `第 ${event.retryIndex} 次重试，${event.delayMs} ms 后 · ${event.providerId} · ${event.reason}`;
    case 'budgetNotice': return `${event.message}（${budgetScope(event.scope)} · ${event.percent.toFixed(1)}%）`;
    case 'budgetWarning': return event.limit > 0 ? `${budgetScope(event.scope)}预算已用 ${Math.round(100 * event.used / event.limit)}%（含预留 ${Math.round(100 * (event.used + event.reserved) / event.limit)}%） · ${event.action}` : `${budgetScope(event.scope)}预算已达上限 · ${event.action}`;
    case 'streamInterrupted': return `${event.partial ? '流已中断，已保留部分输出' : '流已中断'} · ${event.reason}`;
  }
}
const budgetScope = (scope: string) => ({ day: '日', month: '月', session: '会话' })[scope as 'day' | 'month' | 'session'] ?? scope;
const persistedTrace = (message: Message) => message.meta && typeof message.meta === 'object' && !Array.isArray(message.meta) && typeof message.meta.traceId === 'string' ? message.meta.traceId || undefined : undefined;

type Props = {
  session?: Session; chat: ChatController; right: boolean; onRight: (open: boolean) => void; models: ModelRow[]; personas: Persona[]; settings?: AppSettings;
  configurationError: string; onRetryConfiguration: () => void; onSession: (session: Session) => void;
  onCreate: (draft?: ChatBody) => Promise<void>; creating: boolean; approvalOpen: boolean;
  loading: boolean; initialError: string; onRetry: () => void; focusSeq?: number; onConsumeFocus: () => void;
};
export function ChatPage({ session, chat, right, onRight, models, personas, settings, configurationError, onRetryConfiguration, onSession, onCreate, creating, approvalOpen, loading, initialError, onRetry, focusSeq, onConsumeFocus }: Props) {
  const id = session?.id;
  const [text, setText] = useState('');
  const [attachments, setAttachments] = useState<ContentPartInput[]>([]);
  const [modelOverride, setModelOverride] = useState('');
  const [personaOverride, setPersonaOverride] = useState('');
  const [mode, setMode] = useState<ApprovalMode>(modeOf);
  const [error, setError] = useState('');
  const [requestedTrace, setRequestedTrace] = useState<{ id: string; sessionId?: string }>();
  const traceSelection = requestedTrace?.sessionId === id ? requestedTrace : undefined;
  const selectTrace = useCallback((traceId: string | undefined) => {
    setRequestedTrace(traceId ? { id: traceId, sessionId: id } : undefined);
    if (traceId) onRight(true);
  }, [id, onRight]);
  const [readingFiles, setReadingFiles] = useState(false);
  const [scrolledUp, setScrolledUp] = useState(false);
  const [confirm, setConfirm] = useState<{ message: Message; action: 'remove' | 'regenerate' }>();
  const [removing, setRemoving] = useState(false);
  const busy = useRef(false);
  const writingSelection = useRef(false);
  const reading = useRef(false);
  const area = useRef<HTMLTextAreaElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const flow = useRef<HTMLDivElement>(null);
  const autoScroll = useRef(true);
  const lastFocused = useRef<number>();
  const { owned, represented } = useMemo(() => associate(chat.messages, chat.tools), [chat.messages, chat.tools]);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.repeat || approvalOpen || confirm) return;
      if (id && chat.streaming && !chat.stopping) { event.preventDefault(); void chat.stop(id); }
      else if (window.matchMedia('(max-width: 1120px)').matches) onRight(false);
    };
    window.addEventListener('keydown', onKey); return () => window.removeEventListener('keydown', onKey);
  }, [approvalOpen, chat.streaming, chat.stopping, chat.stop, confirm, id, onRight]);
  useLayoutEffect(() => { if (area.current) { area.current.style.height = 'auto'; area.current.style.height = `${Math.min(area.current.scrollHeight, 200)}px`; } }, [text]);
  useLayoutEffect(() => { if (autoScroll.current && flow.current) flow.current.scrollTop = flow.current.scrollHeight; }, [chat.messages, chat.failure, chat.tools, chat.queuePosition, chat.diagnostics]);
  const jump = useCallback((seq: number) => {
    const message = chat.messages.find(m => m.seq === seq);
    const target = flow.current?.querySelector<HTMLElement>(`#message-${represented.get(seq) ?? seq}`)
      ?? (message?.foldedBlockId ? [...(flow.current?.querySelectorAll<HTMLElement>('[data-folded-id]') ?? [])].find(el => el.dataset.foldedId === message.foldedBlockId) : undefined);
    if (!target) return false;
    autoScroll.current = false;
    target.scrollIntoView({ block: 'center' }); target.focus({ preventScroll: true });
    return true;
  }, [represented, chat.messages]);
  useEffect(() => {
    if (focusSeq === undefined) { lastFocused.current = undefined; return; }
    if (lastFocused.current === focusSeq || chat.loading) return;
    if (jump(focusSeq)) { lastFocused.current = focusSeq; onConsumeFocus(); }
  }, [focusSeq, chat.loading, jump, onConsumeFocus]);
  const personaId = personaOverride || session?.personaId || settings?.defaultPersonaId || personas.find(p => p.isDefault)?.id || '';
  const persona = personas.find(p => p.id === personaId);
  const available = models.filter(m => m.enabled);
  const configuredProvider = session?.providerId || persona?.providerId || settings?.defaultProviderId;
  const configuredModel = session?.modelId || persona?.modelId || settings?.defaultModelId;
  const selected = available.find(m => modelKey(m.providerId, m.spec.id) === modelOverride)
    ?? available.find(m => m.providerId === configuredProvider && m.spec.id === configuredModel)
    ?? available.find(m => m.providerId === configuredProvider) ?? available[0];
  const archived = session?.status === 'archived';
  const pending = loading || chat.loading || chat.streaming || chat.recovering || chat.ownTurn || creating || removing;
  const blocked = pending || !!(chat.error || initialError) || archived;
  const persist = async (input: { providerId?: string; modelId?: string; personaId?: string }) => {
    if (!id) return;
    writingSelection.current = true;
    try { onSession(await api.updateSession(id, input)); }
    catch (cause) { setModelOverride(''); setPersonaOverride(''); setError(errorText(cause)); }
    finally { writingSelection.current = false; }
  };
  const options = (): ChatBody => ({ providerId: selected?.providerId, modelId: selected?.spec.id, personaId: personaId || undefined, approvalMode: mode });
  const send = async () => {
    if (busy.current || blocked || reading.current || !(text.trim() || attachments.length)) return;
    busy.current = true;
    setError(''); autoScroll.current = true; setScrolledUp(false);
    const originalText = text;
    const originalParts = attachments;
    const input: ChatBody = { ...options(), text: text.trim(), parts: attachments };
    setText(''); setAttachments([]);
    const restore = () => {
      setText(current => current ? `${originalText}${originalText ? '\n\n' : ''}${current}` : originalText);
      setAttachments(current => [...originalParts, ...current]);
    };
    try {
      const accepted = id ? await chat.run(id, input) : (await onCreate(input), true);
      if (!accepted) restore();
    } catch (cause) { restore(); setError(errorText(cause)); }
    finally { busy.current = false; }
  };
  const regenerate = (message: Message) => {
    if (blocked || !id) return;
    if (chat.messages.some(m => m.seq > message.seq && m.role === 'user')) setConfirm({ message, action: 'regenerate' });
    else { autoScroll.current = true; void chat.run(id, { ...options(), messageId: message.id }, true); }
  };
  const confirmAction = async () => {
    if (!confirm || !id || blocked || busy.current) return;
    const { message, action } = confirm;
    if (action === 'regenerate') { setConfirm(undefined); autoScroll.current = true; void chat.run(id, { ...options(), messageId: message.id }, true); return; }
    busy.current = true; setRemoving(true);
    try { await chat.remove(id, message.id); setConfirm(undefined); }
    catch (cause) { setError(errorText(cause)); }
    finally { setRemoving(false); busy.current = false; }
  };
  const attach = async (files: File[]) => {
    if (reading.current || blocked) return;
    reading.current = true; setReadingFiles(true); setError('');
    let budget = inlineLimit - attachments.reduce((sum, part) => sum + (part.type === 'image' ? part.data.length : 0), 0);
    const parts: ContentPartInput[] = []; const failures: string[] = [];
    try {
      for (const file of files) {
        try {
          if (!file.size) throw new Error(`${file.name} 是空文件`);
          if (file.size > 64 * 1024 * 1024) throw new Error(`${file.name} 超过 64 MiB`);
          if (inlineImage.test(file.type) && file.size * 4 / 3 + 128 < budget) {
            const data = await toDataUri(file); budget -= data.length;
            parts.push({ type: 'image', name: file.name, mime: file.type, data });
          } else {
            const uploaded = await api.uploadFile(file);
            parts.push({ type: 'file', name: uploaded.name, path: uploaded.id, size: uploaded.size, mime: uploaded.mime });
          }
        } catch (cause) { failures.push(errorText(cause)); }
      }
      setAttachments(current => [...current, ...parts]);
      if (failures.length) setError(failures.join('；'));
    } finally { reading.current = false; setReadingFiles(false); }
  };
  const download = useCallback((path: string, name: string) => { void api.downloadFile(path).then(blob => saveDownload(blob, name)).catch(cause => setError(errorText(cause))); }, []);
  const showWelcome = !chat.messages.length && !pending && !initialError && !chat.error;
  const folded = new Set<string>();
  return <div className={`chat-layout ${right ? 'right-open' : ''}`}>
    <section className="conversation" aria-label="对话">
      <div className="conversation-bar"><div><span className="section-index"><Layers3 size={15}/></span><strong>对话</strong><span className="muted convo-slash">/</span><span className="muted convo-title">{session?.title ?? '新对话'}</span></div><div className="conversation-options">
        <label className="select-control persona-top"><select aria-label="人设" value={personaId} disabled={pending} onChange={event => { if (writingSelection.current) return; setPersonaOverride(event.target.value); setError(''); void persist({ personaId: event.target.value }); }}>
          {!persona && <option value={personaId}>默认人设</option>}{personas.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}</select><ChevronDown size={12}/></label>
        <button className="icon-button inspect-toggle" onClick={() => onRight(!right)} title={right ? '收起检查器' : '打开检查器'} aria-expanded={right}><PanelRight size={17}/></button>
      </div></div>
      <div className={`chat-flow ${showWelcome ? 'empty-flow' : ''}`} ref={flow} onScroll={event => { const el = event.currentTarget; autoScroll.current = el.scrollHeight - el.scrollTop - el.clientHeight < 100; setScrolledUp(!autoScroll.current); }}>
        {showWelcome && <Welcome onPrompt={value => { setText(value); area.current?.focus(); }}/>}
        {(chat.loading || loading) && <div className="flow-status" aria-label="载入消息"><div className="skeleton"/><div className="skeleton"/><div className="skeleton"/></div>}
        {(initialError || chat.error) && <div className="message-error" role="alert"><CircleAlert size={16}/><span>{initialError || chat.error}</span><button className="button secondary" onClick={initialError ? onRetry : () => { if (id) void chat.reload(id); }}><RotateCcw size={14}/> 重新读取</button></div>}
        <div className="message-stack" aria-label="消息记录">{chat.messages.map(message => {
          if (message.foldedBlockId) {
            if (folded.has(message.foldedBlockId)) return null;
            folded.add(message.foldedBlockId);
            const block = chat.context?.blocks.find(b => b.startSeq <= message.seq && b.endSeq >= message.seq);
            return <button key={message.foldedBlockId} data-folded-id={message.foldedBlockId} className="chat-folded" onClick={() => onRight(true)}><Layers3 size={15}/><span>{block ? `上下文摘要 ${block.ref}` : '部分消息已折叠'}</span><small>{block ? `m${String(block.startSeq).padStart(5,'0')} – m${String(block.endSeq).padStart(5,'0')}` : '在检查器中展开'}</small></button>;
          }
          return represented.has(message.seq) ? null : <MessageView key={message.id} message={message} tools={owned.get(message.id)} traceId={persistedTrace(message) ?? chat.traceByMessage[message.id]} onTrace={selectTrace} showReasoning={settings?.showReasoning ?? true} canEdit={!blocked} onRegenerate={regenerate} onDelete={m => { setError(''); setConfirm({ message: m, action: 'remove' }); }} onDownload={download}/>;
        })}</div>
        {(chat.queuePosition !== undefined || chat.diagnostics.length > 0 || (chat.failure && chat.activeTraceId)) && <div className="trace-chat-diagnostics" role="log" aria-label="回合诊断">
          {chat.queuePosition !== undefined && <p className="trace-notice">排队中 · 位置 {chat.queuePosition}</p>}
          {chat.diagnostics.map((event, index) => <p key={`${event.turnId}-${index}`} className="trace-notice">{diagnosticText(event)}</p>)}
          {chat.activeTraceId && <button className="trace-message-link" type="button" onClick={() => selectTrace(chat.activeTraceId)}>查看回合 Trace</button>}
        </div>}
        {chat.failure && <div className="message-error" role="status"><CircleAlert size={16}/><span>{chat.failure}</span>{id && !chat.ownTurn && <button className="button secondary" onClick={() => void chat.reload(id)}><RotateCcw size={14}/> 重新读取</button>}</div>}
        {(chat.stopping || chat.recovering) && <div className="chat-progress" role="status"><span className="online-dot"/>{chat.stopping ? '已请求停止，正在等待确认…' : '正在核对已保存的消息…'}</div>}
      </div>
      <div className="composer-wrap">
        {scrolledUp && <button type="button" className="chat-jump-bottom button secondary" onClick={() => { autoScroll.current = true; if (flow.current) flow.current.scrollTop = flow.current.scrollHeight; }}><ArrowDown size={14}/> 回到底部</button>}
        {configurationError && <p className="chat-config-error error-label">{configurationError}<button type="button" className="button secondary" onClick={onRetryConfiguration}>重新读取模型与人设</button></p>}
        <form className="composer glass" onSubmit={event => { event.preventDefault(); void send(); }}>
          {attachments.length > 0 && <div className="attachment-list composer-files">{attachments.map((part, index) => {
            const name = 'name' in part ? part.name || '图片' : '附件';
            return <span className="file-chip" key={`${name}-${index}`}><FileText size={14}/><span>{name}</span><button type="button" className="icon-button" title={`移除 ${name}`} onClick={() => setAttachments(items => items.filter((_, i) => i !== index))}><X size={13}/></button></span>;
          })}</div>}
          <textarea aria-label="输入消息" placeholder={archived ? '会话已归档；恢复后可继续对话' : '输入消息，开始一个想法…'} disabled={archived} ref={area} value={text} rows={2} onChange={event => setText(event.target.value)} onKeyDown={event => {
            if (!event.nativeEvent.isComposing && event.keyCode !== 229 && !event.repeat && event.key === 'Enter' && !event.shiftKey && !event.altKey) { event.preventDefault(); void send(); }
          }}/>
          <div className="composer-actions"><div className="composer-controls">
            <button className="icon-button attachment-button" type="button" title="添加图片或文件" disabled={readingFiles || blocked} onClick={() => fileInput.current?.click()}><Paperclip size={17}/></button>
            <input type="file" multiple hidden ref={fileInput} onChange={event => { const files = Array.from(event.currentTarget.files ?? []); event.currentTarget.value = ''; if (files.length) void attach(files); }}/>
            <i className="composer-divider"/>
            <label className="select-control model-select"><span className="model-dot"/><select aria-label="模型" value={selected ? modelKey(selected.providerId, selected.spec.id) : ''} disabled={pending} onChange={event => {
              if (writingSelection.current) return;
              const value = available.find(m => modelKey(m.providerId, m.spec.id) === event.target.value);
              if (value) { setModelOverride(event.target.value); setError(''); void persist({ providerId: value.providerId, modelId: value.spec.id }); }
            }}>{!available.length && <option value="">默认模型</option>}{available.map(m => <option value={modelKey(m.providerId, m.spec.id)} key={modelKey(m.providerId, m.spec.id)}>{m.spec.displayName}</option>)}</select><ChevronDown size={12}/></label>
          </div><div className="composer-controls composer-right">
            <label className="select-control approval-select" title="自动：按生效人设规则；询问审批：危险工具需确认"><Shield size={14}/><select aria-label="审批模式" value={mode} onChange={event => { const next = event.target.value as ApprovalMode; setMode(next); localStorage.setItem('lumen_approval_mode', next); }} disabled={pending}>{modes.map(m => <option key={m.id} value={m.id}>{m.name}</option>)}</select><ChevronDown size={12}/></label>
            {chat.streaming && id ? <button type="button" className="send-button stop-button" title="停止生成 (Esc)" disabled={chat.stopping} onClick={() => void chat.stop(id)}><Square size={14} fill="currentColor"/></button> : <button type="submit" className="send-button" title="发送消息 (Enter)" disabled={blocked || readingFiles || !(text.trim() || attachments.length)}><ArrowUp size={19}/></button>}
          </div></div>
        </form>{error && !confirm && <p className="error-label" role="alert">{error}</p>}<div className="composer-foot"><LockKeyhole size={11}/> {readingFiles ? '正在处理附件…' : '本地保存 · Shift + Enter 换行'}</div>
      </div>
    </section>
    {right && <><button className="drawer-backdrop right-backdrop" aria-label="关闭检查器" onClick={() => onRight(false)}/><Inspector sessionId={id} context={chat.context} usage={chat.usage} tools={chat.tools} streaming={chat.streaming || chat.recovering} contextRevision={chat.contextRevision} traceRevision={chat.traceRevision} traceSelection={traceSelection} onSelectTrace={selectTrace} onClose={() => onRight(false)} onContextChange={context => { if (id) chat.setContext(id, context); }} onRefreshMessages={async () => { if (id) await chat.refreshMessages(id); }} onJumpToMessage={seq => { jump(seq); }}/></>}
    {confirm && !approvalOpen && <Modal title={confirm.action === 'remove' ? '删除消息' : '重新生成回复'} onClose={() => { if (!removing) { setConfirm(undefined); setError(''); } }} onEnter={() => void confirmAction()}><p className="muted">{confirm.action === 'remove' ? '该消息及其后的全部消息将被删除。' : '从这条回复重新生成会替换后续对话。'}</p>{error && <p className="error-label" role="alert">{error}</p>}<div className="modal-actions"><button data-focus className="button secondary" type="button" disabled={removing} onClick={() => { setConfirm(undefined); setError(''); }}>取消</button><button className={`button ${confirm.action === 'remove' ? 'danger' : 'primary'}`} type="button" disabled={removing || blocked} onClick={() => void confirmAction()}>{confirm.action === 'remove' ? '删除' : '重新生成'}</button></div></Modal>}
  </div>;
}
