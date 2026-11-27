import { Brain, Check, ChevronRight, Clipboard, Download, FileText, GitBranch, RotateCcw, Terminal, Trash2, TriangleAlert } from 'lucide-react';
import { Children, isValidElement, memo, useEffect, useState, type ReactNode } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import hljs from 'highlight.js/lib/core';
import javascript from 'highlight.js/lib/languages/javascript';
import typescript from 'highlight.js/lib/languages/typescript';
import json from 'highlight.js/lib/languages/json';
import python from 'highlight.js/lib/languages/python';
import bash from 'highlight.js/lib/languages/bash';
import { number, percent, time } from '../lib/format';
import type { ContentPart, Message, ToolCall } from '../lib/types';
import type { LiveTool } from '../store/useChat';
import { DiffTitle, FileDiffView, getCommittedDiff } from './FileDiffView';
import { LumenMark } from './Sidebar';

for (const [name, language] of Object.entries({ javascript, typescript, json, python, bash })) hljs.registerLanguage(name, language);
const toolLabels: Record<string, string> = { pending: '等待执行', approval: '等待审批', running: '执行中', complete: '已完成', error: '未成功', cancelled: '已停止' };
export const pretty = (value: unknown) => typeof value === 'string' ? value : JSON.stringify(value, null, 2) ?? '—';
function CodeBlock({ children }: { children?: ReactNode }) {
  const code = Children.toArray(children).find(isValidElement<{ className?: string; children?: ReactNode }>);
  const source = String(code?.props.children ?? '').replace(/\n$/, '');
  const language = code?.props.className?.match(/language-([\w+-]+)/)?.[1] ?? 'text';
  const highlighted = hljs.getLanguage(language) ? hljs.highlight(source, { language, ignoreIllegals: true }).value : undefined;
  const [copied, setCopied] = useState(false);
  useEffect(() => { if (!copied) return; const timer = setTimeout(() => setCopied(false), 1800); return () => clearTimeout(timer); }, [copied]);
  const copy = async () => {
    try { await navigator.clipboard.writeText(source); }
    catch { const node = document.createElement('textarea'); node.value = source; document.body.append(node); node.select(); document.execCommand('copy'); node.remove(); }
    setCopied(true);
  };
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
function Attachments({ parts, onDownload }: { parts: ContentPart[]; onDownload: (path: string, name: string) => void }) {
  const values = parts.filter(attachment);
  if (!values.length) return null;
  return <div className="attachment-list message-files">{values.map((part, index) => {
    if (part.type === 'image' && /^image\/(?:png|jpeg|gif|webp|avif)$/i.test(part.mime)) {
      const src = part.data.startsWith('data:') ? /^data:image\/(?:png|jpeg|gif|webp|avif);base64,/i.test(part.data) ? part.data : '' : /^[A-Za-z0-9+/=\s]+$/.test(part.data) ? `data:${part.mime};base64,${part.data}` : '';
      if (src) return <img className="message-image" key={index} src={src} alt={part.name || '图片附件'} loading="lazy"/>;
    }
    if (part.type === 'file' && /^f_[0-9a-f]{32}(?:\.[^/]+)?$/i.test(part.path)) return <button className="file-chip" key={index} type="button" title={`下载 ${part.name}`} onClick={() => onDownload(part.path, part.name)}><FileText size={14}/>{part.name}<Download size={12}/></button>;
    return <span className="file-chip" key={index}><FileText size={14}/>{part.name || '图片附件'}</span>;
  })}</div>;
}
export const MessageView = memo(function MessageView({ message: m, tools = [], showReasoning, canEdit, onRegenerate, onDelete, onDownload, traceId, onTrace }: { message: Message; traceId?: string; onTrace?: (id: string) => void; tools?: MessageTool[]; showReasoning: boolean; canEdit: boolean; onRegenerate: (message: Message) => void; onDelete: (message: Message) => void; onDownload: (path: string, name: string) => void }) {
  const reasoning = showReasoning ? m.parts.filter(p => p.type === 'reasoning').map(p => p.text).join('') : '';
  const text = textOf(m);
  const actions = canEdit && m.role !== 'tool' && m.role !== 'system' && <span className="message-actions">
    {m.role === 'assistant' && <button className="icon-button" type="button" title="重新生成此回复" onClick={() => onRegenerate(m)}><RotateCcw size={14}/></button>}
    <button className="icon-button" type="button" title="删除此消息及后续消息" onClick={() => onDelete(m)}><Trash2 size={14}/></button>
  </span>;
  if (m.role === 'user') return <article id={`message-${m.seq}`} tabIndex={-1} className="message message-user"><div className="message-author">{actions}<time dateTime={m.createdAt}>{time(m.createdAt)}</time><strong>你</strong></div><div className="user-bubble">{text}<Attachments parts={m.parts} onDownload={onDownload}/></div></article>;
  return <article id={`message-${m.seq}`} tabIndex={-1} className="message message-assistant"><span className="assistant-avatar"><LumenMark/></span><div className="assistant-content"><div className="message-author"><strong>{m.role === 'assistant' ? 'Lumen' : m.role === 'tool' ? m.name || '工具' : '系统'}</strong><time dateTime={m.createdAt}>{time(m.createdAt)}</time>{actions}{m.role === 'assistant' && traceId && onTrace && <button type="button" className="trace-message-link" onClick={() => onTrace(traceId)}><GitBranch size={12}/> Trace</button>}</div>
    {reasoning && <details className="reasoning"><summary><ChevronRight size={14} className="details-chevron"/><Brain size={15}/> 思考过程</summary><div className="reasoning-text">{reasoning}</div></details>}
    {tools.map((tool, index) => <ToolView key={index} tool={tool} assistant={m}/>)}
    {text && (m.role === 'tool' ? <pre className="standalone-tool-result">{text}</pre> : <Markdown text={text}/>)}
    <Attachments parts={m.parts} onDownload={onDownload}/>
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
