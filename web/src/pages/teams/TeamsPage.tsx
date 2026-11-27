import { GitFork, Layers3, Plus, RefreshCw, Rocket, Workflow as WorkflowIcon } from 'lucide-react';
import { useEffect, useRef, useState, type JSX } from 'react';
import { api } from '../../lib/api';
import { teamsApi } from '../../lib/teamsApi';
import type { Run, RunFrame, RunStatus } from '../../lib/types.teams';
import { Forms, type FormKind } from './Forms';
import { eventEntry, RunDetail, type TimelineEntry } from './RunDetail';
import { Badge, Empty, Loading, Notice, errorText, money, runStatuses, useTeamsResource } from './shared';
import './teams.css';

type Panel = 'list' | 'detail' | 'settings';
const panels: Record<Panel, string> = { list: '运行列表', detail: '运行详情', settings: '创建与设置' };
const kindNames = { workflow: '工作流', teammate: '队友', goal: '目标' };
const formatRun = (run: Run, workflowName?: string) => workflowName ?? `${kindNames[run.kind]} · ${run.id.slice(0, 8)}`;
const rootFromUrl = () => new URLSearchParams(window.location.search).get('root') ?? '';

function RootPicker({ root, onRoot }: { root: string; onRoot: (id: string) => void }) {
  const [id, setId] = useState(root);
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const sessions = useTeamsResource(expanded ? 'sessions' : undefined, () => api.sessions());
  return <div className="teams-root">
    <div className="teams-between"><h3>根会话</h3>{root && <code title={root}>{root}</code>}</div>
    <form className="teams-inline" onSubmit={event => { event.preventDefault(); if (id.trim()) onRoot(id.trim()); }}>
      <input value={id} onChange={event => setId(event.target.value)} aria-label="已有根会话 ID" placeholder="已有根会话 ID" required/>
      <button className="teams-button" type="submit" disabled={!id.trim()}>使用</button>
    </form>
    <details className="teams-disclosure" onToggle={event => setExpanded(event.currentTarget.open)}><summary>选择已有会话或新建根会话</summary>
      {sessions.loading && <Loading label="正在读取会话"/>}
      <Notice error={sessions.error && `读取会话失败：${sessions.error}`} retry={sessions.refresh}/>
      {!!sessions.value?.length && <label>已有会话<select value={sessions.value.some(item => item.id === id) ? id : ''} onChange={event => setId(event.target.value)}>
        <option value="">选择会话后点击「使用」</option>{sessions.value.map(item => <option value={item.id} key={item.id}>{item.title || item.id}</option>)}
      </select></label>}
      <form className="teams-form" onSubmit={async event => {
        event.preventDefault();
        const data = new FormData(event.currentTarget);
        const title = String(data.get('title') ?? '').trim();
        const dir = String(data.get('workspace') ?? '').trim();
        if (busy || !title || !dir) return;
        setBusy(true); setError('');
        try { const session = await teamsApi.createRoot(title, dir); onRoot(session.id); }
        catch (cause) { setError(`创建根会话失败：${errorText(cause)}`); }
        finally { setBusy(false); }
      }}>
        <label>根会话名称<input name="title" placeholder="例如：发布检查工作组" required/></label>
        <label>工作区目录<input name="workspace" placeholder="例如：/home/user/project" required/></label>
        <button className="teams-button" type="submit" disabled={busy}><Plus size={14}/>{busy ? '创建中…' : '创建根会话'}</button>
      </form>
      <Notice error={error}/>
    </details>
  </div>;
}

function Workspace({ root, setRoot, panel, setPanel, form, setForm, newWorkflow }: {
  root: string; setRoot: (id: string) => void; panel: Panel; setPanel: (p: Panel) => void; form: FormKind; setForm: (f: FormKind) => void; newWorkflow: number;
}) {
  const [filter, setFilter] = useState<RunStatus | ''>('');
  const [selected, setSelected] = useState<Run>();
  const [pollKey, setPollKey] = useState('');
  const [refreshKey, setRefreshKey] = useState(0);
  const [streams, setStreams] = useState<Record<string, { live: TimelineEntry[]; streaming: boolean; error?: string }>>({});
  const [stopping, setStopping] = useState<Record<string, boolean>>({});
  const controllers = useRef(new Map<string, AbortController>());
  const entryNumber = useRef(0);
  const workflows = useTeamsResource(root || undefined, signal => teamsApi.workflows(root, signal));
  const listKey = root ? `${root}:${filter}` : undefined;
  const runs = useTeamsResource(listKey, signal => teamsApi.runs(root, filter || undefined, signal), listKey && listKey === pollKey ? 10_000 : 0);
  const board = useTeamsResource(root || undefined, signal => teamsApi.tasks(root, signal), listKey && listKey === pollKey ? 10_000 : 0);
  const hasRunning = Boolean(runs.value?.some(run => run.status === 'running') || Object.values(streams).some(value => value.streaming));
  useEffect(() => { if (listKey && runs.value) setPollKey(hasRunning ? listKey : ''); }, [hasRunning, listKey, runs.value]);
  useEffect(() => {
    const active = controllers.current;
    return () => { for (const controller of active.values()) controller.abort(); active.clear(); };
  }, []);
  const current = selected ? runs.value?.find(run => run.id === selected.id) ?? selected : runs.value?.[0];
  const workflowName = (run: Run) => workflows.value?.find(workflow => workflow.id === run.workflowId)?.name;
  const refreshLists = () => { runs.refresh(); board.refresh(); };
  const refreshRun = () => { refreshLists(); setRefreshKey(value => value + 1); };
  const start = async (run: Run) => {
    if (controllers.current.has(run.id)) return;
    const controller = new AbortController();
    controllers.current.set(run.id, controller);
    setStreams(old => ({ ...old, [run.id]: { live: old[run.id]?.live ?? [], streaming: true } }));
    const consume = (frame: RunFrame) => {
      if (controller.signal.aborted) return;
      let entry: TimelineEntry;
      let persisted: TimelineEntry | undefined;
      if (frame.type === 'runStarted' || frame.type === 'runFinished') entry = eventEntry(frame.runEvent);
      else if (frame.type === 'sessionUpdated') {
        const update = frame.session.meta?.runEvent;
        persisted = update?.runId === run.id ? eventEntry(update) : undefined;
        if (!frame.session.meta?.event && !persisted) return;
        entry = { key: `live:${++entryNumber.current}`, kind: 'session_updated', createdAt: new Date().toISOString(), payload: { sessionId: frame.session.id, event: frame.session.meta?.event, runEvent: update } };
      } else return;
      setStreams(old => ({ ...old, [run.id]: { ...old[run.id], live: [...old[run.id].live, entry, ...(persisted ? [persisted] : [])] } }));
      if (frame.type !== 'sessionUpdated') refreshRun();
    };
    try { await teamsApi.start(run.id, consume, controller.signal); }
    catch (cause) { if (!controller.signal.aborted) setStreams(old => ({ ...old, [run.id]: { ...old[run.id], error: `运行流中断或启动失败：${errorText(cause)}` } })); }
    finally {
      controllers.current.delete(run.id);
      if (!controller.signal.aborted) { setStreams(old => ({ ...old, [run.id]: { ...old[run.id], streaming: false } })); refreshRun(); }
    }
  };
  const cancel = async (run: Run) => {
    if (stopping[run.id]) return;
    setStopping(old => ({ ...old, [run.id]: true }));
    setStreams(old => ({ ...old, [run.id]: { ...(old[run.id] ?? { live: [], streaming: false }), error: undefined } }));
    try { await teamsApi.cancel(run.id); refreshRun(); }
    catch (cause) { setStreams(old => ({ ...old, [run.id]: { ...old[run.id], error: `取消运行失败：${errorText(cause)}` } })); }
    finally { setStopping(old => ({ ...old, [run.id]: false })); }
  };
  return <div className="teams-grid" data-panel={panel}>
    <section className="teams-card teams-list" aria-label="运行列表">
      <div className="teams-between"><div className="teams-section-heading"><span>01 / 队列</span><h2>运行列表</h2></div><button className="teams-button" type="button" disabled={!root} title="刷新运行列表" aria-label="刷新运行列表" onClick={refreshRun}><RefreshCw size={15}/></button></div>
      <label>运行状态<select value={filter} onChange={event => { setFilter(event.target.value as RunStatus | ''); setSelected(undefined); }}>
        <option value="">全部状态</option>{Object.entries(runStatuses).map(([status, text]) => <option key={status} value={status}>{text}</option>)}
      </select></label>
      {!root && <Empty>先在「创建与设置」选择根会话，查看它的运行。</Empty>}
      <Notice error={runs.error && `读取运行列表失败：${runs.error}`} retry={runs.refresh}/>
      <Notice error={board.error && `读取任务统计失败：${board.error}`} retry={board.refresh}/>
      {runs.loading && <Loading label="正在读取运行"/>}
      {root && !runs.loading && !runs.error && !runs.value?.length && <Empty>{filter ? '此状态下暂无运行。切换状态可查看其他运行。' : '暂无运行。保存工作流后，点击「新建运行」开始配置。'}</Empty>}
      {!!runs.value?.length && <ul className="teams-run-list">{runs.value.map(run => <li key={run.id}>
        <button className="teams-item" type="button" aria-pressed={current?.id === run.id} onClick={() => { setSelected(run); setPanel('detail'); }}>
          <span className="teams-between"><strong>{formatRun(run, workflowName(run))}</strong><Badge status={run.status}>{runStatuses[run.status]}</Badge></span>
          <small>轮次 {run.round} / {run.maxRounds} · 完成 {board.value ? board.value.filter(task => task.status === 'completed').length : '—'} / {board.value?.length ?? '—'}</small>
          <small className="teams-run-cost">{money(run.spentMicrousd)} / {money(run.budgetMicrousd)}</small>
        </button>
      </li>)}</ul>}
    </section>
    {current ? <RunDetail key={current.id} root={root} run={current} name={formatRun(current, workflowName(current))} refreshKey={refreshKey}
      live={streams[current.id]?.live ?? []} streaming={streams[current.id]?.streaming ?? false} stopping={stopping[current.id] ?? false}
      streamError={streams[current.id]?.error} onStart={() => void start(current)} onCancel={() => void cancel(current)} onRefresh={refreshLists}/> :
      <section className="teams-card teams-detail" aria-label="运行详情"><div className="teams-section-heading"><span>02 / 详情</span><h2>运行详情</h2></div>
        {runs.loading ? <Loading label="等待运行列表"/> : <Empty><Layers3 size={21} aria-hidden="true"/> 在运行列表选择一项，查看任务板、预算、事件和队友。</Empty>}
      </section>}
    <Forms newWorkflow={newWorkflow} root={root} workflows={workflows.value ?? []} active={form} onChange={setForm} onWorkflow={workflows.refresh} refreshWorkflows={workflows.refresh}
      onRun={run => { setFilter(''); setSelected(run); setPanel('detail'); refreshLists(); }}>
      <RootPicker key={root} root={root} onRoot={setRoot}/>
      <Notice error={workflows.error && `读取工作流失败：${workflows.error}`} retry={workflows.refresh}/>
      {workflows.loading && <Loading label="正在读取工作流"/>}
    </Forms>
  </div>;
}

export function TeamsPage(): JSX.Element {
  const [root, setRoot] = useState(rootFromUrl);
  const [panel, setPanel] = useState<Panel>('list');
  const [form, setForm] = useState<FormKind>('workflow');
  const [newWorkflow, setNewWorkflow] = useState(0);
  useEffect(() => {
    const change = () => setRoot(rootFromUrl());
    window.addEventListener('popstate', change);
    return () => window.removeEventListener('popstate', change);
  }, []);
  const changeRoot = (id: string) => {
    if (id === root) return;
    const url = new URL(window.location.href);
    url.searchParams.set('root', id);
    window.history.replaceState(window.history.state, '', url);
    setRoot(id);
  };
  const edit = (target: FormKind) => {
    if (target === 'workflow') setNewWorkflow(value => value + 1);
    setPanel('settings'); setForm(target);
  };
  return <div className="teams-page">
    <header className="teams-hero">
      <div><span className="teams-kicker"><GitFork size={15} aria-hidden="true"/> LUMEN / 多智能体协作</span>
        <h1>编排</h1><p>在一个根会话中组织工作流、追踪运行进度并管理队友任务。</p></div>
      <div className="teams-actions"><button className="teams-button" type="button" onClick={() => edit('workflow')}><WorkflowIcon size={16}/> 新建工作流</button>
        <button className="teams-button teams-primary" type="button" onClick={() => edit('run')}><Rocket size={16}/> 新建运行</button></div>
    </header>
    <nav className="teams-toggle teams-mobile-nav" aria-label="编排面板">{(Object.keys(panels) as Panel[]).map(key =>
      <button key={key} type="button" aria-pressed={panel === key} onClick={() => setPanel(key)}>{panels[key]}</button>)}</nav>
    <Workspace key={root} newWorkflow={newWorkflow} root={root} setRoot={changeRoot} panel={panel} setPanel={setPanel} form={form} setForm={setForm}/>
  </div>;
}
