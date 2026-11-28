import { BookOpen, CheckCircle2, CircleAlert, Trash2, Upload, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { knowledgeApi } from '../../lib/knowledgeApi';
import type { AppSettings } from '../../lib/types';
import type { KnowledgeDocument } from '../../lib/types.knowledge';
import { DocumentDetail, DocumentList, DocumentWatcher, PAGE_SIZE, useDocuments, type DocumentTarget, type StatusFilter } from './Documents';
import { KnowledgeSearch, SearchForm, type SearchRequest } from './KnowledgeSearch';
import { EmbeddingPanel } from './EmbeddingPanel';
import { KnowledgeStats } from './KnowledgeStats';
import { MemoryGraph } from './MemoryGraph';
import { activeDocument, Dialog, ErrorNotice, requestError } from './shared';
import { UploadDialog } from './UploadDialog';
import './knowledge.css';

export function KnowledgePage({ settings, onSettingsChange }: { settings?: AppSettings; onSettingsChange: (next: AppSettings) => void }): JSX.Element {
  const [session, setSession] = useState('');
  const [status, setStatus] = useState<StatusFilter>('');
  const [page, setPage] = useState(0);
  const [upload, setUpload] = useState(false);
  const [target, setTarget] = useState<DocumentTarget>();
  const [pendingDelete, setPendingDelete] = useState<KnowledgeDocument>();
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string>();
  const [search, setSearch] = useState<SearchRequest>();
  const [updates, setUpdates] = useState<Record<string, KnowledgeDocument>>({});
  const [optimistic, setOptimistic] = useState<KnowledgeDocument>();
  const [removed, setRemoved] = useState<Set<string>>(new Set());
  const [pollErrors, setPollErrors] = useState<Record<string, string>>({});
  const [revision, setRevision] = useState(0);
  const [toast, setToast] = useState<{ message: string; error: boolean }>();
  const documents = useDocuments(session, status, page);
  const notify = useCallback((message: string, error = false) => setToast({ message, error }), []);
  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(undefined), toast.error ? 9000 : 5000);
    return () => clearTimeout(timer);
  }, [toast]);

  const matching = optimistic && page === 0 && (!optimistic.sessionId || optimistic.sessionId === session) && !status && !removed.has(optimistic.id) ? optimistic : undefined;
  const visible = documents.value || matching ? [
    ...(matching && !documents.value?.some(doc => doc.id === matching.id) ? [matching] : []),
    ...(documents.value ?? []),
  ].filter(doc => !removed.has(doc.id)).map(doc => updates[doc.id] && updates[doc.id].updatedAt >= doc.updatedAt ? updates[doc.id] : doc) : undefined;
  const watched = useMemo(() => {
    const next = new Map<string, KnowledgeDocument>();
    for (const doc of [...(documents.value ?? []), ...(optimistic ? [optimistic] : [])]) {
      const cached = updates[doc.id];
      const current = cached && cached.updatedAt >= doc.updatedAt ? cached : doc;
      if (!removed.has(doc.id) && activeDocument(current.status)) next.set(doc.id, current);
    }
    return [...next.values()];
  }, [documents.value, optimistic, removed, updates]);
  const refreshDocuments = documents.refresh;
  const update = useCallback((doc: KnowledgeDocument) => {
    setUpdates(current => ({ ...current, [doc.id]: doc }));
    if (!activeDocument(doc.status)) {
      refreshDocuments(); setRevision(value => value + 1);
    }
  }, [refreshDocuments]);
  const pollError = useCallback((id: string, message?: string) => setPollErrors(previous => {
    if (previous[id] === message) return previous;
    const next = { ...previous };
    if (message) next[id] = message; else delete next[id];
    return next;
  }), []);
  function uploaded(docs: KnowledgeDocument[]) {
    if (!docs.length) return;
    setUpload(false);
    setOptimistic(docs[0]);
    setSession(docs[0].sessionId ?? ''); setStatus(''); setPage(0);
    setUpdates(current => { const next = { ...current }; for (const doc of docs) next[doc.id] = doc; return next; });
    documents.refresh(); setRevision(value => value + 1);
    notify(docs.length === 1 ? `已上传「${docs[0].name}」。` : `已上传 ${docs.length} 个文档，索引在后台继续。`);
  }
  function requestDelete(doc: KnowledgeDocument) { setPendingDelete(doc); setDeleteError(undefined); }
  async function confirmDelete() {
    if (!pendingDelete || deleting) return;
    setDeleting(true); setDeleteError(undefined);
    try {
      await knowledgeApi.deleteDocument(pendingDelete.id, pendingDelete.sessionId ?? undefined);
      setRemoved(previous => new Set(previous).add(pendingDelete.id));
      if (target?.id === pendingDelete.id) setTarget(undefined);
      if (optimistic?.id === pendingDelete.id) setOptimistic(undefined);
      setPendingDelete(undefined); documents.refresh(); setRevision(value => value + 1); notify(`已删除「${pendingDelete.name}」。`);
    } catch (cause) { setDeleteError(requestError(cause)); }
    finally { setDeleting(false); }
  }

  return <section className="section-page knowledge-page"><div className="page-inner kb-page">
    <header className="kb-hero">
      <div className="kb-hero-main"><div className="kb-hero-icon"><BookOpen size={23}/></div><div><span className="kb-eyebrow">知识与记忆</span><h1>知识库</h1><p>导入文档、检索分片，并查看记忆之间的关系。</p></div><button type="button" className="kb-button kb-primary kb-upload" onClick={() => setUpload(true)}><Upload size={17}/> 上传文档</button></div>
      <SearchForm session={session} submit={setSearch}/>
    </header>
    {search && <KnowledgeSearch request={search} open={setTarget} close={() => setSearch(undefined)}/>}
    <EmbeddingPanel settings={settings} onChange={onSettingsChange} notify={notify}/>
    <div className="kb-columns">
      <DocumentList docs={visible?.slice(0, PAGE_SIZE)} session={session} setSession={value => { setSession(value); setPage(0); }} status={status} setStatus={value => { setStatus(value); setPage(0); }} page={page} setPage={setPage} hasNext={(documents.value?.length ?? 0) > PAGE_SIZE} loading={documents.loading} error={documents.error} retry={documents.refresh} open={doc => setTarget({ id: doc.id, sessionId: doc.sessionId ?? undefined })} remove={requestDelete} upload={() => setUpload(true)} pollErrors={pollErrors}/>
      <KnowledgeStats revision={revision} notify={notify}/>
    </div>
    <MemoryGraph session={session} notify={notify}/>
    {watched.map(doc => <DocumentWatcher key={doc.id} id={doc.id} sessionId={doc.sessionId} onUpdate={update} onError={pollError}/>)}
    {target && <DocumentDetail key={`${target.id}:${target.chunk?.id ?? ''}`} target={target} snapshot={updates[target.id]} onClose={() => setTarget(undefined)} onDelete={requestDelete}/>}
    {upload && <UploadDialog session={session} onClose={() => setUpload(false)} onUploaded={uploaded}/>}
    {pendingDelete && <Dialog title="删除文档？" onClose={() => { if (!deleting) setPendingDelete(undefined); }}><div className="kb-dialog-body kb-stack"><p>确定删除「{pendingDelete.name}」及其分片和索引？此操作不可撤销。</p><ErrorNotice message={deleteError}/><footer className="kb-actions"><button type="button" className="kb-button" disabled={deleting} onClick={() => setPendingDelete(undefined)}>取消</button><button type="button" className="kb-button kb-danger" disabled={deleting} onClick={() => void confirmDelete()}><Trash2 size={16}/>{deleting ? '正在删除…' : '确认删除'}</button></footer></div></Dialog>}
    {toast && <div className="kb-toast" data-error={toast.error} role={toast.error ? 'alert' : 'status'}>{toast.error ? <CircleAlert size={18}/> : <CheckCircle2 size={18}/>}<span>{toast.message}</span><button type="button" className="kb-icon-button" aria-label="关闭提示" onClick={() => setToast(undefined)}><X size={16}/></button></div>}
  </div></section>;
}
