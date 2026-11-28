/** 单个模型的两种呈现：卡片网格与紧凑列表；操作按钮都是真实 <button>。 */
import { Check, Star, Trash2 } from 'lucide-react';
import type { ModelSpec, Provider } from '../../lib/types';
import { canBeDefault, capabilityLabels, formatContext, modalityLabel, modalityOf, priceText } from './modelMeta';

export interface ModelEntryProps {
  provider: Provider;
  spec: ModelSpec;
  /** 「全部模型」视图下才显示归属提供商。 */
  showProvider: boolean;
  isDefault: boolean;
  busy: boolean;
  onSetDefault: () => void;
  onRemove: () => void;
}

function ModelActions({ spec, isDefault, busy, onSetDefault, onRemove }: Pick<ModelEntryProps, 'spec' | 'isDefault' | 'busy' | 'onSetDefault' | 'onRemove'>) {
  const defaultable = canBeDefault(spec);
  return <div className="models-actions">
    <button type="button" className="models-button" disabled={!defaultable || isDefault || busy} onClick={onSetDefault}
      title={defaultable ? (isDefault ? '该模型已是默认' : '设为默认对话模型') : '仅对话模型可设为默认'}>
      <Star size={14}/> {isDefault ? '当前默认' : '设为默认'}
    </button>
    <button type="button" className="models-button is-danger" disabled={busy} onClick={onRemove} aria-label={`移除模型 ${spec.displayName}`}>
      <Trash2 size={14}/> 移除
    </button>
  </div>;
}

export function ModelCard({ provider, spec, showProvider, isDefault, busy, onSetDefault, onRemove }: ModelEntryProps): JSX.Element {
  const modality = modalityOf(spec);
  const price = priceText(spec);
  const caps = capabilityLabels(spec);
  return <article className={`models-card${busy ? ' is-busy' : ''}`} data-modality={modality} aria-busy={busy || undefined}>
    <header className="models-card-head">
      <h3 title={spec.displayName}>{spec.displayName}</h3>
      <span className="models-chip" data-modality={modality}>{modalityLabel(modality)}</span>
      {isDefault && <span className="models-default"><Check size={12} aria-hidden="true"/> 默认</span>}
    </header>
    <code className="models-id" title={spec.id}>{spec.id}</code>
    {showProvider && <p className="models-provider">{provider.name}</p>}
    <dl className="models-meta">
      <div><dt>上下文</dt><dd>{formatContext(spec.contextWindow)}</dd></div>
      <div><dt>最大输出</dt><dd>{formatContext(spec.maxOutput)}</dd></div>
    </dl>
    <p className={`models-price${price ? '' : ' is-empty'}`}>{price ?? '未定价'}</p>
    <div className="models-caps">
      {caps.length ? caps.map(label => <span key={label} className="models-cap">{label}</span>) : <span className="models-caps-empty">无附加能力</span>}
    </div>
    <ModelActions spec={spec} isDefault={isDefault} busy={busy} onSetDefault={onSetDefault} onRemove={onRemove}/>
  </article>;
}

export function ModelListRow({ provider, spec, showProvider, isDefault, busy, onSetDefault, onRemove }: ModelEntryProps): JSX.Element {
  const modality = modalityOf(spec);
  const price = priceText(spec);
  const caps = capabilityLabels(spec);
  return <div className={`models-list-row${busy ? ' is-busy' : ''}`} data-modality={modality} aria-busy={busy || undefined}>
    <div className="models-row-name">
      <strong title={spec.displayName}>{spec.displayName}</strong>
      <code title={spec.id}>{spec.id}</code>
      {showProvider && <small>{provider.name}</small>}
    </div>
    <span className="models-chip" data-modality={modality}>{modalityLabel(modality)}</span>
    <span className="models-row-cell models-row-context">{formatContext(spec.contextWindow)}</span>
    <span className="models-row-cell models-row-price">{price ?? '未定价'}</span>
    <span className="models-row-caps">{caps.length ? caps.join(' · ') : '—'}</span>
    <div className="models-row-actions">
      <button type="button" className="models-button" disabled={!canBeDefault(spec) || isDefault || busy}
        title={canBeDefault(spec) ? (isDefault ? '该模型已是默认' : '设为默认对话模型') : '仅对话模型可设为默认'}
        onClick={onSetDefault}><Star size={14}/> {isDefault ? '默认' : '设为默认'}</button>
      <button type="button" className="models-button is-danger" disabled={busy} onClick={onRemove} aria-label={`移除模型 ${spec.displayName}`}><Trash2 size={14}/></button>
    </div>
  </div>;
}