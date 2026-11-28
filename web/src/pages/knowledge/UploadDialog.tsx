import { CheckCircle2, CircleAlert, FileText, Loader2, Trash2, UploadCloud } from 'lucide-react';
import { useRef, useState, type FormEvent } from 'react';
import { knowledgeApi } from '../../lib/knowledgeApi';
import type { KnowledgeDocument } from '../../lib/types.knowledge';
import { Dialog, ErrorNotice, requestError, sizeText } from './shared';

const sizeLimit = 32 * 1024 * 1024;
const concurrency = 2;

type QueueItem = { id: string; file: File; status: 'waiting' | 'uploading' | 'done' | 'error'; message?: string };

const accept = /\.(pdf|md|txt|docx)$/i;
let counter = 0;

export function UploadDialog({ session, onClose, onUploaded }: { session: string; onClose: () => void; onUploaded: (docs: KnowledgeDocument[]) => void }) {
  const [mode, setMode] = useState<'file' | 'text'>('file');
  const [queue, setQueue] = useState<QueueItem[]>([]);
  const [text, setText] = useState('');
  const [title, setTitle] = useState('');
  const [sessionId, setSessionId] = useState(session);
  const [source, setSource] = useState('');
  const [keepContent, setKeepContent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [warnings, setWarnings] = useState<string[]>([]);
  const [dragging, setDragging] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  const select = (files: FileList | File[] | null) => {
    if (!files || busy) return;
    const list = Array.from(files);
    if (!list.length) return;
    const rejected: string[] = [];
    const accepted: QueueItem[] = [];
    for (const file of list) {
      if (!accept.test(file.name)) { rejected.push(`${file.name}：格式不支持`); continue; }
      if (file.size === 0) { rejected.push(`${file.name}：空文件`); continue; }
      if (file.size > sizeLimit) { rejected.push(`${file.name}：超过 32 MB`); continue; }
      if (queue.some(item => item.file.name === file.name && item.file.size === file.size)) { rejected.push(`${file.name}：已在队列里`); continue; }
      accepted.push({ id: `q${++counter}`, file, status: 'waiting' });
    }
    if (accepted.length) setQueue(current => [...current, ...accepted]);
    setWarnings(rejected);
    setError(undefined);
  };

  const remove = (id: string) => setQueue(current => current.filter(item => item.id !== id));

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    if (mode === 'text') {
      if (!title.trim() || !text.trim()) { setError('请填写标题和正文。'); return; }
      if (new Blob([text]).size > sizeLimit) { setError('粘贴的文本不能超过 32 MB。'); return; }
    } else if (!queue.length) {
      setError('请先选择文件，可一次拖入多个。');
      return;
    }
    const sourceUrl = source.trim();
    if (sourceUrl && !/^https?:\/\//i.test(sourceUrl)) { setError('网页来源须以 http:// 或 https:// 开头。'); return; }

    setBusy(true); setError(undefined);
    const options = { sessionId: sessionId.trim() || undefined, keepContent, sourceUrl: sourceUrl || undefined };
    try {
      if (mode === 'text') {
        const doc = await knowledgeApi.upload({ ...options, title: title.trim(), text });
        onUploaded([doc]);
        return;
      }
      const pending = queue.filter(item => item.status !== 'done');
      const done: KnowledgeDocument[] = [];
      let cursor = 0;
      const worker = async () => {
        while (cursor < pending.length) {
          const item = pending[cursor++];
          setQueue(current => current.map(row => row.id === item.id ? { ...row, status: 'uploading', message: undefined } : row));
          try {
            const doc = await knowledgeApi.upload({ ...options, file: item.file });
            done.push(doc);
            setQueue(current => current.map(row => row.id === item.id ? { ...row, status: 'done' } : row));
          } catch (cause) {
            const message = requestError(cause);
            setQueue(current => current.map(row => row.id === item.id ? { ...row, status: 'error', message } : row));
          }
        }
      };
      await Promise.all(Array.from({ length: Math.min(concurrency, pending.length) }, () => worker()));
      if (done.length) onUploaded(done);
      if (done.length !== pending.length) setError(`${pending.length - done.length} 个文件失败，可在列表里重试。`);
    } catch (cause) {
      setError(requestError(cause));
    } finally { setBusy(false); }
  }

  const waiting = queue.filter(item => item.status === 'waiting' || item.status === 'error').length;
  const finished = queue.filter(item => item.status === 'done').length;
  const retryFailed = () => setQueue(current => current.map(item => item.status === 'error' ? { ...item, status: 'waiting', message: undefined } : item));

  return <Dialog title="上传文档" onClose={() => { if (!busy) onClose(); }}>
    <form className="kb-dialog-body kb-stack" onSubmit={event => void submit(event)}>
      <div className="kb-switch" role="group" aria-label="导入方式">
        <button type="button" className="kb-button" aria-pressed={mode === 'file'} disabled={busy} onClick={() => { setMode('file'); setError(undefined); }}>上传文件</button>
        <button type="button" className="kb-button" aria-pressed={mode === 'text'} disabled={busy} onClick={() => { setMode('text'); setError(undefined); }}>粘贴文本</button>
      </div>

      {mode === 'file' ? <>
        <input className="kb-file-input" ref={input} type="file" multiple accept=".pdf,.md,.txt,.docx" onChange={event => { select(event.target.files); event.target.value = ''; }} tabIndex={-1}/>
        <button type="button" className="kb-dropzone" disabled={busy} data-dragging={dragging} onClick={() => input.current?.click()}
          onDragOver={event => { event.preventDefault(); if (!busy) setDragging(true); }} onDragLeave={() => setDragging(false)}
          onDrop={event => { event.preventDefault(); setDragging(false); select(event.dataTransfer.files); }}>
          <UploadCloud size={26}/>
          <strong>{queue.length ? `再加几个文件（已选 ${queue.length} 个）` : '拖拽一个或多个文件到这里，或点击选择'}</strong>
          <span>PDF / MD / TXT / DOCX · 单个最大 32 MB · 支持批量，队列里最多 {concurrency} 个并行上传</span>
        </button>

        {queue.length > 0 && <div className="kb-queue">
          <header><span>共 {queue.length} 个 · 完成 {finished} · 待上传 {waiting}</span>{queue.some(item => item.status === 'error') && <button type="button" className="kb-button" disabled={busy} onClick={retryFailed}>重试失败项</button>}</header>
          <ul>{queue.map(item => <li key={item.id} data-status={item.status}>
            <span className="kb-queue-icon">{item.status === 'uploading' ? <Loader2 size={15} className="kb-spin"/> : item.status === 'done' ? <CheckCircle2 size={15}/> : item.status === 'error' ? <CircleAlert size={15}/> : <FileText size={15}/>}</span>
            <span className="kb-queue-name">{item.file.name}<small>{sizeText(item.file.size)}{item.message ? ` · ${item.message}` : item.status === 'uploading' ? ' · 正在上传与索引' : item.status === 'done' ? ' · 已入库' : ''}</small></span>
            <button type="button" className="kb-icon-button" title="从队列移除" disabled={busy || item.status === 'uploading'} onClick={() => remove(item.id)}><Trash2 size={14}/></button>
          </li>)}</ul>
        </div>}
      </> : <>
        <label className="kb-field">标题<input value={title} required disabled={busy} onChange={event => setTitle(event.target.value)} placeholder="例如：项目回顾笔记"/></label>
        <label className="kb-field">正文<textarea rows={6} value={text} required disabled={busy} onChange={event => setText(event.target.value)} placeholder="在这里粘贴要索引的文本"/></label>
      </>}

      <div className="kb-field-grid">
        <label className="kb-field">关联会话（可选）<input value={sessionId} disabled={busy} onChange={event => setSessionId(event.target.value)} placeholder="会话 ID，留空为全局"/></label>
        <label className="kb-field">网页来源（可选）<input type="url" value={source} disabled={busy} onChange={event => setSource(event.target.value)} placeholder="https://…"/></label>
      </div>
      <p className="kb-muted kb-hint">网页来源仅作标记，不会请求该地址。</p>
      <label className="kb-check"><input type="checkbox" checked={keepContent} disabled={busy} onChange={event => setKeepContent(event.target.checked)}/> 保留原件</label>
      {warnings.length > 0 && <p className="kb-hint kb-warn" role="status">已跳过 {warnings.length} 个：{warnings.slice(0, 4).join('；')}{warnings.length > 4 ? ' 等' : ''}</p>}
      <ErrorNotice message={error}/>
      <footer className="kb-actions">
        <button type="button" className="kb-button" onClick={onClose} disabled={busy}>取消</button>
        <button type="submit" className="kb-button kb-primary" disabled={busy || (mode === 'file' && !queue.length)}>
          <UploadCloud size={15}/>{busy ? '正在上传…' : mode === 'file' ? `上传并索引${queue.length > 1 ? ` ${queue.length} 个` : ''}` : '上传并索引'}
        </button>
      </footer>
    </form>
  </Dialog>;
}