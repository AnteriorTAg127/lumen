import { ArrowUpRight, Search } from 'lucide-react';
import { useCallback, useState, type FormEvent } from 'react';
import { knowledgeApi } from '../../lib/knowledgeApi';
import type { RetrievedChunk } from '../../lib/types.knowledge';
import type { DocumentTarget } from './Documents';
import { coordinate, Empty, ErrorNotice, useRead } from './shared';

export type SearchRequest = { q: string; sessionId?: string; topK: number; documentIds?: string[] };
const methods = { vector: '向量', keyword: '关键词', hybrid: '融合' };

export function SearchForm({ session, submit }: { session: string; submit: (request: SearchRequest) => void }) {
  const [q, setQ] = useState('');
  const [k, setK] = useState(10);
  const [ids, setIds] = useState('');
  const [error, setError] = useState<string>();
  const search = (event: FormEvent) => {
    event.preventDefault();
    const documentIds = [...new Set(ids.split(/[,，\s]+/).filter(Boolean))];
    if (!q.trim()) { setError('请输入要检索的内容。'); return; }
    if (documentIds.length > 16) { setError('最多限定 16 个文档 ID。'); return; }
    setError(undefined);
    submit({ q: q.trim(), sessionId: session || undefined, topK: k, documentIds: documentIds.length ? documentIds : undefined });
  };
  return <form className="kb-search-form" onSubmit={search}>
    <div className="kb-search-field"><Search size={18}/><input type="search" aria-label="搜索知识库" placeholder="输入关键词或问题…" value={q} onChange={event => { setQ(event.target.value); setError(undefined); }}/><button className="kb-button kb-primary" type="submit">搜索</button></div>
    <details className="kb-search-options"><summary>高级检索</summary><div className="kb-field-grid"><label className="kb-field">结果数量<select value={k} onChange={event => setK(Number(event.target.value))}>{[5, 10, 15, 20].map(n => <option key={n}>{n}</option>)}</select></label><label className="kb-field">指定文档<input value={ids} onChange={event => setIds(event.target.value)} placeholder="文档 ID，用逗号分隔"/></label></div></details>
    <ErrorNotice message={error}/>
  </form>;
}

function highlight(text: string, query: string) {
  const terms = [...new Set(query.trim().split(/\s+/u).filter(Boolean))].sort((a, b) => b.length - a.length);
  if (!terms.length) return text;
  const escaped = terms.map(term => term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  return text.split(new RegExp(`(${escaped.join('|')})`, 'giu')).map((part, index) => index % 2 ? <mark key={index}>{part}</mark> : part);
}

export function KnowledgeSearch({ request, open, close }: { request: SearchRequest; open: (target: DocumentTarget) => void; close: () => void }) {
  const load = useCallback(async (signal: AbortSignal) => {
    const hits = await knowledgeApi.search(request, signal);
    const ids = [...new Set(hits.map(hit => hit.chunk.documentId))];
    const documents = await Promise.all(ids.map(async id => {
      try { return [id, (await knowledgeApi.document(id, request.sessionId, signal)).name] as const; }
      catch { return [id, id] as const; } // A disappearing document must not hide the other hits.
    }));
    return { hits, titles: new Map(documents) };
  }, [request]);
  const data = useRead(load);
  const renderHit = (hit: RetrievedChunk) => {
    const { chunk, score, method } = hit;
    const title = data.value?.titles.get(chunk.documentId) ?? chunk.documentId;
    return <li className="kb-hit" key={chunk.id}>
      <header><button type="button" className="kb-doc-title" onClick={() => open({ id: chunk.documentId, sessionId: request.sessionId, chunk })}>{title} <ArrowUpRight size={16}/></button><span className="kb-mono">{coordinate(chunk)}</span></header>
      <p>{highlight(chunk.text, request.q)}</p>
      <div className="kb-score"><span>{methods[method]} {score.toFixed(3)}</span><progress aria-label={`${methods[method]}分数`} value={Math.min(1, Math.max(0, score))} max={1}/></div>
    </li>;
  };
  return <section className="kb-panel" aria-labelledby="kb-hits"><header className="kb-section-head"><div><h2 id="kb-hits"><Search size={19}/> 检索结果</h2><p>「{request.q}」 · {request.sessionId ? '全局及当前会话' : '全局文档'}{data.value && ` · ${data.value.hits.length} 条命中`}</p></div><button type="button" className="kb-button" onClick={close}>收起结果</button></header>
    {data.loading && <p className="kb-loading" role="status">正在混合检索…</p>}
    <ErrorNotice message={data.error} retry={data.refresh}/>
    {data.value?.hits.length === 0 && <Empty title="没有找到相关分片">换一个关键词，或扩大文档范围后重试。</Empty>}
    {!!data.value?.hits.length && <ul className="kb-hits">{data.value.hits.map(renderHit)}</ul>}
  </section>;
}
