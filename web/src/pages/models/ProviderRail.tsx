/** 左侧（窄屏时顶部横滑）的提供商导航栏：只有选择，不承担提供商 CRUD。 */
import { Settings2 } from 'lucide-react';
import type { Provider } from '../../lib/types';
import { kindLabel } from './modelMeta';

export const ALL_PROVIDERS = 'all';

export function ProviderRail({ providers, selected, loading, onSelect, onOpenSettings }: {
  providers: Provider[];
  selected: string;
  loading: boolean;
  onSelect: (id: string) => void;
  onOpenSettings: () => void;
}): JSX.Element {
  const total = providers.reduce((sum, provider) => sum + provider.models.length, 0);
  return <aside className="models-rail" aria-label="模型提供商">
    <div className="models-rail-head">
      <h2>提供商</h2>
      <span className="models-rail-total">{providers.length} 个 · {total} 模型</span>
    </div>
    <div className="models-rail-list">
      <button type="button" className="models-rail-item" aria-pressed={selected === ALL_PROVIDERS} onClick={() => onSelect(ALL_PROVIDERS)}>
        <span className="models-rail-dot is-all" aria-hidden="true"/>
        <span className="models-rail-text"><strong>全部模型</strong><small>跨提供商浏览</small></span>
        <span className="models-rail-count">{total}</span>
      </button>
      {loading && providers.length === 0 && [0, 1, 2].map(index => <span key={index} className="models-skeleton models-rail-skeleton"/>)}
      {providers.map(provider => <button key={provider.id} type="button" className="models-rail-item" aria-pressed={selected === provider.id} onClick={() => onSelect(provider.id)}>
        <span className={provider.enabled ? 'models-rail-dot' : 'models-rail-dot is-off'} aria-hidden="true" title={provider.enabled ? '已启用' : '已停用'}/>
        <span className="models-rail-text">
          <strong title={provider.name}>{provider.name}</strong>
          <small>{kindLabel(provider.kind)} · {provider.enabled ? '已启用' : '已停用'}</small>
        </span>
        <span className="models-rail-count">{provider.models.length}</span>
      </button>)}
      {!loading && providers.length === 0 && <p className="models-rail-hint">尚未配置提供商。</p>}
    </div>
    <div className="models-rail-foot">
      <p>新增 / 编辑提供商请到「设置 → 模型与服务」。</p>
      <button type="button" className="models-button" onClick={onOpenSettings}><Settings2 size={14}/> 前往设置</button>
    </div>
  </aside>;
}
