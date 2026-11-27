import { ArrowDownToLine, ArrowUpRight, Box, Brain, ChevronRight, FileText, Gauge, Layers3, Search, Shrink } from 'lucide-react';
import { useCallback, useId, useState } from 'react';
import { api } from '../../lib/api';
import type { ContextBlockPreview, ContextHit, ContextStatus, Message } from '../../lib/types';
import { InspectorDialog, Notice, Skeleton, count, errorText, orderedRef, percentText, useResource } from './shared';

type ContextPanelProps = {
  sessionId?: string;
  context?: ContextStatus;
  revision: number;
  streaming?: boolean;
  onContextChange?: (context: ContextStatus) => void;
  onRefreshMessages?: () => Promise<void>;
  onJumpToMessage?: (seq: number) => void;
};

type Dialog = { kind: 'compact' | 'prompt' } | { kind: 'block'; ref: string; id: string };

function ContextMeter({ context }: { context: ContextStatus }) {
  const id = useId();
  const { tokens, messages, autoCompact } = context;
  const overLimit = tokens.percent > 100;
  const visualPercent = Math.max(0, Math.min(tokens.percent, 100));
  const rowData = [
    ['系统', tokens.system, 'violet'], ['消息', tokens.messages, 'cyan'], ['摘要块', tokens.blocks, 'indigo'],
  ] as const;
  return <div className="context-card ri-context-card">
    <div className={`ring${overLimit ? ' ri-ring-over' : ''}`}>
      <svg viewBox="0 0 108 108" aria-hidden="true">
        <defs><linearGradient id={id} x1="0" y1="0" x2="1" y2="1" gradientUnits="objectBoundingBox"><stop stopColor="var(--violet)"/><stop offset="1" stopColor="var(--cyan)"/></linearGradient></defs>
        <circle cx="54" cy="54" r="47" className="ring-track"/>
        {visualPercent > 0 && <circle cx="54" cy="54" r="47" pathLength="100" stroke={`url(#${id})`} strokeDasharray={`${visualPercent} 100`} transform="rotate(-90 54 54)" className="ring-value"/>}
      </svg>
      <div><b>{percentText(tokens.percent)}</b><small>{overLimit ? '超出窗口' : '窗口已用'}</small></div>
    </div>
    <strong className="context-total">{count(tokens.total)} <sub>/ {count(context.contextWindow)}</sub></strong>
    <small className="context-unit">TOKEN</small>
    <div className="context-lines" aria-label="Token 明细">
      {rowData.map(([label, value, color]) => <div key={label}><span><i className={`legend-dot ${color}`}/>{label}</span><b>{count(value)}</b></div>)}
      <div className="ri-total-row"><span>总计</span><b>{count(tokens.total)}</b></div>
    </div>
    <div className="ri-meter" role="progressbar" aria-label="上下文占用" aria-valuenow={visualPercent} aria-valuetext={percentText(tokens.percent)}><span style={{ width: `${visualPercent}%` }}/>{autoCompact.enabled && <i style={{ insetInlineStart: `${Math.max(0, Math.min(100, autoCompact.threshold * 100))}%` }}/>}</div>
    <p className="ri-context-caption">{autoCompact.enabled ? `达到 ${percentText(autoCompact.threshold * 100)} 时自动折叠，保留最近 ${count(autoCompact.keepRecent)} 条。` : '自动折叠已关闭。'}</p>
    <p className="ri-context-caption">{count(messages.visible)} 条可见 · {count(messages.folded)} 条已折叠 · 共 {count(messages.total)} 条</p>
  </div>;
}

function PreviewMessage({ message }: { message: Message }) {
  const role = { user: '用户', assistant: '助手', tool: '工具', system: '系统' }[message.role];
  return <article className="ri-message-preview"><h4><code>{orderedRef(message.seq)}</code> {role}</h4>
    {message.parts.map((part, index) => <p key={index}>{part.type === 'text' ? part.text : part.type === 'reasoning' ? `思考：${part.text}` : part.type === 'image' ? `[图像${part.name ? `：${part.name}` : ''}]` : `[文件：${part.name}]`}</p>)}
  </article>;
}

export function ContextPanel({ sessionId, context, revision, streaming, onContextChange, onRefreshMessages, onJumpToMessage }: ContextPanelProps) {
  const [mutation, setMutation] = useState(0);
  const [searchOpen, setSearchOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [submittedQuery, setSubmittedQuery] = useState('');
  const [dialog, setDialog] = useState<Dialog>();
  const [focus, setFocus] = useState('');
  const [keepRecent, setKeepRecent] = useState('');
  const [pending, setPending] = useState(false);
  const [actionError, setActionError] = useState<string>();
  const [notice, setNotice] = useState('');
  const currentRevision = revision + mutation;
  const fetchContext = useCallback(() => api.context(sessionId!), [sessionId]);
  const fetchBlocks = useCallback(() => api.blocks(sessionId!, true), [sessionId]);
  const fetchSearch = useCallback(() => api.searchContext(sessionId!, submittedQuery), [sessionId, submittedQuery]);
  const fetchPrompt = useCallback(() => api.systemPrompt(sessionId!), [sessionId]);
  const blockId = dialog?.kind === 'block' ? dialog.id : undefined;
  const fetchBlock = useCallback(() => api.block(blockId!), [blockId]);
  const status = useResource(sessionId, currentRevision, fetchContext);
  const blocks = useResource(sessionId, currentRevision, fetchBlocks);
  const results = useResource(searchOpen && sessionId && submittedQuery ? `${sessionId}/${submittedQuery}` : undefined, currentRevision, fetchSearch);
  const prompt = useResource(dialog?.kind === 'prompt' ? sessionId : undefined, currentRevision, fetchPrompt);
  const detail = useResource(blockId, currentRevision, fetchBlock);
  const snapshot = context ?? status.value;
  const findBlock = (ref: string) => blocks.value?.find(block => `b${block.ordinal}` === ref);

  const compact = async () => {
    if (!sessionId || pending || streaming) return;
    const keep = keepRecent.trim() === '' ? undefined : Number(keepRecent);
    if (keep !== undefined && (!Number.isSafeInteger(keep) || keep < 0)) { setActionError('保留条数须为非负整数。'); return; }
    setPending(true); setActionError(undefined); setNotice('');
    try {
      const response = await api.compact(sessionId, { focus: focus.trim() || undefined, keepRecent: keep });
      setDialog(undefined);
      setNotice(`已折叠 ${count(response.block.sourceCount)} 条消息为 ${response.block.ref}。`);
      await afterMutation();
    } catch (cause) { setActionError(errorText(cause)); }
    finally { setPending(false); }
  };
  const afterMutation = async () => {
    setMutation(value => value + 1);
    // Mutating endpoints omit system-token estimates; fetch a canonical snapshot instead.
    await Promise.allSettled([api.context(sessionId!).then(value => onContextChange?.(value)), onRefreshMessages?.()].filter(Boolean)).then(results => {
      const failed = results.find(result => result.status === 'rejected');
      if (failed?.status === 'rejected') setActionError(`操作已完成，但刷新失败：${errorText(failed.reason)}`);
    });
  };
  const decompress = async (ref: string) => {
    if (!sessionId || pending || streaming) return;
    setPending(true); setActionError(undefined); setNotice('');
    try {
      const response = await api.decompress(sessionId, ref);
      setDialog(undefined);
      setNotice(`已展开 ${response.blockRef}，恢复 ${count(response.restored)} 条消息。`);
      await afterMutation();
    } catch (cause) { setActionError(errorText(cause)); }
    finally { setPending(false); }
  };
  const viewBlock = (ref: string) => { const block = findBlock(ref); if (block) { setActionError(undefined); setDialog({ kind: 'block', id: block.id, ref }); } };
  const showCompact = () => { setFocus(''); setKeepRecent(''); setActionError(undefined); setDialog({ kind: 'compact' }); };
  const displayHit = (hit: ContextHit, index: number) => <li key={`${hit.type}-${hit.ref}-${index}`} className="ri-search-hit">
    <div><code>{hit.ref}</code><small>{hit.type === 'block' ? '摘要块' : '消息'}</small></div>
    <p>{hit.snippet}</p>
    {hit.type === 'block' ? <button type="button" className="button secondary" disabled={!findBlock(hit.ref)} onClick={() => viewBlock(hit.ref)}>查看摘要<ArrowUpRight size={13}/></button> : onJumpToMessage && <button type="button" className="button secondary" onClick={() => onJumpToMessage(hit.seq)}>定位消息<ArrowUpRight size={13}/></button>}
  </li>;
  const displayBlock = (block: ContextBlockPreview) => {
    const fullBlock = findBlock(block.ref);
    return <details key={block.ref} className="summary-block ri-disclosure">
      <summary><span className="block-ref">{block.ref}</span><span>消息 {orderedRef(block.startSeq)}–{orderedRef(block.endSeq)}<small>第 {block.level} 层 · {count(block.tokens)} Token{fullBlock ? ` · ${count(fullBlock.sourceCount)} 条` : ''}</small></span><ChevronRight size={15} className="details-chevron"/></summary>
      <p className="ri-summary-text">{block.summary}</p>
      <button type="button" className="button secondary" disabled={!fullBlock} onClick={() => viewBlock(block.ref)}><FileText size={13}/> 查看</button>
      <button type="button" className="button secondary" disabled={pending || streaming} onClick={() => void decompress(block.ref)}><ArrowDownToLine size={13}/> 展开</button>
    </details>;
  };
  if (!sessionId) return <p className="panel-empty">新建或选中会话后查看上下文。</p>;
  return <>
    <section className="inspector-section"><h3><Gauge size={15}/> 用量概览</h3>
      {snapshot ? <ContextMeter context={snapshot}/> : status.loading && <Skeleton label="正在读取上下文"/>}
      <Notice error={status.error} onRetry={status.retry}/>
      <div className="ri-actions"><button type="button" className="button secondary" disabled={Boolean(streaming || pending || !snapshot?.messages.visible)} onClick={showCompact}><Shrink size={14}/> 立即折叠</button><button type="button" className="button secondary" onClick={() => setDialog({ kind: 'prompt' })}><FileText size={14}/> 系统提示词</button></div>
    </section>
    <section className="inspector-section"><h3><Layers3 size={15}/> 上下文搜索 <button type="button" className="icon-button section-button" title={searchOpen ? '收起上下文搜索' : '打开上下文搜索'} aria-expanded={searchOpen} onClick={() => setSearchOpen(value => !value)}><Search size={15}/></button></h3>
      {searchOpen ? <>
        <form className="compact-form" onSubmit={event => { event.preventDefault(); const value = query.trim(); if (value === submittedQuery && value) results.retry(); else setSubmittedQuery(value); }}><input autoFocus aria-label="上下文关键词" value={query} onChange={event => setQuery(event.target.value)} placeholder="搜索摘要和消息"/><button type="submit" className="icon-button" title="执行上下文搜索" disabled={!query.trim()}><Search size={15}/></button></form>
        {results.loading && !results.value && <Skeleton label="正在搜索上下文"/>}
        <Notice error={results.error} onRetry={results.retry}/>
        {results.value && <><p className="ri-caption" role="status">“{results.value.query}” · {count(results.value.count)} 条结果</p>{results.value.results.length > 0 ? <ul className="ri-list">{results.value.results.map(displayHit)}</ul> : <p className="panel-empty">没有匹配的摘要或消息</p>}</>}
      </> : <p className="ri-caption">按关键词检索摘要块及原始消息。</p>}
    </section>
    <section className="inspector-section"><h3><Box size={15}/> 摘要块 {snapshot && <small>{snapshot.blocks.length}</small>}</h3>
      {snapshot?.blocks.map(displayBlock)}
      {snapshot?.blocks.length === 0 && <p className="panel-empty">暂无摘要块</p>}
      <Notice error={blocks.error} onRetry={blocks.retry}/>
    </section>
    <section className="inspector-section"><h3><Brain size={15}/> 可用记忆</h3>{snapshot && <p className="panel-empty">当前上下文可用记忆 <strong>{count(snapshot.memory.count)}</strong> 条</p>}</section>
    {notice && <p className="ri-success" role="status">{notice}</p>}
    {!dialog && <Notice error={actionError}/>}
    {dialog?.kind === 'compact' && <InspectorDialog title="立即折叠" onClose={() => { if (!pending) setDialog(undefined); }}><form className="ri-form" onSubmit={event => { event.preventDefault(); void compact(); }}>
      <p className="ri-caption">旧消息将归入摘要块，可从检查器查看或展开。</p>
      <label className="field">摘要关注点（可选）<textarea data-focus rows={3} value={focus} onChange={event => setFocus(event.target.value)} placeholder="例如：保留已确定的设计决策"/></label>
      <label className="field">保留最近消息条数<input type="number" min="0" step="1" value={keepRecent} onChange={event => setKeepRecent(event.target.value)} placeholder={String(snapshot?.autoCompact.keepRecent ?? 12)}/></label>
      <Notice error={actionError}/><div className="modal-actions"><button type="button" className="button secondary" disabled={pending} onClick={() => setDialog(undefined)}>取消</button><button type="submit" className="button primary" disabled={pending || streaming}>{pending ? '正在折叠…' : '折叠消息'}</button></div>
    </form></InspectorDialog>}
    {dialog?.kind === 'prompt' && <InspectorDialog title="系统提示词" onClose={() => setDialog(undefined)}>{prompt.loading && !prompt.value && <Skeleton label="正在读取系统提示词"/>}<Notice error={prompt.error} onRetry={prompt.retry}/>{prompt.value && <pre className="ri-pre" tabIndex={0}>{prompt.value.prompt || '暂无系统提示词'}</pre>}</InspectorDialog>}
    {dialog?.kind === 'block' && <InspectorDialog title={`摘要块 ${dialog.ref}`} onClose={() => { if (!pending) setDialog(undefined); }}>
      {detail.loading && !detail.value && <Skeleton label="正在读取摘要块"/>}<Notice error={detail.error} onRetry={detail.retry}/>
      {detail.value && <><p className="ri-caption">第 {detail.value.block.level} 层 · {count(detail.value.block.sourceCount)} 条消息 · {count(detail.value.block.tokenEstimate)} Token</p><pre className="ri-pre" tabIndex={0}>{detail.value.block.summary}</pre><details className="ri-raw-messages"><summary>原始消息 ({detail.value.messages.length})</summary>{detail.value.messages.map(message => <PreviewMessage key={message.id} message={message}/>)}</details></>}
      <Notice error={actionError}/><div className="modal-actions"><button type="button" className="button primary" disabled={pending || streaming || !detail.value?.block.active} onClick={() => void decompress(dialog.ref)}><ArrowDownToLine size={14}/> {pending ? '正在展开…' : '展开到对话'}</button></div>
    </InspectorDialog>}
  </>;
}
