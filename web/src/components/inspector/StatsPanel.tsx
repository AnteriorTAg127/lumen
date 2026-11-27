import { Activity, ChartNoAxesCombined, Gauge } from 'lucide-react';
import { useCallback, useState } from 'react';
import { api } from '../../lib/api';
import { money } from '../../lib/format';
import type { Usage } from '../../lib/types';
import { StatsSummary, TimelineChart } from '../../pages/StatsPage';
import { Notice, Skeleton, count, percentText, useResource } from './shared';

export function StatsPanel({ sessionId, usage, revision }: { sessionId?: string; usage?: Usage | null; revision: number }) {
  const [days, setDays] = useState<7 | 30>(7);
  const fetchStats = useCallback(() => api.sessionStats(sessionId!, days), [sessionId, days]);
  const stats = useResource(sessionId ? `${sessionId}/${days}` : undefined, revision, fetchStats);
  if (!sessionId) return <p className="panel-empty">选中会话后查看用量统计。</p>;
  const rowData = usage ? [
    ['请求 Token', count(usage.promptTokens)], ['生成 Token', count(usage.completionTokens)], ['推理 Token', count(usage.reasoningTokens)],
    ['缓存读取', count(usage.cachedTokens)], ['缓存写入', count(usage.cacheWriteTokens)], ['总 Token', count(usage.totalTokens)],
    ['缓存命中率', usage.promptTokens > 0 ? percentText(usage.cachedTokens / usage.promptTokens * 100) : '—'],
    ['生成速度', usage.tokensPerSec == null ? '—' : `${count(usage.tokensPerSec)} token/s`], ['首字延迟', usage.ttftMs == null ? '—' : `${count(usage.ttftMs)} ms`],
    ['耗时', usage.durationMs == null ? '—' : `${count(usage.durationMs)} ms`], ['成本', money(usage.costUsd)],
  ] : undefined;
  return <>
    <section className="inspector-section"><h3><Activity size={15}/> 会话统计</h3>
      <div className="segmented ri-stats-switch" aria-label="会话统计范围" role="group">{([7, 30] as const).map(value => <button type="button" key={value} aria-pressed={days === value} onClick={() => setDays(value)}>近 {value} 天</button>)}</div>
      <Notice error={stats.error} onRetry={stats.retry}/>
      {(stats.loading || stats.value) && <StatsSummary stats={stats.value} compact/>}
    </section>
    <section className="inspector-section"><h3><ChartNoAxesCombined size={15}/> 会话趋势</h3>
      {(stats.loading || stats.value) && <TimelineChart points={stats.value?.timeline} compact/>}
      {!stats.loading && !stats.value && <p className="panel-empty">暂无趋势数据</p>}
    </section>
    <section className="inspector-section"><h3><Gauge size={15}/> 本轮用量</h3>{rowData ? <dl className="inspector-metrics ri-round-metrics">{rowData.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl> : <><Skeleton label="等待本轮用量"/><p className="ri-caption">生成过程中和结束后显示本轮用量。</p></>}</section>
  </>;
}
