/** 模型管理页：提供商导航 + 工具条 + 模型卡片/紧凑列表 + 拉取与移除弹窗。 */
import { Boxes, CircleAlert, LayoutGrid, List, RefreshCw, Search, Settings2, Sparkles, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { api } from '../../lib/api';
import type { AppSettings, ModelModality, ModelSpec, Provider } from '../../lib/types';
import { ConfirmDialog } from './ConfirmDialog';
import { DiscoverDialog, type DiscoverSummary } from './DiscoverDialog';
import { ModelCard, ModelListRow } from './ModelCard';
import { ALL_PROVIDERS, ProviderRail } from './ProviderRail';
import { MODALITIES, entryKey, errorText, modalityLabel, modalityOf } from './modelMeta';
import './models.css';

type ViewMode = 'grid' | 'list';
type ModalityFilter = 'all' | ModelModality;
interface Notice { text: string; error: boolean }
interface PendingRemoval { provider: Provider; spec: ModelSpec }

/** 跳到设置页（路由由 App 接管，这里只触发一次 popstate）。 */
const openSettings = () => {
  history.pushState({}, '', '/settings');
  dispatchEvent(new PopStateEvent('popstate'));
};

export function ModelsPage(): JSX.Element {
  const [providers, setProviders] = useState<Provider[]>();
  const [settings, setSettings] = useState<AppSettings>();
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [reload, setReload] = useState(0);
  const [selected, setSelected] = useState<string>(ALL_PROVIDERS);
  const [query, setQuery] = useState('');
  const [modality, setModality] = useState<ModalityFilter>('all');
  const [view, setView] = useState<ViewMode>('grid');
  const [busyKey, setBusyKey] = useState<string>();
  const [notice, setNotice] = useState<Notice>();
  const [pending, setPending] = useState<PendingRemoval>();
  const [removing, setRemoving] = useState(false);
  const [removeError, setRemoveError] = useState('');
  const [discoverFor, setDiscoverFor] = useState<string>();

  useEffect(() => {
    let alive = true;
    setLoading(true);
    void Promise.all([api.providers(), api.settings()])
      .then(([rows, config]) => { if (!alive) return; setProviders(rows); setSettings(config); setLoadError(''); })
      .catch((reason: unknown) => { if (alive) setLoadError(errorText(reason)); })
      .finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [reload]);

  useEffect(() => {
    if (providers && selected !== ALL_PROVIDERS && !providers.some(provider => provider.id === selected)) setSelected(ALL_PROVIDERS);
  }, [providers, selected]);

  const entries = useMemo(() => (providers ?? []).flatMap(provider => provider.models.map(spec => ({ provider, spec }))), [providers]);
  const current = providers?.find(provider => provider.id === selected);
  const discoverProvider = providers?.find(provider => provider.id === discoverFor);
  const needle = query.trim().toLowerCase();
  const providerEntries = useMemo(() => entries.filter(entry => selected === ALL_PROVIDERS || entry.provider.id === selected), [entries, selected]);
  const scoped = useMemo(() => providerEntries.filter(entry => !needle
    || entry.spec.id.toLowerCase().includes(needle)
    || entry.spec.displayName.toLowerCase().includes(needle)), [providerEntries, needle]);
  const counts = useMemo(() => {
    const map = new Map<ModelModality, number>();
    for (const entry of scoped) { const value = modalityOf(entry.spec); map.set(value, (map.get(value) ?? 0) + 1); }
    return map;
  }, [scoped]);
  const visible = modality === 'all' ? scoped : scoped.filter(entry => modalityOf(entry.spec) === modality);
  const totalModels = (providers ?? []).reduce((sum, provider) => sum + provider.models.length, 0);

  const replaceProvider = useCallback((next: Provider) => {
    setProviders(rows => rows?.some(row => row.id === next.id) ? rows.map(row => row.id === next.id ? next : row) : rows);
  }, []);

  async function makeDefault(provider: Provider, spec: ModelSpec): Promise<void> {
    const key = entryKey(provider.id, spec.id);
    if (busyKey) return;
    setBusyKey(key); setNotice(undefined);
    try {
      setSettings(await api.updateSettings({ defaultProviderId: provider.id, defaultModelId: spec.id }));
      setNotice({ text: `已将「${spec.displayName}」设为默认模型。`, error: false });
    } catch (reason) {
      setNotice({ text: errorText(reason), error: true });
    } finally {
      setBusyKey(undefined);
    }
  }

  async function confirmRemove(): Promise<void> {
    if (!pending || removing) return;
    setRemoving(true); setRemoveError('');
    const { provider, spec } = pending;
    try {
      replaceProvider(await api.updateProvider(provider.id, { ...provider, models: provider.models.filter(model => model.id !== spec.id) }));
      setPending(undefined);
      setNotice({ text: `已从「${provider.name}」移除「${spec.displayName}」。`, error: false });
    } catch (reason) {
      setRemoveError(errorText(reason));
    } finally {
      setRemoving(false);
    }
  }

  function discovered(saved: Provider, summary: DiscoverSummary): void {
    replaceProvider(saved);
    setNotice({
      text: summary.skipped
        ? `已添加 ${summary.added} 个模型，跳过 ${summary.skipped} 个已存在的 ID。`
        : `已添加 ${summary.added} 个模型。`,
      error: false,
    });
  }

  const isDefault = (provider: Provider, spec: ModelSpec) => settings?.defaultProviderId === provider.id && settings?.defaultModelId === spec.id;
  const actionProps = (provider: Provider, spec: ModelSpec) => {
    const key = entryKey(provider.id, spec.id);
    return {
      provider, spec, showProvider: selected === ALL_PROVIDERS, isDefault: isDefault(provider, spec), busy: busyKey === key,
      onSetDefault: () => void makeDefault(provider, spec),
      onRemove: () => { setRemoveError(''); setPending({ provider, spec }); },
    };
  };

  let emptyTitle = '还没有模型';
  let emptyText = '在左侧选择一个提供商，再点「拉取模型列表」从上游同步可用模型。';
  if (current && current.models.length === 0) {
    emptyTitle = `「${current.name}」还没有模型`;
    emptyText = '点「拉取模型列表」从上游同步可用模型，也可以到设置里手动添加。';
  } else if (needle) { emptyTitle = '没有匹配的模型'; emptyText = '换个关键词，或把模态切回「全部」试试。'; }
  else if (modality !== 'all') { emptyTitle = '该模态下没有模型'; emptyText = '把模态筛选切回「全部」看看。'; }

  return <div className="section-page models-page"><div className="page-inner models-shell">
    <header className="page-intro">
      <div>
        <span className="hero-kicker"><Boxes size={13}/> 模型</span>
        <h1>模型</h1>
        <p>查看各提供商可用的模型，管理默认对话模型与能力信息。共 {providers?.length ?? 0} 个提供商 · {totalModels} 个模型。</p>
      </div>
      <div className="models-intro-actions">
        <button type="button" className="models-button" disabled={loading} onClick={() => setReload(value => value + 1)}>
          <RefreshCw size={15} className={loading ? 'models-spin' : undefined}/> 刷新
        </button>
        <button type="button" className="models-button" onClick={openSettings}><Settings2 size={15}/> 提供商设置</button>
      </div>
    </header>

    {notice && <div className={`models-banner${notice.error ? ' is-error' : ' is-ok'}`} role={notice.error ? 'alert' : 'status'}>
      {notice.error ? <CircleAlert size={15} aria-hidden="true"/> : <Sparkles size={15} aria-hidden="true"/>}
      <span>{notice.text}</span>
      <button type="button" className="icon-button models-banner-close" aria-label="关闭提示" onClick={() => setNotice(undefined)}><X size={14}/></button>
    </div>}
    {loadError && <div className="models-banner is-error" role="alert">
      <CircleAlert size={16}/><span>加载失败：{loadError}</span>
      <button type="button" className="models-button" onClick={() => setReload(value => value + 1)}>重试</button>
    </div>}

    <div className="models-layout">
      <ProviderRail providers={providers ?? []} loading={loading} selected={selected} onSelect={setSelected} onOpenSettings={openSettings}/>
      <section className="models-main" aria-label="模型列表">
        <div className="models-toolbar">
          <label className="models-search">
            <Search size={15} aria-hidden="true"/>
            <input type="search" value={query} placeholder="搜索模型 ID 或名称" aria-label="搜索模型" onChange={event => setQuery(event.target.value)}/>
            {query && <button type="button" className="icon-button" aria-label="清除搜索" onClick={() => setQuery('')}><X size={13}/></button>}
          </label>
          <div className="models-toolbar-right">
            <div className="models-view-toggle" role="group" aria-label="视图切换">
              <button type="button" aria-pressed={view === 'grid'} title="卡片视图" onClick={() => setView('grid')}><LayoutGrid size={15}/><span>卡片</span></button>
              <button type="button" aria-pressed={view === 'list'} title="紧凑列表" onClick={() => setView('list')}><List size={15}/><span>列表</span></button>
            </div>
            <button type="button" className="models-button is-primary" disabled={!current || loading}
              title={current ? `从「${current.name}」拉取模型列表` : '请先在左侧选择一个提供商'}
              onClick={() => current && setDiscoverFor(current.id)}>
              <RefreshCw size={15}/> 拉取模型列表
            </button>
          </div>
        </div>

        <div className="models-chips" role="group" aria-label="模态筛选">
          <button type="button" data-modality="all" aria-pressed={modality === 'all'} onClick={() => setModality('all')}>全部 <span>{scoped.length}</span></button>
          {MODALITIES.map(value => <button key={value} type="button" data-modality={value} aria-pressed={modality === value} onClick={() => setModality(value)}>
            {modalityLabel(value)} <span>{counts.get(value) ?? 0}</span>
          </button>)}
        </div>

        {loading ? <div className="models-grid" aria-busy="true" aria-label="正在加载模型">
          {[0, 1, 2, 3, 4, 5].map(index => <div key={index} className="models-card models-card-skeleton">
            <span className="models-skeleton"/><span className="models-skeleton"/><span className="models-skeleton"/>
          </div>)}
        </div> : !providers?.length ? <div className="models-empty">
          <span className="models-empty-icon"><Boxes size={22} aria-hidden="true"/></span>
          <h2>尚未配置任何提供商</h2>
          <p>先到「设置 → 模型与服务」添加提供商与 API 密钥，再回来管理模型。</p>
          <button type="button" className="models-button is-primary" onClick={openSettings}><Settings2 size={15}/> 前往设置</button>
        </div> : !visible.length ? <div className="models-empty">
          <span className="models-empty-icon"><Search size={21} aria-hidden="true"/></span>
          <h2>{emptyTitle}</h2>
          <p>{emptyText}</p>
          {current && providerEntries.length === 0 && <button type="button" className="models-button is-primary" onClick={() => setDiscoverFor(current.id)}><RefreshCw size={15}/> 拉取模型列表</button>}
        </div> : view === 'grid' ? <div className="models-grid">
          {visible.map(entry => <ModelCard key={entryKey(entry.provider.id, entry.spec.id)} {...actionProps(entry.provider, entry.spec)}/>)}
        </div> : <div className="models-list">
          <div className="models-list-head" aria-hidden="true">
            <span>模型</span><span>模态</span><span>上下文</span><span>价格</span><span>能力</span><span>操作</span>
          </div>
          {visible.map(entry => <ModelListRow key={entryKey(entry.provider.id, entry.spec.id)} {...actionProps(entry.provider, entry.spec)}/>)}
        </div>}
      </section>
    </div>
    {pending && <ConfirmDialog
      title="移除模型"
      description={`从「${pending.provider.name}」移除「${pending.spec.displayName}」（${pending.spec.id}）？只会更新本地模型列表，不影响提供商本身。`}
      confirmLabel="确认移除"
      busy={removing} error={removeError}
      onCancel={() => { if (!removing) setPending(undefined); }}
      onConfirm={() => void confirmRemove()}
    />}
    {discoverProvider && <DiscoverDialog provider={discoverProvider} onSaved={discovered} onClose={() => setDiscoverFor(undefined)}/>}
  </div></div>;
}