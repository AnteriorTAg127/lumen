import { Activity, Brain, GitBranch, Layers3, Wrench, X } from 'lucide-react';
import { lazy, Suspense, useEffect, useId, useRef, useState } from 'react';
import type { ContextStatus, ToolLog, Usage } from '../lib/types';
import { ContextPanel } from './inspector/ContextPanel';
import { MemoryPanel } from './inspector/MemoryPanel';
import { StatsPanel } from './inspector/StatsPanel';
import { ToolsPanel } from './inspector/ToolsPanel';
import './inspector/inspector.css';

const TracePanel = lazy(() => import('./cost/TracePanel').then(module => ({ default: module.TracePanel })));
const tabs = [{ id: 'context', label: '上下文', icon: Layers3 }, { id: 'tools', label: '工具', icon: Wrench }, { id: 'stats', label: '统计', icon: Activity }, { id: 'memory', label: '记忆', icon: Brain }, { id: 'trace', label: '追踪', icon: GitBranch }] as const;
const noTools: ToolLog[] = [];
type TabId = typeof tabs[number]['id'];
export interface InspectorProps {
  sessionId?: string;
  context?: ContextStatus;
  usage?: Usage | null;
  tools?: ToolLog[];
  streaming?: boolean;
  contextRevision?: number;
  traceRevision?: number;
  traceSelection?: { id: string };
  onSelectTrace?: (traceId: string | undefined) => void;
  onClose: () => void;
  onContextChange?: (context: ContextStatus) => void;
  onRefreshMessages?: () => Promise<void>;
  onJumpToMessage?: (seq: number) => void;
}

export function Inspector({ sessionId, context, usage, tools = noTools, streaming = false, contextRevision = 0, traceRevision = 0, traceSelection, onSelectTrace, onClose, onContextChange, onRefreshMessages, onJumpToMessage }: InspectorProps) {
  const [tab, setTab] = useState<TabId>(traceSelection ? 'trace' : 'context');
  useEffect(() => { if (traceSelection) setTab('trace'); }, [traceSelection]);
  const [revision, setRevision] = useState(0);
  const previousStream = useRef({ sessionId, streaming });
  const tabList = useRef<HTMLDivElement>(null);
  const id = useId();
  useEffect(() => {
    if (previousStream.current.sessionId === sessionId && previousStream.current.streaming && !streaming) setRevision(value => value + 1);
    previousStream.current = { sessionId, streaming };
  }, [sessionId, streaming]);
  const tabId = (key: TabId) => `${id}-${key}`;
  return <aside className="inspector lumen-inspector" aria-label="检查器">
    <div className="inspector-title"><span className="inspect-icon"><Activity size={16}/></span><h2>检查器</h2><button type="button" className="icon-button inspector-close" aria-label="关闭检查器" onClick={onClose}><X size={16}/></button></div>
    <div ref={tabList} className="inspector-tabs" role="tablist" aria-label="检查项目">{tabs.map(({ id: key, label, icon: Icon }, index) => <button key={key} id={tabId(key)} type="button" role="tab" tabIndex={tab === key ? 0 : -1} aria-controls={`${id}-panel`} aria-selected={tab === key} onKeyDown={event => {
      const count = tabs.length;
      const next = event.key === 'ArrowRight' ? (index + 1) % count : event.key === 'ArrowLeft' ? (index + count - 1) % count : event.key === 'Home' ? 0 : event.key === 'End' ? count - 1 : -1;
      if (next >= 0) { event.preventDefault(); setTab(tabs[next].id); tabList.current?.querySelectorAll('button')[next]?.focus(); }
    }} onClick={() => setTab(key)}><Icon size={14}/>{label}</button>)}</div>
    <div key={`${sessionId ?? 'empty'}/${tab}`} id={`${id}-panel`} className="inspector-body" role="tabpanel" aria-labelledby={tabId(tab)} tabIndex={0}>
      {tab === 'context' && <ContextPanel sessionId={sessionId} context={context?.sessionId === sessionId ? context : undefined} revision={revision + contextRevision} streaming={streaming} onContextChange={onContextChange} onRefreshMessages={onRefreshMessages} onJumpToMessage={onJumpToMessage}/>}
      {tab === 'tools' && <ToolsPanel sessionId={sessionId} live={tools} revision={revision}/>}
      {tab === 'stats' && <StatsPanel sessionId={sessionId} usage={usage} revision={revision}/>}
      {tab === 'trace' && <Suspense fallback={<p role="status">正在加载追踪面板…</p>}><TracePanel sessionId={sessionId} revision={traceRevision + revision} selectedId={traceSelection?.id} onSelect={traceId => onSelectTrace?.(traceId)}/></Suspense>}
      {tab === 'memory' && <MemoryPanel sessionId={sessionId} revision={revision}/>}
    </div>
  </aside>;
}
