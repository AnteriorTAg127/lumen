import { ArrowRight, Clock3, Copy, Download, Gauge, RefreshCw, Route, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { api } from '../../lib/api';
import { costApi } from '../../lib/costApi';
import { formatMs, formatUsdFromMicrousd } from '../../lib/format';
import type { LlmAttempt, TraceDetail, TraceSpan, TraceStatus, TurnTrace } from '../../lib/types.cost';
import type { Session } from '../../lib/types';
import { Waterfall } from './Waterfall';
import './traces.css';

const statusLabels: Record<TraceStatus, string> = { queued: '排队中', running: '运行中', complete: '已完成', error: '失败', canceled: '已取消', degraded: '已降级' };
const pageSize = 40;
const money = (microusd: number | null | undefined) => typeof microusd === 'number' ? formatUsdFromMicrousd(microusd, 6) : '—';
const stamp = (iso: string) => new Date(iso).toLocaleString('zh-CN', { hour12: false });
const numeric = (value: unknown) => typeof value === 'number' && Number.isFinite(value) ? value : undefined;
const str = (value: unknown) => typeof value === 'string' && value ? value : undefined;
const obj = (value: unknown) => value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
const spanNameLabels: Record<string, string> = {
  route: '选路', admit: '准入', backoff: '退避', dispatch: '请求', first_token: '首 token',
  stream: '流式', settle: '结算', tool: '工具', compact: '折叠', memory: '记忆',
};
const attributeLabels: Record<string, string> = {
  provider: '提供商', model: '模型', step: '步骤', attempt: '尝试', status: '状态', retry_in_ms: '重试等待',
  tokens_in: '输入 token', tokens_out: '输出 token', cache_read: '读取缓存', cost_microusd: '费用（微美元）',
  tool: '工具', reason: '原因', phase: '阶段', retryOf: '重试自', errorCode: '错误码', outcome: '结果',
};
const summaryOf = (trace: TurnTrace) => obj(trace.summary);

function Kpi({ label, value, hint }: { label: string; value: string; hint?: string }) {
  return <div className="trace-kpi"><span>{label}</span><strong>{value}</strong>{hint && <small>{hint}</small>}</div>;
}

export function TracesPage() {
  const [sessions, setSessions] = useState<Session[]>([]);
  // 空串 = 全部会话。默认不按会话过滤：轨迹页问的是「最近发生了什么」，
  // 而不是「某个会话发生了什么」；把默认值钉在「第一个 active 会话」上，
  // 会让页面上写着「12 条」而列表空着——数据在别的会话里。
  const [sessionId, setSessionId] = useState<string>(() => new URLSearchParams(location.search).get('session') ?? '');
  const [status, setStatus] = useState<TraceStatus | ''>('');
  const [items, setItems] = useState<TurnTrace[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [tick, setTick] = useState(0);
  const [selectedId, setSelectedId] = useState<string | undefined>(() => new URLSearchParams(location.search).get('trace') ?? undefined);

  useEffect(() => {
    api.sessions().then(rows => {
      setSessions(rows);
      // 旧 id（会话被删）或地址栏给的 id 不在列表里 → 退回「全部会话」，
      // 否则请求会 404 或返回空列表，页面看起来像坏了。
      setSessionId(current => (current && !rows.some(row => row.id === current) ? '' : current));
    }, () => setSessions([]));
  }, []);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    costApi.traces({ sessionId: sessionId || undefined, status: status || undefined, limit: pageSize }).then(result => {
      if (!alive) return;
      setItems(result.items);
      setError('');
      setSelectedId(current => current && result.items.some(row => row.id === current) ? current : result.items[0]?.id);
    }, cause => { if (alive) setError(cause instanceof Error ? cause.message : '读取轨迹失败'); }).finally(() => { if (alive) setLoading(false); });
    const timer = window.setInterval(() => { if (!document.hidden) setTick(value => value + 1); }, 5000);
    return () => { alive = false; window.clearInterval(timer); };
  }, [sessionId, status, tick]);

  const current = items.find(row => row.id === selectedId);
  const selectTrace = useCallback((id: string) => {
    setSelectedId(id);
    const search = new URLSearchParams(location.search);
    search.set('trace', id);
    if (sessionId) search.set('session', sessionId);
    history.replaceState({}, '', `/traces?${search.toString()}`);
  }, [sessionId]);

  return <section className="section-page traces-page"><div className="page-inner traces-shell">
    <header className="traces-hero">
      <div>
        <span className="traces-kicker"><Route size={15}/> 回合轨迹</span>
        <h1>一次回合里到底发生了什么</h1>
        <p>选路、准入、重试、首 token、流式、工具、结算——每一段都记在库里，可回放、可导出。</p>
      </div>
      <div className="traces-controls">
        <label className="field"><span>会话</span><select value={sessionId} onChange={event => { setSelectedId(undefined); setSessionId(event.target.value); }}><option value="">全部会话</option>{sessions.map(session => <option key={session.id} value={session.id}>{session.title}</option>)}</select></label>
        <label className="field"><span>状态</span><select value={status} onChange={event => setStatus(event.target.value as TraceStatus | '')}><option value="">全部</option>{Object.entries(statusLabels).map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
        <button type="button" className="button secondary" onClick={() => setTick(value => value + 1)}><RefreshCw size={14}/> 刷新</button>
      </div>
    </header>

    {error && <p className="traces-error" role="status">{error}</p>}

    <div className="traces-grid">
      <aside className="traces-list" aria-label="轨迹列表">
        <div className="traces-list-head"><span>{loading && !items.length ? '读取中…' : `${items.length} 条`}</span><small>最近 {pageSize} 条 · 每 5 秒自动刷新</small></div>
        {!loading && !items.length && <p className="traces-empty">{sessionId ? '这个会话还没有轨迹。发一条消息试试。' : '还没有任何回合轨迹。发一条消息试试。'}</p>}
        {items.map(row => {
          const summary = summaryOf(row);
          return <button key={row.id} type="button" className="traces-item" data-active={row.id === selectedId} data-status={row.status} onClick={() => selectTrace(row.id)}>
            <span className="traces-item-top"><i className="trace-dot"/><strong>{statusLabels[row.status] ?? row.status}</strong><small>{stamp(row.createdAt)}</small></span>
            <span className="traces-item-mid"><span><Clock3 size={12}/>{formatMs(row.durationMs)}</span><span><Gauge size={12}/>{numeric(summary.steps) ?? '—'} 步</span><span>{numeric(summary.attempts) ?? '—'} 次尝试</span></span>
            <span className="traces-item-foot"><code>{row.id.slice(0, 12)}</code><span>{money(numeric(summary.costMicrousd))}</span>{numeric(summary.switched) ? <span className="trace-switched">切换 {numeric(summary.switched)}</span> : null}</span>
          </button>;
        })}
      </aside>
      <div className="traces-workbench">
        {current ? <TraceWorkbench trace={current} revision={tick}/> : <p className="traces-empty">{loading ? '正在读取轨迹…' : '选择左侧一条轨迹查看详情。'}</p>}
      </div>
    </div>
  </div></section>;
}

function TraceWorkbench({ trace, revision }: { trace: TurnTrace; revision: number }) {
  const [detail, setDetail] = useState<TraceDetail>();
  const [state, setState] = useState<'loading' | 'ready' | 'error'>('loading');
  const [message, setMessage] = useState('');
  const [picked, setPicked] = useState<TraceSpan>();
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    let alive = true;
    setState('loading');
    costApi.trace(trace.id).then(result => {
      if (!alive) return;
      setDetail(result);
      setState('ready');
      setPicked(current => current && result.spans.some(span => span.id === current.id) ? current : result.spans[0]);
    }, cause => {
      if (!alive) return;
      setMessage(cause instanceof Error ? cause.message : '读取轨迹详情失败');
      setState('error');
    });
    return () => { alive = false; };
  }, [trace.id, revision]);

  const summary = summaryOf(trace);
  const attempts = detail?.attempts ?? [];
  const spans = detail?.spans ?? [];
  const tokens = useMemo(() => {
    const usage = obj(attempts[0]?.usage);
    return {
      input: attempts.reduce((sum, item) => sum + (numeric(obj(item.usage).promptTokens) ?? numeric(obj(item.usage).tokens_in) ?? 0), 0)
        || numeric(usage.promptTokens) || 0,
      cached: attempts.reduce((sum, item) => sum + (numeric(obj(item.usage).cachedTokens) ?? numeric(obj(item.usage).cache_read) ?? 0), 0),
      output: attempts.reduce((sum, item) => sum + (numeric(obj(item.usage).completionTokens) ?? numeric(obj(item.usage).tokens_out) ?? 0), 0),
    };
  }, [attempts]);
  const firstToken = spans.find(span => span.name === 'first_token')?.durationMs;
  const copy = () => {
    void navigator.clipboard?.writeText(trace.id).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1600); }, () => undefined);
  };
  const download = () => {
    if (!detail) return;
    const url = URL.createObjectURL(new Blob([JSON.stringify(detail, null, 2)], { type: 'application/json' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = `trace-${trace.id}.json`;
    link.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  const selectedAttempt = picked ? attempts.find(item => item.id === str(picked.attrs?.attempt) || item.id === str(picked.attrs?.attemptId)) : undefined;

  return <article className="trace-board" data-status={trace.status}>
    <header className="trace-board-head">
      <div>
        <span className="trace-badge" data-trace-status={trace.status}>{statusLabels[trace.status] ?? trace.status}</span>
        <button type="button" className="trace-id" onClick={copy} title="复制轨迹 ID"><code>{trace.id}</code><Copy size={12}/>{copied ? <em>已复制</em> : null}</button>
        <p className="trace-meta">{stamp(trace.createdAt)}{trace.finishedAt ? ` → ${stamp(trace.finishedAt)}` : ' · 进行中'}{trace.errorCode ? ` · ${trace.errorCode}` : ''}</p>
      </div>
      <div className="trace-board-actions">
        <button type="button" className="button secondary" onClick={() => setPicked(undefined)} disabled={!picked}><X size={14}/> 取消选中</button>
        <button type="button" className="button secondary" onClick={download} disabled={state !== 'ready'}><Download size={14}/> 导出 JSON</button>
      </div>
    </header>

    <div className="trace-kpis">
      <Kpi label="总耗时" value={formatMs(trace.durationMs)} hint={trace.durationMs ? undefined : '未结束'}/>
      <Kpi label="首 token" value={firstToken === undefined ? '—' : formatMs(firstToken)} hint={trace.durationMs && firstToken ? `${Math.round((firstToken / trace.durationMs) * 100)}% 等待` : undefined}/>
      <Kpi label="步骤 / 尝试" value={`${numeric(summary.steps) ?? '—'} / ${numeric(summary.attempts) ?? (attempts.length || '—')}`}/>
      <Kpi label="切换模型" value={numeric(summary.switched) ? String(numeric(summary.switched)) : '无'}/>
      <Kpi label="输入 / 缓存" value={`${tokens.input || '—'} / ${tokens.cached || 0}`} hint={tokens.input ? `${Math.round((tokens.cached / Math.max(1, tokens.input)) * 100)}% 命中` : undefined}/>
      <Kpi label="输出 token" value={String(tokens.output || 0)}/>
      <Kpi label="费用" value={money(numeric(summary.costMicrousd))}/>
      <Kpi label="阶段数" value={String(spans.length)}/>
    </div>

    {state === 'error' && <p className="traces-error" role="status">{message}</p>}
    {state === 'loading' && <p className="traces-empty">正在读取阶段与尝试…</p>}

    {state === 'ready' && <>
      <section className="trace-section">
        <h2>阶段瀑布</h2>
        <Waterfall spans={spans} durationMs={trace.durationMs} selectedId={picked?.id} onSelect={setPicked}/>
      </section>

      {picked && <section className="trace-section trace-span-detail">
        <h2>{spanNameLabels[picked.name] ?? picked.name}<small>+{formatMs(picked.startOffsetMs)} · 耗时 {formatMs(picked.durationMs)} · {picked.status}</small></h2>
        <div className="trace-attrs">{Object.entries(picked.attrs ?? {}).filter(([key]) => attributeLabels[key] || ['providerId', 'modelId', 'promptTokens', 'completionTokens'].includes(key)).map(([key, value]) => <div key={key}><span>{attributeLabels[key] ?? key}</span><code>{typeof value === 'string' || typeof value === 'number' ? String(value) : JSON.stringify(value)}</code></div>)}</div>
        {selectedAttempt && <p className="trace-note">这条阶段属于尝试 <code>{selectedAttempt.id.slice(0, 10)}</code>（{selectedAttempt.providerId} / {selectedAttempt.modelId} · 第 {selectedAttempt.step} 步 · {selectedAttempt.phase}）。</p>}
      </section>}

      <section className="trace-section">
        <h2>尝试账本<small>{attempts.length} 条</small></h2>
        {!attempts.length ? <p className="traces-empty">这条轨迹没有远程尝试（例如 Mock 提供商或直接失败）。</p> :
          <div className="trace-table-wrap"><table className="trace-table">
            <thead><tr><th>#</th><th>步骤</th><th>阶段</th><th>提供商 / 模型</th><th>结果</th><th>输入</th><th>缓存</th><th>输出</th><th>费用</th><th>重试自</th></tr></thead>
            <tbody>{attempts.map((item: LlmAttempt) => {
              const usage = obj(item.usage);
              return <tr key={item.id} data-outcome={item.outcome ?? ''}>
                <td><code>{item.id.slice(0, 8)}</code></td>
                <td>{item.step}</td>
                <td>{item.phase}</td>
                <td><span className="trace-model">{item.providerId.slice(0, 10)}<ArrowRight size={11}/>{item.modelId}</span></td>
                <td>{item.outcome ?? item.phaseState}{item.errorCode ? ` · ${item.errorCode}` : ''}</td>
                <td>{numeric(usage.promptTokens) ?? numeric(usage.tokens_in) ?? item.usedTokens}</td>
                <td>{numeric(usage.cachedTokens) ?? numeric(usage.cache_read) ?? 0}</td>
                <td>{numeric(usage.completionTokens) ?? numeric(usage.tokens_out) ?? 0}</td>
                <td>{money(item.usedMicrousd)}</td>
                <td>{item.retryOf ? <code>{item.retryOf.slice(0, 8)}</code> : '—'}</td>
              </tr>;
            })}</tbody>
          </table></div>}
      </section>
    </>}
  </article>;
}
