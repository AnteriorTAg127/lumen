/** 拉取远程模型列表的弹窗：搜索、全选/反选、已存在标记，确认后合并进提供商。 */
import { CircleAlert, Search, Sparkles } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { Modal } from '../../components/Modal';
import { api } from '../../lib/api';
import type { DiscoveredModel, ModelSpec, Provider } from '../../lib/types';
import { discoveredSpec, errorText, formatContext, modalityLabel } from './modelMeta';

export interface DiscoverSummary { added: number; skipped: number }

export function DiscoverDialog({ provider, onSaved, onClose }: {
  provider: Provider;
  onSaved: (provider: Provider, summary: DiscoverSummary) => void;
  onClose: () => void;
}): JSX.Element {
  const [models, setModels] = useState<DiscoveredModel[]>();
  const [error, setError] = useState('');
  const [reload, setReload] = useState(0);
  const [filter, setFilter] = useState('');
  const [picked, setPicked] = useState<string[]>([]);
  const [applying, setApplying] = useState(false);
  const [applyError, setApplyError] = useState('');
  const [applied, setApplied] = useState<DiscoverSummary>();

  useEffect(() => {
    let alive = true;
    setModels(undefined); setError(''); setPicked([]);
    void api.discoverProviderModels(provider.id)
      .then(result => { if (alive) setModels(result.models); })
      .catch((reason: unknown) => { if (alive) setError(errorText(reason)); });
    return () => { alive = false; };
  }, [provider.id, reload]);

  const existing = useMemo(() => new Set(provider.models.map(model => model.id)), [provider.models]);
  const needle = filter.trim().toLowerCase();
  const visible = useMemo(() => (models ?? []).filter(model => !needle || model.id.toLowerCase().includes(needle) || model.displayName.toLowerCase().includes(needle)), [models, needle]);
  const selectable = visible.filter(model => !existing.has(model.id));
  const selected = picked.filter(id => !existing.has(id));
  const allSelected = selectable.length > 0 && selectable.every(model => picked.includes(model.id));
  const duplicates = (models ?? []).filter(model => existing.has(model.id)).length;

  const toggle = (id: string) => setPicked(current => current.includes(id) ? current.filter(item => item !== id) : [...current, id]);
  const toggleAll = () => setPicked(current => allSelected
    ? current.filter(id => !selectable.some(model => model.id === id))
    : [...new Set([...current, ...selectable.map(model => model.id)])]);

  async function apply(): Promise<void> {
    if (!models || !selected.length || applying) return;
    const added: ModelSpec[] = models.filter(model => picked.includes(model.id) && !existing.has(model.id)).map(discoveredSpec);
    setApplying(true); setApplyError('');
    try {
      const saved = await api.updateProvider(provider.id, { ...provider, models: [...provider.models, ...added] });
      const summary = { added: added.length, skipped: duplicates };
      setApplied(summary);
      onSaved(saved, summary);
    } catch (reason) {
      setApplyError(errorText(reason));
    } finally {
      setApplying(false);
    }
  }

  const close = () => { if (!applying) onClose(); };
  return <Modal title={`拉取模型列表 · ${provider.name}`} onClose={close} className="models-dialog">
    {applied ? <div className="models-discover-done">
      <span className="models-empty-icon"><Sparkles size={20} aria-hidden="true"/></span>
      <h3>模型列表已更新</h3>
      <p>{applied.skipped
        ? `已添加 ${applied.added} 个模型，跳过 ${applied.skipped} 个提供商里已存在的 ID。`
        : `已添加 ${applied.added} 个模型。`}</p>
      <div className="models-dialog-actions"><button data-focus type="button" className="models-button is-primary" onClick={onClose}>完成</button></div>
    </div> : <>
      {error && <div className="models-banner is-error" role="alert">
        <CircleAlert size={15}/><span>{error}</span>
        <button type="button" className="models-button" onClick={() => setReload(value => value + 1)}>重试</button>
      </div>}
      {!models && !error && <div className="models-skeleton-list" aria-busy="true" aria-label="正在拉取模型列表">
        {[0, 1, 2, 3, 4].map(index => <span key={index} className="models-skeleton"/>)}
      </div>}
      {models && <>
        <div className="models-discover-tools">
          <label className="models-search">
            <Search size={15} aria-hidden="true"/>
            <input type="search" value={filter} placeholder="搜索模型 ID 或名称" aria-label="搜索远程模型" onChange={event => setFilter(event.target.value)}/>
          </label>
          <button type="button" className="models-button" disabled={!selectable.length} onClick={toggleAll}>{allSelected ? '取消全选' : '全选可添加'}</button>
          <span className="models-discover-count">共 {models.length} 个 · 已选 {selected.length}</span>
        </div>
        <div className="models-discover-list" role="group" aria-label="远程模型列表">
          {visible.map(model => {
            const exists = existing.has(model.id);
            const modality = model.modality ?? 'chat';
            return <label key={model.id} className={`models-discover-row${exists ? ' is-existing' : ''}`} data-modality={modality}>
              <input type="checkbox" disabled={exists} checked={exists || picked.includes(model.id)} onChange={() => toggle(model.id)}/>
              <span className="models-discover-main">
                <span className="models-discover-id">{model.id}</span>
                {model.displayName && model.displayName !== model.id && <small>{model.displayName}</small>}
              </span>
              <span className="models-chip" data-modality={modality}>{modalityLabel(modality)}</span>
              <span className="models-discover-meta">{model.contextWindow ? formatContext(model.contextWindow) : '上下文未知'}</span>
              {exists && <span className="models-discover-tag">已存在</span>}
            </label>;
          })}
          {!visible.length && <p className="models-discover-empty">没有匹配的模型</p>}
        </div>
        {applyError && <div className="models-banner is-error" role="alert"><CircleAlert size={15}/><span>{applyError}</span></div>}
        <div className="models-dialog-actions">
          <button type="button" className="models-button" disabled={applying} onClick={close}>取消</button>
          <button type="button" className="models-button is-primary" disabled={!selected.length || applying} onClick={() => void apply()}>
            {applying ? '正在添加…' : `添加 ${selected.length} 个到 ${provider.name}`}
          </button>
        </div>
      </>}
    </>}
  </Modal>;
}