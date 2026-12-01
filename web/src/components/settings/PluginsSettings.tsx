import { Download, FolderSearch, RefreshCw, ShieldCheck, Trash2, Upload } from 'lucide-react';
import type { CSSProperties } from 'react';
import { useEffect, useRef, useState } from 'react';
import { api } from '../../lib/api';
import type { AutoUpgradeSettings, InstallOrderResult, Json, MarketEntry, MarketHealth, MarketIndex, MarketPlan, MarketRepo, MarketSignature, MarketUpgradeReport, ScheduledCheckReport, UpgradeChannel, UpgradePlan, UpgradePlanApplyReport, PluginConfigDiff, PluginConfigField, PluginConfigKind, PluginConfigVersion, PluginConfigVersionView, PluginConfigView, PluginHookDetail, PluginHookTryResult, PluginInfo, PluginLintReport, PluginPageInfo } from '../../lib/types';
import { HookPayloadPanel, PAYLOAD_SOURCE_LABEL, useHookPayload } from '../../pages/plugins/HookPayload';
import PluginConflictsPanel from './PluginConflictsPanel';
import { ConfigDiffTable } from './ConfigDiffTable';
import { Modal } from '../Modal';
import { PluginPage } from './PluginPage';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsAction, useSettingsResource } from './common';

const statuses: Record<string, string> = { loaded: '已加载', disabled: '已停用', error: '加载失败', installed: '已安装', unloaded: '未加载' };
export const statusName = (status: string) => statuses[status] ?? status;

/** 已知钩子点的中文名；未知名字原样展示（后端 `GET /hooks` 也会带 label）。 */
const hookLabels: Record<string, string> = { 'tool.before': '工具调用前', 'tool.after': '工具调用后', 'turn.before': '回合开始前', 'turn.after': '回合结束后' };
/** 语义差异是用户最需要知道的一句：before 能否决调用，after 只做通知。 */
export const hookSemantics: Record<string, string> = {
  'tool.before': '有权拒绝这次工具调用',
  'tool.after': '只做通知，不影响结果',
};
export const hookLabel = (name: string) => hookLabels[name] ?? name;

/** 钩子能读/写的字段：中文名（白名单见 `crates/lumen-plugins/src/hooks.rs` 的 `HOOK_FIELDS`）。 */
const hookFieldLabels: Record<string, string> = {
  'tool.name': '工具名',
  'tool.args': '参数',
  'tool.result': '结果预览',
  'turn.text': '用户输入',
  'turn.note': '本轮提示',
  'session.id': '会话 id',
  'plugin.config': '插件配置',
  'plugin.kv': '插件键值',
};
export const hookFieldName = (field: string) => hookFieldLabels[field] ?? field;
/** `gate` 会拦截（宿主采纳 deny）；`notify` 只通知，返回值被忽略。 */
export const hookKindName = (kind: string) => (kind === 'gate' ? '拦截' : '通知');
/** `读：工具名 / 参数`；没声明 reads 时说明它不读宿主数据。 */
export const hookReadsText = (reads: string[]) =>
  reads.length > 0 ? `读：${reads.map(hookFieldName).join(' / ')}` : '不读任何宿主数据';
/** `写：本轮提示`；没有写能力时是空串（大多数钩子点都改不了东西）。 */
export const hookWritesText = (writes: string[]) => (writes.length > 0 ? `写：${writes.map(hookFieldName).join(' / ')}` : '');
/** 一行摘要：`工具调用前（拦截）· 读：工具名 / 参数`。市场条目与插件页都用它。 */
export const hookLine = (hook: PluginHookDetail) => `${hook.title || hookLabel(hook.name)}（${hookKindName(hook.kind)}）· ${hookReadsText(hook.reads)}`;
/** 完整一行：摘要 + 写能力（有才加）。 */
export const hookDetailLine = (hook: PluginHookDetail) => [hookLine(hook), hookWritesText(hook.writes)].filter(Boolean).join(' · ');
/**
 * 钩子的声明面：优先用后端给的 `hookDetails`；老后端只有名字时按钩子点推导，
 * 至少「能不能拦」不会显示错（`kind` 由钩子点决定，不是插件自己说了算）。
 */
export const hookDetailsOf = (plugin: { hooks?: string[]; hookDetails?: PluginHookDetail[] }): PluginHookDetail[] => {
  const details = plugin.hookDetails ?? [];
  if (details.length > 0) return details;
  return (plugin.hooks ?? []).map(name => ({
    name,
    title: hookLabel(name),
    kind: name === 'tool.before' ? 'gate' : 'notify',
    description: null,
    reads: [],
    writes: [],
  }));
};

/** 列表端点带 hooks / hookDetails；详情 / 启停 / 扫描暂时不带。合并时保留列表里已有的那份，别让徽标闪没。 */
const keepHooks = (plugin: PluginInfo, previous?: PluginInfo): PluginInfo => ({
  ...plugin,
  hooks: plugin.hooks ?? previous?.hooks ?? [],
  hookDetails: plugin.hookDetails ?? previous?.hookDetails ?? [],
});

/** 跳到独立的插件页：路由归 App 管，这里只改地址再触发一次 popstate。 */
const openPluginsPage = () => {
  history.pushState({}, '', '/plugins');
  dispatchEvent(new PopStateEvent('popstate'));
};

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
  // 依赖行要判断「装了没、版本够不够」：用列表里的版本做本地对照。
  const versions: Record<string, string> = Object.fromEntries(data.map(row => [row.id, row.version]));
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
    <p className="settings-plugin-page-hint">完整管理在侧栏「插件」页：列表、详情、配置历史、权限审计和插件页面预览都在那边。
      <a href="/plugins" onClick={event => { event.preventDefault(); openPluginsPage(); }}>打开插件页 →</a></p>
    <MarketPanel onInstalled={() => retry()}/>
    <TrustedKeysPanel/>
    <PluginConflictsPanel onChanged={retry}/>
    {data.map(plugin => <PluginItem key={plugin.id} plugin={plugin} versions={versions} busy={action.busy} onToggle={enabled => void action.run(async () => {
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

function PluginItem({ plugin, versions, busy, onToggle, onDelete }: { plugin: PluginInfo; versions: Record<string, string>; busy: boolean; onToggle: (enabled: boolean) => void; onDelete: () => void }) {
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
  // 试跑载荷：默认 / 手填 JSON / 当前会话里的真实调用；校验不过就禁用「试跑」。
  const payload = useHookPayload();
  // 页面入口不必等「插件详情」展开：一进来就把声明的页面取回来。
  // blocked / error 的插件宿主不服务页面（回 409），不去请求以免控制台多一条失败记录。
  useEffect(() => {
    let alive = true;
    if (plugin.status !== 'loaded') {
      setPages([]);
      return () => { alive = false; };
    }
    api.pluginPages(plugin.id).then(view => { if (alive) setPages(view.pages); }).catch(() => {});
    return () => { alive = false; };
  }, [plugin.id, plugin.status]);
  const show = async () => {
    if (loading) return;
    setLoading(true); setDetailError('');
    let fresh: PluginInfo | undefined;
    try { fresh = await api.plugin(plugin.id); setDetails(fresh); }
    catch (error) { setDetailError(errorMessage(error)); }
    finally { setLoading(false); }
    if ((fresh?.status ?? plugin.status) !== 'loaded') { setPages([]); return; }
    try { setPages((await api.pluginPages(plugin.id)).pages); }
    catch { setPages([]); }
  };
  const item = details && details.updatedAt === plugin.updatedAt && details.enabled === plugin.enabled && details.status === plugin.status ? details : plugin;
  // 列表端点已经带 hooks / hookDetails；详情端点暂时没有这两个字段——
  // 回落到列表那份，展开详情不会把徽标弄没。
  const hookRows = hookDetailsOf({
    ...plugin,
    ...item,
    hooks: item.hooks ?? plugin.hooks ?? [],
    hookDetails: item.hookDetails ?? plugin.hookDetails,
  });
  const depEntries = manifestDependencies(item.manifest);
  // 体检只读服务端目录：不改变插件状态，结果留在卡片里给用户逐个看。
  const runLint = async () => {
    setLintError('');
    try { setLint(await api.validatePlugin(item.path)); }
    catch (error) { setLintError(errorMessage(error)); }
  };
  const tryHook = async (point: string) => {
    if (trialPoint || payload.invalid) return;
    setTrialPoint(point); setTrialError('');
    try { setTrial(await api.tryPluginHook(item.id, point, payload.sample(point))); }
    catch (error) { setTrial(undefined); setTrialError(errorMessage(error)); }
    finally { setTrialPoint(''); }
  };
  return <article className="plugin-row settings-plugin">
    <div><strong>{item.name}</strong> <code>{item.version}</code><span>{item.path}</span>
      <small>{statusName(item.status)} · {item.kind.toUpperCase()} · {item.tools.length} 个工具
        {/* 加载警告只给一个圆点 + title：详情去 /plugins 看，设置页不展开长文。 */}
        {(item.warnings?.length ?? 0) > 0 && <span className="plugin-warn-dot" role="img"
          aria-label={`${item.warnings!.length} 条加载警告`}
          title={`${item.warnings!.length} 条加载警告：${item.warnings![0]}${item.warnings!.length > 1 ? ' …' : ''}`}/>}
      </small></div>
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
          <dt>依赖</dt><dd className="plugin-deps">{depEntries.length === 0 ? '—' : depEntries.map(([key, constraint]) => {
            const have = versions[key];
            const ok = satisfiesVersion(have, constraint);
            return <span key={key} className="plugin-dep">
              <code>{key} {constraint}</code>{' '}
              {ok
                ? <span title={`已装 ${have}`}>✓</span>
                : <span className="plugin-dep-missing" title={have ? `当前 ${have}，不满足约束` : '未安装'}>✗ {have ? `当前 ${have}` : '未安装'}</span>}
            </span>;
          })}</dd>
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
        {hookRows.length > 0 && <>
          <h3>钩子</h3>
          <HookPayloadPanel ctrl={payload} hooks={hookRows.map(hook => hook.name)} last={trial}/>
          <div className="plugin-hooks">{hookRows.map(hook => <span key={hook.name}>
            <span className={`plugin-hooks-badge settings-tag${hook.kind === 'gate' ? ' is-gate' : ' is-notify'}`}
              title={`${hook.name} · ${hookDetailLine(hook)}${hook.description ? ` · ${hook.description}` : ''}`}>{hookLine(hook)}</span>
            <button type="button" className="button secondary" disabled={Boolean(trialPoint) || payload.invalid}
              title={payload.invalid ? '载荷还没填对：先把手填 JSON 改对' : `试跑 ${hook.name}（载荷取上面「载荷」区里选的那一种）`} aria-label={`试跑 ${hook.name}`}
              onClick={() => void tryHook(hook.name)}>{trialPoint === hook.name ? '试跑中…' : '试跑'}</button>
          </span>)}</div>
          {hookRows.some(hook => hook.description) && <p className="settings-help">
            {hookRows.filter(hook => hook.description).map(hook => `${hook.title}：${hook.description}`).join('；')}
          </p>}
          <p className="plugin-hooks-note settings-help">
            「拦截 / 通知」按钩子点推导（只有 <code>tool.before</code> 能拒绝调用）；
            试跑只执行插件的钩子：不执行真实工具，也不写审计；载荷可以手填，也可以取自当前会话里的一次真实调用。
          </p>
          {trial && <div className="plugin-hook-try" role="status" aria-live="polite">
            <span className={`settings-tag${trial.allowed ? '' : ' warn'}`}>{trial.allowed ? 'allow' : 'deny'}</span>{' '}
            <span>{hookLabel(trial.point)} · {trial.latencyMs} ms{trial.reason ? ` · ${trial.reason}` : ''}</span>
            <span className="settings-help">载荷来源：{PAYLOAD_SOURCE_LABEL[trial.source] ?? trial.source}{trial.payloadNote ? `（${trial.payloadNote}）` : ''}</span>
            {trial.error && <p className="error-label">{trial.error}</p>}
            {trial.payloadPreview && <details className="settings-disclosure"><summary>载荷预览（已脱敏）</summary><pre className="settings-json">{trial.payloadPreview}</pre></details>}
            {trial.raw && <details className="settings-disclosure"><summary>原始返回</summary><pre className="settings-json">{trial.raw}</pre></details>}
          </div>}
          {trialError && <p className="error-label" role="alert">{trialError}</p>}
        </>}
        {item.permissions !== null && <details className="settings-disclosure"><summary>权限</summary><pre className="settings-json">{JSON.stringify(item.permissions, null, 2)}</pre></details>}
        {item.manifest !== null && <details className="settings-disclosure"><summary>清单</summary><pre className="settings-json">{JSON.stringify(item.manifest, null, 2)}</pre></details>}
      </div>
    </details>
    <PluginConfigPanel pluginId={plugin.id} name={item.name}/>
    {openPage && <PluginPage plugin={item} page={openPage.name} title={openPage.title} onClose={() => setOpenPage(undefined)}/>}
  </article>;
}


/** 清单里的 `[dependencies]`：`{ "base-tools": ">=0.2.0" }`；老清单没有这一段。 */
export function manifestDependencies(manifest: Json | null): Array<[string, string]> {
  const raw = (manifest as { dependencies?: unknown } | null)?.dependencies;
  if (!raw || typeof raw !== 'object') return [];
  return Object.entries(raw as Record<string, unknown>)
    .filter((pair): pair is [string, string] => typeof pair[1] === 'string')
    .sort((left, right) => left[0].localeCompare(right[0]));
}

/** 与后端 `satisfies` 对齐的三种形状；判不出来一律当不满足（宁可不给绿灯）。 */
export function satisfiesVersion(version: string | undefined, constraint: string): boolean {
  if (version === undefined) return false;
  const want = constraint.trim();
  if (want === '*') return true;
  const op = want.startsWith('>=') ? '>=' : want.startsWith('=') ? '=' : '';
  if (!op) return false;
  const diff = compareVersions(version, want.slice(op.length));
  return op === '>=' ? diff >= 0 : diff === 0;
}

/** 组件侧的版本比较：只用来决定文案与禁用，真正的裁决在后端（semver）。 */
function compareVersions(left: string, right: string): number {
  const parts = (value: string) => value.trim().replace(/^v/i, '').split('-')[0].split('.').map(part => Number.parseInt(part, 10) || 0);
  const [a, b] = [parts(left), parts(right)];
  for (let i = 0; i < 3; i += 1) if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) - (b[i] ?? 0);
  return 0;
}

/**
 * 市场条目的能力徽标：顺序固定，`http` 排最前——它是唯一能离开本机的能力。
 * 未知能力照原样展示（宿主不会授予，但作者写了就要让用户看见）。
 */
const marketCapabilities: { cap: string; badge: string; detail: string; network?: boolean }[] = [
  { cap: 'http', badge: '可访问网络', detail: '请求任意 http(s) 地址（包括 127.0.0.1 和内网）', network: true },
  { cap: 'kv', badge: '可写本地键值', detail: '读写本插件自己的键值空间' },
  { cap: 'log', badge: '写日志', detail: '向宿主日志写入' },
  { cap: 'time', badge: '读时间', detail: '读取宿主当前时间' },
];
const marketCapability = (cap: string) => marketCapabilities.find(item => item.cap === cap);
const usesNetwork = (entry: MarketEntry) => entry.permissions.includes('http');

/** 安装前的能力面：能力徽标、页面/钩子，以及 http 的单独一行警示。 */
function MarketCapabilities({ entry }: { entry: MarketEntry }) {
  const known = marketCapabilities.filter(item => entry.permissions.includes(item.cap));
  const unknown = entry.permissions.filter(cap => !marketCapability(cap));
  const pages = entry.pages ?? [];
  const hookRows = hookDetailsOf(entry);
  return <>
    {(known.length > 0 || unknown.length > 0) && <p className="plugin-market-caps" aria-label="申请的能力">
      {known.map(item => <span key={item.cap} title={item.detail}
        className={`plugin-market-cap${item.network ? ' is-network' : ''}`}>{item.badge}</span>)}
      {unknown.map(cap => <span key={cap} className="plugin-market-cap is-unknown" title="宿主不会授予未知能力">{cap}</span>)}
    </p>}
    {pages.length > 0 && <small className="plugin-market-surface">
      页面标识：{pages.join(' / ')}
    </small>}
    {hookRows.length > 0 && <small className="plugin-market-surface" title="能不能拦按钩子点推导：只有 tool.before 会拦截">
      钩子 · {hookRows.map(hookLine).join(' · ')}
    </small>}
    {hookRows.some(hook => hook.description) && <small className="plugin-market-surface">
      {hookRows.filter(hook => hook.description).map(hook => `${hook.title}：${hook.description}`).join('；')}
    </small>}
    {usesNetwork(entry) && <p className="plugin-market-http-warning" role="note">安装后它可以请求任意 http(s) 地址，包括 127.0.0.1 和内网。</p>}
  </>;
}

/**
 * 定期检查的可选间隔（小时）：`0` = 关闭。后端的合法区间是 `0..=168`，这里只放四档，
 * 免得下拉框里出现「每 5 小时」这种没人要的选项。
 */
const CHECK_INTERVAL_OPTIONS = [
  { hours: 0, label: '关闭' },
  { hours: 6, label: '每 6 小时' },
  { hours: 24, label: '每天' },
  { hours: 168, label: '每周' },
] as const;

/** 「上次检查 …」那一行：没开、还没跑过、跑过都如实说，不编时间。 */
function lastCheckLine(report?: ScheduledCheckReport) {
  if (!report) return '上次检查：读取失败（服务可能在重载）';
  if (!report.enabled) return '上次检查：未开启自动检查';
  if (!report.checkedAt) return '上次检查：还没跑过（服务启动后最多 60 秒补第一轮）';
  const next = report.nextCheckAt ? ` · 下次 ${formatTime(report.nextCheckAt)}` : '';
  return `上次检查 ${formatTime(report.checkedAt)}${next}`;
}

/** 自动升级默认策略：关着、只升补丁、要求可信签名（与后端 `AutoUpgrade::default()` 一致）。 */
const DEFAULT_POLICY: AutoUpgradeSettings = { enabled: false, channel: 'patch', trustRequired: true, checkEveryHours: 0 };

export function MarketPanel({ onInstalled }: { onInstalled: () => void }) {
  const storageKey = 'lumen.market.repo';
  const [repo, setRepo] = useState(() => localStorage.getItem(storageKey) ?? '');
  const [index, setIndex] = useState<MarketIndex>();
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  const [installing, setInstalling] = useState('');
  const [notice, setNotice] = useState('');
  const [confirm, setConfirm] = useState<MarketEntry>();
  /** 申请了 http 的条目：装之前先过一层「它会访问网络」的确认（记住要不要连带装依赖）。 */
  const [networkRisk, setNetworkRisk] = useState<{ entry: MarketEntry; withDependencies: boolean }>();
  /** 声明了依赖的条目：先算一次计划，弹「需要先安装依赖」的确认层。 */
  const [depPrompt, setDepPrompt] = useState<{ entry: MarketEntry; plan: MarketPlan }>();
  const [plan, setPlan] = useState<InstallOrderResult>();
  const remove = useSettingsAction();
  /** 收藏的插件源：进面板时探测一次，坏源也留在下拉里，只是标红。 */
  const [repos, setRepos] = useState<MarketRepo[]>([]);
  const [reposLoading, setReposLoading] = useState(true);
  const [reposError, setReposError] = useState('');
  const [addOpen, setAddOpen] = useState(false);
  const [addUrl, setAddUrl] = useState('');
  const [addError, setAddError] = useState('');
  const [addBusy, setAddBusy] = useState(false);
  const [removeRepo, setRemoveRepo] = useState<MarketRepo>();
  const removeRepoAction = useSettingsAction();
  /** 巡检结果：只活在这个组件里（不写 localStorage），重开面板即重新点。 */
  const [health, setHealth] = useState<MarketHealth>();
  const [healthLoading, setHealthLoading] = useState(false);
  const [healthError, setHealthError] = useState('');
  const picker = useRef<HTMLDetailsElement>(null);
  const booted = useRef(false);
  /** 一键升级：确认层列出的待升级条目、执行中的 i/N、以及拿回来的报告。 */
  const [upgradePrompt, setUpgradePrompt] = useState<MarketEntry[]>();
  const [upgradeBusy, setUpgradeBusy] = useState<{ current: number; total: number }>();
  const [upgradeReport, setUpgradeReport] = useState<MarketUpgradeReport>();
  const [upgradeError, setUpgradeError] = useState('');
  /** 自动升级策略三件套：只决定「计划里哪些能升」，装不装由确认层那一下决定。 */
  const [policy, setPolicy] = useState<AutoUpgradeSettings>(DEFAULT_POLICY);
  const [policyBusy, setPolicyBusy] = useState(false);
  const [policyError, setPolicyError] = useState('');
  const [policyNotice, setPolicyNotice] = useState('');
  /** 策略预览：plan 是后端算的（不落盘），applyReport 是确认执行后的结果。 */
  /** 上次定期检查的快照：只读（后台算的），界面只负责显示时间与结论摘要。 */
  const [lastCheck, setLastCheck] = useState<ScheduledCheckReport>();
  const [policyPlan, setPolicyPlan] = useState<UpgradePlan>();
  const [policyPlanBusy, setPolicyPlanBusy] = useState(false);
  const [applyReport, setApplyReport] = useState<UpgradePlanApplyReport>();
  const [applyError, setApplyError] = useState('');
  // 仓库级签名状态：enforced 表示设置里填了信任公钥，此时未通过就不能装
  const signature = index?.signature;
  const untrusted = Boolean(signature?.enforced && !(signature.trusted && signature.verified));
  const selectedRepo = repos.find(item => item.url === repo);
  // 「全部升级」只在本机装了、仓库里版本更高时出现；数量直接写在按钮上
  const updatable = index?.plugins.filter(entry => entry.hasUpdate) ?? [];

  /** 真正读索引；`quiet` 用于安装后的自动重读，不刷提示行。 */
  const readIndex = async (target: string, quiet = false) => {
    const value = target.trim();
    if (!value) { if (!quiet) setError('先选一个插件源，或点「+ 添加仓库」'); return; }
    setLoading(true); if (!quiet) { setError(''); setNotice(''); }
    try {
      localStorage.setItem(storageKey, value);
      setIndex(await api.marketIndex(value));
      setPlan(undefined);
    } catch (cause) { setError(errorMessage(cause)); setIndex(undefined); }
    finally { setLoading(false); }
  };

  const load = async (quiet = false) => readIndex(repo, quiet);

  const selectRepo = (url: string) => {
    if (picker.current) picker.current.open = false;
    setRepo(url);
    void readIndex(url);
  };

  /** 巡检全部收藏源：一次请求拿回逐源健康 + 服务端汇总（前端不重算口径）。 */
  const runHealth = async () => {
    setHealthLoading(true); setHealthError('');
    try { setHealth(await api.marketHealth()); }
    catch (cause) { setHealth(undefined); setHealthError(errorMessage(cause)); }
    finally { setHealthLoading(false); }
  };

  /** 首次进面板：先拿收藏列表，再选「上次用的源」；上次是临时地址也读一次，但不自动收藏。 */
  useEffect(() => {
    if (booted.current) return;
    booted.current = true;
    void (async () => {
      setReposLoading(true);
      try {
        const list = await api.marketRepos();
        setRepos(list.repos);
        const wanted = new URLSearchParams(location.search).get('marketRepo')?.trim() ?? '';
        if (wanted) localStorage.setItem(storageKey, wanted);
        const saved = wanted || localStorage.getItem(storageKey)?.trim() || '';
        const target = saved || list.repos[0]?.url || '';
        if (target) { setRepo(target); await readIndex(target); }
      } catch (cause) {
        setReposError(errorMessage(cause));
        const saved = localStorage.getItem(storageKey)?.trim() ?? '';
        if (saved) { setRepo(saved); await readIndex(saved); }
      } finally { setReposLoading(false); }
    })();
    // 只在挂载时跑一次；之后的刷新由用户操作触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const repoAddressValid = (url: string) => /^https?:\/\/\S+$/i.test(url) || (url.startsWith('/') && url.length > 1);

  const addRepository = async () => {
    const url = addUrl.trim();
    if (!repoAddressValid(url)) { setAddError('地址要写成 http(s)://…，或以 / 开头的绝对路径'); return; }
    if (repos.some(item => item.url === url)) { setAddError('这个插件源已经在收藏里'); return; }
    setAddBusy(true); setAddError('');
    try {
      const next = [...repos.map(item => item.url), url];
      const saved = await api.updateSettings({ plugins: { marketRepos: next } });
      const stored = saved.plugins?.marketRepos ?? next;
      // 后端会去空白/去重/丢弃非法值；没留下说明被规范化掉了
      if (!stored.includes(url)) throw new Error('保存后这个地址没有进入收藏（最多 12 个，且必须是 http(s):// 或绝对路径）');
      const list = await api.marketRepos();
      setRepos(list.repos);
      setAddOpen(false); setAddUrl('');
      setRepo(url);
      setNotice(`已添加插件源 ${url}`);
      await readIndex(url, true);
    } catch (cause) { setAddError(errorMessage(cause)); }
    finally { setAddBusy(false); }
  };

  const removeRepository = async () => {
    if (!removeRepo) return '';
    const target = removeRepo.url;
    const next = repos.filter(item => item.url !== target).map(item => item.url);
    const saved = await api.updateSettings({ plugins: { marketRepos: next } });
    const stored = saved.plugins?.marketRepos ?? next;
    const list = await api.marketRepos();
    setRepos(list.repos);
    if (repo === target) {
      const fallback = stored[0] ?? '';
      setRepo(fallback);
      if (fallback) await readIndex(fallback, true);
      else { setIndex(undefined); localStorage.removeItem(storageKey); }
    }
    const text = `已从收藏移除 ${removeRepo.name}；已安装的插件不受影响`;
    setNotice(text);
    return text;
  };

  /** 装之前先看顺序：仓库里的依赖关系由后端拓扑排序算，缺谁也会列出来。 */
  const previewOrder = async () => {
    setError(''); setNotice('');
    try { setPlan(await api.installOrder(repo.trim() || undefined)); }
    catch (cause) { setPlan(undefined); setError(errorMessage(cause)); }
  };

  const install = async (entry: MarketEntry, withDependencies = false) => {
    setInstalling(entry.id); setError(''); setNotice('');
    try {
      // 有更新才带 upgrade=true；同版本重装沿用原有覆盖行为
      const plugin = await api.marketInstall(repo.trim(), entry.id, entry.hasUpdate, withDependencies);
      onInstalled();
      await load(true);
      const done = plugin.upgradedFrom ? `已升级 ${plugin.upgradedFrom} → ${plugin.version}` : `已安装 ${plugin.name} ${plugin.version}`;
      // 连带装上的依赖也报一句：用户要为它们负责（工具、权限都跟着进来了）
      const deps = (plugin.installed ?? []).filter(id => id !== entry.id);
      const extra = withDependencies && deps.length > 0 ? `（连带装了 ${deps.join('、')}）` : '';
      setNotice(plugin.signatureWarning ? `${done}${extra} · ${plugin.signatureWarning}` : `${done}${extra}`);
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setInstalling(''); }
  };

  /**
   * 装之前的两道预检：
   *
   * 1. 声明了 `dependencies` → 先 `api.marketPlan` 算账，弹确认层列出「按什么顺序装」；
   * 2. 申请了 `http` → 过一层「它会访问网络」的确认。
   *
   * 都没有就照旧一步装完。
   */
  const requestInstall = async (entry: MarketEntry) => {
    if (Object.keys(entry.dependencies ?? {}).length > 0) {
      setInstalling(entry.id); setError(''); setNotice('');
      try { setDepPrompt({ entry, plan: await api.marketPlan(repo.trim(), entry.id) }); }
      catch (cause) { setError(errorMessage(cause)); }
      finally { setInstalling(''); }
      return;
    }
    if (usesNetwork(entry)) { setNetworkRisk({ entry, withDependencies: false }); return; }
    await install(entry);
  };

  const uninstall = async (entry: MarketEntry) => {
    await api.deletePlugin(entry.id);
    onInstalled();
    await load(true);
    const text = `已卸载 ${entry.name}，条目回到「安装」态`;
    setNotice(text);
    return text;
  };

  /** 进面板顺带把策略读出来：开关状态决定「全部升级」按钮长什么样。 */
  useEffect(() => {
    void api.settings()
      .then(settings => setPolicy(settings.plugins?.autoUpgrade ?? DEFAULT_POLICY))
      .catch(cause => setPolicyError(errorMessage(cause)));
    // 上次检查只读快照：它由后台循环写进内存，这里读一把就完事，不触发任何检查。
    void api.marketUpgradePlanLast()
      .then(report => setLastCheck(report))
      .catch(() => setLastCheck(undefined));
  }, []);

  /** 保存策略：只写设置，一个插件都不装。 */
  const savePolicy = async (next: AutoUpgradeSettings) => {
    setPolicyBusy(true); setPolicyError(''); setPolicyNotice('');
    try {
      const saved = await api.updateSettings({ plugins: { autoUpgrade: next } });
      const stored = saved.plugins?.autoUpgrade ?? next;
      setPolicy(stored);
      const every = stored.checkEveryHours ?? 0;
      setPolicyNotice(`策略已保存 · ${stored.enabled ? '按策略出建议' : '关着，只手动升级'} · 通道${stored.channel === 'minor' ? '次版本' : '补丁'}${stored.trustRequired ? ' · 只装可信签名' : ''}${every > 0 ? ` · 每 ${every} 小时检查一次（只算建议）` : ' · 不自动检查'}`);
      // 间隔改了，下次检查时间跟着变：重读一把快照，别让界面停在旧值上。
      void api.marketUpgradePlanLast().then(report => setLastCheck(report)).catch(() => setLastCheck(undefined));
    } catch (cause) { setPolicyError(errorMessage(cause)); }
    finally { setPolicyBusy(false); }
  };

  /** 按策略算计划：只出建议，装不装交给确认层里那一下。 */
  const previewPolicyPlan = async () => {
    setPolicyError(''); setPolicyNotice(''); setApplyError(''); setApplyReport(undefined);
    setPolicyPlanBusy(true);
    try { setPolicyPlan(await api.marketUpgradePlan(repo.trim() || undefined)); }
    catch (cause) { setPolicyPlan(undefined); setPolicyError(errorMessage(cause)); }
    finally { setPolicyPlanBusy(false); }
  };

  /** 确认层里点「执行」：只装计划里 action=upgrade 的条目，装完刷新索引与本机列表。 */
  const runPolicyPlan = async () => {
    if (!policyPlan) return;
    setApplyError(''); setPolicyPlanBusy(true);
    try {
      const report = await api.marketUpgradePlanApply(policyPlan.repo.trim() || repo.trim());
      setApplyReport(report);
      onInstalled();
      await load(true);
    } catch (cause) { setApplyError(errorMessage(cause)); }
    finally { setPolicyPlanBusy(false); }
  };

  /**
   * 一键升级：确认层的数据就来自当前索引（不额外打请求），确认后才调后端。
   * 后端一个请求按依赖序装完、单个失败不中断；进度只能给到「正在升级 1/N」，
   * 报告回来立刻换成结果列表，不假装逐条推进。
   */
  const runUpgrade = async () => {
    const targets = upgradePrompt ?? [];
    setUpgradePrompt(undefined);
    if (targets.length === 0) return;
    setUpgradeBusy({ current: 1, total: targets.length });
    setUpgradeError(''); setUpgradeReport(undefined); setNotice('');
    try {
      setUpgradeReport(await api.marketUpgradeAll(repo.trim()));
      onInstalled();
      await load(true);
    } catch (cause) { setUpgradeError(errorMessage(cause)); }
    finally { setUpgradeBusy(undefined); }
  };

  return <section className="plugin-market" aria-busy={loading}>
    <div className="plugin-market-head">
      <div>
        <strong>插件市场</strong>
        <small>收藏多个插件源（相当于 AstrBot 的「插件源」）：下拉选一个就自动读它的 <code>index.json</code>，先校验 wasm 摘要与最低版本，再安装。源可以是本地目录，也可以是 http(s) 地址；索引用 <code>lumen plugin index &lt;dir&gt;</code> 生成。</small>
      </div>
      <div className="settings-toolbar plugin-market-toolbar">
        <details className="plugin-market-repo-picker" ref={picker}>
          <summary aria-label="选择插件源">
            <span className="plugin-market-repo-current">
              {selectedRepo
                ? <>
                    <span className={`plugin-market-dot${selectedRepo.reachable ? '' : ' is-bad'}`} aria-hidden="true" title={selectedRepo.reachable ? '索引可读' : selectedRepo.error ?? '不可达'}/>
                    <span>{selectedRepo.name}</span>
                    <small>{selectedRepo.plugins} 个插件</small>
                  </>
                : repo
                  ? <>
                      <span className="plugin-market-dot is-temp" aria-hidden="true"/>
                      <code>{repo}</code>
                      <small>临时地址</small>
                    </>
                  : <span>{reposLoading ? '读取收藏…' : '选择插件源'}</span>}
            </span>
          </summary>
          <div className="plugin-market-repo-menu" role="listbox" aria-label="收藏的插件源">
            {reposError && <div className="plugin-market-repo-error" role="alert">读取收藏失败：{reposError}</div>}
            {reposLoading && repos.length === 0 && <div className="plugin-market-repo-empty">正在读取收藏…</div>}
            {!reposLoading && repos.length === 0 && !reposError && <div className="plugin-market-repo-empty">还没有收藏的插件源，点右侧「+ 添加仓库」。</div>}
            {repo && !selectedRepo && <div className="plugin-market-repo-option is-temporary" role="option" aria-selected="true" title="临时地址：只读取一次，不会自动收藏">
              <span className="plugin-market-dot is-temp" aria-hidden="true"/>
              <span className="plugin-market-repo-name"><code>{repo}</code></span>
              <small>临时地址 · 未收藏</small>
            </div>}
            {repos.map(item => <button type="button" role="option" aria-selected={item.url === repo} key={item.url}
              className={`plugin-market-repo-option${item.url === repo ? ' is-active' : ''}`}
              title={item.reachable ? item.url : `不可达：${item.error ?? '原因未知'}`}
              onClick={() => selectRepo(item.url)}>
              <span className={`plugin-market-dot${item.reachable ? '' : ' is-bad'}`} aria-hidden="true"/>
              <span className="plugin-market-repo-name">{item.name}</span>
              <small>{item.plugins} 个插件</small>
              {!item.reachable && <small className="plugin-market-repo-error">{item.error ?? '不可达'}</small>}
            </button>)}
          </div>
        </details>
        <button type="button" className="button secondary" onClick={() => { setAddUrl(''); setAddError(''); setAddOpen(true); }}>+ 添加仓库</button>
        {selectedRepo && <button type="button" className="button secondary" onClick={() => { removeRepoAction.clear(); setRemoveRepo(selectedRepo); }}>移除</button>}
        <button type="button" className="button secondary" disabled={healthLoading} onClick={() => void runHealth()}>
          <ShieldCheck size={14}/> {healthLoading ? '巡检中…' : '巡检全部'}
        </button>
        <button type="button" className="button secondary" disabled={loading} onClick={() => void load()}>{loading ? '读取中…' : '读取索引'}</button>
        <button type="button" className="button secondary" disabled={loading || !repo.trim()} onClick={() => void previewOrder()}>预览安装顺序</button>
        {policy.enabled
          ? <button type="button" className="button primary"
              disabled={loading || policyPlanBusy || installing !== '' || !repo.trim()}
              title="按当前策略算一份计划：先看绿色会装什么，点确认才落盘"
              onClick={() => void previewPolicyPlan()}>
              <RefreshCw size={14}/> {policyPlanBusy ? '正在规划…' : '按策略预览'}
            </button>
          : updatable.length > 0 && <button type="button" className="button primary"
              disabled={loading || untrusted || installing !== '' || upgradeBusy !== undefined}
              title={untrusted ? signature?.detail ?? '仓库签名未通过信任策略' : `按依赖顺序把这 ${updatable.length} 个插件升到仓库版本`}
              onClick={() => { setUpgradeError(''); setUpgradeReport(undefined); setUpgradePrompt(updatable); }}>
              <RefreshCw size={14}/> 全部升级 ({updatable.length})
            </button>}
      </div>
    </div>
    {/* 策略区：只决定「计划里能升什么」。开关打开后「全部升级」变成「按策略预览」，装之前一定过确认层。 */}
    <div className="plugin-market-policy">
      <label className="plugin-market-policy-switch" title="打开后按钮变「按策略预览」：先看计划，再决定装不装">
        <input type="checkbox" checked={policy.enabled} disabled={policyBusy}
          onChange={event => void savePolicy({ ...policy, enabled: event.target.checked })}/>
        <span>按策略升级</span>
      </label>
      <label className="plugin-market-policy-field">
        <span>通道</span>
        <select value={policy.channel} disabled={policyBusy}
          onChange={event => void savePolicy({ ...policy, channel: event.target.value as UpgradeChannel })}>
          <option value="patch">补丁 · 0.1.x</option>
          <option value="minor">次版本 · 0.x.0</option>
        </select>
      </label>
      <label className="plugin-market-policy-field" title="只装通过信任校验的签名：未签名或旧密钥的源整片挡住">
        <input type="checkbox" checked={policy.trustRequired} disabled={policyBusy}
          onChange={event => void savePolicy({ ...policy, trustRequired: event.target.checked })}/>
        <span>只装可信签名</span>
      </label>
      <label className="plugin-market-policy-field" title="后台每隔一段时间给收藏的源各算一次建议：只算不装，结果只留在内存里">
        <span>定期检查</span>
        <select value={String(policy.checkEveryHours ?? 0)} disabled={policyBusy}
          onChange={event => void savePolicy({ ...policy, checkEveryHours: Number(event.target.value) })}>
          {CHECK_INTERVAL_OPTIONS.map(option => <option key={option.hours} value={option.hours}>{option.label}</option>)}
        </select>
      </label>
      <small className="settings-help">
        策略只做建议：major 永远不升，跳过和挡住的都写明理由，落盘前一定过确认层。
      </small>
      <small className={`settings-help plugin-market-policy-last${lastCheck?.enabled ? '' : ' is-off'}`} title="定期检查只算建议，不会安装任何东西">
        {lastCheckLine(lastCheck)} · 只算建议，不会安装
        {lastCheck?.enabled && lastCheck.sources.length > 0 && ` · ${lastCheck.summary.sources} 个源：可升 ${lastCheck.summary.upgradable} · 挡住 ${lastCheck.summary.blocked}`}
      </small>
      {policyBusy && <small className="settings-help">保存中…</small>}
    </div>
    {policyError && <div className="error-label settings-feedback" role="alert">策略保存失败：{policyError}</div>}
    {policyNotice && <div className="settings-status settings-feedback" role="status">{policyNotice}</div>}
    {error && <div className="error-label settings-feedback" role="alert">{error}</div>}
    {notice && <div className="settings-status settings-feedback" role="status">{notice}</div>}
    {healthError && <div className="error-label settings-feedback" role="alert">巡检失败：{healthError}</div>}
    {upgradeBusy && <div className="plugin-market-upgrade-progress" role="status">
      <RefreshCw size={14}/> 正在升级 {upgradeBusy.current}/{upgradeBusy.total}…
    </div>}
    {upgradeError && <div className="error-label settings-feedback" role="alert">一键升级失败：{upgradeError}</div>}
    {upgradeReport && <div className="plugin-market-upgrade-result">
      <p className="settings-help">
        一键升级{upgradeReport.dryRun ? '预演' : ''}：成功 {upgradeReport.summary.upgraded} 个 · 跳过 {upgradeReport.summary.skipped} 个 · 失败 {upgradeReport.summary.failed} 个（候选 {upgradeReport.summary.candidates} 个）
      </p>
      <ul className="plugin-market-upgrade-list">
        {upgradeReport.upgraded.map(item => <li key={item.id} className={item.ok ? 'is-ok' : 'is-failed'}>
          <span className="plugin-market-upgrade-mark" aria-hidden="true">{item.ok ? '✓' : '✗'}</span>
          <code>{item.id}</code>
          <small>{item.fromVersion ? `v${item.fromVersion} → v${item.toVersion}` : `v${item.toVersion}`}</small>
          {!item.ok && <span className="plugin-market-upgrade-reason">{item.error ?? '未知原因'}</span>}
        </li>)}
        {upgradeReport.skipped.map(item => <li key={`skip-${item.id}`} className="is-skipped">
          <span className="plugin-market-upgrade-mark" aria-hidden="true">·</span>
          <code>{item.id}</code>
          <span className="plugin-market-upgrade-reason">跳过：{item.reason}</span>
        </li>)}
      </ul>
      <div className="settings-toolbar">
        <button type="button" className="button secondary" onClick={() => setUpgradeReport(undefined)}>收起</button>
      </div>
    </div>}
    {health && <div className="plugin-market-health">
      <div className="plugin-market-health-head">
        <strong>源健康巡检</strong>
        <small>巡检于 {formatTime(health.checkedAt)}</small>
      </div>
      <p className="plugin-market-health-summary">
        {health.summary.reachable}/{health.summary.total} 可达 · {health.summary.stale} 个索引过期 · {health.summary.unsigned} 个未签名
      </p>
      {health.repos.length === 0
        ? <p className="settings-help">还没有收藏的插件源。</p>
        : <ul className="plugin-market-health-list">
            {health.repos.map(item => <li key={item.url} className={item.reachable ? '' : 'is-bad'}>
              <span className={`plugin-market-dot${item.reachable ? '' : ' is-bad'}`} aria-hidden="true" title={item.reachable ? '索引可读' : item.error ?? '不可达'}/>
              <span className="plugin-market-health-name">{item.name}</span>
              <small className="plugin-market-health-count">{item.plugins} 个插件</small>
              <span className={`settings-tag${probeTagClass(item)}`} title={probeTitle(item)}>{probeLabel(item)}</span>
              <small className={`plugin-market-health-when${item.stale ? ' is-stale' : ''}`}>
                {item.generatedAt ? `生成于 ${formatTime(item.generatedAt)}` : '没有生成时间'}
                {item.stale && ' · 索引已过期'}
              </small>
              {item.entryIssues > 0 && <small className="plugin-market-health-issues" title="这些插件的 minLumen 高于当前 Lumen，装上也加载不了">{item.entryIssues} 条要求更高的 Lumen</small>}
              {item.error && <small className="plugin-market-health-error">{item.error}</small>}
              <button type="button" className="button secondary" disabled={healthLoading} onClick={() => selectRepo(item.url)}>{item.url === repo ? '重新读取' : '选用'}</button>
            </li>)}
          </ul>}
    </div>}
    {index && <div className="plugin-market-body">
      <p className="settings-help">{index.name} · 生成于 {formatTime(index.generatedAt)} · {index.plugins.length} 个插件 · 当前 Lumen {index.currentVersion}</p>
      <p className="plugin-market-signature">
        <span className={`settings-tag${signatureTagClass(signature)}`} title={signature?.detail ?? '索引未声明签名'}>{signatureLabel(signature)}</span>
        {signature?.detail && <small className="settings-help"> · {signature.detail}</small>}
      </p>
      {plan && <div className="settings-status settings-feedback" role="status">
        {plan.errors.length > 0
          ? <>还排不出顺序：{plan.errors.join('；')}</>
          : <>按这个顺序装：{plan.order.length ? plan.order.join(' → ') : '（没有要装的插件）'}{plan.missing.length ? ` · 还缺 ${plan.missing.join('；')}` : ''}</>}
      </div>}
      {untrusted && <div className="error-label settings-feedback" role="alert">这个仓库的签名没通过信任策略，安装已禁用。{signature?.detail}
        <small className="settings-help">改设置里的「信任的插件仓库公钥」，或让作者用 <code>lumen plugin index --sign</code> 换你的钥匙重签。</small></div>}
      {index.plugins.length === 0 && <p className="settings-help">这个仓库还没有插件。</p>}
      <ul className="plugin-market-list">
        {index.plugins.map(entry => {
          const installedVersion = entry.installedVersion ?? (entry.installed ? entry.version : null);
          const newer = installedVersion !== null && compareVersions(installedVersion, entry.version) > 0;
          const depsMissing = entry.missingDependencies ?? [];
          const depsBlocked = depsMissing.length > 0;
          return <li key={entry.id} className={entry.installed ? 'is-installed' : ''}>
            <div>
              <strong>{entry.name}</strong>{' '}
              <code>{installedVersion === null ? `v${entry.version}` : entry.hasUpdate ? `v${installedVersion} → v${entry.version}` : `v${installedVersion}`}</code>
              {entry.installed && <span className="settings-tag">已安装</span>}
              {entry.hasUpdate && <span className="settings-tag">可升级</span>}
              {entry.trust === 'active' && <span className="settings-tag" style={{ color: 'var(--green)', borderColor: 'var(--green)' }} title="由当前密钥签名">已签名</span>}
              {entry.trust === 'retired' && <span className="settings-tag" title={entry.trustKeyPrefix ? `旧密钥 ${entry.trustKeyPrefix}… 签名，建议用当前密钥重签后重新索引` : '旧密钥签名，建议重签'}>旧密钥</span>}
              {entry.trust === 'untrusted' && <span className="settings-tag" style={{ color: 'var(--danger)', borderColor: 'var(--danger)' }} title="签名不在信任列表里">未信任</span>}
              {newer && <span className="settings-tag warn">已装 v{installedVersion} 高于仓库</span>}
              {!entry.compatible && <span className="settings-tag warn">需要 Lumen ≥ {entry.minLumen}</span>}
              {depsBlocked && <span className="settings-tag warn">缺依赖</span>}
              <small>{entry.description ?? '—'}{entry.author ? ` · ${entry.author}` : ''}{entry.tools > 0 ? ` · ${entry.tools} 个工具` : ''}</small>
              <MarketCapabilities entry={entry}/>
              {depsBlocked && <p className="plugin-market-deps" role="note">依赖没满足：{depsMissing.join('；')}。先装好这些依赖，再装这个插件。</p>}
            </div>
            <div className="settings-toolbar">
              <button type="button" className="button secondary" disabled={!entry.compatible || newer || installing === entry.id || untrusted || depsBlocked}
                title={untrusted ? signature?.detail ?? '仓库签名未通过信任策略' : depsBlocked ? `先装依赖：${depsMissing.join('；')}` : undefined}
                onClick={() => requestInstall(entry)}>
                {installing === entry.id ? '处理中…' : depsBlocked ? '缺依赖' : entry.hasUpdate ? `升级到 ${entry.version}` : entry.installed ? '重新安装' : '安装'}
              </button>
              {entry.installed && <button type="button" className="button secondary" disabled={installing === entry.id} onClick={() => { remove.clear(); setConfirm(entry); }}>卸载</button>}
            </div>
          </li>;
        })}
      </ul>
    </div>}
    {policyPlan && <Modal title="按策略升级" onClose={() => { if (!policyPlanBusy) { setPolicyPlan(undefined); setApplyError(''); } }}>
      <p className="settings-modal-copy">
        通道{policyPlan.channel === 'minor' ? '次版本' : '补丁'} · 共 {policyPlan.items.length} 项：可升 {policyPlan.upgradable} 个，挡住 {policyPlan.blocked} 个。
        绿色按依赖顺序装，灰色跳过，橙色挡住（理由写在后面）。看到这里为止，一个字节都还没落盘。
      </p>
      <ul className="plugin-market-plan-list">
        {policyPlan.items.map(item => <li key={item.id} className={`is-${item.action}`}>
          <span className="plugin-market-plan-mark" aria-hidden="true">{item.action === 'upgrade' ? '↑' : item.action === 'blocked' ? '✗' : '·'}</span>
          <code>{item.id}</code>
          <small>{item.installedVersion === item.availableVersion ? `v${item.availableVersion}` : `v${item.installedVersion} → v${item.availableVersion}`}</small>
          <span className="plugin-market-plan-reason">{item.reason}</span>
        </li>)}
      </ul>
      {applyError && <div className="error-label settings-feedback" role="alert">执行失败：{applyError}</div>}
      {applyReport && <div className="plugin-market-upgrade-result">
        <p className="settings-help">
          执行完成：装上 {applyReport.applied.length} 项 · 失败 {applyReport.failed.length} 项 · 没动 {applyReport.skipped} 项
        </p>
        <ul className="plugin-market-upgrade-list">
          {applyReport.applied.map(item => <li key={item.id} className="is-ok">
            <span className="plugin-market-upgrade-mark" aria-hidden="true">✓</span>
            <code>{item.id}</code>
            <small>v{item.from} → v{item.to}</small>
          </li>)}
          {applyReport.failed.map(item => <li key={item.id} className="is-failed">
            <span className="plugin-market-upgrade-mark" aria-hidden="true">✗</span>
            <code>{item.id}</code>
            <span className="plugin-market-upgrade-reason">{item.error}</span>
          </li>)}
        </ul>
      </div>}
      <div className="form-actions">
        <button type="button" className="button secondary" disabled={policyPlanBusy}
          onClick={() => { setPolicyPlan(undefined); setApplyError(''); }}>关闭</button>
        <button type="button" className="button primary" disabled={policyPlanBusy || policyPlan.upgradable === 0}
          onClick={() => void runPolicyPlan()}>
          {policyPlanBusy ? '正在执行…' : `执行（${policyPlan.upgradable} 项）`}
        </button>
      </div>
    </Modal>}
    {upgradePrompt && <Modal title="全部升级" onClose={() => setUpgradePrompt(undefined)}>
      <p className="settings-modal-copy">
        这些插件会升到仓库里的版本，按依赖顺序逐个装；单个失败不会中断其它，装完自动刷新索引。
      </p>
      <ul className="plugin-market-upgrade-list">
        {upgradePrompt.map(entry => <li key={entry.id}>
          <strong>{entry.name}</strong>
          <code>v{entry.installedVersion ?? '?'} → v{entry.version}</code>
        </li>)}
      </ul>
      <div className="form-actions">
        <button type="button" className="button secondary" onClick={() => setUpgradePrompt(undefined)}>取消</button>
        <button type="button" className="button primary" onClick={() => void runUpgrade()}>开始升级</button>
      </div>
    </Modal>}
    {confirm && <DeleteConfirmation title="卸载插件"
      description={`从本机卸载「${confirm.name}」${confirm.installedVersion ? ` v${confirm.installedVersion}` : ''}？卸载后市场条目会立刻回到「安装」态。`}
      action={remove} onClose={() => setConfirm(undefined)} onConfirm={() => uninstall(confirm)}/>}
    {networkRisk && <Modal title="该插件会访问网络" onClose={() => setNetworkRisk(undefined)}>
      <p className="settings-modal-copy">
        安装「{networkRisk.entry.name}」v{networkRisk.entry.version} 后，它可以请求任意 http(s) 地址，
        包括 127.0.0.1 和内网——插件拿到什么、发到哪儿，宿主不做内容检查。
      </p>
      <ul className="plugin-market-risk-list">
        {networkRisk.entry.permissions.map(cap => {
          const item = marketCapability(cap);
          return <li key={cap}><code>{cap}</code>{item ? ` — ${item.detail}` : '（宿主不认识的未知能力）'}</li>;
        })}
      </ul>
      <p className="settings-help">
        还会带来 {networkRisk.entry.pages?.length ?? 0} 个页面
        {networkRisk.entry.pages?.length ? `（${networkRisk.entry.pages.join(' / ')}）` : ''}
        、{networkRisk.entry.hooks?.length ?? 0} 个钩子、{networkRisk.entry.tools} 个工具。
        {networkRisk.withDependencies ? '这次会连带装上它缺的依赖，每个依赖的权限同样生效。' : ''}
      </p>
      <div className="form-actions">
        <button type="button" className="button secondary" onClick={() => setNetworkRisk(undefined)}>取消</button>
        <button type="button" className="button primary" onClick={() => { const risk = networkRisk; setNetworkRisk(undefined); void install(risk.entry, risk.withDependencies); }}>仍要安装</button>
      </div>
    </Modal>}

    {depPrompt && <Modal title="需要先安装依赖" onClose={() => setDepPrompt(undefined)}>
      <p className="settings-modal-copy">
        装「{depPrompt.entry.name}」要连带装 {Math.max(depPrompt.plan.order.length - 1, 0)} 个依赖，
        按这个顺序来（被依赖的在前）：
      </p>
      <ol className="plugin-market-plan-order">
        {depPrompt.plan.order.map(id => {
          const item = depPrompt.plan.install.find(row => row.id === id);
          const requirement = Object.entries(item?.dependencies ?? {})
            .map(([dep, constraint]) => `${dep} ${constraint}`)
            .join('、');
          return <li key={id} className={id === depPrompt.plan.id ? 'is-target' : ''}>
            <code>{id}</code>
            {item ? <span>v{item.version}</span> : null}
            {id === depPrompt.plan.id && <span className="settings-tag">目标</span>}
            {item && !item.compatible && <span className="settings-tag warn">需要 Lumen ≥ {item.minLumen}</span>}
            {requirement && <small className="settings-help">依赖 {requirement}</small>}
          </li>;
        })}
      </ol>
      {depPrompt.plan.already.length > 0 && <p className="settings-help">已满足、不重装：{depPrompt.plan.already.join('、')}</p>}
      {(depPrompt.plan.blocked.versionIssues.length > 0 || depPrompt.plan.blocked.missing.length > 0) && <div className="error-label settings-feedback" role="alert">
        {depPrompt.plan.blocked.reason ?? '依赖没满足，装不了。'}
        <small className="settings-help">后端不擅自替你升/降版本：先手工把上面这些依赖装成需要的版本。</small>
      </div>}
      <div className="form-actions">
        <button type="button" className="button secondary" onClick={() => setDepPrompt(undefined)}>取消</button>
        <button type="button" className="button primary"
          disabled={depPrompt.plan.blocked.versionIssues.length > 0 || depPrompt.plan.blocked.missing.length > 0}
          onClick={() => {
            const { entry, plan } = depPrompt;
            setDepPrompt(undefined);
            // 依赖和网络两道确认都要过：先从计划层进来，再看它要不要联网
            if (usesNetwork(entry)) { setNetworkRisk({ entry, withDependencies: plan.order.length > 1 }); return; }
            void install(entry, plan.order.length > 1);
          }}>继续安装（含依赖）</button>
      </div>
    </Modal>}
    {addOpen && <Modal title="添加插件源" onClose={() => { if (!addBusy) setAddOpen(false); }}>
      <p className="settings-modal-copy">
        收藏一个插件源：本地目录（里面要有 <code>index.json</code>）或 http(s) 索引地址。最多 12 个；添加后自动读取，不会安装任何东西。
      </p>
      <label className="field">
        <span>仓库地址</span>
        <input type="text" autoFocus value={addUrl} placeholder="本地目录 /data/plugin-repo，或 https://example.com/plugins/index.json"
          onChange={event => setAddUrl(event.target.value)}
          onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); void addRepository(); } }}/>
      </label>
      {addError && <div className="error-label settings-feedback" role="alert">{addError}</div>}
      <div className="form-actions">
        <button type="button" className="button secondary" disabled={addBusy} onClick={() => setAddOpen(false)}>取消</button>
        <button type="button" className="button primary" disabled={addBusy || !addUrl.trim()} onClick={() => void addRepository()}>{addBusy ? '保存中…' : '添加'}</button>
      </div>
    </Modal>}
    {removeRepo && <DeleteConfirmation title="移除收藏仓库"
      description={`只从收藏里移除「${removeRepo.name}」，已安装的插件不受影响。地址：${removeRepo.url}。`}
      action={removeRepoAction} onClose={() => setRemoveRepo(undefined)} onConfirm={removeRepository}/>}
  </section>;
}

/** 多行框的样式就地写：`settings.css` 不在这一轮的改动范围里。 */
const configAreaStyle: CSSProperties = {
  width: '100%', boxSizing: 'border-box', padding: '7px 10px', borderRadius: 8,
  border: '1px solid var(--line)', background: 'var(--surface-2)', color: 'var(--text)',
  font: '12px/1.6 var(--mono)', resize: 'vertical',
};
const configAreaMonoStyle: CSSProperties = { ...configAreaStyle, whiteSpace: 'pre', overflowX: 'auto' };
const configAreaBadStyle: CSSProperties = { ...configAreaMonoStyle, borderColor: 'var(--danger)' };

const isNumericKind = (kind: PluginConfigKind) => kind === 'number' || kind === 'int' || kind === 'float';
/** `json` 家族：`json` 本体 + AstrBot 写法的两个受限别名（`dict` 只收对象、`list` 只收数组）。 */
const isJsonKind = (kind: PluginConfigKind) => kind === 'json' || kind === 'dict' || kind === 'list';

/** 草稿里的文本形态：`json` / `dict` / `list` 的草稿一直是原文（能保留用户写坏的中间态），其余按字符串。 */
function draftText(field: PluginConfigField, value: unknown): string {
  if (value === undefined || value === null) return '';
  if (isJsonKind(field.kind) && typeof value !== 'string') return JSON.stringify(value, null, 2);
  return String(value);
}

/** 一个 JSON 值的顶层形态名，和后端「收到数组 / 收到字符串」的文案对齐。 */
function jsonTopKind(value: unknown): string {
  if (Array.isArray(value)) return '数组';
  if (value === null) return '空值';
  switch (typeof value) {
    case 'object': return '对象';
    case 'string': return '字符串';
    case 'number': return Number.isInteger(value) ? '整数' : '浮点数';
    case 'boolean': return '布尔值';
    default: return '空值';
  }
}

/**
 * 实时 JSON 校验：空文本不算错（清空 = 回到该 kind 的空值），顶层形态按 kind 判——
 * `dict` 只收对象、`list` 只收数组、`json` 两种都收，文案与后端 `check_json` 一致。
 */
function jsonProblem(text: string, kind: PluginConfigKind): string {
  const raw = text.trim();
  if (!raw) return '';
  let parsed: unknown;
  try { parsed = JSON.parse(raw); } catch { return '不是合法 JSON'; }
  const isObject = typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed);
  if (kind === 'dict' && !isObject) return `需要 dict（JSON 对象），收到${jsonTopKind(parsed)}`;
  if (kind === 'list' && !Array.isArray(parsed)) return `需要 list（JSON 数组），收到${jsonTopKind(parsed)}`;
  if (kind === 'json' && !isObject && !Array.isArray(parsed)) return '顶层只能是对象或数组';
  return '';
}

/** `dict` / `list` 的空值：清空输入框时按各自的形态落盘。 */
const emptyJsonValue = (kind: PluginConfigKind) => (kind === 'list' ? [] : {});

/** 默认值怎么写给人看：`float` 的 0 写成 `0.0`，否则看不出它和 `int` 的区别。 */
function defaultText(field: PluginConfigField): string {
  if (field.kind === 'float' && typeof field.default === 'number' && Number.isInteger(field.default)) {
    return `${field.default}.0`;
  }
  return JSON.stringify(field.default);
}

export function PluginConfigPanel({ pluginId, name }: { pluginId: string; name: string }) {
  const [view, setView] = useState<PluginConfigView>();
  const [draft, setDraft] = useState<Record<string, unknown>>({});
  const [touched, setTouched] = useState<Record<string, boolean>>({});
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(false);
  const [versions, setVersions] = useState<PluginConfigVersion[]>([]);
  const [viewing, setViewing] = useState<PluginConfigVersionView>();
  const [restoring, setRestoring] = useState<PluginConfigVersion>();
  /** 历史行的差异表：一次只展开一行，点另一行会替换。 */
  const [diff, setDiff] = useState<{ file: string; data: PluginConfigDiff }>();
  /** 正在拉哪一份差异（`文件|对照方`），只用来禁用按钮、防连点。 */
  const [diffBusy, setDiffBusy] = useState('');
  /** `file` 字段的候选：只列后端已经暴露的页面文件，开不出任意目录浏览。 */
  const [files, setFiles] = useState<string[]>([]);
  const rollback = useSettingsAction();

  /** 历史只是附加信息：读不到时别把表单本身挡住。 */
  const refreshHistory = async () => {
    try {
      const history = await api.pluginConfigHistory(pluginId);
      setVersions(history.versions);
    } catch {
      setVersions([]);
    }
  };

  const load = async () => {
    if (loading) return;
    setLoading(true); setError(''); setNotice('');
    try {
      const next = await api.pluginConfig(pluginId);
      setView(next); setDraft({ ...next.values }); setTouched({});
      if (next.fields.some(field => field.kind === 'file')) {
        try {
          const pages = await api.pluginPages(pluginId);
          setFiles(Array.from(new Set(pages.pages.map(page => page.entry))));
        } catch { setFiles([]); }
      }
      await refreshHistory();
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setLoading(false); }
  };

  /** `json` / `dict` / `list` 草稿的实时校验：有错就红框、禁用保存，别等 PUT 回来才发现。 */
  const jsonErrors: Record<string, string> = {};
  for (const field of view?.fields ?? []) {
    if (!isJsonKind(field.kind)) continue;
    const problem = jsonProblem(draftText(field, draft[field.key]), field.kind);
    if (problem) jsonErrors[field.key] = problem;
  }
  const blocked = Object.keys(jsonErrors).length > 0;

  const save = async () => {
    if (!view || busy || blocked) return;
    const values: Record<string, unknown> = { ...view.values };
    for (const field of view.fields) {
      if (field.secret && !touched[field.key]) continue;
      if (isJsonKind(field.kind)) {
        // 草稿里是原始文本：落盘前换成真结构，后端再校一次顶层形态与字节数。
        const raw = draftText(field, draft[field.key]).trim();
        values[field.key] = raw ? JSON.parse(raw) : emptyJsonValue(field.kind);
        continue;
      }
      // 数字框清空 = 不填，交给清单里声明的默认值。
      if (isNumericKind(field.kind) && draft[field.key] === '') continue;
      values[field.key] = draft[field.key];
    }
    setBusy(true); setError(''); setNotice('');
    try {
      const saved = await api.savePluginConfig(pluginId, values);
      setView({ ...view, values: saved.values, fields: view.fields.map(field => ({ ...field, hasValue: saved.values[field.key] !== undefined && saved.values[field.key] !== '' })) });
      setDraft({ ...saved.values }); setTouched({});
      setNotice('配置已保存，下次插件调用即生效');
      await refreshHistory();
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setBusy(false); }
  };

  const openVersion = async (version: PluginConfigVersion) => {
    if (busy || loading) return;
    setBusy(true); setError('');
    try { setViewing(await api.pluginConfigVersion(pluginId, version.file)); }
    catch (cause) { setError(errorMessage(cause)); }
    finally { setBusy(false); }
  };

  /** 回滚后重新读一次表单：所见即现在生效的值。 */
  /** 拉一份差异：`against` 是 `current` 或另一份快照的文件名。 */
  const openDiff = async (version: PluginConfigVersion, against: string) => {
    const key = `${version.file}|${against}`;
    if (diffBusy) return;
    setDiffBusy(key); setError('');
    try {
      const data = await api.pluginConfigDiff(pluginId, version.file, against);
      setDiff({ file: version.file, data });
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setDiffBusy(''); }
  };

  const restore = async (): Promise<string> => {
    if (!restoring) return '没有选中历史版本';
    const label = formatTime(restoring.savedAt);
    setBusy(true);
    try {
      await api.rollbackPluginConfig(pluginId, restoring.file);
      await load();
      setNotice(`已恢复到 ${label}`);
      return `已恢复到 ${label}`;
    } finally { setBusy(false); }
  };

  const setValue = (field: PluginConfigField, value: unknown) => {
    setDraft(current => ({ ...current, [field.key]: value }));
    setTouched(current => ({ ...current, [field.key]: true }));
  };

  return <>
    <details className="settings-disclosure settings-plugin-config" onToggle={event => { if (event.currentTarget.open && !view) void load(); }}>
      <summary>插件配置</summary>
      <div className="settings-subfields settings-plugin-config-body" aria-busy={loading || busy}>
        {error && <div className="error-label settings-feedback" role="alert">{error}<button type="button" className="button secondary" onClick={() => void load()}>重试</button></div>}
        {notice && <div className="settings-status settings-feedback" role="status">{notice}</div>}
        {loading && !view && <p className="settings-help">正在读取 {name} 的配置…</p>}
        {view && view.fields.length === 0 && <p className="settings-help">该插件没有声明配置项。在 <code>plugin.toml</code> 里加 <code>[[config]]</code> 即可让宿主渲染这张表单。</p>}
        {view && view.fields.length > 0 && <div className="plugin-config-grid">
          {view.fields.map(field => {
            const id = `plugin-config-${pluginId}-${field.key}`;
            const problem = jsonErrors[field.key] ?? '';
            const value = draftText(field, draft[field.key]);
            return <label key={field.key} className="plugin-config-field" htmlFor={id}>
              <span className="plugin-config-label">{field.label ?? field.key}{field.secret && <em>（密钥）</em>}</span>
              {field.kind === 'boolean'
                ? <input id={id} type="checkbox" checked={Boolean(draft[field.key])} onChange={event => setValue(field, event.target.checked)}/>
                : field.kind === 'select'
                  ? <select id={id} value={String(draft[field.key] ?? '')} onChange={event => setValue(field, event.target.value)}>
                      {field.options.map(option => <option key={option} value={option}>{option}</option>)}
                    </select>
                  : field.kind === 'text'
                    ? <textarea id={id} rows={6} style={configAreaStyle} value={value} maxLength={field.maxChars ?? undefined}
                        placeholder={field.description ?? '支持多行'} onChange={event => setValue(field, event.target.value)}/>
                    : isJsonKind(field.kind)
                      ? <textarea id={id} rows={8} spellCheck={false} style={problem ? configAreaBadStyle : configAreaMonoStyle} value={value}
                          aria-invalid={Boolean(problem)}
                          placeholder={field.kind === 'dict' ? '{"key":"value"}' : field.kind === 'list' ? '["a","b"]' : '{\n  "a": 1\n}'}
                          onChange={event => setValue(field, event.target.value)}/>
                      : field.kind === 'file'
                        ? <>
                            <input id={id} type="text" value={value} list={files.length > 0 ? `${id}-files` : undefined}
                              placeholder="相对插件目录，例如 templates/prompt.tpl" autoComplete="off"
                              onChange={event => setValue(field, event.target.value)}/>
                            {files.length > 0 && <datalist id={`${id}-files`}>
                              {files.map(file => <option key={file} value={file}/>)}
                            </datalist>}
                          </>
                        : <input id={id} type={isNumericKind(field.kind) ? 'number' : field.secret ? 'password' : 'text'}
                            min={field.min ?? undefined} max={field.max ?? undefined}
                            step={field.kind === 'int' ? 1 : field.kind === 'float' ? 'any' : undefined}
                            value={draft[field.key] === undefined || draft[field.key] === null ? '' : String(draft[field.key])}
                            placeholder={field.secret && field.hasValue ? '已保存，留空表示不修改' : ''}
                            autoComplete={field.secret ? 'new-password' : 'off'}
                            onChange={event => setValue(field, event.target.value === '' ? '' : isNumericKind(field.kind) ? Number(event.target.value) : event.target.value)}/>}
              <small className="plugin-config-hint">
                {field.description ?? `默认值：${defaultText(field)}`}
                {field.kind === 'text' ? ` · ${value.length} / ${field.maxChars ?? 8000} 字符` : ''}
                {isJsonKind(field.kind) ? ` · 上限 ${Math.round((field.maxBytes ?? 16384) / 1024)} KiB` : ''}
                {field.kind === 'dict' ? ' · dict：AstrBot 兼容写法，只收 JSON 对象' : ''}
                {field.kind === 'list' ? ' · list：AstrBot 兼容写法，只收 JSON 数组' : ''}
                {field.kind === 'file' ? ' · 相对插件目录，文件必须真实存在' : ''}
                {field.secret && field.hasValue ? ' · 已保存' : ''}
              </small>
              {problem && <small className="plugin-config-hint" style={{ color: 'var(--danger)' }}>{problem}：改好之前不能保存</small>}
            </label>;
          })}
        </div>}
        {view && view.fields.length > 0 && <div className="settings-toolbar">
          <button type="button" className="button" disabled={busy || blocked} title={blocked ? '有 json/dict/list 字段还不是合法写法' : undefined} onClick={() => void save()}>{busy ? '保存中…' : '保存配置'}</button>
          <button type="button" className="button secondary" disabled={busy} onClick={() => { setDraft({ ...view.values }); setTouched({}); setNotice(''); setError(''); }}>还原</button>
        </div>}
        {versions.length > 0 && <details className="settings-disclosure plugin-config-history">
          <summary>历史版本<span className="settings-help">（{versions.length} 个，可回滚）</span></summary>
          <ul className="plugin-history-list">
            {versions.map((version, index) => {
              // 列表是新 → 旧，所以「上一版」是下标更大的那一项；最老的一版没有。
              const previous = versions[index + 1];
              return <li key={version.file} className="plugin-history-entry">
                <div className="plugin-history-item">
                  <span className="plugin-history-when">{formatTime(version.savedAt)} · {changedSummary(version)}</span>
                  <span className="plugin-history-actions">
                    <button type="button" className="button secondary" disabled={busy || loading} onClick={() => void openVersion(version)}>查看</button>
                    <button type="button" className="button secondary" disabled={busy || loading || diffBusy !== ''}
                      onClick={() => void openDiff(version, 'current')}>{diffBusy === `${version.file}|current` ? '对比中…' : '对比当前'}</button>
                    <button type="button" className="button secondary" disabled={busy || loading || !previous}
                      title={previous ? '和上一次留档比' : '再往前没有版本了'}
                      onClick={() => previous && void openDiff(version, previous.file)}>与上一版对比</button>
                    <button type="button" className="button secondary" disabled={busy || loading} onClick={() => setRestoring(version)}>恢复这一版</button>
                  </span>
                </div>
                {diff?.file === version.file && <ConfigDiffTable diff={diff.data} onClose={() => setDiff(undefined)}/>}
              </li>;
            })}
          </ul>
        </details>}
      </div>
    </details>
    {viewing && <Modal title={`历史版本 · ${formatTime(viewing.savedAt)}`} onClose={() => setViewing(undefined)}>
      <dl className="plugin-history-values">
        {Object.entries(viewing.values).map(([key, value]) => <div key={key} className="plugin-history-value">
          <dt>{key}</dt><dd>{historyValue(value)}</dd>
        </div>)}
      </dl>
      {Object.keys(viewing.values).length === 0 && <p className="settings-help">这一版没有保存任何键。</p>}
      <div className="form-actions"><button data-focus type="button" className="button secondary" onClick={() => setViewing(undefined)}>关闭</button></div>
    </Modal>}
    {restoring && <DeleteConfirmation title="恢复配置"
      description={`把「${name}」的配置恢复到 ${formatTime(restoring.savedAt)} 那一版？当前值会被覆盖；覆盖前的值也会留成一条历史，随时能再退回来。`}
      action={rollback} onClose={() => setRestoring(undefined)} onConfirm={restore}/>}
  </>;
}

/**
 * 巡检行用的轻量映射：探针只有 `signed` + `trust`（没有 `SignatureVerdict` 的 label/detail），
 * 这里把它翻成与 `signatureLabel` 同一套语义，免得两处对「可信」给不同说法。
 */
function probeLabel(repo: MarketRepo): string {
  if (!repo.reachable) return '签名未知';
  if (!repo.signed) return '未签名';
  switch (repo.trust) {
    case 'active': return '已签名 · 可信';
    case 'retired': return '已签名 · 旧密钥';
    case 'untrusted': return '签名不可信';
    default: return '已签名 · 未强制校验';
  }
}

/** 与 `signatureTagClass` 同语义：可信中性，不可信/未强制校验 warn。 */
function probeTagClass(repo: MarketRepo): string {
  if (!repo.reachable || !repo.signed) return '';
  return repo.trust === 'active' || repo.trust === 'retired' ? '' : ' warn';
}

/** 胶囊的悬浮说明：档位含义 + 该怎么修。 */
function probeTitle(repo: MarketRepo): string {
  if (!repo.reachable) return repo.error ?? '索引不可读，签名状态未知';
  if (!repo.signed) return '索引没有签名（信任列表为空时仍可安装）';
  switch (repo.trust) {
    case 'active': return '已签名且通过信任校验（active）';
    case 'retired': return '旧密钥签名（retired）：能装，但建议作者用新密钥重签';
    case 'untrusted': return '签名 keyId 不在信任列表里（untrusted），安装会被拒绝';
    default: return '已签名，但信任列表为空、未强制校验（unverified）';
  }
}

/** 胶囊配色：可信为中性，不可信/未强制校验用 warn。 */
function signatureTagClass(signature?: MarketSignature): string {
  if (!signature?.signed) return signature?.enforced ? ' warn' : '';
  if (signature.trusted && signature.verified) return '';
  return ' warn';
}

/** 胶囊文案：三态（可信 / 未签名 / 不可信）；后端给了 label 就直接用。 */
function signatureLabel(signature?: MarketSignature): string {
  if (!signature) return '签名未知';
  if (signature.label) return signature.label;
  if (!signature.signed) return '未签名';
  const short = signature.keyId ? `${signature.keyId.slice(0, 8)}…` : '—';
  if (signature.trusted && signature.verified) return `已签名 · keyId ${short}（可信）`;
  return signature.enforced ? `签名不可信 · keyId ${short}` : `已签名 · keyId ${short}（未强制校验）`;
}

/** 一行一个公钥：容忍空行、前后空格、0x 前缀与多余逗号；后端还会再校验一次。 */
const parseTrustKeys = (text: string) => text.split(/[\s,;]+/).map(key => key.trim()).filter(Boolean);

/**
 * 信任的仓库公钥，分两栏：
 * - 当前密钥（active）：新包必须由它签名；
 * - 已退役密钥（retired）：只用于放过旧包，装完提示重签。
 * 两栏都为空 = 不强制签名，老仓库照旧能装。
 */
export function TrustedKeysPanel() {
  const [activeText, setActiveText] = useState('');
  const [retiredText, setRetiredText] = useState('');
  const [savedActive, setSavedActive] = useState<string[]>([]);
  const [savedRetired, setSavedRetired] = useState<string[]>([]);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);

  const apply = (active: string[], retired: string[]) => {
    setSavedActive(active); setSavedRetired(retired);
    setActiveText(active.join('\n')); setRetiredText(retired.join('\n'));
  };
  const load = async () => {
    setLoading(true); setError('');
    try {
      const settings = await api.settings();
      apply(settings.plugins?.trustedKeys ?? [], settings.plugins?.retiredKeys ?? []);
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setLoading(false); }
  };
  useEffect(() => { void load(); }, []);

  const activeKeys = parseTrustKeys(activeText);
  const retiredKeys = parseTrustKeys(retiredText);
  const dirty = activeKeys.join('\n') !== savedActive.join('\n')
    || retiredKeys.join('\n') !== savedRetired.join('\n');

  const save = async () => {
    setBusy(true); setError(''); setNotice('');
    try {
      // 一次 PATCH 同时写两栏：少一次往返，也不会出现「刚删了当前、退役还没写」的中间态。
      const next = await api.updateSettings({ plugins: { trustedKeys: activeKeys, retiredKeys } });
      apply(next.plugins?.trustedKeys ?? activeKeys, next.plugins?.retiredKeys ?? retiredKeys);
      if (activeKeys.length === 0) {
        setNotice(retiredKeys.length
          ? `当前密钥为空：回到「不强制签名」，任何仓库都能装；${retiredKeys.length} 把退役密钥仅用于给旧包打标`
          : '已清空信任公钥，回到「不强制签名」：任何仓库都能装');
      } else {
        setNotice(retiredKeys.length
          ? `已保存 ${activeKeys.length} 把当前密钥、${retiredKeys.length} 把退役密钥：新包必须由当前密钥签名，旧包可装但会提示重签`
          : `已保存 ${activeKeys.length} 把当前密钥：此后只有这些钥匙签的仓库能装`);
      }
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setBusy(false); }
  };

  return <div className="settings-model plugin-trust-keys" aria-busy={loading || busy}>
    <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(260px, 1fr))', gap: 16 }}>
      <div>
        <label className="field">当前密钥（一行一个 hex）
          <textarea rows={3} spellCheck={false} value={activeText} disabled={loading || busy}
            placeholder="9825d929f6d65bd697a835dbf0a2cbbc45b787c35fe892a6d9dc09e10547b099"
            onChange={event => setActiveText(event.target.value)}/>
        </label>
        <small className="settings-help">新包必须由这些钥匙签名。留空 = 不强制签名，兼容老仓库；只要填了，未签名或 keyId 不在列表里的仓库都会被拒绝安装。</small>
      </div>
      <div>
        <label className="field">已退役密钥（一行一个 hex）
          <textarea rows={3} spellCheck={false} value={retiredText} disabled={loading || busy}
            placeholder="旧 signing.pub：换钥匙后先放这里，等旧包重签完再删"
            onChange={event => setRetiredText(event.target.value)}/>
        </label>
        <small className="settings-help">退役密钥只用于放过旧包，装完提示重签：市场里会显示灰色「旧密钥」胶囊，安装响应也带重签提醒。旧包都重签之后可以清空。</small>
      </div>
    </div>
    <div className="settings-toolbar">
      <button type="button" className="button" disabled={loading || busy || !dirty} onClick={() => void save()}>{busy ? '保存中…' : '保存信任密钥'}</button>
      <button type="button" className="button secondary" disabled={loading || busy} onClick={() => void load()}>重新读取</button>
      {activeKeys.length + retiredKeys.length > 0 && <small className="settings-help">当前 {activeKeys.length} 把 · 退役 {retiredKeys.length} 把</small>}
    </div>
    {error && <div className="error-label settings-feedback" role="alert">{error}</div>}
    {notice && <div className="settings-status settings-feedback" role="status">{notice}</div>}
  </div>;
}

/** 历史行只展示前 3 个变化键，其余用「等 N 个」收口。 */
function changedSummary(version: PluginConfigVersion): string {
  if (version.changed.length === 0) return '无变化';
  const head = version.changed.slice(0, 3).join('、');
  return version.changed.length > 3 ? `${head} 等 ${version.changed.length} 个` : head;
}

/** 只读键值表里的取值：字符串原样，其余 JSON；空值给一个看得见的占位。 */
function historyValue(value: unknown): string {
  if (value === '' || value === null || value === undefined) return '（空）';
  return typeof value === 'string' ? value : JSON.stringify(value);
}

/** 历史快照的时间：与列表里的其它时间同一种格式。 */
export function formatTime(value: string) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString('zh-CN', { hour12: false });
}
