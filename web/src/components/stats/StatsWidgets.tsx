import { Activity, Coins, Database, Gauge } from 'lucide-react';
import { useId, useState } from 'react';
import { money, number, percent } from '../../lib/format';
import type { SessionStats, StatsBase, StatsPoint, StatsReport } from '../../lib/types';
import './stats.css';

export function StatsSummary({ stats, compact = false }: { stats?: StatsReport | SessionStats; compact?: boolean }) {
  const cards = [
    { icon: Activity, title: '总 Token', value: stats ? number(stats.promptTokens + stats.completionTokens) : '', color: 'violet' },
    { icon: Coins, title: '总成本', value: money(stats?.costUsd), color: 'cyan' },
    { icon: Database, title: '缓存命中率', value: percent(stats?.cacheHitRate), color: 'indigo' },
    { icon: Gauge, title: '平均生成速度', value: stats ? `${stats.avgTokensPerSec.toFixed(1)} token/s` : '', color: 'violet' },
  ];
  const session = stats && 'sessionId' in stats ? stats : undefined;
  const details = stats ? [
    ['请求', number(stats.requests)], ['输入 Token', number(stats.promptTokens)],
    ['输出 Token', number(stats.completionTokens)], ['缓存读取', number(stats.cachedTokens)], ['缓存写入', number(stats.cacheWriteTokens)],
    ...(session ? [['推理 Token', number(session.reasoningTokens)], ['平均首字延迟', `${number(Math.round(session.avgTtftMs))} ms`],
      ['上下文用量', `${number(session.contextTokens)} / ${number(session.contextWindow)} · ${percent(session.contextUsage)}`]] : []),
  ] : [];
  return <div className={compact ? 'stats-widget stats-widget-compact' : 'stats-widget'} aria-busy={!stats}>
    <div className="stats-cards">
      {cards.map(({ icon: Icon, title, value, color }) => <section className="page-card metric-card" key={title}>
        <span className={`feature-icon ${color}`} aria-hidden="true"><Icon size={compact ? 13 : 17}/></span><h2>{title}</h2>
        {stats ? <b>{value}</b> : <div className="skeleton"/>}
      </section>)}
    </div>
    {!!details.length && <dl className="stats-details">{details.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl>}
  </div>;
}

/** 全生命周期缓存命中率：不受天数筛选影响的大卡。 */
export function CacheLifetimeCard({ lifetime, loading }: { lifetime?: StatsBase; loading?: boolean }) {
  const rate = lifetime?.cacheHitRate ?? 0;
  const read = lifetime?.cachedTokens ?? 0;
  const prompt = lifetime?.promptTokens ?? 0;
  return <section className="page-card cache-lifetime" aria-busy={loading}>
    <div className="cache-lifetime-main">
      <span className="feature-icon indigo" aria-hidden="true"><Database size={18}/></span>
      <div><h2>总平均缓存命中率</h2>
        <p className="cache-lifetime-note">全部历史回合累计：缓存读取 {number(read)} / 输入 {number(prompt)} tokens</p></div>
    </div>
    {lifetime ? <>
      <b className="cache-lifetime-value">{percent(rate)}</b>
      <div className="cache-lifetime-bar" role="img" aria-label={`缓存命中率 ${percent(rate)}`}><i style={{ width: `${Math.min(100, Math.max(0, rate * 100))}%` }}/></div>
      <dl className="cache-lifetime-meta">
        <div><dt>累计请求</dt><dd>{number(lifetime.requests)}</dd></div>
        <div><dt>累计 Token</dt><dd>{number(prompt + lifetime.completionTokens)}</dd></div>
        <div><dt>累计成本</dt><dd>{money(lifetime.costUsd)}</dd></div>
        <div><dt>缓存写入</dt><dd>{number(lifetime.cacheWriteTokens)}</dd></div>
      </dl>
    </> : <div className="skeleton cache-lifetime-skeleton"/>}
  </section>;
}

export function TimelineChart({ points, compact = false }: { points?: StatsPoint[]; compact?: boolean }) {
  const id = useId();
  const [picked, setPicked] = useState('');
  const [hover, setHover] = useState<number>();
  if (!points) return <div className="skeleton chart-skeleton" aria-label="正在加载用量趋势"/>;
  if (!points.length || points.every(point => !point.requests && !point.promptTokens && !point.completionTokens)) return <p className="panel-empty">此区间没有用量记录</p>;
  const width = compact ? 300 : 838;
  const left = compact ? 41 : 62, right = width - (compact ? 17 : 31);
  const bottom = compact ? 98 : 173, top = compact ? 12 : 26, height = bottom + 32;
  const total = (point: StatsPoint) => point.promptTokens + point.completionTokens;
  const maximum = Math.max(4, ...points.map(p => Math.max(total(p), p.cachedTokens)));
  const unit = 10 ** Math.max(0, Math.floor(Math.log10(maximum)) - 1);
  const upper = Math.ceil(maximum / (4 * unit)) * (4 * unit);
  const x = (i: number) => points.length === 1 ? (left + right) / 2 : left + i * (right - left) / (points.length - 1);
  const y = (value: number) => bottom - value / upper * (bottom - top);
  const draw = (value: (point: StatsPoint) => number) => points.map((p, i) => `${i === 0 ? 'M' : 'L'}${x(i)},${y(value(p))}`).join(' ');
  const path = draw(total);
  const pickedIndex = points.findIndex(p => p.date === picked);
  const marked = Math.min(points.length - 1, hover ?? (pickedIndex < 0 ? points.length - 1 : pickedIndex));
  const current = points[marked];
  const compactNumber = new Intl.NumberFormat('zh-CN', { notation: 'compact', maximumFractionDigits: 1 });
  return <div className={`trend${compact ? ' trend-compact' : ''}`}>
    <div className="chart-meta"><span><i className="legend-dot violet"/>总 Token</span><span><i className="legend-dot cyan"/>缓存 Token</span><span>{current.date} · <b>{number(total(current))}</b></span></div>
    <svg className="trend-svg" viewBox={`0 0 ${width} ${height}`} role="img" aria-label="每日总 Token 与缓存 Token 趋势（UTC）" onPointerLeave={() => setHover(undefined)}>
      <defs><linearGradient id={id} x1="0" y1="0" x2="0" y2="1" gradientUnits="objectBoundingBox"><stop stopColor="var(--accent)" stopOpacity=".18"/><stop offset="1" stopColor="var(--accent)" stopOpacity="0"/></linearGradient></defs>
      {[0, .25, .5, .75, 1].map(fraction => <g key={fraction}><line x1={left} x2={right} y1={y(upper * fraction)} y2={y(upper * fraction)} className="chart-grid"/><text x={left - 7} y={y(upper * fraction) + 4} textAnchor="end">{compact ? compactNumber.format(upper * fraction) : number(upper * fraction)}</text></g>)}
      {points.length > 1 && <path d={`${path} L${right},${bottom} L${left},${bottom} Z`} fill={`url(#${id})`}/>}
      <path d={draw(p => p.cachedTokens)} className="chart-cached"/><path d={path} className="chart-line"/>
      {points.map((p, i) => {
        const start = i === 0 ? left : (x(i - 1) + x(i)) / 2;
        const end = i === points.length - 1 ? right : (x(i) + x(i + 1)) / 2;
        return <g key={p.date}>
          {(i === 0 || i === points.length - 1 || (i % Math.ceil(points.length / (compact ? 3 : 6)) === 0 && i < points.length - 2)) && <text x={x(i)} y={bottom + 22} textAnchor="middle">{p.date.slice(5)}</text>}
          <circle cx={x(i)} cy={y(total(p))} r={marked === i ? 4 : 2} className="chart-point"/>
          {(points.length === 1 || marked === i) && <circle cx={x(i)} cy={y(p.cachedTokens)} r="2.5" className="chart-cache-point"/>}
          <rect x={start} y={top - 4} width={end - start} height={bottom - top + 8} fill="transparent" onPointerEnter={() => setHover(i)}/>
        </g>;
      })}
    </svg>
    <label className="chart-date">查看日期（UTC）<select value={points[pickedIndex]?.date ?? points.at(-1)?.date} onChange={event => { setHover(undefined); setPicked(event.target.value); }}>{points.map(p => <option key={p.date}>{p.date}</option>)}</select></label>
    <p className="stats-chart-note">{number(current.requests)} 次请求 · 缓存 {number(current.cachedTokens)} · {money(current.costUsd)}</p>
  </div>;
}
