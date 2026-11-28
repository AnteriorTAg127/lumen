/** 模型页共用的小工具：中文文案、单位换算、能力标签与「发现结果 → ModelSpec」转换。 */
import { ApiError } from '../../lib/api';
import { number } from '../../lib/format';
import type { DiscoveredModel, ModelModality, ModelSpec } from '../../lib/types';

/** 模态的展示顺序：对话永远在最前。 */
export const MODALITIES: readonly ModelModality[] = ['chat', 'embedding', 'image', 'audio', 'music', 'video', 'decision', 'rerank'];

/** 后端新增模态时按原样显示，避免界面报错。 */
const modalityLabels: Record<string, string> = {
  chat: '对话', embedding: '向量', image: '图像', audio: '语音',
  music: '音乐', video: '视频', decision: '决策', rerank: '重排',
};
export const modalityLabel = (modality: string): string => modalityLabels[modality] || modality;

const kindLabels: Record<string, string> = {
  open_ai: 'OpenAI 兼容', anthropic: 'Anthropic', gemini: 'Gemini', minimax: 'MiniMax', mock: '本地 Mock',
};
/** 未知协议（如实验性的 `jev`）原样显示。 */
export const kindLabel = (kind: string): string => kindLabels[kind] || kind;

/** 旧数据没有 modality 字段，按对话模型处理。 */
export const modalityOf = (spec: ModelSpec): ModelModality => spec.modality ?? 'chat';

/** 上下文窗口：千分位；>=1M 收敛成 `1M`。 */
export const formatContext = (tokens: number | null | undefined): string => {
  if (typeof tokens !== 'number' || !Number.isFinite(tokens) || tokens <= 0) return '—';
  if (tokens >= 1_000_000) return '1M';
  return number(tokens);
};

/**
 * 价格：`$x.xx / 1M in · $y.yy / 1M out`。
 * 注意 ModelSpec.priceIn 的单位是「美元 / 百万 token」（见 crates/lumen-core/src/models.rs），
 * 不是 micro-USD，所以不能套 formatUsdFromMicrousd。全 0 视为未定价。
 */
export const priceText = (spec: ModelSpec): string | null => {
  const input = Number.isFinite(spec.priceIn) ? spec.priceIn : 0;
  const output = Number.isFinite(spec.priceOut) ? spec.priceOut : 0;
  if (input <= 0 && output <= 0) return null;
  const usd = (value: number) => `$${(value > 0 ? value : 0).toFixed(2)}`;
  return `${usd(input)} / 1M in · ${usd(output)} / 1M out`;
};

const capabilityFields = [
  ['supportsTools', '工具'], ['supportsVision', '视觉'], ['supportsCache', '缓存'],
  ['reasoning', '推理'], ['streamUsage', '流式用量'],
] as const;

/** 只列出为 true 的能力。 */
export const capabilityLabels = (spec: ModelSpec): string[] => capabilityFields.filter(([field]) => spec[field]).map(([, label]) => label);

/** 仅对话模型可设为默认。 */
export const canBeDefault = (spec: ModelSpec): boolean => modalityOf(spec) === 'chat';

/** 拉取结果转成可落库的 ModelSpec：缺省值按页面约定补齐。 */
export const discoveredSpec = (model: DiscoveredModel): ModelSpec => {
  const modality = model.modality ?? 'chat';
  return {
    id: model.id,
    displayName: model.displayName.trim() || model.id,
    contextWindow: model.contextWindow ?? 32768,
    maxOutput: model.maxOutput ?? 8192,
    priceIn: 0, priceOut: 0, priceCacheRead: 0, priceCacheWrite: 0,
    supportsTools: modality === 'chat',
    supportsVision: false, supportsCache: false, reasoning: false, streamUsage: true,
    modality,
  };
};

/** 卡片/行的稳定 key：模型 id 里可能带 `/`，用不可见分隔符更安全。 */
export const entryKey = (providerId: string, modelId: string): string => `${providerId}\u0000${modelId}`;

/** 统一的错误文案（ApiError 优先，取 message）。 */
export const errorText = (error: unknown): string => {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error) return error.message;
  return String(error);
};
