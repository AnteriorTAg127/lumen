import { Plus, Star, Trash2, UserRound } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import type { ApprovalMode, AppSettings, MemoryScope, ModelRow, Persona, PersonaInput, ToolSpec } from '../../lib/types';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsAction, useSettingsResource } from './common';

const load = async () => {
  const [personas, models, tools] = await Promise.all([api.personas(), api.models(), api.tools()]);
  return { personas, models, tools };
};
const approvals: Record<ApprovalMode, string> = { auto: '自动', ask: '询问', read_only: '只读' };
const scopes: Record<MemoryScope, string> = { off: '关闭', session: '会话', global: '全局' };
const draftFor = (persona?: Persona) => ({
  name: persona?.name ?? '', description: persona?.description ?? '', systemPrompt: persona?.systemPrompt ?? '',
  avatar: persona?.avatar ?? '', color: persona?.color ?? '', providerId: persona?.providerId ?? '', modelId: persona?.modelId ?? '',
  temperature: persona?.temperature ?? 0.7, topP: persona?.topP ?? 1, maxTokens: persona?.maxTokens ?? 4096,
  approval: persona?.approval ?? 'ask', allowedTools: persona?.allowedTools ?? [], memoryScope: persona?.memoryScope ?? 'session',
  timeAwareness: persona?.timeAwareness ?? true, autoCompact: persona?.autoCompact ?? true,
});

export function PersonasSettings({ onChange, onSettingsChange }: { onChange?: () => void; onSettingsChange?: (value: AppSettings) => void }) {
  const { data, setData, error, retry } = useSettingsResource(load);
  const [selected, select] = useState<string | null>();
  const [create, setCreate] = useState(false);
  const [status, setStatus] = useState('');
  useEffect(() => {
    if (data?.personas.length && selected === undefined) select((data.personas.find(persona => persona.isDefault) ?? data.personas[0]).id);
  }, [data, selected]);
  const persona = data?.personas.find(item => item.id === selected);
  const upsert = (item: Persona) => {
    setData(current => current && ({ ...current, personas: current.personas.some(row => row.id === item.id)
      ? current.personas.map(row => row.id === item.id ? item : row) : [...current.personas, item] }));
    if (create) setStatus('人设已保存');
    select(item.id); setCreate(false); onChange?.();
  };
  if (error) return <SettingsError error={error} retry={retry}/>;
  if (!data) return <SettingsLoading label="正在加载人设"/>;
  return <>
    <div className="settings-grid">
      <div className="page-card provider-list"><h2>人设列表</h2>
        {data.personas.map(item => <button key={item.id} type="button" className={item.id === selected ? 'selected' : ''} aria-pressed={item.id === selected} onClick={() => { select(item.id); setCreate(false); setStatus(''); }}><UserRound size={15}/><strong>{item.name}</strong>{item.isDefault && <small>默认</small>}</button>)}
        {!data.personas.length && <p className="panel-empty">尚无人设</p>}
        <button type="button" className="button secondary" aria-pressed={create} onClick={() => { select(null); setCreate(true); setStatus(''); }}><Plus size={15}/> 新建人设</button>
      </div>
      {(persona || create) && <PersonaEditor key={persona?.id ?? 'new'} persona={persona} models={data.models} tools={data.tools} onSave={upsert}
        onDefault={id => { setData(current => current && ({ ...current, personas: current.personas.map(row => ({ ...row, isDefault: row.id === id })) })); onChange?.(); }}
        onSettingsChange={onSettingsChange}
        onDelete={id => { setData(current => current && ({ ...current, personas: current.personas.filter(row => row.id !== id) })); select(undefined); setStatus('人设已删除'); onChange?.(); }}/>}
    </div>
    {status && <SettingsNotice notice={{ text: status, error: false }}/>}
  </>;
}

function PersonaEditor({ persona, models, tools, onSave, onDelete, onDefault, onSettingsChange }: {
  persona?: Persona; models: ModelRow[]; tools: ToolSpec[]; onSave: (value: Persona) => void; onDelete: (id: string) => void;
  onDefault: (id: string) => void; onSettingsChange?: (value: AppSettings) => void;
}) {
  const [draft, setDraft] = useState(() => draftFor(persona));
  const [confirm, setConfirm] = useState(false);
  const action = useSettingsAction();
  const edit = (value: Partial<typeof draft>) => setDraft(prev => ({ ...prev, ...value }));
  const toolNames = [...new Set([...tools.map(tool => tool.name), ...draft.allowedTools])].sort((a, b) => a.localeCompare(b));
  const modelChoices = models.filter(model => !draft.providerId || model.providerId === draft.providerId);
  const providers = new Map(models.map(model => [model.providerId, model.providerName]));
  if (persona?.providerId && !providers.has(persona.providerId)) providers.set(persona.providerId, persona.providerId);
  const applyDefault = (id: string) => action.run(async () => {
    const result = await api.setDefaultPersona(id);
    const nextId = result.defaultPersonaId;
    onDefault(nextId);
    try { const settings = await api.updateSettings({ defaultPersonaId: nextId }); onSettingsChange?.(settings); }
    catch (error) { throw Error(`人设已标记为默认，但应用默认值尚未更新：${errorMessage(error)}。请重试「设为默认」。`); }
    return '默认人设已更新';
  });
  const save = () => action.run(async () => {
    const name = draft.name.trim();
    if (!name) throw Error('请输入人设名称');
    if ([draft.temperature, draft.topP, draft.maxTokens].some(value => !Number.isFinite(value))) throw Error('请填写有效的采样参数');
    if (persona && (['description', 'avatar', 'color'] as const).some(field => persona[field] && !draft[field].trim())) {
      throw Error('服务端会保留留空的简介、头像与颜色。请填入新值，或创建一条新的人设。');
    }
    if (persona?.modelId && draft.providerId !== persona.providerId && !draft.modelId) throw Error('请为新提供商选择一个模型');
    const defaults: PersonaInput = {
      ...draft, name, description: draft.description.trim() || undefined, avatar: draft.avatar.trim() || undefined, color: draft.color.trim() || undefined,
      providerId: draft.providerId || undefined, modelId: draft.modelId || undefined,
    };
    const saved = persona ? await api.updatePersona(persona.id, defaults) : await api.createPersona(defaults);
    setDraft(draftFor(saved)); onSave(saved);
    return '人设已保存';
  });
  return <>
    <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void save(); }}>
      <header className="settings-panel-header"><h2>{persona ? '编辑人设' : '新建人设'}</h2>{persona?.isBuiltin && <small className="settings-tag">内置人设</small>}</header>
      <fieldset disabled={action.busy} className="settings-fields">
        <div className="settings-columns">
          <label className="field">名称<input required value={draft.name} onChange={event => edit({ name: event.target.value })}/></label>
          <label className="field">简介<input value={draft.description} onChange={event => edit({ description: event.target.value })}/></label>
          <label className="field">头像<input value={draft.avatar} placeholder="图标或文字" onChange={event => edit({ avatar: event.target.value })}/></label>
          <label className="field">颜色<input value={draft.color} placeholder="#7c5cff" onChange={event => edit({ color: event.target.value })}/></label>
        </div>
        <label className="field">系统提示<textarea rows={7} value={draft.systemPrompt} onChange={event => edit({ systemPrompt: event.target.value })}/></label>
        <div className="settings-columns">
          <label className="field">模型提供商<select value={draft.providerId} onChange={event => { const providerId = event.target.value; edit({ providerId, modelId: models.some(row => row.providerId === providerId && row.spec.id === draft.modelId) ? draft.modelId : '' }); }}>
            <option value="" disabled={!!persona?.providerId}>跟随工作台</option>{[...providers].map(([id, name]) => <option key={id} value={id}>{name}</option>)}
          </select></label>
          <label className="field">模型<select value={draft.modelId} onChange={event => edit({ modelId: event.target.value })}>
            <option value="" disabled={!!persona?.modelId}>跟随工作台</option>{draft.modelId && !modelChoices.some(row => row.spec.id === draft.modelId) && <option value={draft.modelId}>{draft.modelId}（当前配置）</option>}
            {[...new Map(modelChoices.map(row => [row.spec.id, row.spec.displayName]))].map(([id, name]) => <option key={id} value={id}>{name}</option>)}
          </select></label>
        </div>
        {persona?.modelId && draft.providerId !== persona.providerId && !draft.modelId && <p className="settings-help">更换提供商时，请为已有模型绑定选择新模型。</p>}
        <h3>生成与执行</h3>
        <div className="settings-columns">
          <label className="field">温度<input type="number" required min="0" max="2" step="any" value={Number.isNaN(draft.temperature) ? '' : draft.temperature} onChange={event => edit({ temperature: event.target.valueAsNumber })}/></label>
          <label className="field">Top P<input type="number" required min="0" max="1" step="any" value={Number.isNaN(draft.topP) ? '' : draft.topP} onChange={event => edit({ topP: event.target.valueAsNumber })}/></label>
          <label className="field">最大输出 (Token)<input type="number" required min="1" max="200000" value={Number.isNaN(draft.maxTokens) ? '' : draft.maxTokens} onChange={event => edit({ maxTokens: event.target.valueAsNumber })}/></label>
          <label className="field">审批模式<select value={draft.approval} onChange={event => edit({ approval: event.target.value as ApprovalMode })}>{Object.entries(approvals).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
          <label className="field">记忆作用域<select value={draft.memoryScope} onChange={event => edit({ memoryScope: event.target.value as MemoryScope })}>{Object.entries(scopes).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
        </div>
        <div className="settings-toggles">
          <label className="toggle-field"><input type="checkbox" checked={draft.timeAwareness} onChange={event => edit({ timeAwareness: event.target.checked })}/> 时间感知</label>
          <label className="toggle-field"><input type="checkbox" checked={draft.autoCompact} onChange={event => edit({ autoCompact: event.target.checked })}/> 自动折叠</label>
        </div>
        <details className="settings-disclosure"><summary>允许的工具 <span className="muted">{draft.allowedTools.length || '不限'}</span></summary>
          <div className="settings-subfields"><p className="settings-help">可多选；未选择时不限制工具。</p>
            {toolNames.length ? <div className="settings-tool-list">{toolNames.map(name => <label key={name} className="toggle-field" title={tools.find(tool => tool.name === name)?.description}><input type="checkbox" checked={draft.allowedTools.includes(name)} onChange={event => edit({ allowedTools: event.target.checked ? [...draft.allowedTools, name] : draft.allowedTools.filter(item => item !== name) })}/> <code>{name}</code></label>)}</div> : <p className="panel-empty">暂无可选工具</p>}
          </div>
        </details>
      </fieldset>
      {!confirm && <SettingsNotice notice={action.notice}/>}
      <div className="form-actions settings-actions">
        {persona && !persona.isBuiltin && <button type="button" className="button secondary settings-danger" disabled={action.busy} onClick={() => { action.clear(); setConfirm(true); }}><Trash2 size={15}/> 删除</button>}
        {persona && <button type="button" className="button secondary" disabled={action.busy} onClick={() => void applyDefault(persona.id)}><Star size={15}/> {persona.isDefault ? '设为默认（当前默认）' : '设为默认'}</button>}
        <button className="button primary" disabled={action.busy}>{action.busy ? '正在处理…' : '保存'}</button>
      </div>
    </form>
    {confirm && persona && <DeleteConfirmation title="删除人设" description={`删除「${persona.name}」？此操作不可撤销。`} action={action} onClose={() => { action.clear(); setConfirm(false); }} onConfirm={async () => { await api.deletePersona(persona.id); onDelete(persona.id); return '人设已删除'; }}/>}
  </>;
}
