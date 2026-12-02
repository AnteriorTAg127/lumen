import { Check, ChevronDown, ChevronRight, Download, FileJson, Inbox, KeyRound, RefreshCw, ScrollText, ShieldCheck, ShieldX, Terminal, Undo2, X } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { api, ApiError } from '../../lib/api';
import { number } from '../../lib/format';
import type {
  ApprovalAuditAction, ApprovalAuditBucket, ApprovalAuditDay, ApprovalAuditEvent,
  ApprovalAuditKind, ApprovalAuditRollup, InboxBatchResult, InboxCall, InboxItem, InboxResponse,
} from '../../lib/types';
import './audit.css';

/** 每页条数默认 50；`?limit=` 可调（1–500），方便演示游标翻页。 */
const DEFAULT_PAGE_SIZE = 50;
function initialPageSize() {
  const raw = Number(new URLSearchParams(location.search).get('limit'));
  return Number.isFinite(raw) && raw >= 1 ? Math.min(500, Math.floor(raw)) : DEFAULT_PAGE_SIZE;
}
/** 标题最多显示 24 个字符，完整标题放 title 属性；没有标题回落 id 前 12 位。 */
const sessionLabel = (event: ApprovalAuditEvent) =>
  event.sessionTitle ? [...event.sessionTitle].slice(0, 24).join('') : event.sessionId ? event.sessionId.slice(0, 12) : '—';
const stamp = (iso: string) => new Date(iso).toLocaleString('zh-CN', { hour12: false });
const shortStamp = (iso: string) => new Date(iso).toLocaleString('zh-CN', {
  month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false,
});
const kindLabels: Record<ApprovalAuditKind, string> = { tool: '工具', plugin: '插件' };
const actionLabels: Record<ApprovalAuditAction, string> = {
  allow: '允许一次', deny: '拒绝', always: '总是允许', grant: '授权', revoke: '撤销', auto: '默认授予',
};
type KindFilter = 'all' | ApprovalAuditKind;
type RangeKey = '1h' | '24h' | '7d' | 'all';
const rangePresets: { key: RangeKey; label: string; ms?: number }[] = [
  { key: '1h', label: '最近 1 小时', ms: 60 * 60 * 1000 },
  { key: '24h', label: '最近 24 小时', ms: 24 * 60 * 60 * 1000 },
  { key: '7d', label: '最近 7 天', ms: 7 * 24 * 60 * 60 * 1000 },
  { key: 'all', label: '全部' },
];

/** 从 URL 的 `?since=` 反推哪个预设是选中的；十分钟内生成的链接仍算对应预设。 */
function detectRange(since: string): RangeKey | 'custom' {
  if (!since) return 'all';
  const at = Date.parse(since);
  if (!Number.isFinite(at)) return 'custom';
  const age = Date.now() - at;
  const tolerance = 10 * 60 * 1000;
  for (const preset of rangePresets) {
    if (preset.ms && Math.abs(age - preset.ms) <= tolerance) return preset.key;
  }
  return 'custom';
}

const pluginIdOf = (subject: string) => subject.split(':', 1)[0] || subject;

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

/** 轮询间隔：15 秒。标签页在后台（`document.hidden`）时跳过这一轮，回来立刻补一次。 */
const INBOX_POLL_MS = 15_000;
const EMPTY_INBOX: InboxResponse = { items: [], counts: { tool: 0, page: 0 } };

/** 剩余秒数：拉取时刻的 `remainingMs` 减去本地流逝的时间；`null` 表示不自动过期。 */
function secondsLeft(item: InboxItem, fetchedAt: number, now: number) {
  if (item.remainingMs == null) return null;
  return Math.max(0, Math.ceil((item.remainingMs - Math.max(0, now - fetchedAt)) / 1000));
}

/** 过期行的统一文案：既在倒计时位置显示，也是按钮禁用的原因。 */
const EXPIRED_TEXT = '已过期，请让发起方重试';
/** 409 / 404 的行内说明：不静默，也不冒充「过期」。 */
const CONFLICT_TEXT = '这条刚在别处被处理过（409 冲突），等下一次刷新再看';
const MISSING_TEXT = '这条已经不在了（404 已处理），等下一次刷新再看';
/** 批量结果的失败原因码 → 人话（后端 `byCode` 的键就是这几个）。 */
const CODE_TEXT: Record<string, string> = {
  gone: '已过期',
  not_found: '已处理或不存在',
  bad_request: '请求不合法',
  internal: '内部错误',
};

/** 倒计时文案：`剩 1:59`（mm:ss）；最后一分钟用「剩 42 秒」更顺口。 */
function remainingLabel(seconds: number | null) {
  if (seconds == null) return '不自动过期';
  if (seconds <= 0) return EXPIRED_TEXT;
  if (seconds < 60) return `剩 ${seconds} 秒`;
  return `剩 ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

type LegacyResolveShape = { confirm?: string; deny?: string };

/**
 * 取这次裁决该发的调用：0.53.0 的收件箱直接给 `{allow, deny}` 两次现成调用。
 *
 * 旧后端（0.52）还只给 `confirm / deny` 两个字符串端点；这里按旧规则补 body，
 * 让前端能在新版后端落地前继续用——统一端点全量上线后这段兼容就能删。
 */
function resolveCall(item: InboxItem, approve: boolean): InboxCall {
  const call = approve ? item.resolve?.allow : item.resolve?.deny;
  if (call && typeof call === 'object' && typeof call.path === 'string') return call;
  const legacy = item.resolve as unknown as LegacyResolveShape | undefined;
  const endpoint = (approve ? legacy?.confirm : legacy?.deny)?.trim();
  if (!endpoint) throw new Error('收件箱没有给出可用的裁决端点');
  const [first, second] = endpoint.split(/\s+/, 2);
  const body = item.source === 'tool'
    ? { decision: approve ? 'allow' : 'deny' }
    : approve ? { approvalId: item.id, approve: true } : {};
  return second ? { method: first, path: second, body } : { method: 'POST', path: first, body };
}

/**
 * 待确认收件箱：工具审批与插件页面动作汇在一处，允许 / 拒绝都发后端算好的端点。
 *
 * 刻意只读：卡片自己不批准任何东西，也不猜端点——`resolve` 里给什么就发什么。
 * 没人点按钮时只轮询（15 秒一次，后台暂停），账本照旧由用户手动决定。
 */
function InboxCard({ onResolved }: { onResolved: () => void }) {
  const [snapshot, setSnapshot] = useState<{ data: InboxResponse; at: number }>({ data: EMPTY_INBOX, at: 0 });
  const [now, setNow] = useState(() => Date.now());
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  /** 行内状态：`expired`（410 或倒计时归零）/ `conflict`（409）/ `missing`（404）。 */
  const [notices, setNotices] = useState<Record<string, 'expired' | 'conflict' | 'missing'>>({});
  /** 已因「倒计时归零」补拉过的 id：过期项仍留在列表里，不记账会每秒重拉一次。 */
  const reloaded = useRef<Set<string>>(new Set());
  /** 勾选中的 id（裸 id：`pa_` 前缀自己就能区分来源，不必拼 source）。 */
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  /** 批量结果摘要：成功几条、失败几条、失败按原因码分开数。 */
  const [batchNote, setBatchNote] = useState('');

  const load = useCallback(async () => {
    try {
      const data = await api.approvalsInbox();
      const at = Date.now();
      setSnapshot({ data, at });
      setNow(at);
      setError('');
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : '读取待确认列表失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => { if (!document.hidden) void load(); }, INBOX_POLL_MS);
    const onVisible = () => { if (!document.hidden) void load(); };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [load]);

  const counting = snapshot.data.items.some(item => item.remainingMs != null);

  // 只有存在会过期的项时才走秒表：空收件箱、或全是工具审批时不白渲染。
  useEffect(() => {
    if (!counting) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [counting]);

  // 归零后补拉一次（每条只补一次），让页面动作按后端事实显示「已失效」。
  useEffect(() => {
    if (!snapshot.at) return;
    const gone = snapshot.data.items.filter(item =>
      secondsLeft(item, snapshot.at, now) === 0 && !reloaded.current.has(item.id));
    if (!gone.length) return;
    for (const item of gone) reloaded.current.add(item.id);
    void load();
  }, [snapshot, now, load]);

  const resolve = async (item: InboxItem, approve: boolean) => {
    const key = `${item.source}:${item.id}`;
    setBusy(item.id);
    setError('');
    try {
      // 端点与 body 都由后端算好（0.53.0 统一是 POST /api/approvals/resolve），这里原样发送。
      await api.inboxResolve(resolveCall(item, approve));
      setNotices(prev => {
        if (!(key in prev)) return prev;
        const next = { ...prev };
        delete next[key];
        return next;
      });
      reloaded.current.delete(item.id);
      await load();
      onResolved();
    } catch (cause) {
      // 410 / 409 / 404 各有各的意思，行内说清楚，不要并成一句「失败了」。
      const status = cause instanceof ApiError ? cause.status : 0;
      if (status === 410) setNotices(prev => ({ ...prev, [key]: 'expired' }));
      else if (status === 409) setNotices(prev => ({ ...prev, [key]: 'conflict' }));
      else if (status === 404) setNotices(prev => ({ ...prev, [key]: 'missing' }));
      else setError(cause instanceof Error ? cause.message : '这条没能处理，刷新后再看一眼');
    } finally {
      setBusy('');
    }
  };

  /**
   * 批量裁决：一次把选中的几条处理掉。
   *
   * 成功的那几条从表里消失，失败的（过期 / 已被别处处理）继续留在勾选里——这样
   * 用户看一眼就知道「还剩这几条要管」，不用自己在列表里重新找。
   * 请求本身不合法（空选、>200 条）后端才回 4xx，这里按普通错误条显示。
   */
  const resolveBatch = async (approve: boolean) => {
    // 只发「现在还在表里」的：轮询把某条收走之后，选中的陈旧 id 只会换回一条 not_found。
    const ids = [...selected].filter(id => items.some(item => item.id === id));
    if (!ids.length) return;
    setBatchBusy(true);
    setError('');
    setBatchNote('');
    try {
      const result: InboxBatchResult = await api.inboxResolveBatch(ids, approve ? 'allow' : 'deny');
      const failed = result.results.filter(row => !row.ok);
      const byCode = failed.reduce<Record<string, number>>((acc, row) => {
        const code = row.code ?? 'internal';
        acc[code] = (acc[code] ?? 0) + 1;
        return acc;
      }, {});
      const detail = Object.entries(byCode)
        .map(([code, count]) => `${CODE_TEXT[code] ?? code} ${count}`)
        .join('、');
      const verb = approve ? '允许' : '拒绝';
      setBatchNote(failed.length
        ? `批量${verb}：成功 ${result.summary.ok} 条，没成 ${failed.length} 条（${detail}），没成的还在选中里`
        : `批量${verb}：${result.summary.ok} 条已处理`);
      setSelected(new Set(failed.map(row => row.id)));
      await load();
      onResolved();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : '批量处理没能发出去');
    } finally {
      setBatchBusy(false);
    }
  };

  const { items, counts } = snapshot.data;
  // 可勾选的只有「现在还真能裁决」的行：过期/已处理的勾上只会让批量整批白跑。
  const pickable = items.filter(item => {
    const key = `${item.source}:${item.id}`;
    const left = secondsLeft(item, snapshot.at, now);
    return notices[key] !== 'expired' && notices[key] !== 'missing' && (left == null || left > 0);
  });
  const picked = [...selected].filter(id => items.some(item => item.id === id));
  const allPicked = pickable.length > 0 && pickable.every(item => selected.has(item.id));
  const toggleOne = (id: string) => setSelected(prev => {
    const next = new Set(prev);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    return next;
  });
  const toggleAll = () => setSelected(allPicked ? new Set() : new Set(pickable.map(item => item.id)));
  return <section className="audit-inbox" role="status" aria-busy={loading} aria-label="待确认收件箱">
    <header className="audit-inbox-head">
      <div className="audit-inbox-title">
        <h2><Inbox size={15}/> 待确认</h2>
        <small>工具审批与页面动作都在这里；处理完这条就从表里消失，不用跑两个页面找。</small>
      </div>
      <div className="audit-inbox-counts">
        {/* 全选放在表头（而不是批量条里）：没勾任何东西时批量条不渲染，勾选入口不能跟着消失。 */}
        <label className="audit-inbox-pickall" title={pickable.length ? '勾上所有现在还能裁决的条目' : '现在没有可裁决的条目'}>
          <input type="checkbox" aria-label="全选可裁决项" checked={allPicked}
            onChange={toggleAll} disabled={batchBusy || !pickable.length}/>
          <span>全选</span>
        </label>
        <span className="audit-inbox-pill" data-source="tool">工具审批 <b>{counts.tool}</b></span>
        <span className="audit-inbox-pill" data-source="page">页面动作 <b>{counts.page}</b></span>
      </div>
    </header>
    {/* 批量条只在勾了东西时出现：平时不占地方，也不用解释「为什么按钮是灰的」。 */}
    {picked.length > 0 && <div className="audit-inbox-batch" role="group" aria-label="批量处理选中项">
      <span className="audit-inbox-batch-count">已选 <b>{picked.length}</b> 条</span>
      <div className="audit-inbox-batch-actions">
        <button type="button" className="button secondary audit-inbox-batch-allow"
          disabled={batchBusy} onClick={() => void resolveBatch(true)}>{batchBusy ? '处理中…' : '批量允许'}</button>
        <button type="button" className="button secondary audit-inbox-batch-deny"
          disabled={batchBusy} onClick={() => void resolveBatch(false)}>{batchBusy ? '处理中…' : '批量拒绝'}</button>
        <button type="button" className="button ghost audit-inbox-batch-clear"
          disabled={batchBusy} onClick={() => { setSelected(new Set()); setBatchNote(''); }}>清除选择</button>
      </div>
    </div>}
    {batchNote && <p className="audit-inbox-batch-note" role="status" aria-live="polite">{batchNote}</p>}
    {error && <p className="audit-inbox-error">{error}</p>}
    {items.length ? <ul className="audit-inbox-list">
      {items.map(item => {
        const key = `${item.source}:${item.id}`;
        const left = secondsLeft(item, snapshot.at, now);
        const notice = notices[key];
        // 倒计时归零或后端已经回 410：这行变灰、按钮禁用，但保留到下一次轮询把它收走。
        const dead = notice === 'expired' || (left != null && left <= 0);
        const noteText = notice === 'conflict' ? CONFLICT_TEXT : notice === 'missing' ? MISSING_TEXT : '';
        const session = item.sessionTitle ?? (item.sessionId ? `${item.sessionId.slice(0, 12)}…` : '—');
        return <li className="audit-inbox-row" key={key} data-source={item.source} data-expired={dead}>
          <input type="checkbox" className="audit-inbox-pick" aria-label={`选择 ${item.title}`}
            checked={selected.has(item.id)} disabled={dead || notice === 'missing' || batchBusy}
            onChange={() => toggleOne(item.id)}/>
          <div className="audit-inbox-body">
            <p className="audit-inbox-headline">
              <span className="audit-inbox-source">{item.source === 'tool' ? '工具' : '页面'}</span>
              <span className="audit-inbox-name" title={item.title}>{item.title}</span>
            </p>
            <p className="audit-inbox-meta">
              <code className="audit-inbox-subject" title={item.subject}>{item.subject}</code>
              <span className="audit-inbox-session" title={item.sessionTitle ?? item.sessionId ?? undefined}>{session}</span>
              <span className="audit-inbox-left" data-expired={dead}
                title={item.expiresAt ? `到期时间 ${stamp(item.expiresAt)}` : '这一条不会自动过期'}>
                {dead ? EXPIRED_TEXT : remainingLabel(left)}
              </span>
            </p>
            {item.detail && <p className="audit-inbox-detail" title={item.detail}>{item.detail}</p>}
            {noteText && <p className="audit-inbox-notice" role="status" aria-live="polite">{noteText}</p>}
          </div>
          <div className="audit-inbox-actions">
            <button type="button" className="button secondary audit-inbox-allow"
              disabled={busy === item.id || dead || notice === 'missing'}
              onClick={() => void resolve(item, true)}><Check size={13}/> 允许</button>
            <button type="button" className="button secondary audit-inbox-deny"
              disabled={busy === item.id || dead || notice === 'missing'}
              onClick={() => void resolve(item, false)}><X size={13}/> 拒绝</button>
          </div>
        </li>;
      })}
    </ul> : <p className="audit-inbox-empty">现在没有等你决定的事。</p>}
  </section>;
}

export function AuditPage() {
  const [kind, setKind] = useState<KindFilter>('all');
  const [denyOnly, setDenyOnly] = useState(() => new URLSearchParams(location.search).get('action') === 'deny');
  const [sessionId, setSessionId] = useState(() => new URLSearchParams(location.search).get('session') ?? '');
  const [appliedSession, setAppliedSession] = useState(sessionId.trim());
  const [subject, setSubject] = useState(() => new URLSearchParams(location.search).get('subject') ?? '');
  const [since, setSince] = useState(() => new URLSearchParams(location.search).get('since') ?? '');
  const [range, setRange] = useState<RangeKey | 'custom'>(() => detectRange(since));
  const [pageSize] = useState(initialPageSize);
  const [items, setItems] = useState<ApprovalAuditEvent[]>([]);
  const [nextCursor, setNextCursor] = useState<number | null>(null);
  const [total, setTotal] = useState(0);
  const [expanded, setExpanded] = useState<Set<number>>(new Set());
  const [rollup, setRollup] = useState<ApprovalAuditRollup | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [summaryLoading, setSummaryLoading] = useState(true);
  const [error, setError] = useState('');
  const [summaryError, setSummaryError] = useState('');
  const [tick, setTick] = useState(0);
  const [exportOpen, setExportOpen] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [bundleExporting, setBundleExporting] = useState(false);
  const [notice, setNotice] = useState('');
  const exportRef = useRef<HTMLDivElement | null>(null);

  // 导出菜单：点空白处或按 Escape 收起。以前只能再点一次按钮，菜单会一直挂在那里挡住下面的卡。
  useEffect(() => {
    if (!exportOpen) return;
    const onPointer = (event: MouseEvent) => {
      if (!exportRef.current?.contains(event.target as Node)) setExportOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setExportOpen(false);
    };
    document.addEventListener('mousedown', onPointer);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onPointer);
      document.removeEventListener('keydown', onKey);
    };
  }, [exportOpen]);

  // 第一页：过滤条件变化或刷新时重取。游标分页只追加，不重建整表。
  useEffect(() => {
    let alive = true;
    setLoading(true);
    setExpanded(new Set());
    api.auditPage({
      kind: kind === 'all' ? undefined : kind,
      action: denyOnly ? 'deny' : undefined,
      sessionId: appliedSession || undefined,
      subject: subject || undefined,
      since: since || undefined,
      limit: pageSize,
    }).then(page => {
      if (!alive) return;
      setItems(page.items);
      setNextCursor(page.nextCursor);
      setTotal(page.total);
      setError('');
    }, cause => {
      if (alive) setError(cause instanceof Error ? cause.message : '读取审批日志失败');
    }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [kind, denyOnly, appliedSession, subject, since, pageSize, tick]);

  const loadMore = async () => {
    if (nextCursor == null || loadingMore) return;
    setLoadingMore(true);
    try {
      const page = await api.auditPage({
        kind: kind === 'all' ? undefined : kind,
        action: denyOnly ? 'deny' : undefined,
        sessionId: appliedSession || undefined,
        subject: subject || undefined,
        since: since || undefined,
        limit: pageSize,
        cursor: nextCursor,
      });
      setItems(current => {
        const seen = new Set(current.map(event => event.id));
        return [...current, ...page.items.filter(event => !seen.has(event.id))];
      });
      setNextCursor(page.nextCursor);
      setTotal(page.total);
      setError('');
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : '加载更多失败');
    } finally {
      setLoadingMore(false);
    }
  };

  const toggleExpanded = (id: number) => setExpanded(current => {
    const next = new Set(current);
    if (next.has(id)) next.delete(id); else next.add(id);
    return next;
  });

  // 概览不跟 subject 走：点了表格行只筛下面的列表，表格本身要一直在。
  useEffect(() => {
    let alive = true;
    setSummaryLoading(true);
    api.auditSummary({
      kind: kind === 'all' ? undefined : kind,
      sessionId: appliedSession || undefined,
      since: since || undefined,
    }).then(value => {
      if (!alive) return;
      setRollup(value);
      setSummaryError('');
    }, cause => {
      if (alive) setSummaryError(cause instanceof Error ? cause.message : '读取概览失败');
    }).finally(() => { if (alive) setSummaryLoading(false); });
    return () => { alive = false; };
  }, [kind, appliedSession, since, tick]);

  // 浏览器前进/后退时 URL 变了但页面不重挂，手动把两个可分享参数追回来。
  useEffect(() => {
    const restore = () => {
      const search = new URLSearchParams(location.search);
      const nextSince = search.get('since') ?? '';
      setSince(nextSince);
      setRange(detectRange(nextSince));
      setSubject(search.get('subject') ?? '');
      setDenyOnly(search.get('action') === 'deny');
    };
    window.addEventListener('popstate', restore);
    return () => window.removeEventListener('popstate', restore);
  }, []);

  /**
   * `?since=`、`?subject=`、`?action=` 是页面状态：分享 / 刷新 / 跳回来都能还原。
   *
   * 三个参数都必须由调用方给出**最新值**：早先这里读的是闭包里的 `since`，
   * 先点范围 chip 再点「只看被拒绝」时，第二次 replaceState 会用旧的空 `since`
   * 把地址栏里刚写进去的范围抹掉（分享出去的链接就丢了时间范围）。
   */
  const syncUrl = useCallback((nextSince: string, nextSubject: string, nextDeny: boolean) => {
    const search = new URLSearchParams(location.search);
    if (nextSince) search.set('since', nextSince); else search.delete('since');
    if (nextSubject) search.set('subject', nextSubject); else search.delete('subject');
    if (nextDeny) search.set('action', 'deny'); else search.delete('action');
    const qs = search.toString();
    history.replaceState(null, '', `${location.pathname}${qs ? `?${qs}` : ''}${location.hash}`);
  }, []);

  const applyFilters = useCallback(() => {
    setAppliedSession(sessionId.trim());
  }, [sessionId]);

  const applyRange = (key: RangeKey) => {
    const preset = rangePresets.find(item => item.key === key);
    const next = preset?.ms ? new Date(Date.now() - preset.ms).toISOString() : '';
    setRange(key);
    setSince(next);
    syncUrl(next, subject, denyOnly);
  };

  const toggleSubject = (value: string) => {
    const next = subject === value ? '' : value;
    setSubject(next);
    syncUrl(since, next, denyOnly);
  };

  const toggleDenyOnly = () => {
    const next = !denyOnly;
    setDenyOnly(next);
    syncUrl(since, subject, next);
  };

  const refresh = () => setTick(value => value + 1);

  const exportAudit = async (format: 'json' | 'csv') => {
    setExportOpen(false);
    setExporting(true);
    setNotice('');
    try {
      const { blob, truncated } = await api.auditExport({
        kind: kind === 'all' ? undefined : kind,
        sessionId: appliedSession || undefined,
        subject: subject || undefined,
        since: since || undefined,
      }, format);
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement('a');
      anchor.href = url;
      anchor.download = `lumen-audit-${new Date().toISOString().slice(0, 10)}.${format}`;
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
      setNotice(truncated ? `已导出 ${format.toUpperCase()}：超过 5000 条，只含最近 5000 条` : `已导出 ${format.toUpperCase()}`);
    } catch (cause) {
      setNotice(cause instanceof Error ? cause.message : '导出失败');
    } finally {
      setExporting(false);
    }
  };

  /**
   * 诊断包：拉一次 `GET /api/diagnostics`（后端已经脱敏：没有密钥、没有消息正文），
   * 原样落成一个 JSON 文件发给维护者。3 秒后自动收提示，不挡住下面的表格。
   */
  const exportDiagnostics = async () => {
    setExportOpen(false);
    setBundleExporting(true);
    setNotice('');
    try {
      const bundle = await api.diagnostics();
      const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: 'application/json' });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement('a');
      anchor.href = url;
      anchor.download = `lumen-diagnostics-${new Date().toISOString().slice(0, 10)}.json`;
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
      setNotice('已导出诊断包');
      window.setTimeout(() => setNotice(current => current === '已导出诊断包' ? '' : current), 3000);
    } catch (cause) {
      setNotice(cause instanceof Error ? cause.message : '导出诊断包失败');
    } finally {
      setBundleExporting(false);
    }
  };

  const totals = rollup?.totals;
  const bySubject = rollup?.bySubject ?? [];
  const byDay = rollup?.byDay ?? [];
  const hasMore = nextCursor !== null;
  const loaded = loading && !items.length ? '读取中…' : `已加载 ${items.length} / 共 ${total} 条`;
  const shownError = error || summaryError;

  return <section className="section-page audit-page"><div className="page-inner audit-shell">
    <header className="audit-hero">
      <div>
        <span className="audit-kicker"><ScrollText size={15}/> 审批日志</span>
        <h1>谁在什么时候批准了什么</h1>
        <p>工具审批与插件能力授权汇在同一本账里，只追加、不可修改；最多保留最近 5000 条。</p>
      </div>
      <div className="audit-hero-actions">
        <div className="audit-export" ref={exportRef}>
          <button type="button" className="button secondary audit-export-trigger" aria-haspopup="menu"
            aria-expanded={exportOpen} onClick={() => setExportOpen(open => !open)} disabled={exporting}>
            <Download size={14}/> {exporting ? '导出中…' : '导出'} <ChevronDown size={13}/>
          </button>
          {exportOpen && <div className="audit-export-menu" role="menu" aria-label="导出审批日志">
            <button type="button" role="menuitem" onClick={() => void exportAudit('json')}>
              JSON<small>过滤条件 + 完整记录</small>
            </button>
            <button type="button" role="menuitem" onClick={() => void exportAudit('csv')}>
              CSV<small>Excel 直接打开（UTF-8 BOM）</small>
            </button>
          </div>}
        </div>
        <button type="button" className="button secondary audit-diagnostics-trigger" onClick={() => void exportDiagnostics()}
          disabled={bundleExporting}>
          <FileJson size={14}/> {bundleExporting ? '导出中…' : '导出诊断包'}
        </button>
        <button type="button" className="button secondary" onClick={refresh} disabled={loading || summaryLoading}><RefreshCw size={14}/> 刷新</button>
      </div>
    </header>
    {notice && <p className="audit-notice" role="status">{notice}</p>}

    <InboxCard onResolved={refresh}/>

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
                  <td><code className="audit-table-subject" title={bucket.subject}>
                    <a className="audit-link" href={bucket.kind === 'plugin'
                      ? `/plugins?plugin=${encodeURIComponent(pluginIdOf(bucket.subject))}`
                      : `/audit?subject=${encodeURIComponent(bucket.subject)}`}
                      onClick={event => event.stopPropagation()}>{bucket.subject}</a>
                  </code></td>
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
      <div className="audit-range" role="group" aria-label="时间范围">
        <span className="audit-range-label">时间</span>
        {rangePresets.map(item => <button key={item.key} type="button" className="audit-chip" data-active={range === item.key}
          aria-pressed={range === item.key} onClick={() => applyRange(item.key)}>{item.label}</button>)}
        {range === 'custom' && <button type="button" className="audit-chip audit-chip-custom" data-active="true"
          title={since} onClick={() => applyRange('all')}>自定义 ×</button>}
      </div>
      <div className="audit-chips" role="group" aria-label="类型">
        {(['all', 'tool', 'plugin'] as const).map(value => <button key={value} type="button" className="audit-chip" data-active={kind === value} aria-pressed={kind === value}
          onClick={() => { setKind(value); setSubject(''); syncUrl(since, '', denyOnly); }}>{value === 'all' ? '全部' : kindLabels[value]}</button>)}
      </div>
      {subject && <button type="button" className="audit-chip audit-chip-subject" data-active="true"
        onClick={() => { setSubject(''); syncUrl(since, '', denyOnly); }} title="清除对象筛选">对象：{subject} ×</button>}
      <button type="button" className="audit-chip audit-chip-deny" data-active={denyOnly}
        aria-pressed={denyOnly} onClick={toggleDenyOnly} title="只筛下面的列表，不影响上方概览">
        <ShieldX size={13}/> 只看被拒绝
      </button>
      <label className="field audit-session"><span>会话</span><input value={sessionId} onChange={event => setSessionId(event.target.value)} onKeyDown={event => { if (event.key === 'Enter') applyFilters(); }} placeholder="留空看全部，或填会话 ID" spellCheck={false}/></label>
      <button type="button" className="button secondary" onClick={applyFilters}>筛选</button>
    </div>

    {shownError && <p className="audit-error" role="status">{shownError}</p>}

    <div className="audit-list" aria-live="polite">
      <div className="audit-list-head"><span>{loaded}</span><small>{subject ? `对象 ${subject} · ` : ''}{denyOnly ? '只看拒绝 · ' : ''}倒序 · 每页 {pageSize} 条 · 只读</small></div>
      {!loading && !items.length && <p className="audit-empty">{subject ? `对象 ${subject} 没有记录` : denyOnly ? '没有被拒绝的记录' : '还没有记录：工具审批与插件授权会出现在这里'}</p>}
      {items.map(event => {
        const open = expanded.has(event.id);
        const raw = event.meta ?? '（这条记录没有 meta）';
        return <article className="audit-row" key={event.id} data-expanded={open}>
          <time className="audit-time" dateTime={event.at} title={event.at}>{stamp(event.at)}</time>
          <span className="audit-kind" data-kind={event.kind}>{event.kind === 'tool' ? <Terminal size={13}/> : <ShieldCheck size={13}/>}{kindLabels[event.kind] ?? event.kind}</span>
          <span className="audit-action" data-action={event.action}>{actionLabels[event.action] ?? event.action}</span>
          <code className="audit-subject" title={event.subject}>
            {event.kind === 'plugin'
              ? <a className="audit-link" href={`/plugins?plugin=${encodeURIComponent(pluginIdOf(event.subject))}`}>{event.subject}</a>
              : event.subject}
          </code>
          <span className="audit-session" title={event.sessionTitle ?? event.sessionId ?? undefined}>
            {event.sessionId
              ? <a className="audit-link" href={`/?session=${encodeURIComponent(event.sessionId)}`}>{sessionLabel(event)}</a>
              : '—'}
          </span>
          <span className="audit-note" title={event.note ?? undefined}>{event.note ?? '—'}</span>
          <button type="button" className="audit-expand" aria-expanded={open}
            aria-label={open ? '收起这一行详情' : '展开这一行详情'} onClick={() => toggleExpanded(event.id)}>
            <ChevronRight size={15}/>
          </button>
          {open && <div className="audit-detail">
            <p className="audit-detail-line">
              {event.kind === 'tool'
                ? <>工具 <code>{event.metaView.tool ?? event.subject}</code> · 参数 <code>{event.metaView.argumentsPreview ?? '{…}'}</code></>
                : <>能力 <code>{event.metaView.capability ?? event.subject.split(':')[1] ?? '—'}</code> · <code>{event.metaView.pluginId ?? pluginIdOf(event.subject)}</code></>}
              {event.metaView.callId && <span className="audit-detail-meta">调用 {event.metaView.callId}</span>}
              {event.metaView.grantedAtNote && <span className="audit-detail-meta">{event.metaView.grantedAtNote}</span>}
            </p>
            {event.metaView.rawInvalid && <p className="audit-detail-warn">meta 不是 JSON 对象，下面保留原文。</p>}
            <pre className="audit-detail-raw">{raw}</pre>
          </div>}
        </article>;
      })}
      {hasMore && <button type="button" className="button secondary audit-more" onClick={() => void loadMore()} disabled={loading || loadingMore}>{loadingMore ? '正在读取…' : `加载更多（还剩 ${Math.max(total - items.length, 0)} 条）`}</button>}
    </div>
  </div></section>;
}