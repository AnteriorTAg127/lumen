import { ChevronDown, ChevronRight, Download, RotateCcw } from 'lucide-react';
import { formatMs, formatUsdFromMicrousd } from '../../lib/format';
import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { costApi } from '../../lib/costApi';
import type { LlmAttempt, TraceDetail as TraceRecord, TraceSpan, TraceStatus, TurnTrace } from '../../lib/types.cost';
import './Trace.css';

export const traceStatusLabels: Record<TraceStatus, string> = {
  queued: '排队中', running: '运行中', complete: '已完成', error: '失败', canceled: '已取消', degraded: '已降级',
};
export const traceActive = (status: TraceStatus | undefined) => status === 'running' || status === 'queued';
export const traceMs = formatMs;
export const traceTime = (value: string) => new Date(value).toLocaleString('zh-CN', { hour12: false });
const traceMoney = (microusd?: number | null) => formatUsdFromMicrousd(microusd, 6);
const traceError = (error: unknown) => error instanceof Error ? error.message : '读取失败，请重试。';
const obj = (value: unknown): Record<string, unknown> => value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
const string = (value: unknown) => typeof value === 'string' && value ? value : undefined;
const numeric = (value: unknown) => typeof value === 'number' ? value : undefined;
export const traceCost = (trace: TurnTrace) => traceMoney(numeric(obj(trace.summary).costMicrousd));
export const traceAttempts = (trace: TurnTrace) => numeric(obj(trace.summary).attempts);
const spanStatuses: Record<string, string> = { ...traceStatusLabels, ok: '正常', skipped: '已跳过', failed: '失败' };
const spanFields: Record<string, string> = {
  provider: '提供商', model: '模型', step: '步骤', attempt: '尝试 ID', status: '状态', retry_in_ms: '重试等待', tokens_in: '输入 token', tokens_out: '输出 token', cache_read: '读取缓存 token', cost_microusd: '费用', tool: '工具', reason: '原因',
  attemptId: '尝试 ID', providerId: '提供商', modelId: '模型', retryOf: '重试自', httpStatus: 'HTTP 状态', usageSource: '用量来源', promptTokens: '输入 token', completionTokens: '输出 token', cachedTokens: '读取缓存 token', cacheWriteTokens: '写入缓存 token', reasoningTokens: '推理 token', costMicrousd: '费用',
};

export interface TraceDetailProps {
  traceId: string;
  revision?: number;
  initialTrace?: TurnTrace;
}

const safeFields = (value: unknown, keys: readonly string[]) => Object.fromEntries(keys.flatMap(key => {
  const field = obj(value)[key];
  return typeof field === 'number' || typeof field === 'string' || typeof field === 'boolean' ? [[key, field]] : [];
}));
function downloadTrace(detail: TraceRecord) {
  const { trace, spans, attempts } = detail;
  const payload = {
    trace: { ...trace, summary: safeFields(trace.summary, ['attempts', 'steps', 'switched', 'costMicrousd', 'truncated']) },
    spans: spans.map(span => ({ ...span, attrs: safeFields(span.attrs, Object.keys(spanFields)) })),
    attempts: attempts?.map(({ quote: _quote, usage, ...attempt }) => ({ ...attempt, usage: safeFields(usage, Object.keys(spanFields)) })),
  };
  const url = URL.createObjectURL(new Blob([JSON.stringify(payload, null, 2)], { type: 'application/json' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = `trace-${trace.id.replace(/[^a-zA-Z0-9_-]/g, '_')}.json`;
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function Values({ rows }: { rows: [string, ReactNode][] }) {
  return <dl className="trace-values">{rows.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value ?? '—'}</dd></div>)}</dl>;
}

export function TraceBadge({ status }: { status: TraceStatus }) {
  return <span className="trace-badge" data-trace-status={status}>{traceStatusLabels[status] ?? status}</span>;
}

function AttemptDetail({ attemptId, revision, active, inline }: { attemptId: string; revision: number; active: boolean; inline?: LlmAttempt }) {
  const [result, setResult] = useState<{ item?: LlmAttempt; error?: string }>({});
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    if (inline) return;
    let current = true;
    costApi.attempt(attemptId).then(item => { if (current) setResult({ item }); }, error => { if (current) setResult({ error: traceError(error) }); });
    return () => { current = false; };
  }, [attemptId, retry, revision, active, inline]);
  if (!inline && result.error) return <p className="trace-notice" role="status">尝试记录：{result.error} <button type="button" className="button secondary" onClick={() => setRetry(x => x + 1)}>重试</button></p>;
  const item = inline ?? result.item;
  if (!item) return <p className="trace-notice" role="status">正在读取尝试记录…</p>;
  const usage = obj(item.usage);
  return <Values rows={[
    ['提供商', item.providerId], ['模型', item.modelId], ['步骤 / 阶段', `${item.step} / ${item.phase}`], ['记账状态', item.phaseState],
    ['重试自', item.retryOf], ['结果', item.outcome], ['错误代码', item.errorCode], ['用量来源', item.billSource],
    ['输入 token', numeric(usage.promptTokens ?? usage.tokens_in)], ['输出 token', numeric(usage.completionTokens ?? usage.tokens_out)], ['读取缓存 token', numeric(usage.cachedTokens ?? usage.cache_read)],
    ['写入缓存 token', numeric(usage.cacheWriteTokens)], ['推理 token', numeric(usage.reasoningTokens)], ['已用 token', item.usedTokens],
    ['预留 token', item.reservedTokens], ['已用费用', traceMoney(item.usedMicrousd)], ['预留费用', traceMoney(item.reservedMicrousd)],
  ]}/>;
}

function Timeline({ spans, attempts, durationMs, revision, active }: { spans: TraceSpan[]; attempts?: LlmAttempt[]; durationMs: number | null | undefined; revision: number; active: boolean }) {
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());
  const [selectedId, select] = useState<string>();
  const { visible, parents } = useMemo(() => {
    const ids = new Set(spans.map(span => span.id));
    const children = new Map<string | undefined, TraceSpan[]>();
    for (const span of [...spans].sort((a, b) => a.startOffsetMs - b.startOffsetMs || a.id.localeCompare(b.id))) {
      const parent = span.parentId && ids.has(span.parentId) && span.parentId !== span.id ? span.parentId : undefined;
      const siblings = children.get(parent) ?? [];
      siblings.push(span);
      children.set(parent, siblings);
    }
    const visible: { span: TraceSpan; depth: number }[] = [];
    const visited = new Set<string>();
    const walk = (span: TraceSpan, depth: number, shown: boolean) => {
      if (visited.has(span.id)) return;
      visited.add(span.id);
      if (shown) visible.push({ span, depth });
      for (const child of children.get(span.id) ?? []) walk(child, depth + 1, shown && !collapsed.has(span.id));
    };
    for (const root of children.get(undefined) ?? []) walk(root, 0, true);
    for (const span of spans) walk(span, 0, true);
    return { visible, parents: children };
  }, [spans, collapsed]);
  const selected = visible.find(({ span }) => span.id === selectedId)?.span ?? visible[0]?.span;
  const extent = Math.max(1, durationMs ?? 0, ...spans.map(span => span.startOffsetMs + span.durationMs));
  const attrs = obj(selected?.attrs);
  const attemptId = string(attrs.attempt) ?? string(attrs.attemptId);
  return <>
    <div className="trace-waterfall-axis"><strong>阶段</strong><span><i>0 ms</i><i>{traceMs(extent)}</i></span></div>
    <ul className="trace-waterfall" aria-label="阶段耗时瀑布">{visible.map(({ span, depth }) => {
      const hasChildren = !!parents.get(span.id)?.length;
      const expanded = !collapsed.has(span.id);
      return <li key={span.id} className="trace-span" data-selected={span.id === selected?.id}>
        <div className="trace-span-label" style={{ paddingInlineStart: Math.min(depth, 6) * 12 }}>
          {hasChildren ? <button type="button" className="icon-button trace-branch" aria-label={`${expanded ? '折叠' : '展开'} ${span.name}`} aria-expanded={expanded} onClick={() => setCollapsed(current => { const next = new Set(current); if (next.has(span.id)) next.delete(span.id); else next.add(span.id); return next; })}>{expanded ? <ChevronDown size={14}/> : <ChevronRight size={14}/>}</button> : <span className="trace-branch"/>}
          <button type="button" className="trace-span-select" aria-pressed={span.id === selected?.id} onClick={() => select(span.id)}><strong>{span.name}</strong><small>{spanStatuses[span.status] ?? span.status}</small></button>
        </div>
        <div className="trace-span-duration" title={`开始 +${traceMs(span.startOffsetMs)} · 耗时 ${traceMs(span.durationMs)}`}>
          <div className="trace-track" aria-hidden="true"><span data-trace-name={span.name} data-trace-status={span.status} style={{ left: `${100 * span.startOffsetMs / extent}%`, width: `${100 * span.durationMs / extent}%`, transform: span.startOffsetMs === extent ? 'translateX(-100%)' : undefined }}/></div>
          <span>{traceMs(span.durationMs)}</span>
        </div>
      </li>;
    })}</ul>
    {selected && <section className="trace-selected" aria-label="所选阶段明细"><h3>{selected.name}</h3><Values rows={[
      ['状态', spanStatuses[selected.status] ?? selected.status], ['开始偏移', `+${traceMs(selected.startOffsetMs)}`], ['耗时', traceMs(selected.durationMs)],
      ...Object.entries(attrs).flatMap(([key, value]): [string, ReactNode][] => {
        if (!Object.hasOwn(spanFields, key) || (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean')) return [];
        const label = spanFields[key];
        return [[label, typeof value === 'number' && label === '费用' ? traceMoney(value) : typeof value === 'number' && key === 'retry_in_ms' ? traceMs(value) : String(value)]];
      }),
    ].filter((row, index, all) => all.findIndex(other => other[0] === row[0]) === index) as [string, ReactNode][]}/>
      {attemptId && <><h4>模型尝试与用量</h4><AttemptDetail key={attemptId} attemptId={attemptId} inline={attempts?.find(item => item.id === attemptId)} revision={revision} active={active}/></>}
    </section>}
  </>;
}

/** API-backed Trace summary and waterfall, embeddable in a drawer, modal or Inspector. */
export function TraceDetail(props: TraceDetailProps) {
  return <TraceDetailBody key={props.traceId} {...props}/>;
}

function TraceDetailBody({ traceId, revision = 0, initialTrace }: TraceDetailProps) {
  const [detail, setDetail] = useState<TraceRecord>();
  const [error, setError] = useState('');
  const [request, refresh] = useState(0);
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    let current = true;
    let pending = false;
    let active = true;
    const load = async () => {
      if (pending) return;
      pending = true;
      try {
        const result = await costApi.trace(traceId);
        active = traceActive(result.trace.status);
        if (current) { setDetail(result); setError(''); }
      } catch (error) {
        if (current) setError(traceError(error));
      } finally { pending = false; if (current) setLoading(false); }
    };
    setLoading(true);
    void load();
    const poll = () => { if (active && !document.hidden && document.hasFocus()) void load(); };
    const timer = window.setInterval(poll, 2_000);
    window.addEventListener('focus', poll);
    document.addEventListener('visibilitychange', poll);
    return () => { current = false; window.clearInterval(timer); window.removeEventListener('focus', poll); document.removeEventListener('visibilitychange', poll); };
  }, [traceId, revision, request]);
  const trace = detail?.trace ?? initialTrace;
  const summary = obj(trace?.summary);
  return <section className="trace-detail" aria-label="Trace 详情">
    <header className="trace-heading"><div><h2>Trace 详情</h2><code>{traceId}</code></div><div className="trace-detail-actions"><button type="button" className="button secondary" aria-label="下载 Trace JSON" disabled={!detail} onClick={() => detail && downloadTrace(detail)}><Download size={14}/> 下载 JSON</button><button type="button" className="icon-button" aria-label="刷新 Trace 详情" onClick={() => refresh(x => x + 1)}><RotateCcw size={15}/></button></div></header>
    {error && <p className="trace-notice error-label" role="status">{error}</p>}
    {!detail && loading && <p className="trace-notice" role="status">正在读取 Trace 详情…</p>}
    {trace && <><TraceBadge status={trace.status}/><Values rows={[
      ['会话', trace.sessionId], ['创建时间', traceTime(trace.createdAt)], ['总耗时', traceMs(trace.durationMs)], ['错误代码', trace.errorCode],
      ['模型尝试', numeric(summary.attempts)], ['步骤', numeric(summary.steps)], ['切换过模型', typeof summary.switched === 'boolean' ? (summary.switched ? '是' : '否') : undefined],
      ['费用', typeof summary.costMicrousd === 'number' ? traceMoney(summary.costMicrousd) : undefined],
    ]}/>{summary.truncated === true && <p className="trace-notice">阶段记录已截断。</p>}</>}
    {detail && (detail.spans.length ? <Timeline spans={detail.spans} attempts={detail.attempts} durationMs={detail.trace.durationMs} revision={revision} active={traceActive(trace?.status)}/>
      : <p className="trace-notice">{traceActive(trace?.status) ? '正在处理，阶段记录将在回合结束后写入。' : detail.trace.detailKept ? '此回合没有阶段记录。' : '此回合未保留阶段明细。'}</p>)}
  </section>;
}
