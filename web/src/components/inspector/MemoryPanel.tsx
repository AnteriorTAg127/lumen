import { Brain, Edit3, Plus, Search, Trash2 } from 'lucide-react';
import { useCallback, useState } from 'react';
import { api } from '../../lib/api';
import type { MemoryItem } from '../../lib/types';
import { InspectorDialog, Notice, Skeleton, count, errorText, percentText, timestamp, useResource } from './shared';

const fetchMemories = () => api.memories();
const scopes: Record<string, string> = { global: '全局', session: '会话', project: '项目' };
const kinds: Record<string, string> = { fact: '事实', preference: '偏好', decision: '决策', insight: '洞察', task: '任务' };
type EditableScope = 'global' | 'session' | 'project';

type EditorProps = { item?: MemoryItem; sessionId?: string; onClose: () => void; onSaved: (text: string) => void };
function MemoryEditor({ item, sessionId, onClose, onSaved }: EditorProps) {
  const [scope, setScope] = useState(item?.scope ?? (sessionId ? 'session' : 'global'));
  const [scopeRef, setScopeRef] = useState(item?.scopeRef ?? '');
  const [content, setContent] = useState(item?.content ?? '');
  const [kind, setKind] = useState(item?.kind ?? 'fact');
  const [tags, setTags] = useState(item?.tags.join(', ') ?? '');
  const [importance, setImportance] = useState(item?.importance ?? .5);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const save = async () => {
    if (pending || !content.trim()) return;
    let reference = scope === 'global' ? '' : scopeRef.trim();
    if (scope === 'session' && !reference) reference = sessionId ?? '';
    if ((scope === 'session' || scope === 'project') && !reference) { setError('请填写作用域引用。'); return; }
    const input = { scope, scopeRef: reference, content: content.trim(), kind, tags: [...new Set(tags.split(/[,，]/).map(tag => tag.trim()).filter(Boolean))], importance };
    setPending(true); setError(undefined);
    try {
      if (item) await api.updateMemory(item.id, input);
      else await api.createMemory({ ...input, sourceSessionId: sessionId });
      onSaved(item ? '记忆已更新。' : '记忆已添加。');
    } catch (cause) { setError(errorText(cause)); }
    finally { setPending(false); }
  };
  const options = Object.keys(scopes) as EditableScope[];
  return <InspectorDialog title={item ? '编辑记忆' : '添加记忆'} onClose={() => { if (!pending) onClose(); }}><form className="ri-form" onSubmit={event => { event.preventDefault(); void save(); }}>
    <label className="field">内容<textarea data-focus rows={4} value={content} required disabled={pending} onChange={event => setContent(event.target.value)}/></label>
    <div className="ri-form-row">
      <label className="field">作用域<select value={scope} disabled={pending} onChange={event => { setScope(event.target.value); setScopeRef(''); }}>
        {!options.some(option => option === scope) && <option value={scope}>{scope}</option>}
        {options.map(value => <option value={value} disabled={value === 'session' && !sessionId && item?.scope !== 'session'} key={value}>{scopes[value]}</option>)}
      </select></label>
      <label className="field">类别<select value={kind} disabled={pending} onChange={event => setKind(event.target.value)}>
        {!Object.hasOwn(kinds, kind) && <option value={kind}>{kind}</option>}
        {Object.entries(kinds).map(([value, label]) => <option value={value} key={value}>{label}</option>)}
      </select></label>
    </div>
    {scope !== 'global' && <label className="field">{scope === 'session' ? '会话 ID' : '作用域引用'}<input value={scopeRef} placeholder={scope === 'session' ? sessionId : undefined} disabled={pending} required={scope === 'project' || (scope === 'session' && !sessionId)} onChange={event => setScopeRef(event.target.value)}/></label>}
    <label className="field">标签（逗号分隔）<input value={tags} disabled={pending} onChange={event => setTags(event.target.value)}/></label>
    <label className="field ri-range-field"><span>重要度 <output>{percentText(importance * 100)}</output></span><input type="range" min="0" max="1" step="0.01" value={importance} aria-valuetext={percentText(importance * 100)} disabled={pending} onChange={event => setImportance(Number(event.target.value))}/></label>
    <Notice error={error}/><div className="modal-actions"><button type="button" className="button secondary" onClick={onClose} disabled={pending}>取消</button><button type="submit" className="button primary" disabled={pending || !content.trim()}>{pending ? '保存中…' : '保存'}</button></div>
  </form></InspectorDialog>;
}

function MemoryDelete({ item, onClose, onDeleted }: { item: MemoryItem; onClose: () => void; onDeleted: () => void }) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  async function remove() {
    if (pending) return;
    setPending(true); setError(undefined);
    try { await api.deleteMemory(item.id); onDeleted(); }
    catch (cause) { setError(errorText(cause)); }
    finally { setPending(false); }
  }
  return <InspectorDialog title="删除记忆？" onClose={() => { if (!pending) onClose(); }}><p className="ri-caption">删除后，此条记忆将不再参与检索。</p><blockquote className="ri-memory-excerpt">{item.content}</blockquote><Notice error={error}/><div className="modal-actions"><button type="button" data-focus className="button secondary" onClick={onClose} disabled={pending}>取消</button><button type="button" className="button secondary ri-danger" onClick={() => void remove()} disabled={pending}>{pending ? '删除中…' : '删除'}</button></div></InspectorDialog>;
}

type MemoryDialog = { kind: 'edit'; item?: MemoryItem } | { kind: 'delete'; item: MemoryItem };
export function MemoryPanel({ sessionId, revision }: { sessionId?: string; revision: number }) {
  const [localRevision, setLocalRevision] = useState(0);
  const [query, setQuery] = useState('');
  const [submittedQuery, setSubmittedQuery] = useState('');
  const [scope, setScope] = useState('all');
  const [dialog, setDialog] = useState<MemoryDialog>();
  const [note, setNote] = useState('');
  const [removed, setRemoved] = useState<string[]>([]);
  const fetchHits = useCallback(() => api.searchMemory(submittedQuery, sessionId), [submittedQuery, sessionId]);
  const memories = useResource('memories', revision + localRevision, fetchMemories);
  const hits = useResource(submittedQuery || undefined, 0, fetchHits);
  const active = submittedQuery ? hits : memories;
  const shown = active.value?.filter(item => !removed.includes(item.id) && (scope === 'all' || item.scope === scope));
  const refresh = (text: string) => { setDialog(undefined); setNote(text); setLocalRevision(value => value + 1); };
  return <section className="inspector-section"><h3><Brain size={15}/> 记忆库 {shown && <small>{shown.length}</small>}<button type="button" className="icon-button section-button" title="添加记忆" onClick={() => { setNote(''); setDialog({ kind: 'edit' }); }}><Plus size={16}/></button></h3>
    <form className="compact-form" onSubmit={event => { event.preventDefault(); const value = query.trim(); if (value && value === submittedQuery) hits.retry(); else setSubmittedQuery(value); }}>
      <input aria-label="记忆关键词" placeholder="检索相关记忆" value={query} onChange={event => setQuery(event.target.value)}/><button type="submit" className="icon-button" title="搜索记忆" disabled={!query.trim()}><Search size={15}/></button>
    </form>
    <div className="ri-memory-filters"><label className="field">筛选作用域<select value={scope} onChange={event => setScope(event.target.value)}><option value="all">全部</option>{Object.entries(scopes).map(([value, label]) => <option value={value} key={value}>{label}</option>)}</select></label>{submittedQuery && <button type="button" className="button secondary" onClick={() => { setSubmittedQuery(''); setQuery(''); }}>清除检索</button>}</div>
    {submittedQuery && <p className="ri-caption">“{submittedQuery}”{sessionId ? ' · 含当前会话记忆' : ''} · 按相关性排序</p>}
    {active.loading && !active.value && <Skeleton label="正在读取记忆"/>}<Notice error={active.error} onRetry={active.retry}/>
    {note && <p className="ri-success" role="status">{note}</p>}
    {shown?.length === 0 && <p className="panel-empty">{submittedQuery ? '没有匹配的记忆' : '暂无记忆'}</p>}
    {shown?.map(item => {
      const currentItem = memories.value?.find(current => current.id === item.id) ?? item;
      return <article className="memory-item ri-memory-item" key={item.id}>
        <div><span className="ri-memory-meta"><span className="badge">{Object.hasOwn(scopes, currentItem.scope) ? scopes[currentItem.scope] : currentItem.scope}</span><span className="badge">{Object.hasOwn(kinds, currentItem.kind) ? kinds[currentItem.kind] : currentItem.kind}</span></span><span className="ri-memory-buttons"><button type="button" className="icon-button" title="编辑记忆" onClick={() => setDialog({ kind: 'edit', item: currentItem })}><Edit3 size={13}/></button><button type="button" className="icon-button" title="删除记忆" onClick={() => setDialog({ kind: 'delete', item: currentItem })}><Trash2 size={13}/></button></span></div>
        <p>{currentItem.content}</p>
        {currentItem.tags.length > 0 && <ul className="ri-tag-list" aria-label="记忆标签">{currentItem.tags.map(tag => <li className="badge" key={tag}>{tag}</li>)}</ul>}
        <footer><span>重要度 <b>{percentText(currentItem.importance * 100)}</b></span><span title={currentItem.lastHitAt ? `上次命中：${timestamp(currentItem.lastHitAt)}` : undefined}>命中 <b>{count(currentItem.hitCount)}</b></span>{'score' in item && typeof item.score === 'number' && <span>相关度 <b>{count(item.score)}</b></span>}</footer>
      </article>;
    })}
    {dialog?.kind === 'edit' && <MemoryEditor item={dialog.item} sessionId={sessionId} onClose={() => setDialog(undefined)} onSaved={refresh}/>}
    {dialog?.kind === 'delete' && <MemoryDelete item={dialog.item} onClose={() => setDialog(undefined)} onDeleted={() => { setRemoved(ids => [...ids, dialog.item.id]); refresh('记忆已删除。'); }}/>}
  </section>;
}
