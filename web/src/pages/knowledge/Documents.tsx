import { ChevronLeft, ChevronRight, FileText, FolderOpen, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ApiError } from '../../lib/api';
import { knowledgeApi } from '../../lib/knowledgeApi';
import type { Chunk, DocumentStatus, KnowledgeDocument } from '../../lib/types.knowledge';
import { activeDocument, coordinate, count, Dialog, DocumentProgress, Empty, ErrorNotice, requestError, sizeText, statuses, timestamp, useRead } from './shared';

export const PAGE_SIZE = 8;
const CHUNK_PAGE = 10;
export type StatusFilter = Exclude<DocumentStatus, 'deleted'> | '';
export type DocumentTarget = { id: string; sessionId?: string; chunk?: Chunk };

export function useDocuments(session: string, status: StatusFilter, page: number) {
  const fetchPage = useCallback((signal: AbortSignal) => knowledgeApi.documents({
    sessionId: session || undefined, status: status || undefined, limit: PAGE_SIZE + 1, offset: page * PAGE_SIZE,
  }, signal), [session, status, page]);
  return useRead(fetchPage);
}

export function DocumentWatcher({ id, sessionId, onUpdate, onError }: { id: string; sessionId: string | null; onUpdate: (doc: KnowledgeDocument) => void; onError: (id: string, error?: string) => void }) {
  useEffect(() => {
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let delay = 1000;
    const schedule = () => { timer = setTimeout(() => void poll(), delay); };
    async function poll() {
      try {
        const next = await knowledgeApi.document(id, sessionId ?? undefined, abort.signal);
        if (abort.signal.aborted) return;
        onError(id);
        onUpdate(next);
        if (!activeDocument(next.status)) return;
      } catch (cause) {
        if (abort.signal.aborted) return;
        onError(id, requestError(cause));
        if (cause instanceof ApiError && cause.status >= 400 && cause.status < 500 && cause.status !== 429) return;
      }
      delay = Math.min(delay + 1000, 3000);
      schedule();
    }
    schedule();
    return () => { abort.abort(); clearTimeout(timer); };
  }, [id, sessionId, onUpdate, onError]);
  return null;
}

export function DocumentList({ docs, session, setSession, status, setStatus, page, setPage, hasNext, loading, error, retry, open, remove, upload, pollErrors }: {
  docs?: KnowledgeDocument[]; session: string; setSession: (session: string) => void;
  status: StatusFilter; setStatus: (status: StatusFilter) => void; page: number;
  setPage: (page: number) => void; hasNext: boolean; loading: boolean; error?: string; retry: () => void;
  open: (doc: KnowledgeDocument) => void; remove: (doc: KnowledgeDocument) => void; upload: () => void;
  pollErrors: Record<string, string>;
}) {
  return <section className="kb-panel" aria-labelledby="kb-documents">
    <header className="kb-section-head"><div><h2 id="kb-documents"><FolderOpen size={19}/> 文档库</h2><p>管理原始资料及索引进度，点击标题查看分片。</p></div>
      <div className="kb-list-filters"><span className="kb-pill">{session ? '全局 + 会话' : '全局文档'}</span>
        <select aria-label="按状态筛选" value={status} onChange={event => setStatus(event.target.value as StatusFilter)}>
          <option value="">全部状态</option>{Object.entries(statuses).filter(([key]) => key !== 'deleted').map(([key, text]) => <option key={key} value={key}>{text}</option>)}
        </select>
      </div>
    </header>
    <div className="kb-scope-row"><form className="kb-inline-form" onSubmit={event => { event.preventDefault(); const data = new FormData(event.currentTarget); setSession(String(data.get('documentSession') ?? '').trim()); }}>
      <label className="kb-field">会话范围<input key={session} name="documentSession" defaultValue={session} placeholder="会话 ID（留空仅全局）"/></label><button className="kb-button" type="submit">应用</button>
    </form></div>
    {loading && !docs && <p className="kb-loading" role="status">正在读取文档…</p>}
    <ErrorNotice message={error} retry={retry}/>
    {docs?.length === 0 && !loading && <Empty title={status ? '没有符合该状态的文档' : page > 0 ? '这一页没有文档' : '暂无文档'}>
      {!status && page === 0 ? <button type="button" className="kb-button" onClick={upload}>导入第一份文档</button> : '可切换筛选或返回上一页。'}
    </Empty>}
    {!!docs?.length && <div className="kb-table-wrap" tabIndex={0} aria-label="文档列表"><table className="kb-table">
      <thead><tr><th scope="col">文档</th><th scope="col">大小</th><th scope="col">分片数</th><th scope="col">状态</th><th scope="col">更新时间</th><th scope="col">操作</th></tr></thead>
      <tbody>{docs.map(doc => <tr key={doc.id}>
        <th scope="row"><button type="button" className="kb-doc-title" onClick={() => open(doc)}><FileText size={16}/><span>{doc.name}</span></button><div className="kb-doc-meta"><span className="kb-pill kb-format">{doc.source === 'web_page' ? 'WEB' : doc.format.toUpperCase()}</span>{doc.sessionId && <small>会话文档</small>}</div></th>
        <td>{sizeText(doc.sizeBytes)}</td><td>{count.format(doc.totalChunks)}</td><td><DocumentProgress doc={doc} compact/>{pollErrors[doc.id] && <small className="kb-doc-error">{pollErrors[doc.id]}</small>}</td>
        <td><time dateTime={doc.updatedAt}>{timestamp(doc.updatedAt)}</time></td>
        <td><button type="button" className="kb-icon-button kb-danger" aria-label={`删除 ${doc.name}`} onClick={() => remove(doc)}><Trash2 size={16}/></button></td>
      </tr>)}</tbody>
    </table></div>}
    <footer className="kb-pagination"><span>第 {page + 1} 页 · 本页 {docs?.length ?? 0} 份</span><div className="kb-actions"><button type="button" className="kb-button" disabled={page === 0} onClick={() => setPage(page - 1)}><ChevronLeft size={15}/> 上一页</button><button type="button" className="kb-button" disabled={!hasNext || loading} onClick={() => setPage(page + 1)}>下一页 <ChevronRight size={15}/></button></div></footer>
  </section>;
}

export function DocumentDetail({ target, snapshot, onClose, onDelete }: { target: DocumentTarget; snapshot?: KnowledgeDocument; onClose: () => void; onDelete: (doc: KnowledgeDocument) => void }) {
  const load = useCallback((signal: AbortSignal) => knowledgeApi.document(target.id, target.sessionId, signal), [target.id, target.sessionId]);
  const detail = useRead(load);
  const doc = snapshot && (!detail.value || snapshot.updatedAt >= detail.value.updatedAt) ? snapshot : detail.value;
  const first = target.chunk?.ordinal ?? 1;
  const [from, setFrom] = useState(first);
  const [cursorHistory, setCursorHistory] = useState<number[]>([]);
  const fetchChunks = useCallback((signal: AbortSignal) => knowledgeApi.chunks(target.id, target.sessionId, from, CHUNK_PAGE, signal), [target.id, target.sessionId, from, doc?.totalChunks]);
  const chunks = useRead(fetchChunks);
  const anchor = useRef<HTMLElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!chunks.value) return;
    if (anchor.current) anchor.current.scrollIntoView({ block: 'nearest' });
    else if (scroller.current) scroller.current.scrollTop = 0;
  }, [chunks.value]);
  return <Dialog title={doc?.name ?? chunks.value?.documentTitle ?? '文档详情'} onClose={onClose} drawer>
    <div className="kb-detail-meta">
      {doc && <><span className="kb-pill kb-format">{doc.source === 'web_page' ? 'WEB' : doc.format.toUpperCase()}</span><span>{sizeText(doc.sizeBytes)} · {count.format(doc.totalChunks)} 个分片</span><button type="button" className="kb-button kb-danger" onClick={() => onDelete(doc)}><Trash2 size={15}/> 删除文档</button></>}
    </div>
    <div className="kb-detail-summary">{doc && <DocumentProgress doc={doc}/>}{detail.loading && !doc && <p role="status">正在读取详情…</p>}<ErrorNotice message={detail.error} retry={detail.refresh}/></div>
    <div className="kb-chunks" ref={scroller} tabIndex={0} aria-label="文档分片">
      {chunks.loading && <p className="kb-loading" role="status">正在读取分片…</p>}
      <ErrorNotice message={chunks.error} retry={chunks.refresh}/>
      {chunks.value?.chunks.length === 0 && <Empty title={doc && activeDocument(doc.status) ? '正在生成分片' : '暂无分片'}>解析完成后将在这里显示正文。</Empty>}
      {chunks.value?.chunks.map(chunk => {
        const selected = chunk.id === target.chunk?.id;
        return <article className="kb-chunk" data-selected={selected} key={chunk.id} ref={selected ? anchor : undefined}>
          <header><strong>{coordinate(chunk)}</strong>{selected && <span className="kb-pill">检索命中</span>}<span>第 {chunk.paragraphStart}{chunk.paragraphEnd === chunk.paragraphStart ? '' : `–${chunk.paragraphEnd}`} 段</span></header>
          {!!chunk.headingPath?.length && <h3>{chunk.headingPath.join(' / ')}</h3>}<p>{chunk.text}</p>
        </article>;
      })}
    </div>
    <footer className="kb-pagination"><span>从第 {from} 片开始</span><div className="kb-actions">
      <button type="button" className="kb-button" disabled={from === 1 || chunks.loading} onClick={() => {
        setFrom(cursorHistory.at(-1) ?? Math.max(1, from - CHUNK_PAGE)); setCursorHistory(cursorHistory.slice(0, -1));
      }}><ChevronLeft size={15}/> 上一批</button>
      <button type="button" className="kb-button" disabled={chunks.loading || chunks.value?.nextFrom == null} onClick={() => {
        if (chunks.value?.nextFrom != null) { setCursorHistory([...cursorHistory, from]); setFrom(chunks.value.nextFrom); }
      }}>下一批 <ChevronRight size={15}/></button>
    </div></footer>
  </Dialog>;
}
