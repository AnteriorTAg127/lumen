import { Braces, ChevronRight, CircleAlert, History, Play, Wrench } from 'lucide-react';
import { useCallback, useMemo, useState } from 'react';
import { api } from '../../lib/api';
import type { Json, ToolLog, ToolSpec } from '../../lib/types';
import { DiffTitle, FileDiffView, getCommittedDiff } from '../FileDiffView';
import { InspectorDialog, Notice, Skeleton, count, errorText, pretty, timestamp, useResource } from './shared';

function mergeLogs(logs: ToolLog[], live: ToolLog[]) {
  const matched = new Set<number>();
  const merged = [...logs];
  for (const row of live) {
    const stamp = Date.parse(row.startedAt);
    const exact = logs.findIndex(candidate => candidate.id === row.id);
    // A provider may reuse a tool-call ID on a later turn; only pair nearby entries.
    const index = exact >= 0 ? exact : logs.reduce((best, candidate, candidateIndex) => {
      const delta = Math.abs(Date.parse(candidate.startedAt) - stamp);
      if (matched.has(candidateIndex) || candidate.callId !== row.callId || candidate.name !== row.name || !Number.isFinite(delta) || delta > 3000) return best;
      return best === -1 || delta < Math.abs(Date.parse(logs[best].startedAt) - stamp) ? candidateIndex : best;
    }, -1);
    if (index < 0) merged.push(row);
    else {
      matched.add(index);
      if (exact >= 0 || merged[index].finishedAt === null && row.finishedAt !== null) merged[index] = row;
      else if (row.display) merged[index] = { ...merged[index], display: row.display };
    }
  }
  return merged.sort((first, second) => Date.parse(second.startedAt) - Date.parse(first.startedAt));
}

function logLabel(row: ToolLog) {
  if (row.status === 'denied' || row.status === 'blocked') return '未批准';
  if (row.status === 'cancelled' || row.status === 'canceled') return '已取消';
  if (row.isError || row.status === 'error' || row.status === 'failed') return '失败';
  if (row.finishedAt || row.status === 'complete' || row.status === 'ok') return '完成';
  if (row.status === 'approval') return '待审批';
  if (row.status === 'pending' || row.status === 'queued') return '等待';
  return '运行中';
}

function ToolLogCard({ row }: { row: ToolLog }) {
  const diff = !row.isError ? getCommittedDiff(row.display) : undefined;
  const result = <><h4>结果</h4>{row.result === null ? <p className="ri-caption">暂无输出</p> : <pre className={`ri-pre${row.isError ? ' tool-error-text' : ''}`} tabIndex={0}>{row.result || '无输出'}</pre>}</>;
  return <details className={`tool-card ri-disclosure ri-tool-log${row.isError ? ' tool-card-error' : diff ? ' tool-card-diff' : ''}`} open={row.isError || undefined}>
    <summary><span className="feature-icon"><Wrench size={13}/></span>{diff ? <DiffTitle {...diff}/> : <code>{row.name}</code>}<span className={`tool-state${row.isError ? ' ri-danger' : ''}`}>{logLabel(row)}</span><ChevronRight size={14} className="details-chevron"/></summary>
    <div className="tool-body"><p className="ri-caption"><time dateTime={row.startedAt}>{timestamp(row.startedAt)}</time>{row.durationMs !== null ? ` · ${count(row.durationMs)} ms` : ''}</p>
      {diff && <FileDiffView key={diff.stageId} diff={diff.diff}/>}
      {row.isError && result}
      <h4>参数{diff && <> · <code>{row.name}</code></>}</h4><pre className="ri-pre" tabIndex={0}>{pretty(row.args)}</pre>
      {!row.isError && result}
    </div>
  </details>;
}

function ToolTrial({ tool, sessionId, onClose }: { tool: ToolSpec; sessionId?: string; onClose: () => void }) {
  const [input, setInput] = useState('');
  const [confirmed, setConfirmed] = useState(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const [result, setResult] = useState<Awaited<ReturnType<typeof api.callTool>>>();
  const sensitive = tool.dangerous || !tool.readOnly;
  const submit = async () => {
    if (pending || !input.trim() || sensitive && !confirmed) return;
    let args: Json;
    try { args = JSON.parse(input) as Json; }
    catch { setError('参数须为有效 JSON。'); return; }
    setPending(true); setConfirmed(false); setError(undefined); setResult(undefined);
    try { setResult(await api.callTool(tool.name, { sessionId, arguments: args })); }
    catch (cause) { setError(errorText(cause)); }
    finally { setPending(false); }
  };
  return <InspectorDialog title="试运行工具" onClose={() => { if (!pending) onClose(); }}><form className="ri-form" onSubmit={event => { event.preventDefault(); void submit(); }}>
    <p className="ri-caption"><code>{tool.name}</code> · {sessionId ? '当前会话工作区' : '全局工作区'}</p>
    <p className="ri-caption">直接调用独立于对话回合，不进入回合审批或日志。</p>
    <label className="field">参数 JSON<textarea data-focus className="ri-json-input" rows={5} value={input} disabled={pending} onChange={event => { setInput(event.target.value); setConfirmed(false); }} spellCheck={false}/></label>
    <details className="ri-raw-messages"><summary>查看参数 Schema</summary><pre className="ri-pre" tabIndex={0}>{pretty(tool.parameters)}</pre></details>
    {sensitive && <label className="toggle-field ri-confirm"><input type="checkbox" checked={confirmed} disabled={pending} onChange={event => setConfirmed(event.target.checked)}/> 已核对参数，确认执行此工具</label>}
    <Notice error={error}/>
    {result && <div className="ri-trial-result" role="status"><strong className={result.isError ? 'ri-danger' : ''}>{result.isError ? '工具返回错误' : '执行完成'}</strong><pre className="ri-pre" tabIndex={0}>{result.content || '无输出'}</pre>{result.display != null && <details className="ri-raw-messages"><summary>结构化输出</summary><pre className="ri-pre" tabIndex={0}>{pretty(result.display)}</pre></details>}</div>}
    <div className="modal-actions"><button type="button" className="button secondary" disabled={pending} onClick={onClose}>{result ? '关闭' : '取消'}</button><button type="submit" className="button primary" disabled={pending || !input.trim() || sensitive && !confirmed}><Play size={14}/> {pending ? '执行中…' : '执行试运行'}</button></div>
  </form></InspectorDialog>;
}

const fetchTools = () => api.tools();
export function ToolsPanel({ sessionId, live, revision }: { sessionId?: string; live: ToolLog[]; revision: number }) {
  const [dialog, setDialog] = useState<ToolSpec>();
  const available = useResource('tools', 0, fetchTools);
  const fetchLogs = useCallback(() => api.toolLogs(sessionId!), [sessionId]);
  const logs = useResource(sessionId, revision, fetchLogs);
  const timeline = useMemo(() => mergeLogs(logs.value ?? [], live), [logs.value, live]);
  return <>
    <section className="inspector-section"><h3><History size={15}/> 调用记录 {timeline.length > 0 && <small>{timeline.length}</small>}</h3>
      <Notice error={logs.error} onRetry={logs.retry}/>
      {!sessionId ? <p className="panel-empty">选中会话后查看调用记录。</p> : timeline.length > 0 ? <div className="tools-timeline">{timeline.map(row => <ToolLogCard key={row.id} row={row}/>)}</div> : logs.loading ? <Skeleton label="正在读取调用记录"/> : !logs.error && <p className="panel-empty">暂无工具调用</p>}
    </section>
    <section className="inspector-section"><h3><Wrench size={15}/> 已注册工具 {available.value && <small>{available.value.length}</small>}</h3>
      {available.loading && !available.value && <Skeleton label="正在读取工具注册表"/>}
      <Notice error={available.error} onRetry={available.retry}/>
      {available.value?.length === 0 && <p className="panel-empty">暂无已注册工具</p>}
      {available.value?.map(tool => {
        const source: ToolSpec['source'] | 'builtin' = tool.source as ToolSpec['source'] | 'builtin';
        const kind = typeof source === 'string' ? source : source.type;
        const pluginName = typeof source !== 'string' && source.type === 'plugin'
          ? source.pluginName ?? (source as { plugin_name?: string }).plugin_name : undefined;
        const label = typeof source !== 'string' && source.type === 'mcp' ? `mcp · ${source.server}` : kind === 'builtin' ? '内置' : '插件';
        return <details className="tool-card ri-disclosure ri-tool-card" key={tool.name}>
          <summary><code>{tool.name}</code><span className="badge ri-tool-source" title={pluginName ?? label}>{label}</span><ChevronRight size={14} className="details-chevron"/></summary>
          <div className="tool-body"><p>{tool.description}</p><div className="ri-tool-flags"><span className="badge">{tool.readOnly ? '只读' : '可写'}</span>{tool.dangerous && <span className="badge ri-danger"><CircleAlert size={11}/> 高影响</span>}{pluginName && <span className="badge">{pluginName}</span>}</div>
            <h4><Braces size={12}/> 参数 Schema</h4><pre className="ri-pre" tabIndex={0}>{pretty(tool.parameters)}</pre>
            <button type="button" className="button secondary" onClick={() => setDialog(tool)}><Play size={13}/> 试运行</button>
          </div>
        </details>;
      })}
    </section>
    {dialog && <ToolTrial tool={dialog} sessionId={sessionId} onClose={() => setDialog(undefined)}/>}
  </>;
}
