import { Activity, CircleAlert } from 'lucide-react';
import { useEffect, useState } from 'react';
import { CacheLifetimeCard, StatsSummary, TimelineChart } from '../components/stats/StatsWidgets';
import { api } from '../lib/api';
import { money, number, percent } from '../lib/format';
import type { ModelRow, StatsReport } from '../lib/types';

export { CacheLifetimeCard, StatsSummary, TimelineChart } from '../components/stats/StatsWidgets';

const modelKey = (providerId: string, modelId: string) => JSON.stringify([providerId, modelId]);

export function StatsPage() {
  const [days, setDays] = useState<7 | 30>(7);
  const [report, setReport] = useState<StatsReport>();
  const [models, setModels] = useState<ModelRow[]>([]);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let active = true;
    void api.models().then(value => { if (active) setModels(value); }).catch(() => { /* IDs fall back when model metadata is unavailable. */ });
    return () => { active = false; };
  }, [retry]);
  useEffect(() => {
    const controller = new AbortController();
    setReport(undefined); setError('');
    void api.stats(days, controller.signal).then(value => { if (!controller.signal.aborted) setReport(value); })
      .catch((e: unknown) => { if (!controller.signal.aborted) setError(e instanceof Error ? e.message : String(e)); });
    return () => controller.abort();
  }, [days, retry]);
  const modelNames = new Map(models.map(row => [modelKey(row.providerId, row.spec.id), row]));
  return <div className="section-page stats-page"><div className="page-inner">
    <header className="page-intro"><div><span className="hero-kicker"><Activity size={13}/> 观测</span><h1>用量统计</h1><p>查看 Token、缓存与生成表现，按模型汇总。</p></div>
      <div className="segmented" aria-label="用量趋势时间范围">{([7, 30] as const).map(period => <button key={period} type="button" aria-pressed={days === period} onClick={() => setDays(period)}>近 {period} 天</button>)}</div>
      <a className="button secondary" href="/cost">成本与可靠性</a>
    </header>
    {error ? <div className="page-card error-label" role="alert"><CircleAlert size={16}/>{error}<button type="button" className="button secondary" onClick={() => setRetry(n => n + 1)}>重试</button></div> : <>
      <p className="stats-range-note">总览与模型表为所选区间；「总平均缓存命中率」为全生命周期累计（UTC）。</p>
      <CacheLifetimeCard lifetime={report?.lifetime} loading={!report && !error}/>
      <StatsSummary stats={report}/>
      <section className="page-card trend-card"><h2>每日用量</h2><TimelineChart points={report?.timeline}/></section>
      <section className="page-card"><h2>按模型汇总</h2>
        {report?.byModel.length ? <div className="data-scroll" tabIndex={0} aria-label="按模型汇总表"><table className="data-table"><thead><tr>{['模型', '请求', '总 Token', '输入 Token', '输出 Token', '缓存 Token', '缓存命中率', '成本'].map(label => <th key={label} scope="col">{label}</th>)}</tr></thead>
          <tbody>{report.byModel.map(row => {
            const key = modelKey(row.providerId, row.modelId);
            const model = modelNames.get(key);
            return <tr key={key}><th scope="row">{model?.spec.displayName ?? row.modelId}<small className="stats-model-provider">{model?.providerName ?? row.providerId}</small></th><td>{number(row.requests)}</td><td>{number(row.promptTokens + row.completionTokens)}</td><td>{number(row.promptTokens)}</td><td>{number(row.completionTokens)}</td><td>{number(row.cachedTokens)}</td><td>{percent(row.promptTokens ? row.cachedTokens / row.promptTokens : 0)}</td><td>{money(row.costUsd)}</td></tr>;
          })}</tbody></table></div> : report ? <p className="panel-empty">没有模型用量记录</p> : <div className="skeleton" aria-label="正在读取模型统计"/>}
      </section>
    </>}
  </div></div>;
}
