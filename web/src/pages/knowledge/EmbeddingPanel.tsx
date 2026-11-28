import { Cpu, Info, Save, ShieldCheck } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { api } from '../../lib/api';
import type { AppSettings, KnowledgeSettings, Provider } from '../../lib/types';

const fallback: KnowledgeSettings = {
  enabled: true, embedProviderId: null, embedModelId: null, embedDims: 768, remoteEmbed: false,
  chunkChars: 600, chunkOverlap: 80, maxDocumentBytes: 33554432, retentionDays: 30, autoLinkMemory: true,
};

const modelHints: Record<string, { id: string; dims: number }[]> = {
  open_ai: [{ id: 'text-embedding-3-small', dims: 1536 }, { id: 'text-embedding-3-large', dims: 3072 }],
  anthropic: [],
  gemini: [{ id: 'text-embedding-004', dims: 768 }, { id: 'gemini-embedding-001', dims: 3072 }],
  mock: [],
};

export function EmbeddingPanel({ settings, onChange, notify }: {
  settings?: AppSettings;
  onChange: (next: AppSettings) => void;
  notify: (message: string, error?: boolean) => void;
}) {
  const [providers, setProviders] = useState<Provider[]>([]);
  const [draft, setDraft] = useState<KnowledgeSettings>(() => settings?.knowledge ?? fallback);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => { if (settings?.knowledge) setDraft(settings.knowledge); }, [settings?.knowledge]);
  useEffect(() => { api.providers().then(setProviders, () => setProviders([])); }, []);

  const remote = providers.filter(provider => provider.kind !== 'mock' && provider.enabled);
  const provider = remote.find(item => item.id === draft.embedProviderId);
  const hints = useMemo(() => {
    const known = modelHints[provider?.kind ?? 'open_ai'] ?? [];
    const declared = (provider?.models ?? []).map(model => ({ id: model.id, dims: model.contextWindow > 0 ? 0 : 0 })).filter(item => !known.some(entry => entry.id === item.id));
    return [...known, ...declared.map(item => ({ id: item.id, dims: 0 }))];
  }, [provider]);

  const patch = (next: Partial<KnowledgeSettings>) => setDraft(current => ({ ...current, ...next }));
  const dirty = JSON.stringify(draft) !== JSON.stringify(settings?.knowledge ?? fallback);
  const save = useCallback(async () => {
    if (busy) return;
    setBusy(true); setError('');
    try {
      const next = await api.updateSettings({ knowledge: draft });
      onChange(next);
      notify('向量与索引设置已保存。');
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : '保存失败');
    } finally { setBusy(false); }
  }, [busy, draft, notify, onChange]);

  const remoteReady = draft.remoteEmbed && !!draft.embedProviderId && !!draft.embedModelId;

  return <section className="kb-panel kb-embed">
    <header className="kb-section-head">
      <div>
        <h2><Cpu size={16}/> 向量模型与索引</h2>
        <p>决定分片怎么切、向量怎么算。默认用离线 768 维字符 n-gram，不联网也能检索；要更准就接远程嵌入模型。</p>
      </div>
      <div className="kb-status-chip" data-ready={remoteReady}>
        {remoteReady ? <><ShieldCheck size={13}/> 远程嵌入已启用 · {draft.embedModelId} / {draft.embedDims} 维</> : <><Info size={13}/> 本地 n-gram · 768 维</>}
      </div>
    </header>

    <div className="kb-embed-body">
      <label className="kb-check kb-embed-toggle">
        <input type="checkbox" checked={draft.remoteEmbed} disabled={busy} onChange={event => patch({ remoteEmbed: event.target.checked })}/>
        <span>允许把文档与记忆正文发送到远程嵌入接口</span>
      </label>
      <p className="kb-hint">关闭时一切在本地完成：正文不出机器，代价是同义改写召回弱一些。开启后只发送分片文本，不发送文件名与路径。</p>

      <div className="kb-field-grid kb-embed-grid">
        <label className="kb-field">嵌入提供商
          <select value={draft.embedProviderId ?? ''} disabled={busy || !draft.remoteEmbed} onChange={event => {
            const id = event.target.value || null;
            const next = remote.find(item => item.id === id);
            const hint = next ? (modelHints[next.kind] ?? [])[0] : undefined;
            patch({ embedProviderId: id, embedModelId: hint?.id ?? null, embedDims: hint?.dims ?? draft.embedDims });
          }}>
            <option value="">（不选：只用本地）</option>
            {remote.map(item => <option key={item.id} value={item.id}>{item.name} · {item.kind}</option>)}
          </select>
        </label>
        <label className="kb-field">嵌入模型
          <input list="kb-embed-models" value={draft.embedModelId ?? ''} disabled={busy || !draft.remoteEmbed} placeholder="text-embedding-3-small"
            onChange={event => {
              const id = event.target.value || null;
              const hint = hints.find(entry => entry.id === id && entry.dims > 0);
              patch({ embedModelId: id, ...(hint ? { embedDims: hint.dims } : {}) });
            }}/>
          <datalist id="kb-embed-models">{hints.map(item => <option key={item.id} value={item.id}>{item.dims ? `${item.dims} 维` : '自定义'}</option>)}</datalist>
        </label>
        <label className="kb-field">向量维度
          <input type="number" min={64} max={8192} step={1} value={draft.embedDims} disabled={busy}
            onChange={event => patch({ embedDims: Math.max(64, Math.min(8192, Number(event.target.value) || 768)) })}/>
        </label>
        <label className="kb-field">分片目标字数
          <input type="number" min={120} max={4000} step={20} value={draft.chunkChars} disabled={busy}
            onChange={event => patch({ chunkChars: Math.max(120, Math.min(4000, Number(event.target.value) || 600)) })}/>
        </label>
        <label className="kb-field">分片重叠字数
          <input type="number" min={0} max={600} step={10} value={draft.chunkOverlap} disabled={busy}
            onChange={event => patch({ chunkOverlap: Math.max(0, Math.min(600, Number(event.target.value) || 0)) })}/>
        </label>
        <label className="kb-field">记忆保留天数
          <input type="number" min={0} max={3650} step={1} value={draft.retentionDays} disabled={busy}
            onChange={event => patch({ retentionDays: Math.max(0, Math.min(3650, Number(event.target.value) || 0)) })}/>
        </label>
      </div>

      <div className="kb-embed-foot">
        <label className="kb-check"><input type="checkbox" checked={draft.autoLinkMemory} disabled={busy} onChange={event => patch({ autoLinkMemory: event.target.checked })}/> 自动建立记忆关联</label>
        <span className="kb-muted">改维度会只影响新写入的向量；旧向量保留原维度，检索时按空间分开比较。</span>
        <button type="button" className="kb-button kb-primary" disabled={busy || !dirty} onClick={() => void save()}><Save size={15}/>{busy ? '正在保存…' : dirty ? '保存设置' : '已保存'}</button>
      </div>
      {error && <p className="kb-error" role="alert">{error}</p>}
    </div>
  </section>;
}