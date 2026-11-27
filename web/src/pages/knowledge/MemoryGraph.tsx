import { ArrowRight, GitFork, Link2, Trash2 } from 'lucide-react';
import { useCallback, useState, type FormEvent } from 'react';
import { knowledgeApi } from '../../lib/knowledgeApi';
import type { MemoryLink, MemoryLinkKind, MemoryVisibility } from '../../lib/types.knowledge';
import type { Notify } from './KnowledgeStats';
import { Empty, ErrorNotice, requestError, useRead } from './shared';

const kinds: Record<MemoryLinkKind, string> = { related: '相关', supports: '支持', supersedes: '替代', duplicate: '重复' };
type Root = MemoryVisibility & { id: string };

export function MemoryGraph({ session, notify }: { session: string; notify: Notify }) {
  const memories = useRead(knowledgeApi.memories);
  const [id, setId] = useState('');
  const [visibility, setVisibility] = useState<MemoryVisibility>({});
  const [root, setRoot] = useState<Root>();
  const [to, setTo] = useState('');
  const [kind, setKind] = useState<MemoryLinkKind>('related');
  const [busy, setBusy] = useState<string>();
  const [error, setError] = useState<string>();
  const read = useCallback((signal: AbortSignal) => root ? Promise.all([
    knowledgeApi.neighbors(root.id, root, signal), knowledgeApi.links(root.id, root, signal),
  ]) : Promise.resolve(undefined), [root]);
  const graph = useRead(read);
  const memoryName = (memoryId: string) => memories.value?.find(item => item.id === memoryId)?.content.slice(0, 55) ?? memoryId;
  function load(event: FormEvent) {
    event.preventDefault(); setError(undefined);
    setRoot({ id: id.trim(), sessionId: visibility.sessionId || session || undefined, projectRef: visibility.projectRef || undefined });
  }
  async function create(event: FormEvent) {
    event.preventDefault(); if (!root || busy) return;
    if (!to.trim() || to.trim() === root.id) { setError('请选择另一条记忆作为目标。'); return; }
    setBusy('create'); setError(undefined);
    try {
      await knowledgeApi.createLink({ fromMemoryId: root.id, toMemoryId: to.trim(), kind }, root);
      setTo(''); graph.refresh(); notify('记忆关联已建立。');
    } catch (cause) { setError(requestError(cause)); }
    finally { setBusy(undefined); }
  }
  async function remove(link: MemoryLink) {
    if (!root || busy) return;
    setBusy(link.id); setError(undefined);
    try { await knowledgeApi.deleteLink(link.id, root); graph.refresh(); notify('记忆关联已删除。'); }
    catch (cause) { setError(requestError(cause)); }
    finally { setBusy(undefined); }
  }
  return <section className="kb-panel" aria-labelledby="kb-memory">
    <header className="kb-section-head"><div><h2 id="kb-memory"><GitFork size={19}/> 记忆关系</h2><p>以一条记忆为起点，查看两跳内的关联。</p></div></header>
    <div className="kb-graph-body kb-stack">
      <form className="kb-stack" onSubmit={load}>
        <div className="kb-inline-form"><label className="kb-field">记忆 ID<input value={id} onChange={event => setId(event.target.value)} placeholder="输入记忆 ID" required/></label><button className="kb-button kb-primary" type="submit" disabled={!id.trim() || !!busy}>查看关系</button></div>
        <label className="kb-field">从最近 50 条记忆中选择<select value="" onChange={event => {
          const item = memories.value?.find(item => item.id === event.target.value);
          if (!item) return;
          setId(item.id);
          const scope = { sessionId: item.scope === 'session' ? item.scopeRef ?? undefined : undefined, projectRef: item.scope === 'project' ? item.scopeRef ?? undefined : undefined };
          setVisibility(scope); setError(undefined); setRoot({ id: item.id, sessionId: scope.sessionId || session || undefined, projectRef: scope.projectRef });
        }} disabled={!!busy || !memories.value?.length}><option value="">{memories.loading ? '正在读取…' : '选择记忆'}</option>{memories.value?.map(item => <option key={item.id} value={item.id}>{item.content.slice(0, 70)} · {item.id.slice(0, 8)}</option>)}</select></label>
        <details className="kb-search-options"><summary>可见范围</summary><div className="kb-field-grid"><label className="kb-field">会话 ID<input value={visibility.sessionId ?? ''} placeholder={session || '可选'} onChange={event => setVisibility({ ...visibility, sessionId: event.target.value.trim() })}/></label><label className="kb-field">项目标识<input value={visibility.projectRef ?? ''} placeholder="可选" onChange={event => setVisibility({ ...visibility, projectRef: event.target.value.trim() })}/></label></div></details>
      </form>
      <ErrorNotice message={memories.error} retry={memories.refresh}/>
      {!root ? <Empty title="尚未选择记忆">选择一条记忆，查看它的直接关联及更远的邻居。</Empty> : <>
        <div className="kb-graph-root"><Link2 size={16}/> <strong>{memoryName(root.id)}</strong></div>
        {graph.loading && <p className="kb-loading" role="status">正在读取关系…</p>}
        <ErrorNotice message={graph.error} retry={graph.refresh}/>
        {graph.value && <div className="kb-graph-groups">{[1, 2].map(depth => {
          const neighbors = graph.value?.[0].filter(neighbor => neighbor.depth === depth) ?? [];
          return <section className="kb-graph-hop" key={depth}><h3>{depth === 1 ? '一跳 · 直接关联' : '二跳 · 间接关联'} <span className="kb-pill">{neighbors.length}</span></h3>
            {!neighbors.length && <p className="kb-muted">暂无{depth === 1 ? '直接' : '间接'}邻居</p>}
            {neighbors.map(({ memory, via }) => <article className="kb-neighbor" key={memory.id}><header><span className="kb-pill">{kinds[via.kind]}</span><span className="kb-mono">{memory.id}</span></header><p>{memory.content}</p></article>)}
          </section>;
        })}</div>}
        {!!graph.value?.[1].length && <section className="kb-edge-list"><h3>直接关系</h3>{graph.value[1].map(link => <article key={link.id}><div><span>{memoryName(link.fromMemoryId)}</span><ArrowRight size={15}/><span>{memoryName(link.toMemoryId)}</span><span className="kb-pill">{kinds[link.kind]}</span></div><button type="button" className="kb-icon-button kb-danger" aria-label={`删除关系 ${link.id}`} disabled={!!busy} onClick={() => void remove(link)}><Trash2 size={15}/></button></article>)}</section>}
        <form className="kb-stack kb-link-form" onSubmit={event => void create(event)}><h3>建立关联</h3><div className="kb-link-fields"><label className="kb-field">目标记忆 ID<input required value={to} disabled={!!busy} onChange={event => setTo(event.target.value)} placeholder="输入目标记忆 ID"/></label><label className="kb-field">关系类型<select value={kind} disabled={!!busy} onChange={event => setKind(event.target.value as MemoryLinkKind)}>{Object.entries(kinds).map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select></label></div>
          <ErrorNotice message={error}/><div className="kb-actions"><button type="submit" className="kb-button kb-primary" disabled={!!busy || !to.trim()}><Link2 size={15}/>{busy === 'create' ? '正在建立…' : '建立关联'}</button></div>
        </form>
      </>}
    </div>
  </section>;
}
