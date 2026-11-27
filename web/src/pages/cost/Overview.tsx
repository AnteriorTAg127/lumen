import { Activity, ArrowUpRight, Clock3, Gauge, HeartPulse, Layers3, RefreshCw } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { costApi } from '../../lib/costApi';
import { formatMs, formatTokens, formatUsdFromMicrousd, number, percent } from '../../lib/format';
import type { ReliabilityProvider, TurnTrace } from '../../lib/types.cost';
import type { Provider } from '../../lib/types';
import { BudgetWatermark } from './Budgets';
import { errorMessage, Feedback, useResource } from './common';

const healthLabels = { closed: '正常', open: '熔断', halfOpen: '半开探测' };
const traceLabels = { queued: '排队', running: '运行中', complete: '已完成', error: '错误', canceled: '已取消', degraded: '已降级' };
const numeric = (value: unknown) => typeof value === 'number' ? value : undefined;
function HealthCard({ item, name, now, onRecovered }: { item: ReliabilityProvider; name?: string; now: number; onRecovered: () => void }) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const health = item.health;
  const [override, setOverride] = useState<{ snapshot: typeof health; state: NonNullable<typeof health> }>();
  const current = override?.snapshot === health ? override?.state : health;
  const state = current?.state ?? 'closed';
  const cooldown = current?.openUntilMs == null ? null : Math.max(0, Math.ceil((current.openUntilMs - now) / 1000));
  const result = item.successes + item.failures;
  const recover = async () => {
    setPending(true); setError('');
    try { setOverride({ snapshot: health, state: await costApi.recoverProvider(item.providerId) }); onRecovered(); }
    catch (cause) { setError(errorMessage(cause)); }
    finally { setPending(false); }
  };
  return <article className="page-card cost-card cost-provider"><div className="cost-between"><span className="cost-provider-icon"><Activity size={16}/></span><span className={`cost-health ${state}`}><i/>{healthLabels[state]}</span></div>
    <h3>{name ?? item.providerId}</h3>
    <dl className="cost-provider-metrics"><div><dt>连续失败</dt><dd>{number(current?.consecutiveFailures ?? 0)}</dd></div><div><dt>错误率</dt><dd>{result ? percent(item.failures / result) : '无数据'}</dd></div><div><dt>重试</dt><dd>{number(item.retries)}</dd></div></dl>
    <div className="cost-between cost-provider-footer"><span className="muted">{state === 'open' ? cooldown ? `冷却剩余 ${Math.floor(cooldown / 60)}:${String(cooldown % 60).padStart(2, '0')}` : '冷却已结束' : state === 'halfOpen' ? '等待探测结果' : '无需冷却'}</span><button type="button" className="button secondary" aria-label={`手动恢复 ${name ?? item.providerId}`} disabled={state === 'closed' || pending} onClick={() => void recover()}>{pending ? '恢复中…' : '手动恢复'}</button></div>
    <Feedback error={error}/>
  </article>;
}
export function Overview({ sessionId, providers, days = 7, onTrace, maintenance = true }: { sessionId?: string; providers?: Provider[]; days?: number; onTrace: (trace: TurnTrace) => void; maintenance?: boolean }) {
  const load = useCallback(() => costApi.reliability(days, sessionId), [days, sessionId]);
  const { data, error, retry } = useResource(load, 5000);
  const [now, setNow] = useState(Date.now);
  const [maint, setMaint] = useState<{ kind: 'purge' | 'recover'; pending: boolean; notice?: string; error?: string }>();
  useEffect(() => { const timer = window.setInterval(() => { if (!document.hidden) setNow(Date.now()); }, 1000); return () => window.clearInterval(timer); }, []);
  const providerName = (id: string) => providers?.find(v => v.id === id)?.name;
  const modelName = (providerId: string, modelId: string) => providers?.find(v => v.id === providerId)?.models.find(model => model.id === modelId)?.displayName ?? modelId;
  const runMaintenance = async (kind: 'purge' | 'recover') => {
    if (maint?.pending) return;
    setMaint({ kind, pending: true });
    try { const counts = await costApi.maintenance(kind); setMaint({ kind, pending: false, notice: `已${kind === 'purge' ? '清理' : '恢复'}：追踪 ${number(counts.traces)} · 账本 ${number(counts.inflight)} · 熔断 ${number(counts.health)}` }); retry(); }
    catch (cause) { setMaint({ kind, pending: false, error: errorMessage(cause) }); }
  };
  return <div className="cost-stack"><Feedback error={error} retry={retry}/>{!data ? !error && <p className="muted" role="status">正在读取可靠性数据…</p> : <>
    {data.window.partial && <p className="cost-note" role="status">数据量超过服务端聚合上限；当前统计只覆盖部分记录。</p>}
    <section aria-label="回合统计" className="cost-grid cost-metrics">
      <article className="page-card cost-card"><span><Activity size={16}/> 回合成功率</span><strong>{data.turns.successRate == null ? '无数据' : percent(data.turns.successRate)}</strong><small>{number(data.turns.successes)} 成功 / {number(data.turns.completed)} 已完成</small></article>
      <article className="page-card cost-card"><span><RefreshCw size={16}/> 平均尝试次数</span><strong>{data.turns.averageAttempts == null ? '无数据' : data.turns.averageAttempts.toFixed(2)}</strong><small>平均重试 {data.turns.averageRetries?.toFixed(2) ?? '—'} 次 · {number(data.turns.total)} 回合</small></article>
      <article className="page-card cost-card"><span><Layers3 size={16}/> 等待队列</span><strong>{data.queue.capacity == null ? '—' : `${number(data.queue.queued)} / ${number(data.queue.capacity)}`}</strong><small>{data.queue.note ?? '当前排队 / 最大容量'}</small></article>
    </section>
    <section className="cost-stack cost-section"><div className="cost-heading"><h2><HeartPulse size={19}/> 提供商健康</h2><small>服务状态 · 每 5 秒刷新</small></div>{data.providers.length ? <div className="cost-grid">{data.providers.map(item => <HealthCard key={item.providerId} item={item} name={providerName(item.providerId)} now={now} onRecovered={retry}/>)}</div> : <p className="muted">没有提供商记录。</p>}</section>
    <section className="page-card cost-card cost-stack"><div className="cost-heading"><h2><Gauge size={18}/> 预算水位</h2><small>取金额和 Token 中较高比例</small></div><div className="cost-grid">{data.budgets.map(value => <BudgetWatermark key={value.scope} value={value}/>)}</div></section>
    <div className="cost-detail-grid">
      <section className="page-card cost-card"><div className="cost-heading"><h2><Layers3 size={17}/> 按模型汇总</h2><small>近 {days} 天</small></div>
        {data.turns.byModel?.length ? <div className="cost-list">{data.turns.byModel.map(model => <div className="cost-list-row" key={`${model.providerId}/${model.modelId}`}><span><strong>{modelName(model.providerId, model.modelId)}</strong><small>{formatTokens(model.tokens)} Token · {number(model.attempts)} 次</small></span><code>{formatUsdFromMicrousd(model.costMicrousd)}</code></div>)}</div> : <p className="muted">没有模型用量记录。</p>}
      </section>
      <section className="page-card cost-card"><div className="cost-heading"><h2><Clock3 size={17}/> 慢 Trace</h2><small>按总耗时倒序</small></div>
        {data.slowTraces.length ? <div className="cost-list">{data.slowTraces.map(trace => <button className="cost-list-row cost-trace-link" type="button" key={trace.id} aria-label={`查看追踪 ${trace.id}`} onClick={() => onTrace(trace)}><span><strong>{traceLabels[trace.status]}</strong><small>{trace.id} · {number(numeric(trace.summary.attempts))} 次 · {formatUsdFromMicrousd(numeric(trace.summary.costMicrousd))}</small></span><code>{formatMs(trace.durationMs)}</code><ArrowUpRight size={14}/></button>)}</div> : <p className="muted">没有已完成的追踪。</p>}
      </section>
    </div>
    {maintenance && <details className="page-card cost-card cost-maint"><summary>维护操作</summary><p className="muted">清理过期追踪或恢复中断的账本、健康记录与追踪。</p><div className="cost-actions"><button type="button" className="button secondary" aria-label="清理过期追踪" disabled={maint?.pending} onClick={() => void runMaintenance('purge')}>清理过期追踪</button><button type="button" className="button secondary" aria-label="恢复中断记录" disabled={maint?.pending} onClick={() => void runMaintenance('recover')}>恢复中断记录</button></div><Feedback error={maint?.error}/>{maint?.notice && <p role="status">{maint.notice}</p>}</details>}
  </>}</div>;
}