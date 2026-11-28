import { FlaskConical, Plus, RefreshCw, Trash2, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import type { DiscoveredModel, ModelModality, ModelSpec, Provider, ProviderInput, ProviderKind } from '../../lib/types';
import { DeleteConfirmation, errorMessage, SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from './common';

const kinds: Record<ProviderKind, { name: string; url: string; note?: string }> = {
  open_ai: { name: 'OpenAI 兼容', url: 'https://api.openai.com/v1' },
  anthropic: { name: 'Anthropic', url: 'https://api.anthropic.com' },
  gemini: { name: 'Gemini', url: 'https://generativelanguage.googleapis.com/v1beta' },
  minimax: {
    name: 'MiniMax', url: 'https://api.minimax.io/v1',
    note: '对话走 OpenAI 兼容入口；图像 / 音乐 / 语音 / 视频走 MiniMax 原生接口（模型名如 MiniMax-H3、MiniMax-H3-Image、speech-2.8-hd、music-3.0）',
  },
  jev: { name: 'Jev 决策 API', url: 'https://jevapi.net/api/v1' },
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
/** 手填模型时的模态选项：决定它出现在「能力模型」的哪个槽位下拉里。 */
const modalityOptions = [
  ['chat', '对话'], ['image', '图像'], ['audio', '语音'], ['music', '音乐'], ['video', '视频'],
  ['embedding', '嵌入'], ['rerank', '重排'], ['decision', '决策'],
] as const;
let key = 0;
const modelRow = (model = defaults) => ({ key: ++key, model: { ...model } });
const headerRow = (name = '', value = '') => ({ key: ++key, name, value });
const MAX_TOKENS = 4_294_967_295;
const spinCss = '@keyframes lumen-spin{to{transform:rotate(360deg)}}.lumen-spin{animation:lumen-spin .9s linear infinite}';
const tokenField = (value: number | null, fallback: number) => typeof value === 'number' && Number.isFinite(value) && value > 0 ? Math.min(Math.round(value), MAX_TOKENS) : fallback;
const looksReasoning = (id: string) => /reasoning|think|o1|o3|r1/iu.test(id);
const contextLabel = (value: number | null) => (typeof value === 'number' && value > 0 ? `${value.toLocaleString('en-US')} 上下文` : '未知');

/** 把拉回来的候选模型补成完整 ModelSpec：缺什么就用当前协议的合理默认值。 */
function specFor(model: DiscoveredModel, kind: ProviderKind): ModelSpec {
  // MiniMax 的对话接口也是 OpenAI 兼容的，所以工具 / 视觉 / 缓存都按兼容协议给默认值。
  const compatible = kind === 'open_ai' || kind === 'jev' || kind === 'minimax';
  const modality = model.modality ?? 'chat';
  return {
    ...defaults,
    id: model.id,
    displayName: model.displayName.trim() || model.id,
    contextWindow: tokenField(model.contextWindow, defaults.contextWindow),
    maxOutput: tokenField(model.maxOutput, defaults.maxOutput),
    supportsTools: modality === 'chat',
    supportsVision: compatible && modality === 'chat',
    supportsCache: compatible && modality === 'chat',
    reasoning: looksReasoning(model.id),
    modality,
  };
}
interface Discovery {
  models: DiscoveredModel[];
  selected: string[];
  filter: string;
}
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
  const [discovery, setDiscovery] = useState<Discovery | null>(null);
  const [discovering, setDiscovering] = useState(false);
  const [discoverError, setDiscoverError] = useState<string | null>(null);
  const edit = (change: Partial<typeof draft>) => { setDraft(prev => ({ ...prev, ...change })); setDirty(true); };
  const editModel = (key: number, change: Partial<ModelSpec>) => edit({ models: draft.models.map(row => row.key === key ? { ...row, model: { ...row.model, ...change } } : row) });
  const editHeader = (key: number, change: { name?: string; value?: string }) => edit({ headers: draft.headers.map(row => row.key === key ? { ...row, ...change } : row) });
  const added = new Set(draft.models.map(row => row.model.id.trim()).filter(Boolean));
  const refreshModels = async () => {
    setDiscoverError(null);
    setDiscovering(true);
    const body = { kind: draft.kind, name: draft.name.trim(), baseUrl: draft.baseUrl.trim(), apiKey: draft.apiKey.trim() };
    try {
      const result = provider ? await api.discoverProviderModels(provider.id, body) : await api.discoverModels(body);
      setDiscovery({ models: result.models, selected: [], filter: '' });
      if (!result.models.length) setDiscoverError('提供商没有返回任何模型');
    } catch (error) {
      setDiscoverError(errorMessage(error));
    } finally {
      setDiscovering(false);
    }
  };
  const togglePick = (id: string) => setDiscovery(prev => prev ? { ...prev, selected: prev.selected.includes(id) ? prev.selected.filter(item => item !== id) : [...prev.selected, id] } : prev);
  const needle = discovery?.filter.trim().toLowerCase() ?? '';
  const visibleModels = discovery ? discovery.models.filter(model => !needle || model.id.toLowerCase().includes(needle) || model.displayName.toLowerCase().includes(needle)) : [];
  const pickable = visibleModels.filter(model => !added.has(model.id));
  const pickedCount = discovery ? discovery.selected.filter(id => !added.has(id)).length : 0;
  const toggleAll = () => setDiscovery(prev => {
    if (!prev) return prev;
    const ids = pickable.map(model => model.id);
    const all = ids.length > 0 && ids.every(id => prev.selected.includes(id));
    return { ...prev, selected: all ? prev.selected.filter(id => !ids.includes(id)) : [...new Set([...prev.selected, ...ids])] };
  });
  const addPicked = () => {
    if (!discovery) return;
    const picks = discovery.models.filter(model => discovery.selected.includes(model.id) && !added.has(model.id));
    if (!picks.length) return;
    const kept = draft.models.filter(row => row.model.id.trim());
    edit({ models: [...kept, ...picks.map(model => modelRow(specFor(model, draft.kind)))] });
    setDiscovery(null);
    setDiscoverError(null);
  };
  const submit = () => action.run(async () => {
    const models = draft.models.map(({ model }) => ({ ...model, id: model.id.trim(), displayName: model.displayName.trim(), modality: model.modality ?? 'chat' }));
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
    <style>{spinCss}</style>
    <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void submit(); }}>
      <h2>{provider?.name ?? '新建提供商'}</h2>
      <fieldset disabled={action.busy} className="settings-fields">
        <div className="settings-columns">
          <label className="field">显示名称<input value={draft.name} placeholder="可留空，由服务端命名" onChange={event => edit({ name: event.target.value })}/></label>
          <label className="field">协议类型<select value={draft.kind} onChange={event => edit({ kind: event.target.value as ProviderKind })}>{Object.entries(kinds).map(([kind, info]) => <option key={kind} value={kind}>{info.name}</option>)}</select></label>
          <label className="field">接口基址<input type="url" value={draft.baseUrl} placeholder={kinds[draft.kind].url} onChange={event => edit({ baseUrl: event.target.value })}/></label>
          <label className="field">API 密钥<input type="password" autoComplete="new-password" value={draft.apiKey} placeholder={provider?.apiKey ? '已保存，填写以替换' : '可留空'} onChange={event => edit({ apiKey: event.target.value })}/>{provider?.apiKey && <small className="settings-help">留空保留现有密钥。</small>}</label>
        </div>
        {kinds[draft.kind].note && <p className="settings-help">{kinds[draft.kind].note}</p>}
        <label className="toggle-field"><input type="checkbox" checked={draft.enabled} onChange={event => edit({ enabled: event.target.checked })}/> 启用该提供商</label>
        <details className="settings-disclosure">
          <summary>自定义请求头 <span className="muted">{draft.headers.length}</span></summary>
          <div className="settings-subfields">{draft.headers.map((row, i) => <div className="model-row" key={row.key}>
            <input required aria-label={`请求头 ${i + 1} 名称`} placeholder="X-Header" value={row.name} onChange={event => editHeader(row.key, { name: event.target.value })}/>
            <input aria-label={`请求头 ${i + 1} 值`} placeholder="请求头值" value={row.value} onChange={event => editHeader(row.key, { value: event.target.value })}/>
            <button type="button" className="icon-button" aria-label={`移除请求头 ${i + 1}`} onClick={() => edit({ headers: draft.headers.filter(header => header.key !== row.key) })}><X size={15}/></button>
          </div>)}<button type="button" className="button secondary" onClick={() => edit({ headers: [...draft.headers, headerRow()] })}><Plus size={15}/> 添加请求头</button></div>
        </details>
        <div className="settings-toolbar">
          <button type="button" className="button secondary" disabled={discovering} onClick={() => void refreshModels()}><RefreshCw size={15} className={discovering ? 'lumen-spin' : undefined}/> {discovering ? '拉取中…' : '拉取模型列表'}</button>
          <small className="settings-help">从提供商读取可用模型，勾选后加入下方列表。</small>
        </div>
        {discoverError && <p className="error-label" role="alert">{discoverError}</p>}
        {discovery && <section className="settings-model" aria-label="远程模型列表">
          <div className="settings-toolbar">
            <input type="search" aria-label="搜索模型" placeholder="搜索模型 ID 或名称" value={discovery.filter} onChange={event => setDiscovery(prev => prev ? { ...prev, filter: event.target.value } : prev)} style={{ flex: '1 1 150px', minWidth: 0, minHeight: 32, background: 'var(--field)', border: '1px solid var(--line)', borderRadius: 7, padding: '5px 8px', color: 'var(--text)' }}/>
            <label className="toggle-field"><input type="checkbox" disabled={!pickable.length} checked={pickable.length > 0 && pickable.every(model => discovery.selected.includes(model.id))} onChange={toggleAll}/> 全选</label>
            <small className="settings-help">共 {discovery.models.length} 个</small>
          </div>
          <div style={{ display: 'grid', gap: 2, maxHeight: 232, overflowY: 'auto' }}>
            {visibleModels.map(model => <label key={model.id} style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '4px 2px', fontSize: 12, opacity: added.has(model.id) ? 0.5 : 1 }}>
              <input type="checkbox" disabled={added.has(model.id)} checked={added.has(model.id) || discovery.selected.includes(model.id)} onChange={() => togglePick(model.id)}/>
              <span style={{ fontFamily: 'var(--mono)', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{model.id}</span>
              {model.displayName !== model.id && <span className="muted" style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{model.displayName}</span>}
              <span className="settings-tag" style={{ marginLeft: 'auto' }}>{contextLabel(model.contextWindow)}</span>
              {added.has(model.id) && <span className="settings-tag">已添加</span>}
            </label>)}
            {!visibleModels.length && <p className="settings-help">没有匹配的模型</p>}
          </div>
          <div className="settings-toolbar">
            <button type="button" className="button primary" disabled={!pickedCount} onClick={addPicked}>添加选中 {pickedCount} 个</button>
            <button type="button" className="button secondary" onClick={() => { setDiscovery(null); setDiscoverError(null); }}>收起</button>
          </div>
        </section>}
        <h3>可选模型</h3>
        {draft.models.map(({ key, model }, i) => <section className="settings-model" key={key}>
          <div className="model-row"><input required aria-label={`模型 ${i + 1} ID`} placeholder="模型 ID" value={model.id} onChange={event => editModel(key, { id: event.target.value })}/>
            <input aria-label={`模型 ${i + 1} 名称`} placeholder="显示名称" value={model.displayName} onChange={event => editModel(key, { displayName: event.target.value })}/>
            <button type="button" className="icon-button" aria-label={`移除模型 ${i + 1}`} onClick={() => edit({ models: draft.models.filter(row => row.key !== key) })}><X size={15}/></button></div>
          <details className="settings-disclosure"><summary>模型容量、价格与能力</summary><div className="settings-subfields">
            <label className="field">模态<select aria-label={`模型 ${i + 1} 模态`} value={model.modality ?? 'chat'} onChange={event => editModel(key, { modality: event.target.value as ModelModality })}>{modalityOptions.map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select><small className="settings-help">模态决定它出现在「能力模型」的哪个槽位下拉里。</small></label>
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
