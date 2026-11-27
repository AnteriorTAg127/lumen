import { Activity, ArrowUpRight, Play, Square, Users } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { teamsApi } from '../../lib/teamsApi';
import type { Run, RunDetail as RunData, RunEvent, ScopeConflict, Teammate, TeamTask } from '../../lib/types.teams';
import { TaskBoard } from './TaskBoard';
import { Badge, Empty, Loading, Notice, errorText, money, runStatuses, time, useTeamsResource } from './shared';

export interface TimelineEntry { key: string; seq?: number; kind: string; createdAt: string; payload: unknown }
export const eventEntry = (event: RunEvent): TimelineEntry => ({ ...event, key: `event:${event.seq}` });
const labels: Record<string, string> = { run_started: '运行开始', task_claimed: '任务已认领', task_completed: '任务已完成', round_finished: '轮次结束', run_finished: '运行结束', session_updated: '会话更新' };
const teammateStatuses = { running: '运行中', inactive: '空闲', failed: '失败' };
const merge = (entries: TimelineEntry[]) => [...new Map(entries.map(entry => [entry.key, entry])).values()].sort((a, b) =>
  a.seq != null && b.seq != null ? a.seq - b.seq : Date.parse(a.createdAt) - Date.parse(b.createdAt));

function useTimeline(id: string) {
  const [entries, setEntries] = useState<TimelineEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  const after = useRef(0);
  useEffect(() => {
    const controller = new AbortController();
    let timer: number | undefined;
    async function poll() {
      try {
        const result = await teamsApi.events(id, after.current, controller.signal);
        if (controller.signal.aborted) return;
        after.current = Math.max(after.current, ...result.events.map(event => event.seq), ...result.mailbox.map(message => message.seq));
        setEntries(old => merge([...old, ...result.events.map(eventEntry)]));
        setError('');
      } catch (cause) {
        if (!controller.signal.aborted) setError(errorText(cause));
      } finally {
        if (!controller.signal.aborted) { setLoading(false); timer = window.setTimeout(() => void poll(), 5_000); }
      }
    }
    void poll();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [id, revision]);
  return { entries, loading, error, refresh: () => setRevision(value => value + 1) };
}

function Stats({ run, data, timeline }: { run: Run; data?: RunData; timeline: TimelineEntry[] }) {
  const started = timeline.find(item => item.kind === 'run_started');
  const finished = [...timeline].reverse().find(item => item.kind === 'run_finished');
  const { spentMicrousd: spent, budgetMicrousd: budget, reservedMicrousd: reserved } = data?.budget ?? run;
  const tasks = data?.tasks;
  return <div className="teams-overview">
    <div className="teams-stat-grid">
      <div className="teams-stat"><small>状态</small><Badge status={run.status}>{runStatuses[run.status]}</Badge></div>
      <div className="teams-stat"><small>轮次</small><strong>{run.round} / {run.maxRounds}</strong></div>
      <div className="teams-stat"><small>已完成任务</small><strong>{tasks?.completed ?? '—'} / {tasks?.total ?? '—'}</strong></div>
    </div>
    <div className="teams-meta"><span>待处理 {tasks?.pending ?? '—'}</span><span>进行中 {tasks?.inProgress ?? '—'}</span><span>完成 {tasks?.completed ?? '—'}</span><span>失败 {tasks?.failed ?? '—'}</span>{Boolean(tasks?.blocked) && <span>阻塞 {tasks?.blocked}</span>}</div>
    <div className="teams-budget"><div className="teams-between"><span>预算消耗</span><strong>{money(spent)} / {money(budget)}</strong></div>
      <progress className="teams-progress" aria-label="预算消耗" max={budget || 1} value={Math.min(spent, budget || 1)}/>
      {reserved > 0 && <small>已预留 {money(reserved)}</small>}
    </div>
    <div className="teams-meta"><span>开始：{time(started?.createdAt)}</span><span>结束：{time(finished?.createdAt)}</span></div>
    {run.reasonCode && <p className="teams-muted">结束原因：<code>{run.reasonCode}</code></p>}
  </div>;
}

export function RunDetail({ root, run, name, refreshKey, live, streaming, stopping, streamError, onStart, onCancel, onRefresh }: {
  root: string; run: Run; name: string; refreshKey: number; live: TimelineEntry[]; streaming: boolean; stopping: boolean;
  streamError?: string; onStart: () => void; onCancel: () => void; onRefresh: () => void;
}) {
  const detail = useTeamsResource(run.id, signal => teamsApi.detail(run.id, signal), run.status === 'running' || streaming ? 5_000 : 0);
  const tasks = useTeamsResource<TeamTask[]>(root, signal => teamsApi.tasks(root, signal), run.status === 'running' || streaming ? 5_000 : 0);
  const teammates = useTeamsResource<Teammate[]>(root, signal => teamsApi.teammates(root, signal), run.status === 'running' || streaming ? 5_000 : 0);
  const conflicts = useTeamsResource<ScopeConflict[]>(root, signal => teamsApi.conflicts(root, signal));
  const timeline = useTimeline(run.id);
  const refresh = () => { detail.refresh(); tasks.refresh(); teammates.refresh(); conflicts.refresh(); timeline.refresh(); onRefresh(); };
  const callbacks = useRef(refresh);
  callbacks.current = refresh;
  const previousRefresh = useRef(refreshKey);
  useEffect(() => {
    if (previousRefresh.current !== refreshKey) { previousRefresh.current = refreshKey; callbacks.current(); }
  }, [refreshKey]);
  const current = detail.value && detail.value.run.updatedAt >= run.updatedAt ? detail.value.run : run;
  const entries = merge([...(detail.value?.events ?? []).map(eventEntry), ...timeline.entries, ...live]);
  return <section className="teams-card teams-detail" aria-label="运行详情">
    <div className="teams-section-heading"><span>02 / 详情</span><h2>运行详情</h2></div>
    <div className="teams-run-heading"><div><h3>{name}</h3><code>{run.id}</code></div>
      {(streaming || current.status === 'running') ? <button type="button" className="teams-button teams-stop" disabled={stopping} onClick={onCancel}><Square size={14}/>{stopping ? '正在取消…' : '取消运行'}</button> :
        <button type="button" className="teams-button teams-primary" disabled={current.status !== 'queued'} onClick={onStart}><Play size={15}/> 开始运行</button>}
    </div>
    <Notice error={streamError}/><Notice error={detail.error && `读取运行详情失败：${detail.error}`} retry={detail.refresh}/>
    {detail.loading && <Loading label="正在读取运行详情"/>}
    <Stats run={current} data={detail.value} timeline={entries}/>
    <TaskBoard root={root} tasks={tasks.value ?? []} teammates={teammates.value ?? []} loading={tasks.loading} error={tasks.error} conflicts={conflicts.value ?? []} onRefresh={refresh}/>
    <Notice error={conflicts.error && `读取写入范围冲突失败：${conflicts.error}`} retry={conflicts.refresh}/>
    <section className="teams-detail-block"><div className="teams-block-heading"><Activity size={17} aria-hidden="true"/><h3>事件时间线</h3></div>
      <Notice error={timeline.error && `读取事件失败：${timeline.error}`} retry={timeline.refresh}/>
      {timeline.loading && !entries.length && <Loading label="正在读取时间线"/>}
      {!timeline.loading && !timeline.error && !entries.length && <Empty>暂无事件。开始运行后，这里会记录状态、任务与轮次变化。</Empty>}
      {!!entries.length && <ol className="teams-timeline">{[...entries].reverse().map(event => <li key={event.key}>
        <div className="teams-between"><strong>{labels[event.kind] ?? event.kind}</strong><small>{time(event.createdAt)}</small></div>
        <code>{event.seq != null && `#${event.seq} · `}{event.kind}</code>
        {event.payload != null && <details className="teams-disclosure"><summary>查看事件数据</summary><pre className="teams-payload">{JSON.stringify(event.payload, null, 2)}</pre></details>}
      </li>)}</ol>}
    </section>
    <section className="teams-detail-block"><div className="teams-block-heading"><Users size={17} aria-hidden="true"/><h3>队友</h3></div>
      <Notice error={teammates.error && `读取队友失败：${teammates.error}`} retry={teammates.refresh}/>
      {teammates.loading && <Loading label="正在读取队友"/>}
      {!teammates.loading && !teammates.error && !teammates.value?.length && <Empty>暂无队友。工作流创建的队友会出现在这里。</Empty>}
      {!!teammates.value?.length && <ul className="teams-members">{teammates.value.map(member => <li key={member.id}>
        <div className="teams-between"><a href={`/?session=${encodeURIComponent(member.sessionId)}`}>{member.name} <ArrowUpRight size={14} aria-hidden="true"/></a><Badge status={member.status}>{teammateStatuses[member.status]}</Badge></div>
        <small>{member.providerId} / {member.modelId}</small>
      </li>)}</ul>}
    </section>
  </section>;
}
