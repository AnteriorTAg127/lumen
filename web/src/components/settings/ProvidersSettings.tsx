import { FlaskConical, Plus, Trash2, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import type { ModelSpec, Provider, ProviderInput, ProviderKind } from '../../lib/types';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from './common';

const kinds: Record<ProviderKind, { name: string; url: string }> = {
  open_ai: { name: 'OpenAI 兼容', url: 'https://api.openai.com/v1' },
  anthropic: { name: 'Anthropic', url: 'https://api.anthropic.com' },
  gemini: { name: 'Gemini', url: 'https://generativelanguage.googleapis.com/v1beta' },
  mock: { name: '本地 Mock', url: 'mock://local' },
};
const defaults: ModelSpec = { id: '', displayName: '', contextWindow: 128000, maxOutput: 8192, priceIn: 0, priceOut: 0, priceCacheRead: 0, priceCacheWrite: 0, supportsTools: true, supportsVision: false, supportsCache: false, reasoning: false, streamUsage: true };
const modelNumbers = [
  { key: 'contextWindow', label: '上下文窗口 (Token)', integer: true }, { key: 'maxOutput', label: '最大输出 (Token)', integer: true },
  { key: 'priceIn', label: '输入价格', integer: false }, { key: 'priceOut', label: '输出价格', integer: false },
  { key: 'priceCacheRead', label: '缓存读取价格', integer: false }, { key: 'priceCacheWrite', label: '缓存写入价格', integer: false },
] as const;
const modelBooleans = [
  ['supportsTools', '支持工具'], ['supportsVision', '支持视觉'], ['supportsCache', '支持缓存'], ['reasoning', '支持推理'], ['streamUsage', '流内用量'],
] as const;
let key = 0;
const modelRow = (model = defaults) => ({ key: ++key, model: { ...model } });
const headerRow = (name = '', value = '') => ({ key: ++key, name, value });
const draftFor = (provider?: Provider) => ({
  name: provider?.name ?? '', kind: provider?.kind ?? 'open_ai', baseUrl: provider?.baseUrl ?? '', apiKey: '', enabled: provider?.enabled ?? true,
  headers: Object.entries(provider?.headers ?? {}).map(([name, value]) => headerRow(name, value)),
  models: provider ? provider.models.map(modelRow) : [modelRow()],
});

export function ProvidersSettings({ onChange }: { onChange?: () => void }) {
  const { data, setData, error, retry } = useSettingsResource(api.providers);
  const [selected, select] = useState<string | null>();
  useEffect(() => { if (data && selected === undefined && data.length) select(data[0].id); }, [data, selected]);
  const provider = data?.find(item => item.id === selected);
  const upsert = (item: Provider) => {
    setData(rows => rows?.some(row => row.id === item.id) ? rows.map(row => row.id === item.id ? item : row) : [...(rows ?? []), item]);
    select(item.id); onChange?.();
  };
  if (error) return <SettingsError error={error} retry={retry}/>;
  if (!data) return <SettingsLoading label="正在加载提供商"/>;
  return <div className="settings-grid">
    <div className="page-card provider-list"><h2>模型提供商</h2>
      {data.map(item => <button key={item.id} type="button" className={item.id === selected ? 'selected' : ''} aria-pressed={item.id === selected} onClick={() => select(item.id)}><span className={item.enabled ? 'online-dot' : 'legend-dot'}/><strong>{item.name}</strong><small>{item.enabled ? '已启用' : '已停用'}</small></button>)}
      {!data.length && <p className="panel-empty">尚未配置提供商</p>}
      <button type="button" className="button secondary" aria-pressed={selected === null} onClick={() => select(null)}><Plus size={15}/> 新建提供商</button>
    </div>
    {(provider || selected === null) && <ProviderEditor key={provider?.id ?? 'new'} provider={provider} onSave={upsert} onDelete={id => { setData(rows => rows?.filter(row => row.id !== id)); select(undefined); onChange?.(); }}/>} 
  </div>;
}

function ProviderEditor({ provider, onSave, onDelete }: { provider?: Provider; onSave: (value: Provider) => void; onDelete: (id: string) => void }) {
  const [draft, setDraft] = useState(() => draftFor(provider));
  const [dirty, setDirty] = useState(!provider);
  const [confirm, setConfirm] = useState(false);
  const action = useSettingsAction();
  const edit = (change: Partial<typeof draft>) => { setDraft(prev => ({ ...prev, ...change })); setDirty(true); };
  const editModel = (key: number, change: Partial<ModelSpec>) => edit({ models: draft.models.map(row => row.key === key ? { ...row, model: { ...row.model, ...change } } : row) });
  const editHeader = (key: number, change: { name?: string; value?: string }) => edit({ headers: draft.headers.map(row => row.key === key ? { ...row, ...change } : row) });
  const submit = () => action.run(async () => {
    const models = draft.models.map(({ model }) => ({ ...model, id: model.id.trim(), displayName: model.displayName.trim() }));
    if (!models.length || models.some(model => !model.id)) throw Error('请添加至少一个模型，并填写全部模型 ID');
    if (new Set(models.map(model => model.id)).size !== models.length) throw Error('模型 ID 不能重复');
    if (models.some(model => modelNumbers.some(({ key, integer }) => !Number.isFinite(model[key]) || model[key] < 0 || (integer && (!Number.isInteger(model[key]) || model[key] < 1 || model[key] > 4_294_967_295))))) {
      throw Error('请填写有效的模型容量与价格');
    }
    if (/^•{4,}/u.test(draft.apiKey.trim())) throw Error('请输入未脱敏的 API 密钥，或留空保留原密钥');
    const names = draft.headers.map(row => row.name.trim());
    if (names.some(name => !/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(name))) throw Error('请输入有效的 HTTP 请求头名称');
    if (new Set(names.map(name => name.toLowerCase())).size !== names.length) throw Error('请求头名称不能重复');
    if (draft.headers.some(row => /[\r\n]/.test(row.value))) throw Error('请求头值不能包含换行');
    const input: ProviderInput = {
      name: draft.name.trim(), kind: draft.kind, baseUrl: draft.baseUrl.trim(), enabled: draft.enabled, models,
      headers: Object.fromEntries(draft.headers.map(row => [row.name.trim(), row.value])),
      ...(draft.apiKey.trim() ? { apiKey: draft.apiKey.trim() } : {}),
    };
    const saved = provider ? await api.updateProvider(provider.id, input) : await api.createProvider(input);
    setDraft(draftFor(saved)); setDirty(false); onSave(saved);
    return '提供商已保存';
  });
  return <>
    <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void submit(); }}>
      <h2>{provider?.name ?? '新建提供商'}</h2>
      <fieldset disabled={action.busy} className="settings-fields">
        <div className="settings-columns">
          <label className="field">显示名称<input value={draft.name} placeholder="可留空，由服务端命名" onChange={event => edit({ name: event.target.value })}/></label>
          <label className="field">协议类型<select value={draft.kind} onChange={event => edit({ kind: event.target.value as ProviderKind })}>{Object.entries(kinds).map(([kind, info]) => <option key={kind} value={kind}>{info.name}</option>)}</select></label>
          <label className="field">接口基址<input type="url" value={draft.baseUrl} placeholder={kinds[draft.kind].url} onChange={event => edit({ baseUrl: event.target.value })}/></label>
          <label className="field">API 密钥<input type="password" autoComplete="new-password" value={draft.apiKey} placeholder={provider?.apiKey ? '已保存，填写以替换' : '可留空'} onChange={event => edit({ apiKey: event.target.value })}/>{provider?.apiKey && <small className="settings-help">留空保留现有密钥。</small>}</label>
        </div>
        <label className="toggle-field"><input type="checkbox" checked={draft.enabled} onChange={event => edit({ enabled: event.target.checked })}/> 启用该提供商</label>
        <details className="settings-disclosure">
          <summary>自定义请求头 <span className="muted">{draft.headers.length}</span></summary>
          <div className="settings-subfields">{draft.headers.map((row, i) => <div className="model-row" key={row.key}>
            <input required aria-label={`请求头 ${i + 1} 名称`} placeholder="X-Header" value={row.name} onChange={event => editHeader(row.key, { name: event.target.value })}/>
            <input aria-label={`请求头 ${i + 1} 值`} placeholder="请求头值" value={row.value} onChange={event => editHeader(row.key, { value: event.target.value })}/>
            <button type="button" className="icon-button" aria-label={`移除请求头 ${i + 1}`} onClick={() => edit({ headers: draft.headers.filter(header => header.key !== row.key) })}><X size={15}/></button>
          </div>)}<button type="button" className="button secondary" onClick={() => edit({ headers: [...draft.headers, headerRow()] })}><Plus size={15}/> 添加请求头</button></div>
        </details>
        <h3>可选模型</h3>
        {draft.models.map(({ key, model }, i) => <section className="settings-model" key={key}>
          <div className="model-row"><input required aria-label={`模型 ${i + 1} ID`} placeholder="模型 ID" value={model.id} onChange={event => editModel(key, { id: event.target.value })}/>
            <input aria-label={`模型 ${i + 1} 名称`} placeholder="显示名称" value={model.displayName} onChange={event => editModel(key, { displayName: event.target.value })}/>
            <button type="button" className="icon-button" aria-label={`移除模型 ${i + 1}`} onClick={() => edit({ models: draft.models.filter(row => row.key !== key) })}><X size={15}/></button></div>
          <details className="settings-disclosure"><summary>模型容量、价格与能力</summary><div className="settings-subfields">
            <p className="settings-help">价格单位：美元 / 百万 Token。</p>
            <div className="settings-columns">{modelNumbers.map(({ key: field, label, integer }) => <label key={field} className="field">{label}<input type="number" aria-label={`模型 ${i + 1} ${label}`} min={integer ? 1 : 0} max={integer ? 4_294_967_295 : undefined} step={integer ? 1 : 'any'} value={Number.isNaN(model[field]) ? '' : model[field]} onChange={event => editModel(key, { [field]: event.target.valueAsNumber })}/></label>)}</div>
            <div className="settings-toggles">{modelBooleans.map(([field, label]) => <label className="toggle-field" key={field}><input type="checkbox" checked={model[field]} onChange={event => editModel(key, { [field]: event.target.checked })}/> {label}</label>)}</div>
          </div></details>
        </section>)}
        <button type="button" className="button secondary" onClick={() => edit({ models: [...draft.models, modelRow()] })}><Plus size={15}/> 添加模型</button>
      </fieldset>
      {!confirm && <SettingsNotice notice={action.notice}/>}
      <div className="form-actions settings-actions">
        {provider && <button type="button" className="button secondary settings-danger" disabled={action.busy} onClick={() => { action.clear(); setConfirm(true); }}><Trash2 size={15}/> 删除</button>}
        <button type="button" className="button secondary" disabled={!provider || dirty || action.busy} title={!provider || dirty ? '请先保存配置' : undefined} onClick={() => { if (provider) void action.run(async () => { const result = await api.testProvider(provider.id); if (!result.ok) throw Error(`连接失败 · ${result.latencyMs} ms：${result.message}`); return `连接成功 · ${result.latencyMs} ms：${result.message}`; }); }}><FlaskConical size={15}/> 测试连接</button>
        <button className="button primary" disabled={action.busy}>{action.busy ? '正在处理…' : '保存'}</button>
      </div>
    </form>
    {confirm && provider && <DeleteConfirmation title="删除提供商" description={`删除「${provider.name}」及其模型配置？此操作不可撤销。`} action={action} onClose={() => { action.clear(); setConfirm(false); }} onConfirm={async () => { await api.deleteProvider(provider.id); onDelete(provider.id); return '提供商已删除'; }}/>}
  </>;
}
