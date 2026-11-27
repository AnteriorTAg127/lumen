import { ArrowLeft, ChevronRight, RotateCcw } from 'lucide-react';
import { useEffect, useState } from 'react';
import { costApi } from '../../lib/costApi';
import type { TraceStatus, TurnTrace } from '../../lib/types.cost';
import { number } from '../../lib/format';
import { TraceBadge, TraceDetail, traceAttempts, traceCost, traceMs, traceStatusLabels, traceTime } from './TraceDetail';

type Props = {
  sessionId?: string;
  revision?: number;
  selectedId?: string;
  onSelect: (traceId: string | undefined) => void;
};
const pageSize = 20;

export function TracePanel({ sessionId, revision = 0, selectedId, onSelect }: Props) {
  const [status, setStatus] = useState<TraceStatus | ''>('');
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [items, setItems] = useState<TurnTrace[]>([]);
  const [cursor, setCursor] = useState<string | null>();
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const [pages, setPages] = useState(1);
  const isoFrom = from ? new Date(`${from}T00:00:00`).toISOString() : undefined;
  // Local calendar dates are inclusive in the UI; the API upper bound is exclusive.
  const nextDay = to ? new Date(`${to}T00:00:00`) : undefined;
  if (nextDay) nextDay.setDate(nextDay.getDate() + 1);
  const isoTo = nextDay?.toISOString();
  const invalid = !!(from && to && from > to);
  useEffect(() => {
    if (!sessionId || invalid || selectedId) return;
    let current = true;
    let polling = false;
    const load = async (foreground: boolean) => {
      if (polling) return;
      polling = true;
      if (foreground) { setLoading(true); setError(''); }
      try {
        let rows: TurnTrace[] = [];
        let nextCursor: string | null | undefined;
        for (let page = 0; page < pages; page++) {
          const result = await costApi.traces({ sessionId, status: status || undefined, from: isoFrom, to: isoTo, cursor: nextCursor ?? undefined, limit: pageSize });
          if (!current) return;
          rows = [...rows, ...result.items];
          nextCursor = result.nextCursor;
          if (!nextCursor) break;
        }
        setItems(rows);
        setCursor(nextCursor);
        setError('');
      } catch (cause) {
        if (current) setError(cause instanceof Error ? cause.message : '读取 Trace 列表失败。');
      } finally {
        polling = false;
        if (current) setLoading(false);
      }
    };
    void load(true);
    const poll = () => { if (!document.hidden && document.hasFocus() && pages === 1) void load(false); };
    const timer = window.setInterval(poll, 5_000);
    window.addEventListener('focus', poll);
    document.addEventListener('visibilitychange', poll);
    return () => { current = false; window.clearInterval(timer); window.removeEventListener('focus', poll); document.removeEventListener('visibilitychange', poll); };
  }, [sessionId, status, isoFrom, isoTo, invalid, revision, selectedId, retry, pages]);
  const reset = () => { setItems([]); setCursor(undefined); setPages(1); setLoading(true); setError(''); };
  if (!sessionId) return <p className="trace-notice">选择一个会话后查看 Trace。</p>;
  if (selectedId) return <div className="trace-panel"><button type="button" className="button secondary" onClick={() => onSelect(undefined)}><ArrowLeft size={14}/> 返回记录</button><TraceDetail traceId={selectedId} revision={revision} initialTrace={items.find(row => row.id === selectedId)}/></div>;
  return <section className="trace-panel" aria-label="会话 Trace">
    <header className="trace-heading"><h2>会话 Trace</h2><button type="button" className="icon-button" aria-label="刷新 Trace 列表" onClick={() => setRetry(x => x + 1)}><RotateCcw size={15}/></button></header>
    <div className="trace-filters">
      <label>状态<select value={status} onChange={event => { reset(); setStatus(event.currentTarget.value as TraceStatus | ''); }}><option value="">全部状态</option>{Object.entries(traceStatusLabels).map(([id, name]) => <option key={id} value={id}>{name}</option>)}</select></label>
      <label>从<input type="date" value={from} onChange={event => { reset(); setFrom(event.currentTarget.value); }}/></label>
      <label>到<input type="date" value={to} onChange={event => { reset(); setTo(event.currentTarget.value); }}/></label>
    </div>
    {invalid && <p role="status" className="trace-notice error-label">开始日期应早于或等于结束日期。</p>}
    {error && <p role="status" className="trace-notice error-label">{error}</p>}
    {loading && !invalid && !items.length && <p role="status" className="trace-notice">正在读取 Trace 记录…</p>}
    {!loading && !invalid && !error && !items.length && <p className="trace-notice">没有符合条件的 Trace 记录。</p>}
    <ul className="trace-list">{items.map(item => <li key={item.id}><button type="button" aria-label={`查看追踪 ${item.id}`} onClick={() => onSelect(item.id)}>
      <div><TraceBadge status={item.status}/><time dateTime={item.createdAt}>{traceTime(item.createdAt)}</time></div>
      <div><code title={item.id}>{item.id}</code><span>{traceMs(item.durationMs)}</span><ChevronRight size={14} aria-hidden="true"/></div>
      <div><small>{traceAttempts(item) == null ? '—' : `${number(traceAttempts(item))} 次尝试`}</small><small>{traceCost(item)}</small></div>
    </button></li>)}</ul>
    {cursor && <button className="button secondary" type="button" disabled={loading} onClick={() => { setLoading(true); setPages(value => value + 1); }}>{loading ? '读取中…' : '加载更多'}</button>}
  </section>;
}
