import { KeyRound, RefreshCw, ScrollText, ShieldCheck, ShieldX, Terminal, Undo2 } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import type { ReactNode } from 'react';
import { api } from '../../lib/api';
import { number } from '../../lib/format';
import type {
  ApprovalAuditAction, ApprovalAuditBucket, ApprovalAuditDay, ApprovalAuditEvent,
  ApprovalAuditKind, ApprovalAuditRollup,
} from '../../lib/types';
import './audit.css';

const pageSize = 100;
const stamp = (iso: string) => new Date(iso).toLocaleString('zh-CN', { hour12: false });
const shortStamp = (iso: string) => new Date(iso).toLocaleString('zh-CN', {
  month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false,
});
const kindLabels: Record<ApprovalAuditKind, string> = { tool: '工具', plugin: '插件' };
const actionLabels: Record<ApprovalAuditAction, string> = {
  allow: '允许一次', deny: '拒绝', always: '总是允许', grant: '授权', revoke: '撤销', auto: '默认授予',
};
type KindFilter = 'all' | ApprovalAuditKind;

/** 纯 SVG 柱状图：总数是普通柱，拒绝数用危险色叠在柱顶。 */
function TrendChart({ days }: { days: ApprovalAuditDay[] }) {
  const width = 640;
  const height = 172;
  const padTop = 12;
  const padBottom = 24;
  const padLeft = 26;
  const padRight = 6;
  const innerHeight = height - padTop - padBottom;
  const max = Math.max(1, ...days.map(day => day.count));
  const step = (width - padLeft - padRight) / Math.max(1, days.length);
  const barWidth = Math.max(5, Math.min(18, step * 0.52));
  const baseline = padTop + innerHeight;
  const barHeight = (value: number) => value > 0 ? Math.max(2, (value / max) * innerHeight) : 0;
  const ticks = [...new Set([max, Math.round(max / 2), 0])];
  return <svg className="audit-chart" viewBox={`0 0 ${width} ${height}`} role="img"
    aria-label={`最近 ${days.length} 天审批次数，共 ${days.reduce((sum, day) => sum + day.count, 0)} 条`}>
    {ticks.map(value => {
      const y = baseline - (value / max) * innerHeight;
      return <g key={value}>
        <line className="audit-chart-grid" x1={padLeft} x2={width - padRight} y1={y} y2={y}/>
        <text className="audit-chart-tick" x={padLeft - 6} y={y + 3} textAnchor="end">{value}</text>
      </g>;
    })}
    {days.map((day, index) => {
      const x = padLeft + index * step + (step - barWidth) / 2;
      const total = barHeight(day.count);
      const denied = barHeight(day.deny);
      return <g key={day.day}>
        <title>{`${day.day} · ${day.count} 条 · 拒绝 ${day.deny}`}</title>
        {total > 0 && <rect className="audit-chart-bar" x={x} y={baseline - total} width={barWidth} height={total} rx={3}/>}
        {denied > 0 && <rect className="audit-chart-deny" x={x} y={baseline - total} width={barWidth} height={denied} rx={3}/>}
      </g>;
    })}
    {days.map((day, index) => (index % 3 === 0 || index === days.length - 1) ? <text key={day.day}
      className="audit-chart-day" x={padLeft + index * step + step / 2} y={height - 7} textAnchor="middle">
      {day.day.slice(5)}
    </text> : null)}
  </svg>;
}

function Kpi({ label, icon, tone, value, hint }: {
  label: string; icon: ReactNode; tone: string; value?: number; hint: string;
}) {
  return <article className="audit-kpi" data-tone={tone}>
    <span className="audit-kpi-label">{icon}{label}</span>
    <b>{number(value)}</b>
    <small>{hint}</small>
  </article>;
}

export function AuditPage() {
  const [kind, setKind] = useState<KindFilter>('all');
  const [sessionId, setSessionId] = useState(() => new URLSearchParams(location.search).get('session') ?? '');
  const [appliedSession, setAppliedSession] = useState(sessionId.trim());
  const [subject, setSubject] = useState('');
  const [limit, setLimit] = useState(pageSize);
  const [items, setItems] = useState<ApprovalAuditEvent[]>([]);
  const [rollup, setRollup] = useState<ApprovalAuditRollup | null>(null);
  const [loading, setLoading] = useState(true);
  const [summaryLoading, setSummaryLoading] = useState(true);
  const [error, setError] = useState('');
  const [summaryError, setSummaryError] = useState('');
  const [tick, setTick] = useState(0);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    api.audit({
      kind: kind === 'all' ? undefined : kind,
      sessionId: appliedSession || undefined,
      subject: subject || undefined,
      limit,
    }).then(rows => {
      if (!alive) return;
      setItems(rows);
      setError('');
    }, cause => {
      if (alive) setError(cause instanceof Error ? cause.message : '读取审批日志失败');
    }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [kind, appliedSession, subject, limit, tick]);

  // 概览不跟 subject 走：点了表格行只筛下面的列表，表格本身要一直在。
  useEffect(() => {
    let alive = true;
    setSummaryLoading(true);
    api.auditSummary({
      kind: kind === 'all' ? undefined : kind,
      sessionId: appliedSession || undefined,
    }).then(value => {
      if (!alive) return;
      setRollup(value);
      setSummaryError('');
    }, cause => {
      if (alive) setSummaryError(cause instanceof Error ? cause.message : '读取概览失败');
    }).finally(() => { if (alive) setSummaryLoading(false); });
    return () => { alive = false; };
  }, [kind, appliedSession, tick]);

  const applyFilters = useCallback(() => {
    setLimit(pageSize);
    setAppliedSession(sessionId.trim());
  }, [sessionId]);

  const refresh = () => setTick(value => value + 1);
  const toggleSubject = (value: string) => {
    setSubject(current => current === value ? '' : value);
    setLimit(pageSize);
  };
  const totals = rollup?.totals;
  const bySubject = rollup?.bySubject ?? [];
  const byDay = rollup?.byDay ?? [];
  const hasMore = items.length >= limit && limit < 500;
  const shownError = error || summaryError;

  return <section className="section-page audit-page"><div className="page-inner audit-shell">
    <header className="audit-hero">
      <div>
        <span className="audit-kicker"><ScrollText size={15}/> 审批日志</span>
        <h1>谁在什么时候批准了什么</h1>
        <p>工具审批与插件能力授权汇在同一本账里，只追加、不可修改；最多保留最近 5000 条。</p>
      </div>
      <button type="button" className="button secondary" onClick={refresh} disabled={loading || summaryLoading}><RefreshCw size={14}/> 刷新</button>
    </header>

    <section className="audit-overview" aria-label="审批概览" aria-busy={summaryLoading}>
      <div className="audit-kpis">
        <Kpi label="总记录" icon={<ScrollText size={14}/>} tone="accent" value={totals?.total}
          hint={totals?.firstAt ? `首条 ${shortStamp(totals.firstAt)}` : '还没有记录'}/>
        <Kpi label="允许" icon={<ShieldCheck size={14}/>} tone="green"
          value={totals ? totals.allow + totals.always : undefined}
          hint={totals ? `一次 ${totals.allow} · 总是 ${totals.always}` : '—'}/>
        <Kpi label="拒绝" icon={<ShieldX size={14}/>} tone="danger" value={totals?.deny}
          hint="拒绝后不会执行"/>
        <Kpi label="授权" icon={<KeyRound size={14}/>} tone="third"
          value={totals ? totals.grant + totals.auto : undefined}
          hint={totals ? `手动 ${totals.grant} · 默认 ${totals.auto}` : '—'}/>
        <Kpi label="撤销" icon={<Undo2 size={14}/>} tone="muted" value={totals?.revoke}
          hint="撤销后需重新授权"/>
      </div>

      <div className="audit-panels">
        <section className="audit-panel audit-trend-panel" aria-label="按天趋势">
          <header className="audit-panel-head">
            <div><h2>最近 {byDay.length || 14} 天</h2><small>柱高是条数，红色叠层是拒绝</small></div>
            <span className="audit-legend"><i/> 全部 <i data-deny="true"/> 拒绝</span>
          </header>
          {byDay.length ? <TrendChart days={byDay}/> : <p className="audit-panel-empty">{summaryLoading ? '读取中…' : '还没有按天数据'}</p>}
        </section>

        <section className="audit-panel audit-subject-panel" aria-label="按对象聚合">
          <header className="audit-panel-head">
            <div><h2>按对象</h2><small>点一行把下面的列表筛到该对象</small></div>
            <span className="audit-panel-count">{bySubject.length} 个对象</span>
          </header>
          {bySubject.length ? <div className="audit-table-wrap">
            <table className="audit-table">
              <thead><tr>
                <th>对象</th><th>类型</th><th>允许</th><th>拒绝</th><th>总是</th>
                <th>授权</th><th>撤销</th><th>默认</th><th>最后</th>
              </tr></thead>
              <tbody>
                {bySubject.map((bucket: ApprovalAuditBucket) => <tr key={bucket.subject}
                  data-active={subject === bucket.subject} tabIndex={0}
                  aria-label={`筛选对象 ${bucket.subject}`} aria-pressed={subject === bucket.subject}
                  onClick={() => toggleSubject(bucket.subject)}
                  onKeyDown={event => {
                    if (event.key === 'Enter' || event.key === ' ') {
                      event.preventDefault();
                      toggleSubject(bucket.subject);
                    }
                  }}>
                  <td><code className="audit-table-subject" title={bucket.subject}>{bucket.subject}</code></td>
                  <td><span className="audit-table-kind" data-kind={bucket.kind}>{kindLabels[bucket.kind] ?? bucket.kind}</span></td>
                  <td>{bucket.allow}</td>
                  <td data-danger={bucket.deny > 0}>{bucket.deny}</td>
                  <td>{bucket.always}</td>
                  <td>{bucket.grant}</td>
                  <td>{bucket.revoke}</td>
                  <td>{bucket.auto}</td>
                  <td><time dateTime={bucket.lastAt} title={stamp(bucket.lastAt)}>{shortStamp(bucket.lastAt)}</time></td>
                </tr>)}
              </tbody>
            </table>
          </div> : <p className="audit-panel-empty">{summaryLoading ? '读取中…' : '还没有可聚合的记录'}</p>}
        </section>
      </div>
    </section>

    <div className="audit-filters" role="search" aria-label="审批日志筛选">
      <div className="audit-chips" role="group" aria-label="类型">
        {(['all', 'tool', 'plugin'] as const).map(value => <button key={value} type="button" className="audit-chip" data-active={kind === value} aria-pressed={kind === value}
          onClick={() => { setKind(value); setLimit(pageSize); setSubject(''); }}>{value === 'all' ? '全部' : kindLabels[value]}</button>)}
      </div>
      {subject && <button type="button" className="audit-chip audit-chip-subject" data-active="true"
        onClick={() => setSubject('')} title="清除对象筛选">对象：{subject} ×</button>}
      <label className="field audit-session"><span>会话</span><input value={sessionId} onChange={event => setSessionId(event.target.value)} onKeyDown={event => { if (event.key === 'Enter') applyFilters(); }} placeholder="留空看全部，或填会话 ID" spellCheck={false}/></label>
      <button type="button" className="button secondary" onClick={applyFilters}>筛选</button>
    </div>

    {shownError && <p className="audit-error" role="status">{shownError}</p>}

    <div className="audit-list" aria-live="polite">
      <div className="audit-list-head"><span>{loading && !items.length ? '读取中…' : `${items.length} 条`}</span><small>{subject ? `对象 ${subject} · ` : ''}倒序 · 每页 {pageSize} 条 · 只读</small></div>
      {!loading && !items.length && <p className="audit-empty">{subject ? `对象 ${subject} 没有记录` : '还没有记录：工具审批与插件授权会出现在这里'}</p>}
      {items.map(event => <article className="audit-row" key={event.id}>
        <time className="audit-time" dateTime={event.at} title={event.at}>{stamp(event.at)}</time>
        <span className="audit-kind" data-kind={event.kind}>{event.kind === 'tool' ? <Terminal size={13}/> : <ShieldCheck size={13}/>}{kindLabels[event.kind] ?? event.kind}</span>
        <span className="audit-action" data-action={event.action}>{actionLabels[event.action] ?? event.action}</span>
        <code className="audit-subject" title={event.meta ?? undefined}>{event.subject}</code>
        <span className="audit-session" title={event.sessionId ?? undefined}>{event.sessionId ? event.sessionId.slice(0, 12) : '—'}</span>
        <span className="audit-note" title={event.note ?? undefined}>{event.note ?? '—'}</span>
      </article>)}
      {hasMore && <button type="button" className="button secondary audit-more" onClick={() => setLimit(value => Math.min(value + pageSize, 500))} disabled={loading}>{loading ? '正在读取…' : `加载更多（最多 500 条）`}</button>}
    </div>
  </div></section>;
}