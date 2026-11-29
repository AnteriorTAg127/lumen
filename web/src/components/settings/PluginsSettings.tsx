import { Download, FolderSearch, RefreshCw, Trash2, Upload } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api } from '../../lib/api';
import type { MarketEntry, MarketIndex, PluginConfigField, PluginConfigView, PluginHookTryResult, PluginInfo, PluginLintReport, PluginPageInfo } from '../../lib/types';
import PluginConflictsPanel from './PluginConflictsPanel';
import { PluginPage } from './PluginPage';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsAction, useSettingsResource } from './common';

const statuses: Record<string, string> = { loaded: '已加载', disabled: '已停用', error: '加载失败', installed: '已安装', unloaded: '未加载' };
const statusName = (status: string) => statuses[status] ?? status;

/** 已知钩子点的中文名；未知名字原样展示（后端 `GET /hooks` 也会带 label）。 */
const hookLabels: Record<string, string> = { 'tool.before': '工具调用前', 'tool.after': '工具调用后', 'turn.before': '回合开始前', 'turn.after': '回合结束后' };
/** 语义差异是用户最需要知道的一句：before 能否决调用，after 只做通知。 */
const hookSemantics: Record<string, string> = {
  'tool.before': '有权拒绝这次工具调用',
  'tool.after': '只做通知，不影响结果',
};
const hookLabel = (name: string) => hookLabels[name] ?? name;
/** 列表端点带 hooks；详情 / 启停 / 扫描暂时不带。合并时保留列表里已有的那份，别让徽标闪没。 */
const keepHooks = (plugin: PluginInfo, previous?: PluginInfo): PluginInfo => ({ ...plugin, hooks: plugin.hooks ?? previous?.hooks ?? [] });

export function PluginsSettings({ onChange }: { onChange?: () => void }) {
  const { data, setData, error, retry } = useSettingsResource(api.plugins);
  const [path, setPath] = useState('');
  const [confirm, setConfirm] = useState<PluginInfo>();
  const action = useSettingsAction();
  const upsert = (plugin: PluginInfo) => setData(items => {
    const next = keepHooks(plugin, (items ?? []).find(item => item.id === plugin.id));
    return [next, ...(items ?? []).filter(item => item.id !== plugin.id)];
  });
  const filePicker = useRef<HTMLInputElement>(null);
  const exportAll = async () => {
    const bundle = await api.exportPlugins();
    const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = `lumen-plugins-${new Date().toISOString().slice(0, 10)}.json`;
    link.click();
    URL.revokeObjectURL(url);
    return `已导出 ${bundle.plugins.length} 个插件的启用状态与配置（密钥默认不导出）`;
  };
  const importAll = async (file: File) => {
    const bundle = JSON.parse(await file.text()) as Parameters<typeof api.importPlugins>[0];
    const report = await api.importPlugins(bundle, false);
    retry();
    const applied = report.applied.length;
    const skipped = report.skipped.length;
    return applied || skipped
      ? `导入完成 · 应用 ${applied} 项，跳过 ${skipped} 项`
      : 'bundle 里没有可对齐的插件';
  };
  const refresh = async (kind: 'scan' | 'reload') => {
    const rows = await (kind === 'scan' ? api.scanPlugins() : api.reloadPlugins());
    setData(items => rows.map(row => keepHooks(row, (items ?? []).find(item => item.id === row.id))));
    onChange?.();
    return kind === 'scan' ? `扫描完成 · ${rows.length} 个插件` : `重载完成 · ${rows.length} 个插件`;
  };
  if (error) return <SettingsError error={error} retry={retry}/>;
  if (!data) return <SettingsLoading label="正在加载插件"/>;
  return <section className="page-card settings-form">
    <header className="settings-panel-header settings-panel-wrap"><h2>WASM 插件</h2><div className="settings-toolbar">
      <button type="button" className="button secondary" disabled={action.busy} onClick={() => void action.run(() => refresh('scan'))}><FolderSearch size={15}/> 扫描目录</button>
      <button type="button" className="button secondary" disabled={action.busy} onClick={() => void action.run(() => refresh('reload'))}><RefreshCw size={15}/> 重载插件</button>
      <button type="button" className="button secondary" disabled={action.busy} onClick={() => void action.run(exportAll)}><Download size={15}/> 导出状态</button>
      <button type="button" className="button secondary" disabled={action.busy} onClick={() => filePicker.current?.click()}><Upload size={15}/> 导入状态</button>
      <input ref={filePicker} type="file" accept="application/json,.json" hidden onChange={event => {
        const file = event.target.files?.[0];
        event.target.value = '';
        if (file) void action.run(() => importAll(file));
      }}/>
    </div></header>
    <MarketPanel onInstalled={() => retry()}/>
    <PluginConflictsPanel onChanged={retry}/>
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
  const [pages, setPages] = useState<PluginPageInfo[]>([]);
  const [openPage, setOpenPage] = useState<PluginPageInfo>();
  const [lint, setLint] = useState<PluginLintReport>();
  const [lintError, setLintError] = useState('');
  // 钩子试跑：同一时刻只跑一个点，结果留在徽标下方（raw 折叠起来）。
  const [trialPoint, setTrialPoint] = useState('');
  const [trial, setTrial] = useState<PluginHookTryResult>();
  const [trialError, setTrialError] = useState('');
  // 页面入口不必等「插件详情」展开：一进来就把声明的页面取回来
  useEffect(() => {
    let alive = true;
    api.pluginPages(plugin.id).then(view => { if (alive) setPages(view.pages); }).catch(() => {});
    return () => { alive = false; };
  }, [plugin.id]);
  const show = async () => {
    if (loading) return;
    setLoading(true); setDetailError('');
    try { setDetails(await api.plugin(plugin.id)); }
    catch (error) { setDetailError(errorMessage(error)); }
    finally { setLoading(false); }
    try { setPages((await api.pluginPages(plugin.id)).pages); }
    catch { setPages([]); }
  };
  const item = details && details.updatedAt === plugin.updatedAt && details.enabled === plugin.enabled && details.status === plugin.status ? details : plugin;
  // 列表端点已经带 hooks；详情端点暂时没有这个字段——回落到列表那份，展开详情不会把徽标弄没。
  const hooks = item.hooks ?? plugin.hooks ?? [];
  // 体检只读服务端目录：不改变插件状态，结果留在卡片里给用户逐个看。
  const runLint = async () => {
    setLintError('');
    try { setLint(await api.validatePlugin(item.path)); }
    catch (error) { setLintError(errorMessage(error)); }
  };
  const tryHook = async (point: string) => {
    if (trialPoint) return;
    setTrialPoint(point); setTrialError('');
    try { setTrial(await api.tryPluginHook(item.id, point)); }
    catch (error) { setTrial(undefined); setTrialError(errorMessage(error)); }
    finally { setTrialPoint(''); }
  };
  return <article className="plugin-row settings-plugin">
    <div><strong>{item.name}</strong> <code>{item.version}</code><span>{item.path}</span>
      <small>{statusName(item.status)} · {item.kind.toUpperCase()} · {item.tools.length} 个工具</small></div>
    <div className="settings-toolbar"><label className="toggle-field"><input type="checkbox" checked={item.enabled} disabled={busy} onChange={event => onToggle(event.target.checked)} aria-label={`启用 ${item.name}`}/> 启用</label>
      {pages.map(page => <button key={page.name} type="button" className="button secondary" onClick={() => setOpenPage(page)} title={`打开插件页面 ${page.name}`}>{page.title}</button>)}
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
        <h3>清单体检</h3>
        <div className="settings-toolbar">
          <button type="button" className="button secondary" onClick={() => void runLint()}>体检</button>
          {lint && <small className="settings-help">{lint.ok ? (lint.issues.length ? `通过 · ${lint.issues.length} 项警告` : '通过') : `未通过 · ${lint.issues.filter(issue => issue.level === 'error').length} 个错误`}</small>}
        </div>
        {lintError && <p className="error-label" role="alert">{lintError}</p>}
        {lint && (lint.issues.length === 0
          ? <p className="settings-help">清单没问题</p>
          : <ul className="settings-plugin-tools">{lint.issues.map(issue => <li key={`${issue.field}:${issue.message}`}>
            <code>{issue.field}</code>
            <p style={{ color: issue.level === 'error' ? 'var(--danger)' : 'var(--warn, #d9a03c)' }}>{issue.level === 'error' ? '✗' : '⚠'} {issue.message}</p>
          </li>)}</ul>)}
        <h3>提供的工具</h3>{item.tools.length ? <ul className="settings-plugin-tools">{item.tools.map(tool => <li key={tool.name}><code>{tool.name}</code>{tool.description && <p>{tool.description}</p>}<small>{tool.readOnly ? '只读' : '可写'}{tool.dangerous ? ' · 敏感操作' : ''}</small></li>)}</ul> : <p className="settings-help">该插件没有提供工具。</p>}
        {hooks.length > 0 && <>
          <h3>钩子</h3>
          <div className="plugin-hooks">{hooks.map(name => <span key={name}>
            <span className={`plugin-hooks-badge settings-tag${hookSemantics[name] ? '' : ' is-unknown'}${name === 'tool.before' ? ' is-gate' : ''}`}
              title={hookSemantics[name] ? `${name} · ${hookSemantics[name]}` : name}>{hookLabel(name)}</span>
            <button type="button" className="button secondary" disabled={Boolean(trialPoint)}
              title={`用默认 payload 试跑 ${name}`} aria-label={`试跑 ${name}`}
              onClick={() => void tryHook(name)}>{trialPoint === name ? '试跑中…' : '试跑'}</button>
          </span>)}</div>
          {trial && <div className="plugin-hook-try" role="status" aria-live="polite">
            <span className={`settings-tag${trial.allowed ? '' : ' warn'}`}>{trial.allowed ? 'allow' : 'deny'}</span>{' '}
            <span>{hookLabel(trial.point)} · {trial.latencyMs} ms{trial.reason ? ` · ${trial.reason}` : ''}</span>
            {trial.error && <p className="error-label">{trial.error}</p>}
            {trial.raw && <details className="settings-disclosure"><summary>原始返回</summary><pre className="settings-json">{trial.raw}</pre></details>}
          </div>}
          {trialError && <p className="error-label" role="alert">{trialError}</p>}
          {hooks.some(name => hookSemantics[name]) && <p className="plugin-hooks-note settings-help">
            {hooks.filter(name => hookSemantics[name]).map(name => `${hookLabels[name]}：${hookSemantics[name]}`).join('；')}。
          </p>}
        </>}
        {item.permissions !== null && <details className="settings-disclosure"><summary>权限</summary><pre className="settings-json">{JSON.stringify(item.permissions, null, 2)}</pre></details>}
        {item.manifest !== null && <details className="settings-disclosure"><summary>清单</summary><pre className="settings-json">{JSON.stringify(item.manifest, null, 2)}</pre></details>}
      </div>
    </details>
    <PluginConfigPanel pluginId={plugin.id} name={item.name}/>
    {openPage && <PluginPage plugin={item} page={openPage.name} title={openPage.title} onClose={() => setOpenPage(undefined)}/>}
  </article>;
}


/** 组件侧的版本比较：只用来决定文案与禁用，真正的裁决在后端（semver）。 */
function compareVersions(left: string, right: string): number {
  const parts = (value: string) => value.trim().replace(/^v/i, '').split('-')[0].split('.').map(part => Number.parseInt(part, 10) || 0);
  const [a, b] = [parts(left), parts(right)];
  for (let i = 0; i < 3; i += 1) if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) - (b[i] ?? 0);
  return 0;
}

function MarketPanel({ onInstalled }: { onInstalled: () => void }) {
  const storageKey = 'lumen.market.repo';
  const [repo, setRepo] = useState(() => localStorage.getItem(storageKey) ?? '');
  const [index, setIndex] = useState<MarketIndex>();
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  const [installing, setInstalling] = useState('');
  const [notice, setNotice] = useState('');
  const [confirm, setConfirm] = useState<MarketEntry>();
  const remove = useSettingsAction();

  /** quiet = 安装/升级/卸载后的自动重读：不刷新提示行，也不因空仓库弹错。 */
  const load = async (quiet = false) => {
    const target = repo.trim();
    if (!target) { if (!quiet) setError('先填仓库地址（本地目录或 http(s) 索引地址）'); return; }
    setLoading(true); if (!quiet) { setError(''); setNotice(''); }
    try {
      localStorage.setItem(storageKey, target);
      setIndex(await api.marketIndex(target));
    } catch (cause) { setError(errorMessage(cause)); setIndex(undefined); }
    finally { setLoading(false); }
  };

  const install = async (entry: MarketEntry) => {
    setInstalling(entry.id); setError(''); setNotice('');
    try {
      // 有更新才带 upgrade=true；同版本重装沿用原有覆盖行为
      const plugin = await api.marketInstall(repo.trim(), entry.id, entry.hasUpdate);
      onInstalled();
      await load(true);
      setNotice(plugin.upgradedFrom ? `已升级 ${plugin.upgradedFrom} → ${plugin.version}` : `已安装 ${plugin.name} ${plugin.version}`);
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setInstalling(''); }
  };

  const uninstall = async (entry: MarketEntry) => {
    await api.deletePlugin(entry.id);
    onInstalled();
    await load(true);
    const text = `已卸载 ${entry.name}，条目回到「安装」态`;
    setNotice(text);
    return text;
  };

  return <section className="plugin-market" aria-busy={loading}>
    <div className="plugin-market-head">
      <div>
        <strong>插件市场</strong>
        <small>读仓库的 <code>index.json</code>：先校验 wasm 摘要与最低版本，再安装。可以是本地目录，也可以是 http(s) 地址（索引与插件文件都从网上取）。索引用 <code>lumen plugin index &lt;dir&gt;</code> 生成。</small>
      </div>
      <div className="settings-toolbar">
        <input type="text" value={repo} placeholder="本地目录 /data/plugin-repo，或 https://example.com/plugins" onChange={event => setRepo(event.target.value)} aria-label="插件仓库地址"/>
        <button type="button" className="button secondary" disabled={loading} onClick={() => void load()}>{loading ? '读取中…' : '读取索引'}</button>
      </div>
    </div>
    {error && <div className="error-label settings-feedback" role="alert">{error}</div>}
    {notice && <div className="settings-status settings-feedback" role="status">{notice}</div>}
    {index && <div className="plugin-market-body">
      <p className="settings-help">{index.name} · 生成于 {formatTime(index.generatedAt)} · {index.plugins.length} 个插件 · 当前 Lumen {index.currentVersion}</p>
      {index.plugins.length === 0 && <p className="settings-help">这个仓库还没有插件。</p>}
      <ul className="plugin-market-list">
        {index.plugins.map(entry => {
          const installedVersion = entry.installedVersion ?? (entry.installed ? entry.version : null);
          const newer = installedVersion !== null && compareVersions(installedVersion, entry.version) > 0;
          return <li key={entry.id} className={entry.installed ? 'is-installed' : ''}>
            <div>
              <strong>{entry.name}</strong>{' '}
              <code>{installedVersion === null ? `v${entry.version}` : entry.hasUpdate ? `v${installedVersion} → v${entry.version}` : `v${installedVersion}`}</code>
              {entry.installed && <span className="settings-tag">已安装</span>}
              {entry.hasUpdate && <span className="settings-tag">可升级</span>}
              {newer && <span className="settings-tag warn">已装 v{installedVersion} 高于仓库</span>}
              {!entry.compatible && <span className="settings-tag warn">需要 Lumen ≥ {entry.minLumen}</span>}
              <small>{entry.description ?? '—'}{entry.author ? ` · ${entry.author}` : ''}{entry.tools.length ? ` · ${entry.tools.length} 个工具` : ''}</small>
            </div>
            <div className="settings-toolbar">
              <button type="button" className="button secondary" disabled={!entry.compatible || newer || installing === entry.id} onClick={() => void install(entry)}>
                {installing === entry.id ? '处理中…' : entry.hasUpdate ? `升级到 ${entry.version}` : entry.installed ? '重新安装' : '安装'}
              </button>
              {entry.installed && <button type="button" className="button secondary" disabled={installing === entry.id} onClick={() => { remove.clear(); setConfirm(entry); }}>卸载</button>}
            </div>
          </li>;
        })}
      </ul>
    </div>}
    {confirm && <DeleteConfirmation title="卸载插件"
      description={`从本机卸载「${confirm.name}」${confirm.installedVersion ? ` v${confirm.installedVersion}` : ''}？卸载后市场条目会立刻回到「安装」态。`}
      action={remove} onClose={() => setConfirm(undefined)} onConfirm={() => uninstall(confirm)}/>}
  </section>;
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
