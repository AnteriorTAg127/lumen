import { ClipboardList, Link2, Plus } from 'lucide-react';
import { useState } from 'react';
import { ApiError } from '../../lib/api';
import { teamsApi } from '../../lib/teamsApi';
import type { ScopeConflict, TaskAction, Teammate, TeamTask } from '../../lib/types.teams';
import { Badge, Empty, Loading, Notice, errorText, taskStatuses, useTeamsResource } from './shared';

function TaskCard({ task, tasks, teammates, conflicts, refresh }: {
  task: TeamTask; tasks: TeamTask[]; teammates: Teammate[]; conflicts: ScopeConflict[]; refresh: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [owner, setOwner] = useState('');
  const [blockedBy, setBlockedBy] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const { id, rootSessionId, revision, status } = task;
  const deps = useTeamsResource(open ? `${id}:${revision}` : undefined, signal => teamsApi.dependencies(rootSessionId, id, signal));
  const update = async (write: () => Promise<TeamTask>, onSuccess?: () => void) => {
    if (busy) return;
    setBusy(true); setError('');
    try { await write(); onSuccess?.(); refresh(); }
    catch (cause) {
      const conflict = cause instanceof ApiError && cause.status === 409;
      setError(conflict ? `任务更新冲突，正在重新读取任务；请核对后重试。${errorText(cause)}` : `更新任务失败：${errorText(cause)}`);
      if (conflict) { refresh(); deps.refresh(); }
    } finally { setBusy(false); }
  };
  const action = (change: TaskAction) => void update(() => teamsApi.updateTask(id, { ...change, rootSessionId, expectedRevision: revision }));
  return <article className="teams-task">
    <div className="teams-between"><h4>{task.title}</h4><Badge status={status}>{taskStatuses[status]}</Badge></div>
    {task.description && <p className="teams-task-description">{task.description}</p>}
    <div className="teams-meta"><span>归属：{teammates.find(item => item.id === task.owner)?.name ?? task.owner ?? '未认领'}</span><span>版本 {revision}</span></div>
    <code className="teams-task-id" title="任务 ID">{id}</code>
    {!!task.writeScopes.length && <ul className="teams-chips" aria-label="写入范围">{task.writeScopes.map(scope => <li key={scope}><code>{scope}</code></li>)}</ul>}
    {task.blockReason && <p className="teams-warning">阻塞原因：{task.blockReason}</p>}
    {conflicts.map((entry, index) => <p className="teams-warning" key={index}>写入范围重叠：{entry.scope}{entry.otherScope ? ` · ${entry.otherScope}` : ' · 另一任务'}</p>)}
    <div className="teams-actions">
      {status === 'pending' && teammates.length > 0 && <><select value={owner} onChange={event => setOwner(event.target.value)} aria-label={`“${task.title}”的认领队友`}>
        <option value="">选择队友</option>{teammates.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select><button className="teams-button" type="button" disabled={!owner || busy} onClick={() => action({ action: 'claim', owner })}>认领</button></>}
      {status === 'pending' && !teammates.length && <small>创建队友后可认领</small>}
      {(status === 'pending' || status === 'in_progress') && <button className="teams-button" type="button" disabled={busy} onClick={() => action({ action: 'complete' })}>完成</button>}
      {status === 'in_progress' && <button className="teams-button" type="button" disabled={busy} onClick={() => action({ action: 'fail' })}>标记失败</button>}
    </div>
    <details className="teams-disclosure" onToggle={event => setOpen(event.currentTarget.open)}>
      <summary><Link2 size={14} aria-hidden="true"/> 依赖（{task.blockedBy.length}）</summary>
      {deps.loading && <Loading label="正在读取依赖"/>}
      <Notice error={deps.error && `读取依赖失败：${deps.error}`} retry={deps.refresh}/>
      {deps.value && (deps.value.length ? <ul className="teams-dependencies">{deps.value.map(dep => <li key={dep.blockedBy}>
        {tasks.find(item => item.id === dep.blockedBy)?.title ?? dep.blockedBy}
      </li>)}</ul> : <p className="teams-muted">没有前置任务。</p>)}
      {(status === 'pending' || status === 'blocked') && <form className="teams-inline" onSubmit={event => {
        event.preventDefault();
        if (blockedBy.trim()) void update(() => teamsApi.addDependency(rootSessionId, id, blockedBy.trim(), revision), () => setBlockedBy(''));
      }}><input aria-label="前置任务 ID" value={blockedBy} onChange={event => setBlockedBy(event.target.value)} placeholder="输入前置任务 ID" required/>
        <button type="submit" className="teams-button" disabled={busy || !blockedBy.trim()}>添加</button>
      </form>}
    </details>
    <Notice error={error}/>
  </article>;
}

export function TaskBoard({ root, tasks, teammates, conflicts, loading, error, onRefresh }: {
  root: string; tasks: TeamTask[]; teammates: Teammate[]; conflicts: ScopeConflict[]; loading: boolean; error?: string; onRefresh: () => void;
}) {
  const [title, setTitle] = useState('');
  const [busy, setBusy] = useState(false);
  const [createError, setCreateError] = useState('');
  return <section className="teams-detail-block">
    <div className="teams-block-heading"><ClipboardList size={17} aria-hidden="true"/><h3>任务板</h3></div>
    <p className="teams-muted">同一根会话的运行共享当前任务板，非历史快照。</p>
    <Notice error={error && `读取任务板失败：${error}`} retry={onRefresh}/>
    {loading && <Loading label="正在读取任务"/>}
    {!loading && !error && !tasks.length && <Empty>还没有任务。创建一项任务，或通过工作流填充任务板。</Empty>}
    <form className="teams-inline" onSubmit={async event => {
      event.preventDefault();
      if (!title.trim() || busy) return;
      setBusy(true); setCreateError('');
      try { await teamsApi.createTask(root, title.trim()); setTitle(''); onRefresh(); }
      catch (cause) { setCreateError(`创建任务失败：${errorText(cause)}`); }
      finally { setBusy(false); }
    }}>
      <input aria-label="新任务标题" placeholder="输入新任务标题" value={title} onChange={event => setTitle(event.target.value)} required/>
      <button className="teams-button" type="submit" disabled={busy || !title.trim()}><Plus size={14}/> 添加任务</button>
    </form>
    <Notice error={createError}/>
    {tasks.length > 0 && <div className="teams-task-grid">{tasks.map(task => <TaskCard key={task.id} task={task} tasks={tasks} teammates={teammates}
      conflicts={conflicts.filter(conflict => conflict.taskId === task.id)} refresh={onRefresh}/>)}</div>}
  </section>;
}
