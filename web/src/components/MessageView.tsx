import { Brain, Check, ChevronRight, Clipboard, Copy, Download, FileText, GitBranch, Quote, RotateCcw, Terminal, Trash2, TriangleAlert, Volume2, VolumeX } from 'lucide-react';
import { Children, isValidElement, lazy, Suspense, memo, useEffect, useState, type ReactNode } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import hljs from 'highlight.js/lib/core';
import javascript from 'highlight.js/lib/languages/javascript';
import typescript from 'highlight.js/lib/languages/typescript';
import json from 'highlight.js/lib/languages/json';
import python from 'highlight.js/lib/languages/python';
import bash from 'highlight.js/lib/languages/bash';
import { insertDraft, quoteBlock } from '../lib/composer';
import { number, percent, time } from '../lib/format';
import { canSpeak, useSpeech } from '../lib/speech';
import type { ContentPart, Message, ToolCall } from '../lib/types';
import type { LiveTool } from '../store/useChat';
import { DiffTitle, FileDiffView, getCommittedDiff } from './FileDiffView';
import { LumenMark } from './Sidebar';

const Lightbox = lazy(() => import('./Lightbox'));

for (const [name, language] of Object.entries({ javascript, typescript, json, python, bash })) hljs.registerLanguage(name, language);
const toolLabels: Record<string, string> = { pending: '等待执行', approval: '等待审批', running: '执行中', complete: '已完成', error: '未成功', cancelled: '已停止' };
export const pretty = (value: unknown) => typeof value === 'string' ? value : JSON.stringify(value, null, 2) ?? '—';
export const anchorOf = (seq: number) => `m${String(seq).padStart(5, '0')}`;
async function writeClipboard(text: string) {
  try { await navigator.clipboard.writeText(text); }
  catch {
    const node = document.createElement('textarea');
    node.value = text; node.setAttribute('readonly', ''); node.style.position = 'fixed'; node.style.opacity = '0';
    document.body.append(node); node.select(); document.execCommand('copy'); node.remove();
  }
}
function CodeBlock({ children }: { children?: ReactNode }) {
  const code = Children.toArray(children).find(isValidElement<{ className?: string; children?: ReactNode }>);
  const source = String(code?.props.children ?? '').replace(/\n$/, '');
  const language = code?.props.className?.match(/language-([\w+-]+)/)?.[1] ?? 'text';
  const highlighted = hljs.getLanguage(language) ? hljs.highlight(source, { language, ignoreIllegals: true }).value : undefined;
  const [copied, setCopied] = useState(false);
  useEffect(() => { if (!copied) return; const timer = setTimeout(() => setCopied(false), 1800); return () => clearTimeout(timer); }, [copied]);
  const copy = async () => { await writeClipboard(source); setCopied(true); };
  return <div className="code-block"><div><span><Terminal size={13}/>{language}</span><button className="icon-button" title="复制代码" onClick={() => void copy()}>{copied ? <Check size={14}/> : <Clipboard size={14}/>}</button></div><pre>{highlighted === undefined ? <code>{source}</code> : <code dangerouslySetInnerHTML={{ __html: highlighted }}/>}</pre></div>;
}
export function Markdown({ text }: { text: string }) {
  return <ReactMarkdown className="markdown" remarkPlugins={[remarkGfm]} skipHtml components={{ pre: ({ children }) => <CodeBlock>{children}</CodeBlock>, a: ({ href, children }) => <a href={href} target="_blank" rel="noopener noreferrer">{children}</a>, img: ({ alt }) => <span>[图片：{alt ?? '未命名'}]</span> }}>{text}</ReactMarkdown>;
}
export type MessageTool = { call: ToolCall; live?: LiveTool; output?: Message };
const textOf = (message: Message | undefined) => message?.parts.filter(p => p.type === 'text').map(p => p.text).join('\n\n') ?? '';
function formattedArguments(value: unknown) {
  if (typeof value !== 'string') return pretty(value);
  try { return pretty(JSON.parse(value)); } catch { return value || '—'; }
}
function ToolView({ tool, assistant }: { tool: MessageTool; assistant: Message }) {
  const { call, live, output } = tool;
  const failed = !!live?.isError || output?.status === 'error' || !!output?.error;
  const status = failed ? 'error' : live?.status === 'pending' && output ? 'complete' : live?.status ?? (output ? 'complete' : assistant.status === 'cancelled' ? 'cancelled' : assistant.status === 'error' ? 'error' : assistant.status === 'complete' ? '' : 'pending');
  const result = live?.result ?? (output ? output.error || textOf(output) : null);
  const name = call.name || live?.name || '工具调用';
  const diff = !failed ? getCommittedDiff(live?.display) : undefined;
  const resultView = result !== null && <><label>结果{live?.durationMs != null && <span className="tool-duration">{live.durationMs} ms</span>}</label><pre className={failed ? 'tool-error-text' : undefined}>{result || '无文本结果'}</pre></>;
  return <details className={`tool-card${failed ? ' tool-card-error' : diff ? ' tool-card-diff' : ''}`} open={failed || undefined}>
    <summary><ChevronRight size={15} className="details-chevron"/><span className="feature-icon cyan"><GitBranch size={15}/></span>{diff ? <DiffTitle {...diff}/> : <code>{name}</code>}<span className={`tool-state ${status === 'error' ? 'danger-text' : ''}`}>{toolLabels[status] ?? '调用记录'}</span></summary>
    <div className="tool-body">
      {diff && <FileDiffView key={diff.stageId} diff={diff.diff}/>}
      {failed && resultView}
      <label>参数{diff && <> · <code>{name}</code></>}</label><pre>{formattedArguments(live?.args ?? call.arguments)}</pre>
      {!failed && resultView}
    </div>
  </details>;
}
const attachment = (part: ContentPart): part is Extract<ContentPart, { type: 'file' | 'image' }> => part.type === 'image' || part.type === 'file';
const inlinePattern = /^image\/(?:png|jpeg|gif|webp|avif)$/i;
function imageSource(part: Extract<ContentPart, { type: 'image' }>) {
  if (part.data.startsWith('data:')) return /^data:image\/(?:png|jpeg|gif|webp|avif);base64,/i.test(part.data) ? part.data : '';
  return /^[A-Za-z0-9+/=\s]+$/.test(part.data) ? `data:${part.mime};base64,${part.data}` : '';
}
function Attachments({ parts, onDownload, onOpen }: { parts: ContentPart[]; onDownload: (path: string, name: string) => void; onOpen: (index: number) => void }) {
  const values = parts.filter(attachment);
  if (!values.length) return null;
  let cursor = 0;
  return <div className="attachment-list message-files">{values.map((part, index) => {
    if (part.type === 'image' && inlinePattern.test(part.mime)) {
      const src = imageSource(part);
      if (src) {
        const position = cursor;
        cursor += 1;
        return <button type="button" className="message-image-button" key={index} title="点击查看大图" onClick={() => onOpen(position)}>
          <img className="message-image" src={src} alt={part.name || '图片附件'} loading="lazy"/>
        </button>;
      }
    }
    if (part.type === 'file' && /^f_[0-9a-f]{32}(?:\.[^/]+)?$/i.test(part.path)) return <button className="file-chip" key={index} type="button" title={`下载 ${part.name}`} onClick={() => onDownload(part.path, part.name)}><FileText size={14}/>{part.name}<Download size={12}/></button>;
    return <span className="file-chip" key={index}><FileText size={14}/>{part.name || '图片附件'}</span>;
  })}</div>;
}
type Props = {
  message: Message; traceId?: string; onTrace?: (id: string) => void; tools?: MessageTool[]; showReasoning: boolean; canEdit: boolean;
  onRegenerate: (message: Message) => void; onDelete: (message: Message) => void; onDownload: (path: string, name: string) => void;
};
export const MessageView = memo(function MessageView({ message: m, tools = [], showReasoning, canEdit, onRegenerate, onDelete, onDownload, traceId, onTrace }: Props) {
  const reasoning = showReasoning ? m.parts.filter(p => p.type === 'reasoning').map(p => p.text).join('') : '';
  const text = textOf(m);
  const { speakingId, speak, stop } = useSpeech();
  const speaking = speakingId === m.id;
  const [copied, setCopied] = useState<'' | 'text' | 'anchor'>('');
  const [lightbox, setLightbox] = useState<number>();
  const images = m.parts.filter((part): part is Extract<ContentPart, { type: 'image' }> => part.type === 'image' && inlinePattern.test(part.mime))
    .map(part => ({ src: imageSource(part), name: part.name || '图片附件' }))
    .filter(image => !!image.src);
  useEffect(() => { if (!copied) return; const timer = setTimeout(() => setCopied(''), 1600); return () => clearTimeout(timer); }, [copied]);
  const copy = async (value: string, kind: 'text' | 'anchor') => { await writeClipboard(value); setCopied(kind); };
  const quote = () => { insertDraft(quoteBlock(m.seq, text || m.parts.map(part => part.type === 'image' ? '[图片]' : part.type === 'file' ? `[附件 ${part.name}]` : '').join(' ')), 'prepend'); };
  const editable = m.role !== 'tool' && m.role !== 'system';
  const actions = editable && <span className="message-actions" role="group" aria-label="消息操作">
    {!!text && <button className="icon-button" type="button" title={copied === 'text' ? '已复制' : '复制内容'} onClick={() => void copy(text, 'text')}>{copied === 'text' ? <Check size={14}/> : <Copy size={14}/>}</button>}
    <button className="icon-button" type="button" title="引用到输入框" onClick={quote}><Quote size={14}/></button>
    {canSpeak() && !!text && <button className={`icon-button${speaking ? ' is-active' : ''}`} type="button" title={speaking ? '停止朗读' : '朗读'} aria-pressed={speaking} onClick={() => speaking ? stop() : speak(text, m.id)}>{speaking ? <VolumeX size={14}/> : <Volume2 size={14}/>}</button>}
    {m.role === 'assistant' && canEdit && <button className="icon-button" type="button" title="重新生成此回复" onClick={() => onRegenerate(m)}><RotateCcw size={14}/></button>}
    {canEdit && <button className="icon-button" type="button" title="删除此消息及后续消息" onClick={() => onDelete(m)}><Trash2 size={14}/></button>}
  </span>;
  const anchor = <button type="button" className="message-anchor" title="复制消息锚点" onClick={() => void copy(anchorOf(m.seq), 'anchor')}>{copied === 'anchor' ? '已复制' : anchorOf(m.seq)}</button>;
  const lightboxLayer = lightbox !== undefined && images.length > 0 && <Suspense fallback={null}><Lightbox images={images} index={lightbox} onClose={() => setLightbox(undefined)}/></Suspense>;
  if (m.role === 'user') return <article data-message-id={m.id} id={`message-${m.seq}`} tabIndex={-1} className="message message-user"><div className="message-author">{actions}<time dateTime={m.createdAt}>{time(m.createdAt)}</time>{anchor}<strong>你</strong></div><div className="user-bubble">{text}<Attachments parts={m.parts} onDownload={onDownload} onOpen={setLightbox}/></div>{lightboxLayer}</article>;
  return <article data-message-id={m.id} id={`message-${m.seq}`} tabIndex={-1} className="message message-assistant"><span className="assistant-avatar"><LumenMark/></span><div className="assistant-content"><div className="message-author"><strong>{m.role === 'assistant' ? 'Lumen' : m.role === 'tool' ? m.name || '工具' : '系统'}</strong><time dateTime={m.createdAt}>{time(m.createdAt)}</time>{anchor}{actions}{m.role === 'assistant' && traceId && onTrace && <button type="button" className="trace-message-link" onClick={() => onTrace(traceId)}><GitBranch size={12}/> Trace</button>}</div>
    {reasoning && <details className="reasoning"><summary><ChevronRight size={14} className="details-chevron"/><Brain size={15}/> 思考过程</summary><div className="reasoning-text">{reasoning}</div></details>}
    {tools.map((tool, index) => <ToolView key={index} tool={tool} assistant={m}/>)}
    {text && (m.role === 'tool' ? <pre className="standalone-tool-result">{text}</pre> : <Markdown text={text}/>)}
    <Attachments parts={m.parts} onDownload={onDownload} onOpen={setLightbox}/>
    {lightboxLayer}
    {m.status === 'streaming' && <span className="cursor" aria-label="正在生成"/>}
    {m.status === 'error' && <p className="message-local-status error-label"><TriangleAlert size={14}/> {m.error || '生成未完成'}</p>}
    {m.status === 'cancelled' && <p className="message-local-status muted">已停止生成</p>}
    {m.role === 'assistant' && m.usage && <div className="message-usage" aria-label="消息用量">
      <span>{number(m.usage.totalTokens)} token</span>
      {m.usage.ttftMs !== null && <span>首字 {number(m.usage.ttftMs)} ms</span>}
      {m.usage.tokensPerSec !== null && <span>{number(Math.round(m.usage.tokensPerSec * 10) / 10)} tok/s</span>}
      {m.usage.promptTokens > 0 && <span>缓存命中 {percent(m.usage.cachedTokens / m.usage.promptTokens)}</span>}
    </div>}
  </div></article>;
});
