import { FileText, X } from 'lucide-react';
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { ApiError } from '../../lib/api';
import type { Chunk, DocumentStatus, KnowledgeDocument } from '../../lib/types.knowledge';

export const statuses: Record<DocumentStatus, string> = {
  pending: '等待处理', parsing: '正在解析', embedding: '正在索引',
  ready: '已就绪', degraded: '降级可用', failed: '处理失败', deleted: '已删除',
};
export const activeDocument = (status: DocumentStatus) => status === 'pending' || status === 'parsing' || status === 'embedding';
export const errorText = (error: unknown) => error instanceof Error ? error.message : '请求失败，请重试。';
export const requestError = (error: unknown) => error instanceof ApiError ? error.message :
  error instanceof TypeError ? '网络请求失败，请检查连接后重试。' : errorText(error);
export const count = new Intl.NumberFormat('zh-CN');
const when = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' });
export const timestamp = (time: string) => Number.isFinite(Date.parse(time)) ? when.format(new Date(time)) : '—';
export const coordinate = ({ page, ordinal }: Chunk) => page == null ? `[#${ordinal}]` : `[p${page} · #${ordinal}]`;
export const sizeText = (bytes: number) => bytes < 1024 ? `${bytes} B` :
  bytes < 1024 ** 2 ? `${(bytes / 1024).toFixed(1)} KB` : `${(bytes / 1024 ** 2).toFixed(1)} MB`;

export function ErrorNotice({ message, retry }: { message?: string; retry?: () => void }) {
  return message ? <div className="kb-error" role="alert"><span>{message}</span>{retry && <button type="button" className="kb-button" onClick={retry}>重试</button>}</div> : null;
}

export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return <div className="kb-empty"><FileText size={20}/><strong>{title}</strong>{children && <span>{children}</span>}</div>;
}

export function Dialog({ title, children, onClose, drawer = false }: { title: string; children: ReactNode; onClose: () => void; drawer?: boolean }) {
  const node = useRef<HTMLDialogElement>(null);
  const label = useId();
  useEffect(() => {
    const dialog = node.current!;
    dialog.showModal();
    return () => { dialog.close(); };
  }, []);
  return <dialog ref={node} className={`kb-dialog${drawer ? ' kb-drawer' : ''}`} aria-labelledby={label} onCancel={event => { event.preventDefault(); onClose(); }}>
    <header className="kb-dialog-head"><h2 id={label}>{title}</h2><button type="button" className="kb-icon-button" aria-label="关闭" onClick={onClose}><X size={18}/></button></header>
    {children}
  </dialog>;
}

export function DocumentProgress({ doc, compact = false }: { doc: KnowledgeDocument; compact?: boolean }) {
  return <div className={compact ? 'kb-progress kb-progress-compact' : 'kb-progress'}>
    <span className="kb-pill kb-status" data-status={doc.status}>{statuses[doc.status]}</span>
    {activeDocument(doc.status) && <div className="kb-progress-row"><progress aria-label={`${doc.name} 索引进度`} max={Math.max(1, doc.totalChunks)} value={doc.totalChunks > 0 ? doc.indexedChunks : undefined}/><span>{doc.indexedChunks}/{doc.totalChunks}</span></div>}
    {doc.errorMessage && <span className="kb-doc-error">{doc.errorMessage}</span>}
  </div>;
}

// Aborts reads on scope changes and keeps old data only when refreshing that same scope.
export function useRead<T>(load: (signal: AbortSignal) => Promise<T>) {
  const [version, setVersion] = useState(0);
  const refresh = useCallback(() => setVersion(value => value + 1), []);
  const [state, setState] = useState<{ load: typeof load; version: number; value?: T; error?: string }>();
  useEffect(() => {
    const abort = new AbortController();
    load(abort.signal).then(value => {
      if (!abort.signal.aborted) setState({ load, version, value });
    }).catch(error => {
      if (!abort.signal.aborted) setState(previous => ({ load, version, value: previous?.load === load ? previous.value : undefined, error: requestError(error) }));
    });
    return () => abort.abort();
  }, [load, version]);
  return {
    value: state?.load === load ? state.value : undefined,
    error: state?.load === load && state.version === version ? state.error : undefined,
    loading: state?.load !== load || state.version !== version,
    refresh,
  };
}
