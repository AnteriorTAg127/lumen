import { FileText, UploadCloud } from 'lucide-react';
import { useRef, useState, type FormEvent } from 'react';
import { knowledgeApi } from '../../lib/knowledgeApi';
import type { KnowledgeDocument } from '../../lib/types.knowledge';
import { Dialog, ErrorNotice, requestError, sizeText } from './shared';

const sizeLimit = 32 * 1024 * 1024;

export function UploadDialog({ session, onClose, onUploaded }: { session: string; onClose: () => void; onUploaded: (doc: KnowledgeDocument) => void }) {
  const [mode, setMode] = useState<'file' | 'text'>('file');
  const [file, setFile] = useState<File>();
  const [text, setText] = useState('');
  const [title, setTitle] = useState('');
  const [sessionId, setSessionId] = useState(session);
  const [source, setSource] = useState('');
  const [keepContent, setKeepContent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [dragging, setDragging] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  const select = (files: FileList | null) => {
    if (!files?.length || busy) return;
    if (files.length !== 1) { setError('一次请选择一个文件。'); return; }
    const next = files[0];
    if (!/\.(pdf|md|txt|docx)$/i.test(next.name)) { setError('请选择 PDF、Markdown、TXT 或 DOCX 文件。'); return; }
    if (next.size === 0 || next.size > sizeLimit) { setError('请选择非空且不超过 32 MB 的文件。'); return; }
    setFile(next); setError(undefined);
  };
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    if (mode === 'file' && !file) { setError('请先选择文件。'); return; }
    if (mode === 'text') {
      if (!title.trim() || !text.trim()) { setError('请填写标题和正文。'); return; }
      if (new Blob([text]).size > sizeLimit) { setError('粘贴的文本不能超过 32 MB。'); return; }
    }
    const sourceUrl = source.trim();
    if (sourceUrl && !/^https?:\/\//i.test(sourceUrl)) { setError('网页来源须以 http:// 或 https:// 开头。'); return; }
    setBusy(true); setError(undefined);
    try {
      const options = { sessionId: sessionId.trim() || undefined, keepContent, sourceUrl: sourceUrl || undefined };
      const doc = await knowledgeApi.upload(mode === 'file' && file ? { ...options, file } : { ...options, title: title.trim(), text });
      onUploaded(doc);
    } catch (cause) { setError(requestError(cause)); }
    finally { setBusy(false); }
  }
  return <Dialog title="上传文档" onClose={() => { if (!busy) onClose(); }}>
    <form className="kb-dialog-body kb-stack" onSubmit={event => void submit(event)}>
      <div className="kb-switch" role="group" aria-label="导入方式">
        <button type="button" className="kb-button" aria-pressed={mode === 'file'} disabled={busy} onClick={() => { setMode('file'); setError(undefined); }}>上传文件</button>
        <button type="button" className="kb-button" aria-pressed={mode === 'text'} disabled={busy} onClick={() => { setMode('text'); setError(undefined); }}>粘贴文本</button>
      </div>
      {mode === 'file' ? <>
        <input className="kb-file-input" ref={input} type="file" accept=".pdf,.md,.txt,.docx" onChange={event => { select(event.target.files); event.target.value = ''; }} tabIndex={-1}/>
        <button type="button" className="kb-dropzone" disabled={busy} data-dragging={dragging} onClick={() => input.current?.click()}
          onDragOver={event => { event.preventDefault(); if (!busy) setDragging(true); }} onDragLeave={() => setDragging(false)}
          onDrop={event => { event.preventDefault(); setDragging(false); select(event.dataTransfer.files); }}>
          {file ? <FileText size={24}/> : <UploadCloud size={26}/>}
          <strong>{file?.name ?? '拖拽文件到这里，或点击选择'}</strong>
          <span>{file ? `${sizeText(file.size)} · 点击更换文件` : 'PDF / MD / TXT / DOCX · 单文件最大 32 MB'}</span>
        </button>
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
      <ErrorNotice message={error}/>
      <footer className="kb-actions"><button type="button" className="kb-button" onClick={onClose} disabled={busy}>取消</button><button type="submit" className="kb-button kb-primary" disabled={busy}><UploadCloud size={15}/>{busy ? '正在上传…' : '上传并索引'}</button></footer>
    </form>
  </Dialog>;
}
