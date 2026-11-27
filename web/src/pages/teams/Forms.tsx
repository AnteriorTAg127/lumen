import { CalendarClock, Code2, Plus, Rocket } from 'lucide-react';
import { useState, type FormEvent, type ReactNode } from 'react';
import { ApiError } from '../../lib/api';
import { teamsApi } from '../../lib/teamsApi';
import type { Run, Schedule, TeamSettings, Workflow } from '../../lib/types.teams';
import { Badge, Empty, Loading, Notice, errorText, parseInput, time, useTeamsResource } from './shared';

export type FormKind = 'workflow' | 'run' | 'schedule';
const sections = { workflow: ['工作流', Code2], run: ['运行配置', Rocket], schedule: ['计划', CalendarClock] } as const;
const starter = 'export default async function (input) {\n  return input;\n}';
function useSubmit() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const submit = async (event: FormEvent, write: () => Promise<void>, conflict?: () => void) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true); setError('');
    try { await write(); }
    catch (cause) {
      const stale = cause instanceof ApiError && cause.status === 409;
      if (stale) conflict?.();
      setError(stale ? `提交发生冲突，请核对最新版本后重试。${errorText(cause)}` : `保存失败：${errorText(cause)}`);
    } finally { setBusy(false); }
  };
  return { busy, error, submit };
}
function field(data: FormData, key: string) { return String(data.get(key) ?? '').trim(); }

function WorkflowForm({ root, workflows, onSaved, refresh }: { root: string; workflows: Workflow[]; onSaved: () => void; refresh: () => void }) {
  const [draft, setDraft] = useState({ id: '', revision: 0, name: '', source: starter });
  const { busy, error, submit } = useSubmit();
  const current = workflows.find(item => item.id === draft.id);
  const stale = Boolean(draft.id && current?.revision !== draft.revision);
  return <form className="teams-form" onSubmit={event => void submit(event, async () => {
    const input = { rootSessionId: root, name: draft.name.trim(), source: draft.source };
    if (!input.name || !input.source.trim()) throw new Error('请填写名称和源码。');
    const value = draft.id ? await teamsApi.updateWorkflow(draft.id, { ...input, expectedRevision: draft.revision }) : await teamsApi.createWorkflow(input);
    setDraft(value); onSaved();
  }, refresh)}>
    <label>编辑对象<select value={draft.id} onChange={event => setDraft(workflows.find(item => item.id === event.target.value) ?? { id: '', revision: 0, name: '', source: starter })}>
      <option value="">新建工作流</option>{workflows.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
    </select></label>
    <label>名称<input required value={draft.name} onChange={event => setDraft({ ...draft, name: event.target.value })} placeholder="例如：文档检查"/></label>
    <label>JavaScript 源码<textarea className="teams-code" spellCheck={false} rows={6} required value={draft.source} onChange={event => setDraft({ ...draft, source: event.target.value })}/></label>
    <small>源码仅在此处保存，不在浏览器执行。{draft.id && ` · 版本 ${draft.revision}`}</small>
    {stale && current && <div className="teams-form"><p className="teams-muted">服务端已更新至版本 {current.revision}。核对最新内容后再提交草稿。</p><details><summary>查看最新版本：{current.name}</summary><pre className="teams-payload">{current.source}</pre></details><button type="button" className="teams-button" onClick={() => setDraft({ ...draft, revision: current.revision })}>保留草稿并基于最新版本编辑</button></div>}
    <Notice error={error}/><button type="submit" className="teams-button teams-primary" disabled={busy || !root || stale}>{busy ? '保存中…' : '保存工作流'}</button>
  </form>;
}

function WorkflowOptions({ workflows }: { workflows: Workflow[] }) {
  return <><option value="">选择工作流</option>{workflows.map(item => <option key={item.id} value={item.id}>{item.name} · v{item.revision}</option>)}</>;
}
function RunForm({ root, workflows, onCreated, settings }: { root: string; workflows: Workflow[]; onCreated: (run: Run) => void; settings?: TeamSettings }) {
  const { busy, error, submit } = useSubmit();
  return <form className="teams-form" onSubmit={event => {
    const data = new FormData(event.currentTarget);
    void submit(event, async () => {
      const budgetField = field(data, 'budget');
      const roundsField = field(data, 'rounds');
      const budget = budgetField ? Math.round(Number(budgetField) * 1_000_000) : undefined;
      const maxRounds = roundsField ? Number(roundsField) : undefined;
      if ((budget != null && (!Number.isSafeInteger(budget) || budget < 0)) || (maxRounds != null && (!Number.isInteger(maxRounds) || maxRounds < 1 || maxRounds > 4_294_967_295))) throw new Error('请检查预算和轮次。');
      const run = await teamsApi.createRun({ rootSessionId: root, workflowId: field(data, 'workflow'),
        input: parseInput(field(data, 'input')), workspaceDir: field(data, 'workspace') || undefined,
        maxRounds, budgetMicrousd: budget, providerId: field(data, 'provider') || undefined,
        modelId: field(data, 'model') || undefined, personaId: field(data, 'persona') || undefined,
        allowedTools: field(data, 'tools').split(/[,，\s]+/).filter(Boolean), approvalMode: 'read_only' });
      onCreated(run);
    });
  }}>
    <label>工作流<select name="workflow" required defaultValue=""><WorkflowOptions workflows={workflows}/></select></label>
    <div className="teams-field-row"><label>最大轮次<input name="rounds" type="number" min="1" step="1" placeholder={settings ? String(settings.defaultMaxRounds) : '服务默认'}/></label><label>预算（USD）<input name="budget" type="number" min="0" step="0.000001" placeholder={settings ? settings.defaultBudgetUsd.toFixed(2) : '服务默认'}/></label></div>
    <small>轮次和预算留空时使用服务默认值。</small>
    {settings && <small>团队设置：并行上限 {settings.maxParallel} · {settings.requireReport ? '要求结构化报告' : '自由格式报告'} · {settings.allowWriteTools ? '允许队友使用写入工具' : '队友写入工具关闭'}</small>}
    <label>输入 JSON（可选）<textarea className="teams-code" name="input" rows={2} placeholder="{}"/></label>
    <details className="teams-disclosure"><summary>运行选项</summary><div className="teams-form">
      <label>工作区路径<input name="workspace" placeholder="默认沿用根会话"/></label>
      <label>提供商 ID<input name="provider" placeholder="沿用默认设置"/></label><label>模型 ID<input name="model" placeholder="沿用默认设置"/></label>
      <label>人设 ID<input name="persona" placeholder="沿用默认设置"/></label><label>允许的工具<input name="tools" placeholder="以逗号分隔；留空不启用"/></label>
      <label>审批模式<select disabled aria-label="审批模式"><option>只读</option></select></label>
    </div></details>
    <Notice error={error}/><button type="submit" className="teams-button teams-primary" disabled={busy || !root || !workflows.length}>{busy ? '创建中…' : '创建运行'}</button>
  </form>;
}

function ScheduleForm({ root, workflows, schedule, onSave, onConflict }: {
  root: string; workflows: Workflow[]; schedule?: Schedule; onSave: () => void; onConflict: () => void;
}) {
  const { busy, error, submit } = useSubmit();
  return <form className="teams-form" onSubmit={event => {
    const data = new FormData(event.currentTarget);
    void submit(event, async () => {
      const timestamp = field(data, 'nextAt');
      const date = new Date(timestamp);
      if (!/(Z|[+-]\d{2}:\d{2})$/i.test(timestamp) || !Number.isFinite(date.getTime())) throw new Error('下次时间请使用带时区偏移的 RFC 3339 格式，例如 2026-12-01T09:00:00+08:00。');
      const values = { rootSessionId: root, workflowId: field(data, 'workflow'), cron: field(data, 'cron'), timezone: field(data, 'timezone'), nextAt: date.toISOString(), input: parseInput(field(data, 'input')) ?? null };
      if (schedule) await teamsApi.updateSchedule({ ...schedule, ...values, paused: data.has('paused') });
      else await teamsApi.createSchedule(values);
      onSave();
    }, onConflict);
  }}>
    <label>工作流<select name="workflow" defaultValue={schedule?.workflowId ?? ''} required><WorkflowOptions workflows={workflows}/></select></label>
    <label>Cron 表达式<input className="teams-code" name="cron" defaultValue={schedule?.cron} required placeholder="0 9 * * 1-5"/></label>
    <label>IANA 时区<input name="timezone" defaultValue={schedule?.timezone ?? Intl.DateTimeFormat().resolvedOptions().timeZone} required placeholder="Asia/Shanghai"/></label>
    <label>下次触发时间（RFC 3339）<input className="teams-code" name="nextAt" defaultValue={schedule?.nextAt} required placeholder="2026-12-01T09:00:00+08:00"/></label>
    <label>输入 JSON（可选）<textarea className="teams-code" name="input" rows={2} defaultValue={schedule?.input == null ? '' : JSON.stringify(schedule.input)}/></label>
    {schedule && <label className="teams-check"><input type="checkbox" name="paused" defaultChecked={schedule.paused}/> 暂停计划 · 版本 {schedule.revision}</label>}
    <Notice error={error}/><button className="teams-button teams-primary" type="submit" disabled={!workflows.length || busy}>{busy ? '保存中…' : '保存计划'}</button>
  </form>;
}

function ScheduleList({ root, workflows }: { root: string; workflows: Workflow[] }) {
  const schedules = useTeamsResource(root, signal => teamsApi.schedules(root, signal));
  const [editor, setEditor] = useState<Schedule | 'new'>();
  const current = editor && editor !== 'new' ? schedules.value?.find(item => item.id === editor.id) : undefined;
  const isStale = Boolean(current && editor && editor !== 'new' && current.revision !== editor.revision);
  return <div className="teams-form">
    <p className="teams-muted">自动调度已开启。到达下次触发时间时，服务会创建并启动运行。</p>
    <Notice error={schedules.error && `读取计划失败：${schedules.error}`} retry={schedules.refresh}/>
    {schedules.loading && <Loading label="正在读取计划"/>}
    {!schedules.loading && !schedules.error && !schedules.value?.length && <Empty>暂无计划。先选工作流，再设置 Cron 与时区。</Empty>}
    {schedules.value?.map(schedule => <button type="button" className="teams-item teams-schedule" key={schedule.id} onClick={() => setEditor(schedule)}>
      <span className="teams-between"><strong>{workflows.find(item => item.id === schedule.workflowId)?.name ?? schedule.workflowId}</strong><Badge status={schedule.paused ? 'inactive' : 'running'}>{schedule.paused ? '已暂停' : '未暂停'}</Badge></span>
      <code>{schedule.cron} · {schedule.timezone}</code><small>下次触发（本地）{time(schedule.nextAt)}</small><small>{schedule.nextAt}</small>
    </button>)}
    <button className="teams-button" type="button" onClick={() => setEditor('new')} disabled={!workflows.length}><Plus size={15}/> 新建计划</button>
    {isStale && current && <Notice error="计划已有新版本。当前草稿仍保留；点击下方按钮可重新载入服务端版本。"/>}
    {isStale && current && <button className="teams-button" type="button" onClick={() => setEditor(current)}>载入最新计划</button>}
    {editor && <ScheduleForm key={editor === 'new' ? editor : `${editor.id}:${editor.revision}`} root={root} workflows={workflows}
      schedule={editor === 'new' ? undefined : editor} onConflict={schedules.refresh} onSave={() => { schedules.refresh(); setEditor(undefined); }}/>}
  </div>;
}

export function Forms({ root, workflows, active, onChange, onWorkflow, refreshWorkflows, onRun, newWorkflow, children }: {
  root: string; workflows: Workflow[]; active: FormKind; onChange: (form: FormKind) => void; onWorkflow: () => void;
  refreshWorkflows: () => void; onRun: (run: Run) => void; newWorkflow: number; children?: ReactNode;
}) {
  const settings = useTeamsResource(active === 'run' ? 'settings' : undefined, teamsApi.settings);
  return <section className="teams-card teams-config" aria-label="创建与设置">
    <div className="teams-section-heading"><span>03 / 设置</span><h2>创建与设置</h2></div>
    <nav className="teams-toggle" aria-label="编排设置分类">{(Object.keys(sections) as FormKind[]).map(key => {
      const [label, Icon] = sections[key];
      return <button type="button" key={key} aria-pressed={active === key} onClick={() => onChange(key)}><Icon size={14} aria-hidden="true"/>{label}</button>;
    })}</nav>
    {children}
    <div hidden={active !== 'workflow'}><WorkflowForm key={newWorkflow} root={root} workflows={workflows} onSaved={onWorkflow} refresh={refreshWorkflows}/></div>
    <div hidden={active !== 'run'}>{!workflows.length && <Empty>先保存工作流，然后配置运行。</Empty>}<Notice error={settings.error && `读取团队默认设置失败：${settings.error}`} retry={settings.refresh}/><RunForm root={root} workflows={workflows} onCreated={onRun} settings={settings.value}/></div>
    {root && <div hidden={active !== 'schedule'}><ScheduleList root={root} workflows={workflows}/></div>}
    {!root && active === 'schedule' && <Empty>先选择根会话，再创建计划。</Empty>}
  </section>;
}
