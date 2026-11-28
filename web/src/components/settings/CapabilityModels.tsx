import { BrainCircuit, Image, Music4, Shapes, Sparkles, Video, Volume2, Waves } from 'lucide-react';
import { useMemo, useState } from 'react';
import { api } from '../../lib/api';
import type { AppSettings, CapabilitySettings, ModelBinding, ModelModality, ModelRow } from '../../lib/types';
import { SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from './common';

type Slot = { key: keyof CapabilitySettings; modality: ModelModality; label: string; hint: string; icon: typeof BrainCircuit };

const slots: Slot[] = [
  { key: 'decision', modality: 'decision', label: '决策模型', hint: '一次性判断：给状态和问题，返回是非 / 分类 / 评分。适合做任务分流、优先级判定。', icon: BrainCircuit },
  { key: 'image', modality: 'image', label: '图像模型', hint: '文生图、图生图、图像编辑。', icon: Image },
  { key: 'audio', modality: 'audio', label: '语音合成', hint: '给 audio_generate 用：把文字读成音频（TTS）。', icon: Volume2 },
  { key: 'music', modality: 'music', label: '音乐模型', hint: '按描述生成音乐或歌曲片段。', icon: Music4 },
  { key: 'video', modality: 'video', label: '视频模型', hint: '文生视频、首尾帧、镜头重绘。', icon: Video },
  { key: 'embedding', modality: 'embedding', label: '嵌入模型', hint: '文档与记忆向量化；知识库面板里的远程嵌入开关会同步这一项。', icon: Shapes },
  { key: 'rerank', modality: 'rerank', label: '重排模型', hint: '对召回结果做精排，通常比纯向量相似度更准。', icon: Waves },
];

const modalityLabels: Record<ModelModality, string> = {
  chat: '对话', embedding: '嵌入', image: '图像', audio: '语音', music: '音乐', video: '视频', decision: '决策', rerank: '重排',
};
const modalityOf = (row: ModelRow) => row.spec.modality ?? 'chat';

export function CapabilityModels() {
  const { data, setData, error, retry } = useSettingsResource(load);
  return <div className="settings-stack">
    {error ? <SettingsError error={error} retry={retry}/> : data
      ? <CapabilityForm initial={data.settings} models={data.models} onSaved={next => setData(current => current && { ...current, settings: next })}/>
      : <SettingsLoading label="正在加载能力模型"/>}
  </div>;
}

async function load() {
  const [settings, models] = await Promise.all([api.settings(), api.models()]);
  return { settings, models };
}

function CapabilityForm({ initial, models, onSaved }: { initial: AppSettings; models: ModelRow[]; onSaved: (next: AppSettings) => void }) {
  const [draft, setDraft] = useState<CapabilitySettings>(() => normalize(initial.capabilities));
  const [baseline, setBaseline] = useState<CapabilitySettings>(() => normalize(initial.capabilities));
  const action = useSettingsAction();
  const dirty = JSON.stringify(draft) !== JSON.stringify(baseline);

  const grouped = useMemo(() => {
    const map = new Map<ModelModality, ModelRow[]>();
    for (const row of models) {
      const key = modalityOf(row);
      map.set(key, [...(map.get(key) ?? []), row]);
    }
    return map;
  }, [models]);

  const jevModels = useMemo(() => models.filter(row => row.kind === 'jev'), [models]);

  const pick = (modality: ModelModality, value: string) => {
    const row = models.find(item => `${item.providerId}::${item.spec.id}` === value);
    const binding: ModelBinding | null = row ? { providerId: row.providerId, modelId: row.spec.id } : null;
    setDraft(current => ({ ...current, [slots.find(slot => slot.modality === modality)!.key]: binding }));
  };

  const save = () => action.run(async () => {
    const next = await api.updateSettings({ capabilities: draft });
    setDraft(normalize(next.capabilities));
    setBaseline(normalize(next.capabilities));
    onSaved(next);
    return `已保存 ${Object.values(draft).filter(Boolean).length} 个能力模型`;
  });

  const options = (modality: ModelModality) => {
    // 决策模型只认 Jev：别的模型绑上去也调不通，不如不列。
    if (modality === 'decision') return { candidates: jevModels, others: [] };
    const candidates = grouped.get(modality) ?? [];
    const others = models.filter(row => modalityOf(row) !== modality);
    return { candidates, others };
  };

  return <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void save(); }}>
    <h2><Sparkles size={16}/> 能力模型</h2>
    <p className="settings-hint">对话以外的活交给专门的模型：决策只回判断，图像/语音/音乐/视频各自生成，嵌入负责向量化，重排负责精排。留空表示不启用该能力。当前可选 {models.length} 个模型，其中非对话模型 {models.length - (grouped.get('chat')?.length ?? 0)} 个。</p>
    <fieldset className="settings-fields" disabled={action.busy}>
      {slots.map(({ key, modality, label, hint, icon: Icon }) => {
        const binding = draft[key];
        const selected = binding ? `${binding.providerId}::${binding.modelId}` : '';
        const { candidates, others } = options(modality);
        const matched = candidates.length > 0;
        const emptyHint = modality === 'decision'
          ? '还没有 Jev 提供商：先到「提供商」新建一个，类别选「Jev 决策 API」'
          : `没有标记为「${modalityLabels[modality]}」的模型`;
        return <div key={key} className="capability-row">
          <div className="capability-lead"><span className="capability-icon"><Icon size={15}/></span><div><strong>{label}</strong><small>{hint}</small></div></div>
          <label className="field capability-pick">
            <span>{matched ? `${modalityLabels[modality]}模型（${candidates.length}）` : emptyHint}</span>
            <select value={selected} onChange={event => pick(modality, event.target.value)}>
              <option value="">{matched || modality === 'decision' ? '不启用' : '不启用（可先用其它模型顶上）'}</option>
              {matched ? candidates.map(row => <option key={`${row.providerId}::${row.spec.id}`} value={`${row.providerId}::${row.spec.id}`}>{row.spec.displayName} · {row.providerName}{!row.enabled ? '（已停用）' : ''}</option>)
                : others.map(row => <option key={`${row.providerId}::${row.spec.id}`} value={`${row.providerId}::${row.spec.id}`}>{row.spec.displayName} · {row.providerName}（{modalityLabels[modalityOf(row)]}）</option>)}
            </select>
          </label>
        </div>;
      })}
      <div className="capability-foot">
        <span className="settings-hint">能力模型只影响各自的工具与后台任务，不参与对话回合的选路。知识库的远程嵌入仍以「向量模型与索引」面板为准，两者会互相同步。</span>
        <button type="submit" className="button primary" disabled={action.busy || !dirty}>{action.busy ? '正在保存…' : dirty ? '保存能力模型' : '已保存'}</button>
      </div>
    </fieldset>
    <SettingsNotice notice={action.notice}/>
  </form>;
}

function normalize(value?: CapabilitySettings): CapabilitySettings {
  return {
    decision: value?.decision ?? null, image: value?.image ?? null, audio: value?.audio ?? null,
    music: value?.music ?? null, video: value?.video ?? null,
    embedding: value?.embedding ?? null, rerank: value?.rerank ?? null,
  };
}