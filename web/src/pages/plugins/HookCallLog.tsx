/**
 * 钩子调用记录：最近 50 次「宿主 → 插件」回调的逐条证据。
 *
 * 和「运行时台账」的分工：那边是**汇总数字**（跑了几趟、几次被拦），这边是**每一次**——
 * 时间是几秒、哪个钩子点、放行还是拦下、花多久、哪个会话与工具、到底看到了哪些键。
 * 载荷内容一律不存（里面有用户文本与工具参数），所以这里只有键名与字节数。
 *
 * 三个克制：
 * - 只读：想重放用试跑面板（`HookPayload`），这里不提供「再跑一次」的按钮；
 * - 数据在宿主内存里，环形缓冲 500 条，重启清零——所以「空」是正常状态，不是故障；
 * - 15 秒自动刷新一次，页面隐藏即停（切回来立刻补一次），免得后台标签页一直打接口。
 */
import { Eraser, RefreshCw } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { errorMessage } from '../../components/settings/common';
import { api } from '../../lib/api';
import type { HookCallEntry, HookCallList } from '../../lib/types';
import './plugins.css';

/** 一次拉多少条：表格只放得下几十行，再多的旧记录意义不大（真想看全量就调接口）。 */
const LIMIT = 50;
/** 自动刷新间隔：钩子调用不密集，15 秒足够跟上，又不至于把接口当心跳。 */
const REFRESH_MS = 15_000;

/** 钩子点的中文名（与后端 `HookPoint::label()` 同措辞）。 */
const POINT_LABEL: Record<string, string> = {
  'tool.before': '工具调用前',
  'tool.after': '工具调用后',
  'turn.before': '回合开始前',
  'turn.after': '回合结束后',
};

/** 结局的中文名；颜色交给 CSS 的 `is-*`（allow 灰、deny 橙、error/timeout 红）。 */
const VERDICT_LABEL: Record<string, string> = {
  allow: '放行',
  deny: '拦截',
  error: '出错',
  timeout: '超时',
};

/** 毫秒：亚毫秒调用（空转一次 wasm 也就几十微秒）保留两位小数；一秒以上换成秒。 */
function msOf(value: number): string {
  if (!Number.isFinite(value)) return '—';
  if (value >= 1000) return `${(value / 1000).toFixed(2)} s`;
  return `${value.toFixed(2)} ms`;
}

/** 时间列：只到秒，完整时间放 `title`——同一秒内的两条靠 id 区分。 */
function stamp(at: string): string {
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false });
}

/** 载荷字节数：小到几百、大到几十 KB，统一按 1 位小数给 B / KB。 */
function bytes(value: number): string {
  return value < 1024 ? `${value} B` : `${(value / 1024).toFixed(1)} KB`;
}

/** 会话短 id：8 位足够在列表里认人，完整 id 放 `title`。 */
function shortId(sessionId: string | null): string {
  return sessionId ? sessionId.slice(0, 8) : '—';
}

export function HookCallLog({ pluginId }: { pluginId: string }): JSX.Element {
  const [view, setView] = useState<HookCallList>();
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const [clearing, setClearing] = useState(false);
  const [visible, setVisible] = useState(() => !document.hidden);
  /** 组件还挂着吗：15 秒一次的回包可能在切插件之后才到，别往已卸载的树上写。 */
  const alive = useRef(true);
  /** 同一时刻只放一个请求出去：刷新按钮连点、定时器与手动刷新撞上都不会打两次。 */
  const inFlight = useRef(false);

  const load = useCallback(async (quiet: boolean) => {
    if (inFlight.current) return;
    inFlight.current = true;
    if (!quiet) setLoading(true);
    try {
      const next = await api.hookLog(pluginId, undefined, LIMIT);
      if (!alive.current) return;
      setView(next);
      setError('');
    } catch (cause) {
      if (alive.current) setError(errorMessage(cause));
    } finally {
      inFlight.current = false;
      if (alive.current) setLoading(false);
    }
  }, [pluginId]);

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  // 换插件就得重新拉：旧插件的记录留在屏幕上会读成「新插件跑过这些」。
  useEffect(() => { void load(false); }, [load]);

  useEffect(() => {
    const onVisibility = () => setVisible(!document.hidden);
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, []);

  useEffect(() => {
    if (!visible) return;
    // 切回前台先补一次，免得盯着十几秒前的快照。
    void load(true);
    const timer = window.setInterval(() => { void load(true); }, REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [visible, load]);

  const clear = async () => {
    if (clearing) return;
    setClearing(true);
    try {
      await api.clearHookLog(pluginId);
      if (alive.current) setError('');
      await load(true);
    } catch (cause) {
      if (alive.current) setError(errorMessage(cause));
    } finally {
      if (alive.current) setClearing(false);
    }
  };

  const items = view?.items ?? [];
  const capacity = view?.capacity ?? 500;
  /** 触发的键最多显示 3 个：再多就把行撑开，剩下的去 title 里看。 */
  const keysText = (entry: HookCallEntry) => entry.payloadKeys.length === 0
    ? '—'
    : entry.payloadKeys.slice(0, 3).join(',') + (entry.payloadKeys.length > 3 ? ` +${entry.payloadKeys.length - 3}` : '');

  return <section className="hook-log" aria-label="钩子调用记录">
    <header className="hook-log-head">
      <div>
        <h3>调用记录</h3>
        <p>
          最近 {items.length} 次回调（环形缓冲最多留 {capacity} 条，重启清零）。
          只记形状：交出去的顶层键与字节数，载荷内容一律不留。
        </p>
      </div>
      <div className="hook-log-actions">
        <button type="button" className="plugins-button is-tiny" onClick={() => void load(false)}
          disabled={loading} aria-label="刷新钩子调用记录">
          <RefreshCw size={12}/>{loading ? '刷新中…' : '刷新'}
        </button>
        <button type="button" className="plugins-button is-tiny" onClick={() => void clear()}
          disabled={clearing || items.length === 0} aria-label="清空钩子调用记录">
          <Eraser size={12}/>{clearing ? '清空中…' : '清空记录'}
        </button>
      </div>
    </header>

    {error && <p className="error-label" role="alert">{error}</p>}

    {items.length === 0
      ? <p className="hook-log-empty">
        {loading ? '读取中…' : '这个插件还没被回调过（装了钩子但还没触发）'}
      </p>
      : <div className="hook-log-table" role="table" aria-label="钩子调用记录">
        <div className="hook-log-row hook-log-header" role="row">
          <span role="columnheader">时间</span>
          <span role="columnheader">钩子点</span>
          <span role="columnheader">结果</span>
          <span role="columnheader">耗时</span>
          <span role="columnheader">会话</span>
          <span role="columnheader">工具</span>
          <span role="columnheader" title="裁剪后真正交给插件的 payload 顶层键，以及它的 JSON 字节数">触发的键</span>
          <span role="columnheader">说明</span>
        </div>
        {items.map(entry => <div key={entry.id} className="hook-log-row" role="row" data-verdict={entry.verdict}>
          <span className="hook-log-time" role="cell"
            title={new Date(entry.at).toLocaleString('zh-CN')}>{stamp(entry.at)}</span>
          <span className="hook-log-point" role="cell" title={entry.point}>
            {POINT_LABEL[entry.point] ?? entry.point}
            <code>{entry.point}</code>
          </span>
          <span className={`hook-log-verdict is-${entry.verdict}`} role="cell">
            {VERDICT_LABEL[entry.verdict] ?? entry.verdict}
          </span>
          <span className="hook-log-ms" role="cell" title={`${entry.micros} µs`}>{msOf(entry.ms)}</span>
          <span className="hook-log-session" role="cell" title={entry.sessionId ?? '载荷里没有会话 id'}>
            {entry.sessionId ? <code>{shortId(entry.sessionId)}</code> : '—'}
          </span>
          <span className="hook-log-tool" role="cell" title={entry.tool ?? '载荷里没有工具名（回合钩子通常如此）'}>
            {entry.tool ? <code>{entry.tool}</code> : '—'}
          </span>
          <span className="hook-log-keys" role="cell"
            title={`${entry.payloadKeys.join(', ') || '（空对象）'} · ${bytes(entry.payloadBytes)}`}>
            {keysText(entry)}<small>{bytes(entry.payloadBytes)}</small>
          </span>
          <span className={`hook-log-note${entry.note ? '' : ' is-empty'}`} role="cell" title={entry.note ?? ''}>
            {entry.note ?? '—'}
          </span>
        </div>)}
      </div>}
  </section>;
}