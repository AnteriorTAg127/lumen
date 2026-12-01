/**
 * 插件页：把设置页里的「插件」标签升级成独立页面。
 *
 * 分两栏：左边是插件清单（搜索 / 状态点 / 工具数 / 市场与依赖徽标），
 * 右边是选中插件的详情：能力授权（就地授予/撤销，授权即重载）、工具、钩子、页面预览、
 * 配置与历史版本、依赖；底部是只读的权限审计矩阵。
 * 配置表单、冲突裁决、插件页面 iframe、市场面板都复用 `components/settings/` 的实现，这里只排版。
 */
import { Clock3, Download, Eye, FolderSearch, Puzzle, RefreshCw, Search, ShieldAlert, Trash2, Upload, Wrench } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
// 配置表单、插件页面浮层、市场面板的样式都在 settings.css 里：这里直接引入，避免复制。
import '../../components/settings/settings.css';
import { PluginPage } from '../../components/settings/PluginPage';
import PluginConflictsPanel from '../../components/settings/PluginConflictsPanel';
import {
  MarketPanel, PluginConfigPanel, TrustedKeysPanel,
  formatTime, hookDetailLine, hookFieldName, hookLabel, hookKindName, hookLine, hookDetailsOf,
  manifestDependencies, satisfiesVersion, statusName,
} from '../../components/settings/PluginsSettings';
import { DeleteConfirmation, errorMessage, useSettingsAction, useSettingsResource } from '../../components/settings/common';
import { api } from '../../lib/api';
import type { MarketIndex, PendingPageAction, PluginGrants, PluginHookTryResult, PluginInfo, PluginLintReport, PluginPageInfo, PluginStats, PluginStatsHistory } from '../../lib/types';
import { CapabilityGrants } from './CapabilityGrants';
import { HookPayloadPanel, PAYLOAD_SOURCE_LABEL, useHookPayload } from './HookPayload';
import { DependencyGraph } from './DependencyGraph';
import { PermissionAudit } from './PermissionAudit';
import { PluginLogs } from './PluginLogs';
import { RuntimeLedger } from './RuntimeLedger';
import { StatsHistory } from './StatsHistory';
import { HookCallLog } from './HookCallLog';
import { allPluginsReportFilename, buildAllPluginsReport, buildPluginReport, pluginReportFilename, REPORT_LOG_LIMIT } from './report';
import './plugins.css';

/** 市场索引只在用户读过仓库时才有：本地存过地址就拿一份，用不上就安静地不显示徽标。 */
const MARKET_REPO_KEY = 'lumen.market.repo';

const readMarketRepo = () => {
  try { return localStorage.getItem(MARKET_REPO_KEY)?.trim() ?? ''; } catch { return ''; }
};

/** 清单 `[dependencies]` 里没被满足的项：列表徽标与详情共用一份判断。 */
function missingDependencies(plugin: PluginInfo, versions: Record<string, string>): string[] {
  return manifestDependencies(plugin.manifest)
    .filter(([key, constraint]) => !satisfiesVersion(versions[key], constraint))
    .map(([key, constraint]) => `${key} ${constraint}`);
}

/** `statusName` 只认识 loaded/disabled/error/…：闸门多出来的 `blocked` 在这里补上。 */
const statusLabel = (status: string) => (status === 'blocked' ? '待授权' : statusName(status));

/** 浏览器下载：单插件报告与全部报告共用，blob URL 用完即收。 */
function downloadMarkdown(filename: string, markdown: string) {
  const blob = new Blob([markdown], { type: 'text/markdown;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  link.click();
  URL.revokeObjectURL(url);
}

type Badge = { text: string; warn?: boolean; title?: string };

/** 市场侧的状态：有没有更新、仓库版本要求、仓库缺依赖、签名可不可信。 */
function marketBadges(plugin: PluginInfo, index?: MarketIndex): Badge[] {
  const entry = index?.plugins.find(row => row.id === plugin.id);
  if (!entry) return [];
  const badges: Badge[] = [];
  if (entry.hasUpdate) badges.push({ text: `可升级 v${entry.version}`, title: `本机 v${entry.installedVersion ?? plugin.version}，仓库 v${entry.version}` });
  if (!entry.compatible) badges.push({ text: `需 Lumen ≥ ${entry.minLumen ?? '?'}`, warn: true, title: '宿主机版本低于仓库要求，装不上' });
  if ((entry.missingDependencies ?? []).length) badges.push({ text: '仓库里缺依赖', warn: true, title: (entry.missingDependencies ?? []).join('；') });
  if (entry.trust === 'retired') badges.push({ text: '旧密钥', title: '旧密钥签名：能装，但建议用新密钥重签后重新索引' });
  else if (entry.trust === 'untrusted') badges.push({ text: '未信任', warn: true, title: '签名不在信任列表里，装不上' });
  else if (entry.signed === false) badges.push({ text: '未签名', warn: true, title: '仓库里的这份没有 ed25519 签名' });
  else if (index?.signature?.enforced && !index.signature.verified) badges.push({ text: '签名不可信', warn: true, title: index.signature.detail ?? '签名没通过信任列表' });
  return badges;
}

export function PluginsPage(): JSX.Element {
  const { data, setData, error, retry } = useSettingsResource(api.plugins);
  const action = useSettingsAction();
  const removal = useSettingsAction();
  const [query, setQuery] = useState('');
  const [selectedId, setSelectedId] = useState('');
  const [removing, setRemoving] = useState<PluginInfo>();
  const [market, setMarket] = useState<MarketIndex>();
  /** 每张能力授权视图按插件 id 存：列表端点一次给全，详情卡片直接用，不各自再请求一遍。 */
  const [grants, setGrants] = useState<Record<string, PluginGrants>>({});
  /** 依赖图跟着插件状态走：扫描 / 启停 / 卸载之后 +1，卡片据此重算。 */
  const [graphToken, setGraphToken] = useState(0);
  /** 运行时台账只活在宿主内存里：插件清单变动（扫描/启停/卸载）后重取，读不到就当没有记录。 */
  const [stats, setStats] = useState<PluginStats[]>([]);
  const [statsLoading, setStatsLoading] = useState(false);
  /** 报告里的 Lumen 版本：`/meta` 拿不到就省略那一行，不编造。 */
  const [lumenVersion, setLumenVersion] = useState<string>();
  /** 全部报告按钮与 3 秒反馈：与详情里的单插件报告同一套节奏。 */
  const [allReportBusy, setAllReportBusy] = useState(false);
  const [allReportNotice, setAllReportNotice] = useState('');
  const allReportTimer = useRef<number>();
  /** 按天台账（落库那份）：趋势问题，跟当前进程的累计值不是一回事。 */
  const [historyDays, setHistoryDays] = useState(14);
  const [history, setHistory] = useState<PluginStatsHistory | undefined>();
  const [historyLoading, setHistoryLoading] = useState(false);
  const filePicker = useRef<HTMLInputElement>(null);

  // 选中项跟着数据走：优先 URL 的 ?plugin=（审计页的跳转靠它），
  // 被卸载/扫描换了 id 之后自动落到第一个，别留空详情。
  useEffect(() => {
    if (!data?.length) { setSelectedId(''); return; }
    const requested = new URLSearchParams(location.search).get('plugin')?.trim() ?? '';
    setSelectedId(current => {
      if (requested && data.some(plugin => plugin.id === requested)) return requested;
      return data.some(plugin => plugin.id === current) ? current : data[0].id;
    });
  }, [data]);

  // 授权视图跟着插件清单走：扫描 / 启停 / 授权之后都会重取（读不到就当没有闸门信息）。
  useEffect(() => {
    let alive = true;
    api.pluginGrants()
      .then(view => { if (alive) setGrants(Object.fromEntries(view.items.map(row => [row.id, row]))); })
      .catch(() => { if (alive) setGrants({}); });
    return () => { alive = false; };
  }, [data]);

  useEffect(() => {
    let alive = true;
    setStatsLoading(true);
    api.pluginStats()
      .then(view => { if (alive) setStats(view.plugins); })
      .catch(() => { if (alive) setStats([]); })
      .finally(() => { if (alive) setStatsLoading(false); });
    return () => { alive = false; };
  }, [data]);

  // 提示只活 3 秒：卸载时把计时器收掉，免得留一个悬着的 setState。
  useEffect(() => () => { if (allReportTimer.current) window.clearTimeout(allReportTimer.current); }, []);

  // 版本只用于报告抬头：读不到就静默省略，不挡页面、不弹错。
  useEffect(() => {
    let alive = true;
    api.meta()
      .then(meta => { if (alive) setLumenVersion(meta.version); })
      .catch(() => { if (alive) setLumenVersion(undefined); });
    return () => { alive = false; };
  }, []);

  // 按天台账跟着「选中的插件 + 窗口 + 清单变动」走：换插件就换那份趋势，读不到就当没落过库。
  useEffect(() => {
    if (!selectedId) { setHistory(undefined); return; }
    let alive = true;
    setHistoryLoading(true);
    api.pluginStatsHistory(historyDays, selectedId)
      .then(view => { if (alive) setHistory(view); })
      .catch(() => { if (alive) setHistory(undefined); })
      .finally(() => { if (alive) setHistoryLoading(false); });
    return () => { alive = false; };
  }, [selectedId, historyDays, graphToken]);

  // 市场徽标是锦上添花：读不到索引就当作没有仓库，不弹错、不挡页面。
  useEffect(() => {
    const repo = readMarketRepo();
    if (!repo) return;
    let alive = true;
    api.marketIndex(repo).then(value => { if (alive) setMarket(value); }).catch(() => { if (alive) setMarket(undefined); });
    return () => { alive = false; };
  }, []);

  const plugins = data ?? [];
  const versions: Record<string, string> = Object.fromEntries(plugins.map(plugin => [plugin.id, plugin.version]));
  const needle = query.trim().toLowerCase();
  const visible = needle
    ? plugins.filter(plugin => `${plugin.name} ${plugin.id} ${plugin.description ?? ''}`.toLowerCase().includes(needle))
    : plugins;
  const loaded = plugins.filter(plugin => plugin.status === 'loaded').length;
  const toolCount = plugins.reduce((sum, plugin) => sum + plugin.tools.length, 0);
  const selected = plugins.find(plugin => plugin.id === selectedId) ?? plugins[0];

  /** 列表里的 hooks / hookDetails 是列表端点补的字段；启停/扫描的返回没有，合并时保住原来那份。 */
  const mergeHooks = (next: PluginInfo, items: PluginInfo[] | undefined) => {
    const previous = items?.find(row => row.id === next.id);
    return { ...next, hooks: next.hooks ?? previous?.hooks ?? [], hookDetails: next.hookDetails ?? previous?.hookDetails };
  };

  const refresh = (kind: 'scan' | 'reload') => void action.run(async () => {
    const rows = await (kind === 'scan' ? api.scanPlugins() : api.reloadPlugins());
    setData(items => rows.map(row => mergeHooks(row, items)));
    setGraphToken(token => token + 1);
    return kind === 'scan' ? `扫描完成 · ${rows.length} 个插件` : `重载完成 · ${rows.length} 个插件`;
  });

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

  /** 全部插件总览：一次拼完，不需要逐插件请求配置 / 日志。 */
  const exportAllReports = async () => {
    if (allReportBusy) return;
    setAllReportBusy(true);
    const flash = (text: string) => {
      setAllReportNotice(text);
      if (allReportTimer.current) window.clearTimeout(allReportTimer.current);
      allReportTimer.current = window.setTimeout(() => setAllReportNotice(''), 3000);
    };
    try {
      downloadMarkdown(allPluginsReportFilename(), buildAllPluginsReport(plugins, new Date().toISOString(), lumenVersion));
      flash('已导出全部报告');
    } catch (cause) {
      flash(`导出失败：${errorMessage(cause)}`);
    } finally {
      setAllReportBusy(false);
    }
  };

  const importAll = async (file: File) => {
    const bundle = JSON.parse(await file.text()) as Parameters<typeof api.importPlugins>[0];
    const report = await api.importPlugins(bundle, false);
    retry();
    return report.applied.length || report.skipped.length
      ? `导入完成 · 应用 ${report.applied.length} 项，跳过 ${report.skipped.length} 项`
      : 'bundle 里没有可对齐的插件';
  };

  /** 授权/撤销：后端会就地重载该插件，所以直接用它返回的 plugin 覆盖列表里那一行。 */
  const setGrant = (plugin: PluginInfo, capability: string, grant: boolean) => void action.run(async () => {
    const result = await api.setPluginGrant(plugin.id, capability, grant);
    setData(items => (items ?? []).map(row => row.id === result.plugin.id ? mergeHooks(result.plugin, items) : row));
    setGrants(current => ({ ...current, [result.id]: result.grants }));
    setGraphToken(token => token + 1);
    const head = grant ? `已授权「${capability}」` : `已撤销「${capability}」`;
    return result.grants.pending.length
      ? `${head} · 仍待授权：${result.grants.pending.join('、')}`
      : `${head} · 「${result.plugin.name}」已加载`;
  });

  /** 清零只动运行时台账（宿主内存里的计数），不碰插件自己写的那份日志。 */
  const resetStats = (id: string) => void action.run(async () => {
    await api.resetPluginStats(id);
    setStats(rows => rows.filter(row => row.id !== id));
    const name = data?.find(row => row.id === id)?.name ?? id;
    return `已清零「${name}」的运行时台账（日志不受影响）`;
  });

  const toggle = (plugin: PluginInfo, enabled: boolean) => void action.run(async () => {
    const saved = await api.enablePlugin(plugin.id, enabled);
    setData(items => (items ?? []).map(row => row.id === saved.id ? mergeHooks(saved, items) : row));
    setGraphToken(token => token + 1);
    return enabled ? `已启用「${plugin.name}」` : `已停用「${plugin.name}」`;
  });

  return <div className="section-page plugins-page"><div className="page-inner plugins-shell">
    <header className="page-intro">
      <div>
        <span className="hero-kicker"><Puzzle size={13}/> 插件</span>
        <h1>插件</h1>
        <p>{plugins.length} 个插件 · {loaded} 已加载 · {toolCount} 个工具。能力靠清单声明、宿主按白名单放行，这一页把它们摊开看。</p>
      </div>
      <div className="plugins-intro-actions">
        {allReportNotice && <span className="plugins-report-notice" role="status" aria-live="polite">{allReportNotice}</span>}
        <button type="button" className="plugins-button" disabled={action.busy} onClick={() => refresh('scan')}><FolderSearch size={15}/> 扫描目录</button>
        <button type="button" className="plugins-button" disabled={action.busy} onClick={() => refresh('reload')}><RefreshCw size={15}/> 重载</button>
        <button type="button" className="plugins-button" disabled={action.busy} onClick={() => void action.run(exportAll)}><Download size={15}/> 导出状态</button>
        <button type="button" className="plugins-button" disabled={action.busy || allReportBusy}
          title="导出全部插件的 Markdown 状态总览（配置里的密钥会脱敏）"
          onClick={() => void exportAllReports()}><Download size={15}/> 导出全部</button>
        <button type="button" className="plugins-button" disabled={action.busy} onClick={() => filePicker.current?.click()}><Upload size={15}/> 导入状态</button>
        <input ref={filePicker} type="file" accept="application/json,.json" hidden onChange={event => {
          const file = event.target.files?.[0];
          event.target.value = '';
          if (file) void action.run(() => importAll(file));
        }}/>
      </div>
    </header>

    {/* 待确认动作：页面发的可写动作挂在宿主这里，确认/撤回只属于这一页。 */}
    <PendingActions names={Object.fromEntries(plugins.map(plugin => [plugin.id, plugin.name]))}/>

    {action.notice && <div className={`plugins-banner${action.notice.error ? ' is-error' : ' is-ok'}`} role={action.notice.error ? 'alert' : 'status'}>
      {action.notice.error && <ShieldAlert size={15}/>}<span>{action.notice.text}</span>
    </div>}
    {error && <div className="plugins-banner is-error" role="alert"><ShieldAlert size={15}/><span>{error}</span>
      <button type="button" className="plugins-button" onClick={retry}>重试</button></div>}

    <PluginConflictsPanel onChanged={retry}/>

    <div className="plugins-layout">
      <aside className="plugins-rail" aria-label="插件清单">
        <label className="plugins-search">
          <Search size={15} aria-hidden="true"/>
          <input type="search" value={query} placeholder="搜索插件名 / id / 描述" aria-label="搜索插件"
            onChange={event => setQuery(event.target.value)}/>
        </label>
        <ul className="plugins-list">
          {visible.map(plugin => {
            const deps = missingDependencies(plugin, versions);
            const badges = [...(deps.length ? [{ text: '缺依赖', warn: true, title: deps.join('；') }] : []), ...marketBadges(plugin, market)];
            return <li key={plugin.id}>
              <button type="button" className={`plugins-item${plugin.id === selected?.id ? ' is-active' : ''}`}
                aria-current={plugin.id === selected?.id ? 'true' : undefined} onClick={() => setSelectedId(plugin.id)}>
                <span className="plugins-item-head">
                  <i className="plugins-dot" data-status={plugin.status} aria-hidden="true"/>
                  <b>{plugin.name}</b>
                  <code>{plugin.version}</code>
                </span>
                <span className="plugins-item-foot">
                  <span>{statusLabel(plugin.status)}</span>
                  <span>{plugin.tools.length} 个工具</span>
                  {(plugin.hooks?.length ?? 0) > 0 && <span>{plugin.hooks?.length} 个钩子</span>}
                </span>
                {badges.length > 0 && <span className="plugins-item-badges">
                  {badges.map(badge => <span key={badge.text} className={`plugins-badge${badge.warn ? ' is-warn' : ''}`} title={badge.title}>{badge.text}</span>)}
                </span>}
              </button>
            </li>;
          })}
        </ul>
        {plugins.length === 0 && !error && <p className="plugins-empty-line">还没有插件。把含 <code>plugin.toml</code> 的目录放进插件目录后点「扫描目录」，或在下面的市场里装一个。</p>}
        {plugins.length > 0 && visible.length === 0 && <p className="plugins-empty-line">没有匹配「{query.trim()}」的插件。</p>}
      </aside>

      <div className="plugins-main">
        {!data && !error && <div className="plugins-card plugins-skeleton" aria-busy="true" aria-label="正在加载插件"><span/><span/><span/></div>}
        {selected && <>
          <PluginDetail key={selected.id} plugin={selected} plugins={plugins} versions={versions}
            stats={stats.find(row => row.id === selected.id)} lumenVersion={lumenVersion} busy={action.busy}
            grants={grants[selected.id]} onGrant={(capability, grant) => setGrant(selected, capability, grant)}
            onToggle={enabled => toggle(selected, enabled)} onRemove={() => { removal.clear(); setRemoving(selected); }}/>
          <PermissionAudit plugins={plugins} selectedId={selected.id}/>
        </>}
        <RuntimeLedger stats={stats} loading={statsLoading} onReset={resetStats}/>
        {selected && <StatsHistory rows={history?.rows ?? []} days={history?.days ?? historyDays}
          loading={historyLoading} pluginName={selected.name} onDaysChange={setHistoryDays}/>}
      </div>
    </div>

    <DependencyGraph selectedId={selected?.id ?? ''} onSelect={setSelectedId} refreshToken={graphToken}/>

    <section className="plugins-card plugins-market" aria-labelledby="plugins-market-title">
      <header className="plugins-card-head">
        <div>
          <h2 id="plugins-market-title">插件市场</h2>
          <p>从仓库的 <code>index.json</code> 装插件：先看签名是否可信、依赖能不能排上序，再决定装不装。</p>
        </div>
      </header>
      <MarketPanel onInstalled={retry}/>
      <TrustedKeysPanel/>
    </section>

    {removing && <DeleteConfirmation title="卸载插件"
      description={`卸载「${removing.name}」？该插件提供的工具与页面会立刻从工作台消失。`} action={removal}
      onClose={() => setRemoving(undefined)}
      onConfirm={async () => {
        await api.deletePlugin(removing.id);
        setData(items => items?.filter(row => row.id !== removing.id));
        setGraphToken(token => token + 1);
        return `已卸载「${removing.name}」`;
      }}/>}
  </div></div>;
}

/** 右侧详情：概览 + 工具 + 钩子 + 页面 + 配置（含历史版本）+ 依赖。 */
function PluginDetail({ plugin, plugins, versions, busy, grants, stats, lumenVersion, onGrant, onToggle, onRemove }: {
  plugin: PluginInfo;
  plugins: PluginInfo[];
  versions: Record<string, string>;
  busy: boolean;
  grants?: PluginGrants;
  /** 当前进程的运行时台账：报告里原样抄一份。 */
  stats?: PluginStats;
  /** `/meta` 里的宿主版本：拿不到就省略报告里那一行。 */
  lumenVersion?: string;
  onGrant: (capability: string, grant: boolean) => void;
  onToggle: (enabled: boolean) => void;
  onRemove: () => void;
}) {
  const [pages, setPages] = useState<PluginPageInfo[]>([]);
  const [openPage, setOpenPage] = useState<PluginPageInfo>();
  const [lint, setLint] = useState<PluginLintReport>();
  const [lintError, setLintError] = useState('');
  const [trialPoint, setTrialPoint] = useState('');
  const [trial, setTrial] = useState<PluginHookTryResult>();
  const [trialError, setTrialError] = useState('');
  /** 导出报告的瞬时反馈：成功只留 3 秒，别一直占着详情头。 */
  const [reportBusy, setReportBusy] = useState(false);
  const [reportNotice, setReportNotice] = useState('');
  const reportTimer = useRef<number>();
  // 试跑载荷：默认 / 手填 JSON / 当前会话里的真实调用（三选一，面板自己管状态）。
  const payload = useHookPayload();

  // 页面入口不必等用户展开任何东西：一进来就把声明的页面取回来，标题按钮直接可点。
  // 但 blocked / error 的插件宿主根本不会服务页面（回 409），这时不去请求——
  // 否则浏览器会在控制台留一条 failed to load resource，看起来像页面出错。
  useEffect(() => {
    let alive = true;
    if (plugin.status !== 'loaded') {
      setPages([]);
      return () => { alive = false; };
    }
    api.pluginPages(plugin.id).then(view => { if (alive) setPages(view.pages); }).catch(() => { if (alive) setPages([]); });
    return () => { alive = false; };
  }, [plugin.id, plugin.status]);

  const hookRows = hookDetailsOf(plugin);
  const deps = manifestDependencies(plugin.manifest);

  // 体检只读服务端目录：不改插件状态，结果留在详情里逐个看。
  const runLint = async () => {
    setLintError('');
    try { setLint(await api.validatePlugin(plugin.path)); }
    catch (cause) { setLintError(errorMessage(cause)); }
  };

  const tryHook = async (point: string) => {
    if (trialPoint || payload.invalid) return;
    setTrialPoint(point); setTrialError('');
    try { setTrial(await api.tryPluginHook(plugin.id, point, payload.sample(point))); }
    catch (cause) { setTrial(undefined); setTrialError(errorMessage(cause)); }
    finally { setTrialPoint(''); }
  };

  // 提示只活 3 秒：卸载时把计时器收掉，免得留一个悬着的 setState。
  useEffect(() => () => { if (reportTimer.current) window.clearTimeout(reportTimer.current); }, []);

  /** 导出报告：配置 / 日志 / 页面按需现取，其余用页面已有的视图拼。 */
  const exportReport = async () => {
    if (reportBusy) return;
    setReportBusy(true);
    const flash = (text: string) => {
      setReportNotice(text);
      if (reportTimer.current) window.clearTimeout(reportTimer.current);
      reportTimer.current = window.setTimeout(() => setReportNotice(''), 3000);
    };
    try {
      const [config, logList, pageView] = await Promise.all([
        api.pluginConfig(plugin.id).catch(() => undefined),
        api.pluginLogs(plugin.id, REPORT_LOG_LIMIT).catch(() => undefined),
        // blocked / error 的插件宿主不服务页面（409），这时退回清单里声明的 [[pages]]。
        plugin.status === 'loaded'
          ? api.pluginPages(plugin.id).catch(() => undefined)
          : Promise.resolve(undefined),
      ]);
      const markdown = buildPluginReport({
        plugin, plugins, config, logs: logList,
        pages: pageView?.pages ?? pages,
        grants, stats, lumenVersion,
      });
      downloadMarkdown(pluginReportFilename(plugin.id), markdown);
      flash('已导出报告');
    } catch (cause) {
      flash(`导出失败：${errorMessage(cause)}`);
    } finally {
      setReportBusy(false);
    }
  };

  return <article className="plugins-card plugins-detail" aria-label={`${plugin.name} 详情`}>
    <header className="plugins-detail-head">
      <div className="plugins-detail-title">
        <h2>{plugin.name} <code>{plugin.version}</code></h2>
        <p>{plugin.description ?? '这个插件没有写描述。'}</p>
      </div>
      <div className="plugins-detail-actions">
        {reportNotice && <span className="plugins-report-notice" role="status" aria-live="polite">{reportNotice}</span>}
        <label className="plugins-switch">
          <input type="checkbox" checked={plugin.enabled} disabled={busy} onChange={event => onToggle(event.target.checked)} aria-label={`启用 ${plugin.name}`}/>
          {plugin.enabled ? '已启用' : '已停用'}
        </label>
        <button type="button" className="button secondary" disabled={busy || reportBusy}
          title="导出 Markdown 状态报告（配置里的密钥会脱敏）" aria-label={`导出 ${plugin.name} 的状态报告`}
          onClick={() => void exportReport()}><Download size={15}/> 导出报告</button>
        <button type="button" className="plugins-icon-button is-danger" disabled={busy} aria-label={`卸载 ${plugin.name}`} title="卸载插件" onClick={onRemove}><Trash2 size={15}/></button>
      </div>
    </header>
    {plugin.lastError && <p className="error-label" role="alert">{plugin.lastError}</p>}

    {/* 最近一次崩溃：trap 与 panic 的处置不同——trap 是单次调用的问题，实例还能用；
        panic 会把实例停用。所以把「什么时候、哪一种、挂在哪」摆出来，别只留一行英文。 */}
    {plugin.lastCrash && <p className="plugins-crash" role="status">
      <strong>{plugin.lastCrash.kind === 'panic' ? '上次把宿主弄挂了' : '上次调用踩到 trap'}</strong>
      <span> · <code>{plugin.lastCrash.op}</code> · {new Date(plugin.lastCrash.at).toLocaleString()}</span>
      <code>{plugin.lastCrash.detail}</code>
      {plugin.lastCrash.argsPreview && <code className="plugins-crash-args">参数：{plugin.lastCrash.argsPreview}</code>}
      {plugin.lastCrash.stack?.length ? <details className="plugins-crash-stack"><summary>调用栈（{plugin.lastCrash.stack.length} 帧）</summary>
        <ol>{plugin.lastCrash.stack.map((frame, index) => <li key={index}><code>{frame}</code></li>)}</ol>
      </details> : null}
    </p>}

    {/* 加载警告：插件照样能用，但声明面和宿主真实能力对不上，装的人有权先知道。 */}
    {(plugin.warnings?.length ?? 0) > 0 && <section className="plugins-warnings" aria-label="加载警告">
      <h3>加载警告 {plugin.warnings!.length} 条</h3>
      <ul>{plugin.warnings!.map(warning => <li key={warning}>{warning}</li>)}</ul>
    </section>}

    <dl className="plugins-meta">
      <dt>ID</dt><dd><code>{plugin.id}</code></dd>
      <dt>状态</dt><dd><span className="plugins-status"><i className="plugins-dot" data-status={plugin.status}/>{statusLabel(plugin.status)}</span></dd>
      <dt>类型</dt><dd>{plugin.kind.toUpperCase()}</dd>
      <dt>作者</dt><dd>{plugin.author ?? '—'}</dd>
      <dt>路径</dt><dd><code>{plugin.path}</code></dd>
      <dt>安装时间</dt><dd><time dateTime={plugin.installedAt}>{formatTime(plugin.installedAt)}</time></dd>
      <dt>更新时间</dt><dd><time dateTime={plugin.updatedAt}>{formatTime(plugin.updatedAt)}</time></dd>
    </dl>

    <CapabilityGrants plugin={plugin} view={grants} busy={busy} onGrant={onGrant}/>

    <section className="plugins-block">
      <h3><Wrench size={14}/> 工具 <span className="plugins-count">{plugin.tools.length}</span></h3>
      {plugin.tools.length === 0
        ? <p className="plugins-hint">这个插件没有提供工具。</p>
        : <ul className="plugins-tools">{plugin.tools.map(tool => <li key={tool.name}>
            <code>{tool.name}</code>
            {tool.description && <p>{tool.description}</p>}
            <small>{tool.readOnly ? '只读' : '可写'}{tool.dangerous ? ' · 敏感操作' : ''}</small>
          </li>)}</ul>}
    </section>

    <section className="plugins-block">
      <h3>钩子 <span className="plugins-count">{hookRows.length}</span></h3>
      {hookRows.length === 0 ? <p className="plugins-hint">没有声明钩子：插件只能通过自己的工具被调用。</p> : <>
        <HookPayloadPanel ctrl={payload} hooks={hookRows.map(hook => hook.name)} last={trial}/>
        <div className="plugins-hooks">{hookRows.map(hook => <span key={hook.name} className="plugins-hook">
          <span className={`plugins-hook-badge${hook.kind === 'gate' ? ' is-gate' : ' is-notify'}`}
            title={`${hook.name} · ${hookKindName(hook.kind)}：${hook.kind === 'gate' ? '它返回 deny 时这次工具调用就被拒绝' : '它的返回值被忽略，只做通知'}`}>{hookLine(hook)}</span>
          {hook.enforced && <span className="plugins-hook-enforced"
            title="受约束：宿主只把声明过的字段交给它（hook / sessionId 例外），没声明写权限的写回会被丢弃。裁剪不是沙箱——声明过的字段仍是完整内容。">受约束</span>}
          <button type="button" className="plugins-button is-tiny" disabled={Boolean(trialPoint) || payload.invalid}
            title={payload.invalid ? '载荷还没填对：先把手填 JSON 改对' : `试跑 ${hook.name}（载荷取「载荷」区里选的那一种）`} aria-label={`试跑钩子 ${hook.name}`}
            onClick={() => void tryHook(hook.name)}>{trialPoint === hook.name ? '试跑中…' : '试跑'}</button>
        </span>)}</div>
        <div className="plugins-hook-decls">{hookRows.map(hook => <div key={hook.name} className="plugins-hook-decl">
          <p className="plugins-hook-desc">{hook.description ?? '这个钩子没有写 description：它干什么只能靠钩子点和插件源码判断。'}</p>
          <p className="plugins-hook-fields">
            <small>{hookDetailLine(hook)}</small>
            {hook.reads.map(field => <span key={`r:${field}`} className="plugins-hook-chip" title="能在 payload 里读到的字段">读 {hookFieldName(field)}</span>)}
            {hook.writes.map(field => <span key={`w:${field}`} className="plugins-hook-chip is-write" title="能改写宿主状态的字段">写 {hookFieldName(field)}</span>)}
            {hook.writes.length === 0 && <span className="plugins-hook-chip is-none" title="这个钩子的返回值被忽略">改不了任何东西</span>}
          </p>
        </div>)}</div>
        <p className="plugins-hint">
          「拦截 / 通知」按钩子点推导（只有 <code>tool.before</code> 能拒绝调用），插件自己写的 <code>kind</code> 只用来对账。
          试跑只执行插件的钩子：不执行真实工具，也不写审计；载荷可以手填，也可以取自当前会话里的一次真实调用。
        </p>
        {trial && <div className="plugins-trial" role="status" aria-live="polite">
          <span className={`plugins-badge${trial.allowed ? '' : ' is-warn'}`}>{trial.allowed ? 'allow' : 'deny'}</span>
          <span>{hookLabel(trial.point)} · {trial.latencyMs} ms{trial.reason ? ` · ${trial.reason}` : ''}</span>
          <span className="plugins-trial-source">载荷来源：{PAYLOAD_SOURCE_LABEL[trial.source] ?? trial.source}{trial.payloadNote ? `（${trial.payloadNote}）` : ''}</span>
          {trial.payloadPreview && <details className="plugins-payload-inline">
            <summary>载荷预览（已脱敏）</summary>
            <pre className="plugins-payload-preview">{trial.payloadPreview}</pre>
          </details>}
          {trial.error && <p className="error-label">{trial.error}</p>}
        </div>}
        {trialError && <p className="error-label" role="alert">{trialError}</p>}
      </>}
      {/* 声明面之外再给一份运行时证据：试跑是「我让它跑」，这里是「它真被跑过」。 */}
      <HookCallLog pluginId={plugin.id}/>
    </section>

    <section className="plugins-block">
      <h3><Eye size={14}/> 插件页面 <span className="plugins-count">{pages.length}</span></h3>
      {pages.length === 0 ? <p className="plugins-hint">没有声明页面。清单里加 <code>[[pages]]</code> 就能给插件一块自己的界面。</p> : <>
        <ul className="plugins-pages">{pages.map(page => <li key={page.name}>
          <div><b>{page.title}</b><small><code>{page.name}</code> · {page.entry} · sandbox iframe</small></div>
          <button type="button" className="plugins-button" aria-label={`预览插件页面 ${page.name}`} onClick={() => setOpenPage(page)}><Eye size={14}/> 预览</button>
        </li>)}</ul>
        <p className="plugins-hint">页面跑在 <code>sandbox="allow-scripts"</code> 的 iframe 里：没有宿主 DOM / Cookie / 接口，要数据只能走只读的 postMessage 桥。</p>
      </>}
    </section>

    <section className="plugins-block">
      <h3>配置与历史版本</h3>
      <p className="plugins-hint">表单由清单里的 <code>[[config]]</code> 生成；每次保存都会留一版快照，可以逐版对比与恢复。</p>
      <PluginConfigPanel pluginId={plugin.id} name={plugin.name}/>
    </section>

    <section className="plugins-block">
      <h3>依赖 <span className="plugins-count">{deps.length}</span></h3>
      {deps.length === 0 ? <p className="plugins-hint">没有声明依赖。</p> : <ul className="plugins-deps">{deps.map(([key, constraint]) => {
        const have = versions[key];
        const ok = satisfiesVersion(have, constraint);
        return <li key={key} className={ok ? undefined : 'is-missing'}>
          <code>{key} {constraint}</code>
          <span>{ok ? `✓ 已装 ${have}` : have ? `✗ 当前 ${have}，不满足约束` : '✗ 未安装'}</span>
        </li>;
      })}</ul>}
    </section>

    <section className="plugins-block">
      <h3>清单体检</h3>
      <div className="plugins-inline">
        <button type="button" className="plugins-button" onClick={() => void runLint()}>体检</button>
        {lint && <small className="plugins-hint">{lint.ok
          ? lint.issues.length ? `通过 · ${lint.issues.length} 项警告` : '通过'
          : `未通过 · ${lint.issues.filter(issue => issue.level === 'error').length} 个错误`}</small>}
      </div>
      {lintError && <p className="error-label" role="alert">{lintError}</p>}
      {lint && (lint.issues.length === 0
        ? <p className="plugins-hint">清单没问题。</p>
        : <ul className="plugins-lint">{lint.issues.map(issue => <li key={`${issue.field}:${issue.message}`} data-level={issue.level}>
            <code>{issue.field}</code>{issue.level === 'error' ? '✗' : '⚠'} {issue.message}
          </li>)}</ul>)}
    </section>

    <PluginLogs pluginId={plugin.id}/>
    {openPage && <PluginPage plugin={plugin} page={openPage.name} title={openPage.title} actions={openPage.actions} onClose={() => setOpenPage(undefined)}/>}
  </article>;
}
/** 待确认动作的轮询间隔：令牌寿命 120 秒，15 秒一次就够跟上「别处确认掉了」。 */
const PENDING_POLL_MS = 15_000;
/** 一条提示留多久：够看清，又不会一直占着版面。 */
const PENDING_NOTICE_MS = 6_000;

/**
 * 「待确认的动作」横幅：宿主侧的账本。
 *
 * 插件页面（sandbox iframe）发一个可写动作时，令牌挂在宿主这边；iframe 只知道「我在等结果」，
 * 看不到这条队列、也撤不回。所以这份列表、倒计时和「取消」按钮都长在宿主页面上：
 * 用户在别处也能看出「有东西卡着装不上」，并且当场作废，不用回去点页面里那条确认条。
 *
 * 两处刷新：一次 15 秒的轮询（页面隐藏时不发），以及某条倒计时走到 0 的那一刻（令牌会过期，
 * 列表得跟着变）。拉取失败一律安静——这条横幅是旁路，不该用错误打断用户手里的事。
 */
function PendingActions({ names }: { names: Record<string, string> }) {
  /** 列表和它的取样时刻一起存：倒计时要在前端每秒重算，不能每秒钟问一次后端。 */
  const [feed, setFeed] = useState<{ items: PendingPageAction[]; at: number }>();
  const [now, setNow] = useState(() => Date.now());
  const [cancelling, setCancelling] = useState('');
  const [notice, setNotice] = useState<{ text: string; error: boolean }>();
  /** 上一次看到的条数：用来分辨「刚被清空」，好补一句「已无待确认动作」。 */
  const seen = useRef(0);
  const inFlight = useRef(false);

  const load = useCallback(async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    try {
      const view = await api.pendingPageActions();
      setFeed({ items: view.items, at: Date.now() });
      setNow(Date.now());
      if (seen.current > 0 && view.items.length === 0) {
        setNotice(current => ({
          text: current?.text.startsWith('已取消') ? '已取消，这条确认号作废 · 已无待确认动作' : '已无待确认动作',
          error: false,
        }));
      }
      seen.current = view.items.length;
    } catch {
      // 静默：读不到就维持上一次的样子，倒计时照走。
    } finally {
      inFlight.current = false;
    }
  }, []);

  // 轮询：进来先拉一次，之后每 15 秒；页面隐藏就停，回到前台立刻对齐。
  useEffect(() => {
    void load();
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') void load();
    }, PENDING_POLL_MS);
    const onVisible = () => { if (document.visibilityState === 'visible') void load(); };
    document.addEventListener('visibilitychange', onVisible);
    return () => { window.clearInterval(timer); document.removeEventListener('visibilitychange', onVisible); };
  }, [load]);

  // 每秒重画倒计时；某条刚好走到 0（原本还有剩）就重新拉一次，把过期后的账本对齐。
  useEffect(() => {
    const timer = window.setInterval(() => {
      // 页面藏起来就不再倒计时：回来时上面那个 visibilitychange 会把列表和时钟一起对齐。
      if (document.visibilityState !== 'visible') return;
      const at = Date.now();
      setNow(at);
      if (feed?.items.some(item => item.remainingMs > 0 && at - feed.at >= item.remainingMs)) void load();
    }, 1_000);
    return () => window.clearInterval(timer);
  }, [feed, load]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(undefined), PENDING_NOTICE_MS);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const cancel = async (id: string) => {
    setCancelling(id);
    try {
      await api.cancelPageAction(id);
      setNotice({ text: '已取消，这条确认号作废', error: false });
    } catch (cause) {
      // 404/410 都说明这条号早没了：如实说，然后靠下面的刷新对齐列表。
      setNotice({ text: errorMessage(cause), error: true });
    } finally {
      setCancelling('');
    }
    await load();
  };

  const items = feed?.items ?? [];
  if (items.length === 0 && !notice) return null;
  const at = feed?.at ?? now;

  return <section className="plugins-pending" role="status" aria-live="polite" aria-label="待确认的插件页面动作">
    {items.length > 0 && <>
      <header className="plugins-pending-head">
        <h2><Clock3 size={14}/> 待确认的动作 <span className="plugins-count">{items.length}</span></h2>
        <p>插件页面发起的可写工具停在这里，还没有执行。确认或撤回都只能在宿主这一页做：iframe 自己既看不到这条队列，也撤不回。</p>
      </header>
      <ul className="plugins-pending-list">{items.map(item => {
        // 剩余时间按取样时刻往后推：每秒本地递减，归零后再由上面的 effect 去重拉。
        const left = Math.max(0, item.remainingMs - Math.max(0, now - at));
        const name = names[item.plugin] ?? item.plugin;
        return <li key={item.id} className={`plugins-pending-row${left === 0 ? ' is-expired' : ''}`}>
          <span className="plugins-pending-what">
            <b title={item.plugin}>{name}</b> · {item.page} · <code>{item.tool}</code>
          </span>
          <span className="plugins-pending-age" title={item.sessionId
            ? `令牌 ${item.id}，来自会话 ${item.sessionId}`
            : `令牌 ${item.id}，没有绑定会话`}>剩 {Math.ceil(left / 1000)} 秒</span>
          <button type="button" className="plugins-button is-tiny" disabled={cancelling === item.id}
            aria-label={`取消 ${item.plugin} 的 ${item.tool}`} onClick={() => void cancel(item.id)}>
            {cancelling === item.id ? '撤回中…' : '取消'}
          </button>
        </li>;
      })}</ul>
    </>}
    {notice && <p className={`plugins-pending-note${notice.error ? ' is-error' : ''}`} role={notice.error ? 'alert' : undefined}>
      {notice.error && <ShieldAlert size={14}/>}{notice.text}
    </p>}
  </section>;
}
