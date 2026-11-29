import { RefreshCw, ScrollText, ShieldCheck, Terminal } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { api } from '../../lib/api';
import type { ApprovalAuditAction, ApprovalAuditEvent, ApprovalAuditKind } from '../../lib/types';
import './audit.css';

const pageSize = 100;
const stamp = (iso: string) => new Date(iso).toLocaleString('zh-CN', { hour12: false });
const kindLabels: Record<ApprovalAuditKind, string> = { tool: '工具', plugin: '插件' };
const actionLabels: Record<ApprovalAuditAction, string> = {
  allow: '允许一次', deny: '拒绝', always: '总是允许', grant: '授权', revoke: '撤销', auto: '默认授予',
};
type KindFilter = 'all' | ApprovalAuditKind;

export function AuditPage() {
  const [kind, setKind] = useState<KindFilter>('all');
  const [sessionId, setSessionId] = useState(() => new URLSearchParams(location.search).get('session') ?? '');
  const [appliedSession, setAppliedSession] = useState(sessionId.trim());
  const [limit, setLimit] = useState(pageSize);
  const [items, setItems] = useState<ApprovalAuditEvent[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [tick, setTick] = useState(0);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    api.audit({
      kind: kind === 'all' ? undefined : kind,
      sessionId: appliedSession || undefined,
      limit,
    }).then(rows => {
      if (!alive) return;
      setItems(rows);
      setError('');
    }, cause => {
      if (alive) setError(cause instanceof Error ? cause.message : '读取审批日志失败');
    }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [kind, appliedSession, limit, tick]);

  const applyFilters = useCallback(() => {
    setLimit(pageSize);
    setAppliedSession(sessionId.trim());
  }, [sessionId]);

  const refresh = () => setTick(value => value + 1);
  const hasMore = items.length >= limit && limit < 500;

  return <section className="section-page audit-page"><div className="page-inner audit-shell">
    <header className="audit-hero">
      <div>
        <span className="audit-kicker"><ScrollText size={15}/> 审批日志</span>
        <h1>谁在什么时候批准了什么</h1>
        <p>工具审批与插件能力授权汇在同一本账里，只追加、不可修改；最多保留最近 5000 条。</p>
      </div>
      <button type="button" className="button secondary" onClick={refresh} disabled={loading}><RefreshCw size={14}/> 刷新</button>
    </header>

    <div className="audit-filters" role="search" aria-label="审批日志筛选">
      <div className="audit-chips" role="group" aria-label="类型">
        {(['all', 'tool', 'plugin'] as const).map(value => <button key={value} type="button" className="audit-chip" data-active={kind === value} aria-pressed={kind === value} onClick={() => { setKind(value); setLimit(pageSize); }}>{value === 'all' ? '全部' : kindLabels[value]}</button>)}
      </div>
      <label className="field audit-session"><span>会话</span><input value={sessionId} onChange={event => setSessionId(event.target.value)} onKeyDown={event => { if (event.key === 'Enter') applyFilters(); }} placeholder="留空看全部，或填会话 ID" spellCheck={false}/></label>
      <button type="button" className="button secondary" onClick={applyFilters}>筛选</button>
    </div>

    {error && <p className="audit-error" role="status">{error}</p>}

    <div className="audit-list" aria-live="polite">
      <div className="audit-list-head"><span>{loading && !items.length ? '读取中…' : `${items.length} 条`}</span><small>倒序 · 每页 {pageSize} 条 · 只读</small></div>
      {!loading && !items.length && <p className="audit-empty">还没有记录：工具审批与插件授权会出现在这里</p>}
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