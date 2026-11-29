import { FolderSearch, RefreshCw, Trash2 } from 'lucide-react';
import { useState } from 'react';
import { api } from '../../lib/api';
import type { PluginConfigField, PluginConfigView, PluginInfo } from '../../lib/types';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsAction, useSettingsResource } from './common';

const statuses: Record<string, string> = { loaded: '已加载', disabled: '已停用', error: '加载失败', installed: '已安装', unloaded: '未加载' };
const statusName = (status: string) => statuses[status] ?? status;

export function PluginsSettings({ onChange }: { onChange?: () => void }) {
  const { data, setData, error, retry } = useSettingsResource(api.plugins);
  const [path, setPath] = useState('');
  const [confirm, setConfirm] = useState<PluginInfo>();
  const action = useSettingsAction();
  const upsert = (plugin: PluginInfo) => setData(items => [plugin, ...(items ?? []).filter(item => item.id !== plugin.id)]);
  const refresh = async (kind: 'scan' | 'reload') => {
    const rows = await (kind === 'scan' ? api.scanPlugins() : api.reloadPlugins());
    setData(rows); onChange?.();
    return kind === 'scan' ? `扫描完成 · ${rows.length} 个插件` : `重载完成 · ${rows.length} 个插件`;
  };
  if (error) return <SettingsError error={error} retry={retry}/>;
  if (!data) return <SettingsLoading label="正在加载插件"/>;
  return <section className="page-card settings-form">
    <header className="settings-panel-header settings-panel-wrap"><h2>WASM 插件</h2><div className="settings-toolbar">
      <button type="button" className="button secondary" disabled={action.busy} onClick={() => void action.run(() => refresh('scan'))}><FolderSearch size={15}/> 扫描目录</button>
      <button type="button" className="button secondary" disabled={action.busy} onClick={() => void action.run(() => refresh('reload'))}><RefreshCw size={15}/> 重载插件</button>
    </div></header>
    {data.map(plugin => <PluginItem key={plugin.id} plugin={plugin} busy={action.busy} onToggle={enabled => void action.run(async () => {
      upsert(await api.enablePlugin(plugin.id, enabled)); onChange?.(); return enabled ? '插件已启用' : '插件已停用';
    })} onDelete={() => { action.clear(); setConfirm(plugin); }}/>) }
    {!data.length && <p className="panel-empty">尚未安装插件</p>}
    <form className="plugin-form" onSubmit={event => { event.preventDefault(); void action.run(async () => {
      if (!path.trim()) throw Error('请输入插件路径');
      upsert(await api.installPlugin(path.trim())); setPath(''); onChange?.(); return '插件已安装';
    }); }}>
      <label className="field">安装路径<input required value={path} disabled={action.busy} onChange={event => setPath(event.target.value)} placeholder="/path/to/hello"/><small className="settings-help">填写含 plugin.toml 的服务端目录，可用绝对路径或相对于插件目录的路径。</small></label>
      <button className="button primary" disabled={action.busy || !path.trim()}>安装插件</button>
    </form>
    {!confirm && <SettingsNotice notice={action.notice}/>}
    {confirm && <DeleteConfirmation title="卸载插件" description={`卸载「${confirm.name}」？该插件提供的工具将从工作台移除。`} action={action}
      onClose={() => setConfirm(undefined)} onConfirm={async () => { await api.deletePlugin(confirm.id); setData(rows => rows?.filter(row => row.id !== confirm.id)); onChange?.(); return '插件已卸载'; }}/>}
  </section>;
}

function PluginItem({ plugin, busy, onToggle, onDelete }: { plugin: PluginInfo; busy: boolean; onToggle: (enabled: boolean) => void; onDelete: () => void }) {
  const [details, setDetails] = useState<PluginInfo>();
  const [detailError, setDetailError] = useState('');
  const [loading, setLoading] = useState(false);
  const show = async () => {
    if (loading) return;
    setLoading(true); setDetailError('');
    try { setDetails(await api.plugin(plugin.id)); }
    catch (error) { setDetailError(errorMessage(error)); }
    finally { setLoading(false); }
  };
  const item = details && details.updatedAt === plugin.updatedAt && details.enabled === plugin.enabled && details.status === plugin.status ? details : plugin;
  return <article className="plugin-row settings-plugin">
    <div><strong>{item.name}</strong> <code>{item.version}</code><span>{item.path}</span>
      <small>{statusName(item.status)} · {item.kind.toUpperCase()} · {item.tools.length} 个工具</small></div>
    <div className="settings-toolbar"><label className="toggle-field"><input type="checkbox" checked={item.enabled} disabled={busy} onChange={event => onToggle(event.target.checked)} aria-label={`启用 ${item.name}`}/> 启用</label>
      <button type="button" className="icon-button settings-danger" disabled={busy} aria-label={`卸载 ${item.name}`} title="卸载插件" onClick={onDelete}><Trash2 size={15}/></button></div>
    {item.lastError && <p className="error-label" role="alert">{item.lastError}</p>}
    <details className="settings-disclosure settings-plugin-details" onToggle={event => { if (event.currentTarget.open) void show(); }}><summary>插件详情</summary>
      <div className="settings-subfields" aria-busy={loading}>
        {detailError && <div className="error-label settings-feedback" role="alert">{detailError}<button type="button" className="button secondary" onClick={() => void show()}>重试</button></div>}
        {item.description && <p>{item.description}</p>}
        <dl className="settings-meta">
          <dt>ID</dt><dd><code>{item.id}</code></dd><dt>作者</dt><dd>{item.author ?? '—'}</dd>
          <dt>安装时间</dt><dd><time dateTime={item.installedAt}>{formatTime(item.installedAt)}</time></dd>
          <dt>更新时间</dt><dd><time dateTime={item.updatedAt}>{formatTime(item.updatedAt)}</time></dd>
        </dl>
        <h3>提供的工具</h3>{item.tools.length ? <ul className="settings-plugin-tools">{item.tools.map(tool => <li key={tool.name}><code>{tool.name}</code>{tool.description && <p>{tool.description}</p>}<small>{tool.readOnly ? '只读' : '可写'}{tool.dangerous ? ' · 敏感操作' : ''}</small></li>)}</ul> : <p className="settings-help">该插件没有提供工具。</p>}
        {item.permissions !== null && <details className="settings-disclosure"><summary>权限</summary><pre className="settings-json">{JSON.stringify(item.permissions, null, 2)}</pre></details>}
        {item.manifest !== null && <details className="settings-disclosure"><summary>清单</summary><pre className="settings-json">{JSON.stringify(item.manifest, null, 2)}</pre></details>}
      </div>
    </details>
    <PluginConfigPanel pluginId={plugin.id} name={item.name}/>
  </article>;
}

function PluginConfigPanel({ pluginId, name }: { pluginId: string; name: string }) {
  const [view, setView] = useState<PluginConfigView>();
  const [draft, setDraft] = useState<Record<string, unknown>>({});
  const [touched, setTouched] = useState<Record<string, boolean>>({});
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(false);

  const load = async () => {
    if (loading) return;
    setLoading(true); setError(''); setNotice('');
    try {
      const next = await api.pluginConfig(pluginId);
      setView(next); setDraft({ ...next.values }); setTouched({});
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setLoading(false); }
  };

  const save = async () => {
    if (!view || busy) return;
    const values: Record<string, unknown> = { ...view.values };
    for (const field of view.fields) if (!field.secret || touched[field.key]) values[field.key] = draft[field.key];
    setBusy(true); setError(''); setNotice('');
    try {
      const saved = await api.savePluginConfig(pluginId, values);
      setView({ ...view, values: saved.values, fields: view.fields.map(field => ({ ...field, hasValue: saved.values[field.key] !== undefined && saved.values[field.key] !== '' })) });
      setDraft({ ...saved.values }); setTouched({});
      setNotice('配置已保存，下次插件调用即生效');
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setBusy(false); }
  };

  const setValue = (field: PluginConfigField, value: unknown) => {
    setDraft(current => ({ ...current, [field.key]: value }));
    setTouched(current => ({ ...current, [field.key]: true }));
  };

  return <details className="settings-disclosure settings-plugin-config" onToggle={event => { if (event.currentTarget.open && !view) void load(); }}>
    <summary>插件配置</summary>
    <div className="settings-subfields settings-plugin-config-body" aria-busy={loading || busy}>
      {error && <div className="error-label settings-feedback" role="alert">{error}<button type="button" className="button secondary" onClick={() => void load()}>重试</button></div>}
      {notice && <div className="settings-status settings-feedback" role="status">{notice}</div>}
      {loading && !view && <p className="settings-help">正在读取 {name} 的配置…</p>}
      {view && view.fields.length === 0 && <p className="settings-help">该插件没有声明配置项。在 <code>plugin.toml</code> 里加 <code>[[config]]</code> 即可让宿主渲染这张表单。</p>}
      {view && view.fields.length > 0 && <div className="plugin-config-grid">
        {view.fields.map(field => <label key={field.key} className="plugin-config-field" htmlFor={`plugin-config-${pluginId}-${field.key}`}>
          <span className="plugin-config-label">{field.label ?? field.key}{field.secret && <em>（密钥）</em>}</span>
          {field.kind === 'boolean'
            ? <input id={`plugin-config-${pluginId}-${field.key}`} type="checkbox" checked={Boolean(draft[field.key])} onChange={event => setValue(field, event.target.checked)}/>
            : field.kind === 'select'
              ? <select id={`plugin-config-${pluginId}-${field.key}`} value={String(draft[field.key] ?? '')} onChange={event => setValue(field, event.target.value)}>
                  {field.options.map(option => <option key={option} value={option}>{option}</option>)}
                </select>
              : <input id={`plugin-config-${pluginId}-${field.key}`} type={field.kind === 'number' ? 'number' : field.secret ? 'password' : 'text'}
                  value={draft[field.key] === undefined || draft[field.key] === null ? '' : String(draft[field.key])}
                  placeholder={field.secret && field.hasValue ? '已保存，留空表示不修改' : ''}
                  autoComplete={field.secret ? 'new-password' : 'off'}
                  onChange={event => setValue(field, field.kind === 'number' ? (event.target.value === '' ? '' : Number(event.target.value)) : event.target.value)}/>}
          <small className="plugin-config-hint">{field.description ?? `默认值：${JSON.stringify(field.default)}`}{field.secret && field.hasValue ? ' · 已保存' : ''}</small>
        </label>)}
      </div>}
      {view && view.fields.length > 0 && <div className="settings-toolbar">
        <button type="button" className="button" disabled={busy} onClick={() => void save()}>{busy ? '保存中…' : '保存配置'}</button>
        <button type="button" className="button secondary" disabled={busy} onClick={() => { setDraft({ ...view.values }); setTouched({}); setNotice(''); setError(''); }}>还原</button>
      </div>}
    </div>
  </details>;
}

function formatTime(value: string) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString('zh-CN', { hour12: false });
}
