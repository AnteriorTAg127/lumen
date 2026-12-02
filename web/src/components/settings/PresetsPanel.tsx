import { Pencil, Play, Plus, SlidersHorizontal, Trash2 } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import { costApi } from '../../lib/costApi';
import type { AgentPreset, ApprovalMode, MemoryScope, ModelRow, PresetInput, Provider, Session, ToolSpec } from '../../lib/types';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from './common';

/**
 * 提示词模板名：`GET /api/prompt-templates` 只按名字分页，这里取一页去重当选项。
 * 取不到就当空列表——后端没装模板不该连累整个预设面板。
 */
const templateNames = async () => {
  try {
    const page = await costApi.templates(undefined, { limit: 100 });
    return [...new Set(page.versions.map(item => item.name))].sort((left, right) => left.localeCompare(right));
  } catch {
    return [];
  }
};
const load = async () => {
  const [list, models, tools, providers, sessions, templates] = await Promise.all([
    api.presets(), api.models(), api.tools(), api.providers(), api.sessions(true), templateNames(),
  ]);
  return { list, models, tools, providers, sessions, templates };
};
const approvals: Record<ApprovalMode, string> = { auto: '自动', ask: '询问', read_only: '只读' };
const scopes: Record<MemoryScope, string> = { off: '关闭', session: '会话', global: '全局' };
/** 契约校验：`workspaceDir` 非空时必须是绝对路径（`/`、盘符或 UNC 开头）。 */
const absolutePath = (value: string) => /^(\/|[A-Za-z]:[\\/]|\\\\)/.test(value);
const summaryOf = (item: AgentPreset) => [
  item.providerId ? (item.modelId ? `${item.providerId}/${item.modelId}` : item.providerId) : '跟随会话',
  `温度 ${item.temperature}`,
  item.allowedTools.length ? `工具 ${item.allowedTools.length} 个` : '工具不限制',
].join(' · ');
const draftFor = (preset?: AgentPreset) => ({
  name: preset?.name ?? '', description: preset?.description ?? '', systemPrompt: preset?.systemPrompt ?? '',
  providerId: preset?.providerId ?? '', modelId: preset?.modelId ?? '',
  temperature: preset?.temperature ?? 0.7, topP: preset?.topP ?? 1, maxTokens: preset?.maxTokens ?? 4096,
  approval: preset?.approval ?? 'ask', allowedTools: preset?.allowedTools ?? [], memoryScope: preset?.memoryScope ?? 'session',
  timeAwareness: preset?.timeAwareness ?? true, autoCompact: preset?.autoCompact ?? true,
  promptTemplate: preset?.promptTemplate ?? '', workspaceDir: preset?.workspaceDir ?? '',
});

/** 设置页「会话预设」：列表 + 行内套用/编辑/删除，表单与列表同页（不弹模态）。 */
export function PresetsPanel({ onChange }: { onChange?: () => void }) {
  const { data, setData, error, retry } = useSettingsResource(load);
  const [selected, select] = useState<string | null>();
  const [create, setCreate] = useState(false);
  const [status, setStatus] = useState('');
  const [confirm, setConfirm] = useState<AgentPreset | null>(null);
  const [targets, setTargets] = useState<Record<string, string>>({});
  const action = useSettingsAction();
  const removal = useSettingsAction();
  // 成功提示是轻量的：3 秒后自己消失，别把整页顶出一条常驻绿条。
  useEffect(() => {
    if (!status) return;
    const timer = setTimeout(() => setStatus(''), 3000);
    return () => clearTimeout(timer);
  }, [status]);
  if (error) return <SettingsError error={error} retry={retry}/>;
  if (!data) return <SettingsLoading label="正在加载会话预设"/>;
  const preset = data.list.items.find(item => item.id === selected);
  const activeSessions = data.sessions.filter(item => item.status === 'active');
  const targetOf = (id: string) => targets[id] ?? activeSessions[0]?.id ?? '';
  const upsert = (item: AgentPreset, notice: string) => {
    setData(current => current && ({ ...current, list: current.list.items.some(row => row.id === item.id)
      ? { items: current.list.items.map(row => row.id === item.id ? item : row), count: current.list.count }
      : { items: [item, ...current.list.items], count: current.list.count + 1 } }));
    select(item.id); setCreate(false); setStatus(notice); onChange?.();
  };
  const apply = (item: AgentPreset) => {
    const sessionId = targetOf(item.id);
    const session = activeSessions.find(row => row.id === sessionId);
    void (async () => {
      const ok = await action.run(async () => {
        if (!sessionId) throw Error('还没有可套用的会话');
        const result = await api.applyPreset(sessionId, item.id);
        setData(current => current && ({ ...current, sessions: current.sessions.map(row => row.id === result.session.id ? result.session : row) }));
        onChange?.();
        return result.notice || `已套用预设「${item.name}」`;
      });
      if (ok) setStatus(`${item.name} 已套用到「${session?.title ?? sessionId.slice(0, 8)}」`);
    })();
  };
  return <>
    <header className="settings-panel-header"><h2>会话预设</h2><SlidersHorizontal size={16}/></header>
    <p className="settings-help">把常用的模型、人设、工具白名单存成一套，新会话一键套上。</p>
    {status && <SettingsNotice notice={{ text: status, error: false }}/>}
    <div className="settings-grid">
      <div className="page-card provider-list settings-preset-list">
        <h2>预设列表</h2>
        {data.list.items.map(item => <div key={item.id} className={`settings-preset${item.id === selected ? ' selected' : ''}`} data-preset-id={item.id}>
          <div className="settings-preset-head">
            <strong>{item.name}</strong>
            {item.autoCompact && <small className="settings-tag">自动压缩</small>}
          </div>
          <p className="settings-meta">{summaryOf(item)}{item.workspaceDir ? ` · ${item.workspaceDir}` : ''}</p>
          <div className="settings-preset-actions">
            <select className="settings-preset-target" aria-label={`「${item.name}」套用到哪个会话`} value={targetOf(item.id)} disabled={!activeSessions.length} onChange={event => setTargets(current => ({ ...current, [item.id]: event.target.value }))}>
              {!activeSessions.length && <option value="">没有会话</option>}
              {activeSessions.map(row => <option key={row.id} value={row.id}>{row.title}</option>)}
            </select>
            <button type="button" className="button secondary" data-preset-apply={item.id} aria-label={`套用预设 ${item.name}`} disabled={action.busy || !activeSessions.length} onClick={() => apply(item)}><Play size={14}/> 套用</button>
            <button type="button" className="button secondary" data-preset-edit={item.id} aria-label={`编辑预设 ${item.name}`} onClick={() => { select(item.id); setCreate(false); action.clear(); }}><Pencil size={14}/> 编辑</button>
            <button type="button" className="button secondary settings-danger" data-preset-delete={item.id} aria-label={`删除预设 ${item.name}`} disabled={removal.busy} onClick={() => { removal.clear(); setConfirm(item); }}><Trash2 size={14}/> 删除</button>
          </div>
        </div>)}
        {!data.list.items.length && <><p className="panel-empty">还没有预设。把它存成一套，下一个会话就能直接套上。</p>
          <button type="button" className="button secondary" aria-pressed={create} onClick={() => { select(null); setCreate(true); action.clear(); }}><Plus size={15}/> 新建预设</button></>}
        {action.notice?.error && <SettingsNotice notice={action.notice}/>}
      </div>
      {(preset || create) && <PresetEditor key={preset?.id ?? 'new'} preset={preset} data={data} onSave={upsert}
        onDelete={id => { setData(current => current && ({ ...current, list: { items: current.list.items.filter(row => row.id !== id), count: Math.max(0, current.list.count - 1) } })); select(undefined); setCreate(false); setStatus('预设已删除'); onChange?.(); }}/>}
    </div>
    {confirm && <DeleteConfirmation title="删除会话预设" description={`删除「${confirm.name}」？已套用到会话上的人设不受影响。`} action={removal}
      onClose={() => { removal.clear(); setConfirm(null); }}
      onConfirm={async () => { await api.deletePreset(confirm.id); setData(current => current && ({ ...current, list: { items: current.list.items.filter(row => row.id !== confirm.id), count: Math.max(0, current.list.count - 1) } })); if (selected === confirm.id) select(undefined); setCreate(false); setStatus('预设已删除'); onChange?.(); return '预设已删除'; }}/>}
  </>;
}

function PresetEditor({ preset, data, onSave, onDelete }: {
  preset?: AgentPreset;
  data: Awaited<ReturnType<typeof load>>;
  onSave: (preset: AgentPreset, notice: string) => void;
  onDelete: (id: string) => void;
}) {
  const [draft, setDraft] = useState(() => draftFor(preset));
  const [confirm, setConfirm] = useState(false);
  const action = useSettingsAction();
  const edit = (value: Partial<typeof draft>) => setDraft(prev => ({ ...prev, ...value }));
  const providerChoices: Provider[] = data.providers;
  const modelChoices: ModelRow[] = data.models.filter(model => !draft.providerId || model.providerId === draft.providerId);
  const toolNames = [...new Set([...data.tools.map((tool: ToolSpec) => tool.name), ...draft.allowedTools])].sort((left, right) => left.localeCompare(right));
  const templates = [...new Set([...data.templates, draft.promptTemplate].filter(Boolean))].sort((left, right) => left.localeCompare(right));
  const save = () => action.run(async () => {
    const name = draft.name.trim();
    if (!name) throw Error('请输入预设名称');
    if (name.length > 40) throw Error('预设名称最多 40 个字符');
    if (!Number.isFinite(draft.temperature) || draft.temperature < 0 || draft.temperature > 2) throw Error('温度必须在 0–2 之间');
    if (!Number.isFinite(draft.topP) || draft.topP < 0 || draft.topP > 1) throw Error('top_p 必须在 0–1 之间');
    if (!Number.isFinite(draft.maxTokens) || draft.maxTokens < 1 || draft.maxTokens > 200000) throw Error('最大输出必须在 1–200000 之间');
    const workspaceDir = draft.workspaceDir.trim();
    if (workspaceDir && !absolutePath(workspaceDir)) throw Error('工作区必须是绝对路径（以 / 或盘符开头）');
    // 与后端同一套规则：工具去重、最多 64 个；空数组 = 不限制。
    const allowedTools = [...new Set(draft.allowedTools.map(tool => tool.trim()).filter(Boolean))].slice(0, 64);
    const input: PresetInput = {
      name, description: draft.description.trim() || null, systemPrompt: draft.systemPrompt,
      providerId: draft.providerId || null, modelId: draft.modelId || null,
      temperature: draft.temperature, topP: draft.topP, maxTokens: Math.round(draft.maxTokens),
      approval: draft.approval, allowedTools, memoryScope: draft.memoryScope,
      timeAwareness: draft.timeAwareness, autoCompact: draft.autoCompact,
      promptTemplate: draft.promptTemplate || null, workspaceDir: workspaceDir || null,
    };
    const saved = preset ? await api.updatePreset(preset.id, input) : await api.createPreset(input);
    setDraft(draftFor(saved.preset));
    onSave(saved.preset, saved.notice || `已保存预设「${name}」`);
    return saved.notice || '预设已保存';
  });
  return <>
    <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void save(); }}>
      <header className="settings-panel-header"><h2>{preset ? '编辑预设' : '新建预设'}</h2>{preset && <small className="settings-tag">{preset.id.slice(0, 8)}</small>}</header>
      <fieldset disabled={action.busy} className="settings-fields">
        <div className="settings-columns">
          <label className="field">名称<input required aria-label="预设名称" maxLength={40} value={draft.name} onChange={event => edit({ name: event.target.value })}/></label>
          <label className="field">说明<input aria-label="预设说明" value={draft.description} onChange={event => edit({ description: event.target.value })}/></label>
        </div>
        <label className="field">系统提示词<textarea aria-label="系统提示词" rows={6} value={draft.systemPrompt} onChange={event => edit({ systemPrompt: event.target.value })}/></label>
        <div className="settings-columns">
          <label className="field">提供商<select aria-label="提供商" value={draft.providerId} onChange={event => { const providerId = event.target.value; edit({ providerId, modelId: data.models.some(row => row.providerId === providerId && row.spec.id === draft.modelId) ? draft.modelId : '' }); }}>
            <option value="">跟随会话</option>{providerChoices.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
          </select></label>
          <label className="field">模型<select aria-label="模型" value={draft.modelId} onChange={event => edit({ modelId: event.target.value })}>
            <option value="">跟随会话</option>{draft.modelId && !modelChoices.some(row => row.spec.id === draft.modelId) && <option value={draft.modelId}>{draft.modelId}（当前配置）</option>}
            {[...new Map(modelChoices.map(row => [row.spec.id, row.spec.displayName]))].map(([id, name]) => <option key={id} value={id}>{name}</option>)}
          </select></label>
        </div>
        <h3>生成与执行</h3>
        <label className="field settings-range">温度 <output>{draft.temperature}</output><input aria-label="温度" type="range" min="0" max="2" step="0.1" value={Number.isNaN(draft.temperature) ? 0.7 : draft.temperature} onChange={event => edit({ temperature: event.target.valueAsNumber })}/></label>
        <label className="field settings-range">Top P <output>{draft.topP}</output><input aria-label="Top P" type="range" min="0" max="1" step="0.05" value={Number.isNaN(draft.topP) ? 1 : draft.topP} onChange={event => edit({ topP: event.target.valueAsNumber })}/></label>
        <div className="settings-columns">
          <label className="field">最大输出 (Token)<input aria-label="最大输出" type="number" required min="1" max="200000" value={Number.isNaN(draft.maxTokens) ? '' : draft.maxTokens} onChange={event => edit({ maxTokens: event.target.valueAsNumber })}/></label>
          <label className="field">审批模式<select aria-label="审批模式" value={draft.approval} onChange={event => edit({ approval: event.target.value as ApprovalMode })}>{Object.entries(approvals).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
          <label className="field">记忆范围<select aria-label="记忆范围" value={draft.memoryScope} onChange={event => edit({ memoryScope: event.target.value as MemoryScope })}>{Object.entries(scopes).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
          <label className="field">提示词模板<select aria-label="提示词模板" value={draft.promptTemplate} onChange={event => edit({ promptTemplate: event.target.value })}>
            <option value="">不绑定模板</option>{templates.map(name => <option key={name} value={name}>{name}</option>)}
          </select></label>
        </div>
        <div className="settings-toggles">
          <label className="toggle-field"><input type="checkbox" checked={draft.timeAwareness} onChange={event => edit({ timeAwareness: event.target.checked })}/> 时间感知</label>
          <label className="toggle-field"><input type="checkbox" checked={draft.autoCompact} onChange={event => edit({ autoCompact: event.target.checked })}/> 自动压缩</label>
        </div>
        <label className="field">工作区<input aria-label="工作区" placeholder="/home/baifeng/projects" value={draft.workspaceDir} onChange={event => edit({ workspaceDir: event.target.value })}/></label>
        <details className="settings-disclosure" open><summary>工具白名单 <span className="muted">{draft.allowedTools.length || '不限制'}</span></summary>
          <div className="settings-subfields"><p className="settings-help">一个都不选 = 不限制工具。可多选，最多 64 个。</p>
            {toolNames.length ? <div className="settings-tool-list">{toolNames.map(name => <label key={name} className="toggle-field" title={data.tools.find((tool: ToolSpec) => tool.name === name)?.description}><input type="checkbox" checked={draft.allowedTools.includes(name)} onChange={event => edit({ allowedTools: event.target.checked ? [...draft.allowedTools, name] : draft.allowedTools.filter(item => item !== name) })}/> <code>{name}</code></label>)}</div> : <p className="panel-empty">暂无可选工具</p>}
          </div>
        </details>
      </fieldset>
      {!confirm && <SettingsNotice notice={action.notice}/>}
      <div className="form-actions settings-actions">
        {preset && <button type="button" className="button secondary settings-danger" disabled={action.busy} onClick={() => { action.clear(); setConfirm(true); }}><Trash2 size={15}/> 删除</button>}
        <button className="button primary" disabled={action.busy}>{action.busy ? '正在处理…' : '保存'}</button>
      </div>
    </form>
    {confirm && preset && <DeleteConfirmation title="删除会话预设" description={`删除「${preset.name}」？已套用到会话上的人设不受影响。`} action={action}
      onClose={() => { action.clear(); setConfirm(false); }}
      onConfirm={async () => { await api.deletePreset(preset.id); onDelete(preset.id); return '预设已删除'; }}/>}
  </>;
}
