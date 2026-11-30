/**
 * 插件日志卡：插件调 `host_call("log")` 时宿主落库的那些行，按等级/会话筛着看。
 *
 * 口径与 `GET /api/plugins/{id}/logs` 一致：新的在前、最多 200 行，`total` 是当前筛选下
 * 的总量（库里每插件最多留 2000 条）；`sessions` 是该插件出现过的全部会话，不受会话筛选
 * 影响。「清空」清的是整个插件的日志（后端没有按会话删的入口），所以走一次确认弹窗。
 *
 * 会话这一层用 `GET /api/plugins/{id}/logs/sessions` 的汇总（total/warn/error/首末时间），
 * 于是下拉里能直接标出「哪一轮出过事」；选中会话后卡头给出打开会话、看轨迹、复制 id
 * 三个出口，把「看日志」接到「去那一轮」。
 *
 * 时间范围是三个 chip（全部时间 / 近 1 小时 / 近 24 小时）：切了就把算出来的 `since`
 * 同时传给明细与汇总两个接口，服务端裁剪，前端只负责显示空态。
 */
import { RefreshCw, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import {
  DeleteConfirmation, errorMessage, useSettingsAction, useSettingsResource,
} from '../../components/settings/common';
import { api } from '../../lib/api';
import type { PluginLogEntry, PluginLogSessionSummary } from '../../lib/types';

/** 一次最多显示 200 行：后端上限 500，这里按「够看清最近出了什么事」取值。 */
const LOG_LIMIT = 200;

type LevelFilter = 'all' | 'warn' | 'error';
const FILTERS: { key: LevelFilter; label: string }[] = [
  { key: 'all', label: '全部' },
  { key: 'warn', label: '警告' },
  { key: 'error', label: '错误' },
];

/** 会话范围：全部会话 / 只看有 warn+error 的会话。 */
type SessionScope = 'all' | 'abnormal';
const isAbnormal = (session: PluginLogSessionSummary) => session.warn + session.error > 0;

/** 时间范围 chip：`hours` 为 undefined 表示不筛。 */
type TimeRange = 'all' | '1h' | '24h';
const TIME_RANGES: { key: TimeRange; label: string; hours?: number }[] = [
  { key: 'all', label: '全部时间' },
  { key: '1h', label: '近 1 小时', hours: 1 },
  { key: '24h', label: '近 24 小时', hours: 24 },
];

/** 时间 chip → 接口的 `since`（RFC3339 UTC 毫秒串）；「全部时间」不传。 */
function sinceFor(range: TimeRange): string | undefined {
  const hours = TIME_RANGES.find(item => item.key === range)?.hours;
  return hours ? new Date(Date.now() - hours * 3_600_000).toISOString() : undefined;
}

/** `at` 是 UTC ISO：卡片里只显示时分秒，完整时间挂在 `title` 上。 */
function clock(iso: string): string {
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? iso : at.toLocaleTimeString(undefined, { hour12: false });
}

/** 会话列：标题优先，没有标题（会话已删）就显示 id 前 12 位；加载期的行显示 `-`。 */
function sessionCell(
  sessionId: string | null,
  titles: Map<string, string>,
): { text: string; title?: string } {
  if (!sessionId) return { text: '-' };
  const title = titles.get(sessionId) ?? sessionId.slice(0, 12);
  const chars = Array.from(title);
  return {
    text: chars.length > 18 ? `${chars.slice(0, 18).join('')}…` : title,
    title: `${title} · ${sessionId}`,
  };
}

/** 路由归 App 管：改地址再触发一次 popstate，和 ChatPage / PluginsSettings 的跳法一致。 */
function navigate(url: string) {
  history.pushState({}, '', url);
  dispatchEvent(new PopStateEvent('popstate'));
}

/** 复制：优先 Clipboard API，非安全上下文（http + 内网 IP）退回临时 textarea。 */
async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    const copied = document.execCommand('copy');
    area.remove();
    return copied;
  }
}

function LogRow({ entry, titles }: { entry: PluginLogEntry; titles: Map<string, string> }) {
  const cell = sessionCell(entry.sessionId, titles);
  return <li className="plugin-logs-row" data-level={entry.level}>
    <time className="plugin-logs-time" dateTime={entry.at} title={entry.at}>{clock(entry.at)}</time>
    <span className="plugin-logs-level">{entry.level}</span>
    <span className="plugin-logs-message">{entry.message}</span>
    <span className="plugin-logs-session-cell" title={cell.title}>{cell.text}</span>
  </li>;
}

export function PluginLogs({ pluginId }: { pluginId: string }) {
  const [session, setSession] = useState('');
  // 换插件时把会话筛选清掉：上一个插件的会话 id 对新插件没有意义（渲染期调整，避免多拉一次）。
  const [loadedPlugin, setLoadedPlugin] = useState(pluginId);
  if (loadedPlugin !== pluginId) {
    setLoadedPlugin(pluginId);
    setSession('');
  }
  const [timeRange, setTimeRange] = useState<TimeRange>('all');
  // 明细与汇总一起取：一个是当前筛选下的行，一个是（同一时间范围内）全部会话的计数/首末时间。
  const load = useCallback(async () => {
    const since = sinceFor(timeRange);
    const [list, summaries] = await Promise.all([
      api.pluginLogs(pluginId, LOG_LIMIT, session || undefined, since),
      api.pluginLogSessions(pluginId, since),
    ]);
    return { list, summaries };
  }, [pluginId, session, timeRange]);
  const { data, error, retry } = useSettingsResource(load);
  const [filter, setFilter] = useState<LevelFilter>('all');
  const [scope, setScope] = useState<SessionScope>('all');
  const [copied, setCopied] = useState('');
  const [confirming, setConfirming] = useState(false);
  const clearAction = useSettingsAction();

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(''), 1600);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const entries = data?.list.entries ?? [];
  const total = data?.list.total ?? 0;
  const summaries: PluginLogSessionSummary[] = data?.summaries.sessions ?? [];
  const orphan = data?.summaries.orphan;
  const abnormalCount = summaries.filter(isAbnormal).length;
  const visibleSessions = scope === 'abnormal' ? summaries.filter(isAbnormal) : summaries;
  const titles = new Map(summaries.map(item => [item.sessionId, item.title]));
  const selected = summaries.find(item => item.sessionId === session);
  const orphanNote = orphan && orphan.total > 0
    ? ` 另有 ${orphan.total} 条未归属回合的日志${
      orphan.warn + orphan.error > 0 ? `（${orphan.warn + orphan.error} 条异常）` : ''}。`
    : '';
  const counts: Record<LevelFilter, number> = {
    all: entries.length,
    warn: entries.filter(entry => entry.level === 'warn').length,
    error: entries.filter(entry => entry.level === 'error').length,
  };
  const shown = filter === 'all' ? entries : entries.filter(entry => entry.level === filter);

  const chooseScope = (next: SessionScope) => {
    setScope(next);
    // 只看异常时，当前选中的会话若没有异常就不该继续筛着（下拉里已经没有它了）。
    const nextVisible = next === 'abnormal' ? summaries.filter(isAbnormal) : summaries;
    if (session && !nextVisible.some(item => item.sessionId === session)) setSession('');
  };
  const chooseTimeRange = (next: TimeRange) => {
    setTimeRange(next);
    // 换了时间窗，上一轮选中的会话可能已经不在范围内：回到「全部会话」，别让下拉悬空。
    setSession('');
  };
  const copySessionId = async (id: string) => {
    setCopied(await copyText(id) ? id : '');
  };

  return <section className="plugins-block">
    <h3>
      日志 {total > 0 && <span className="plugins-count">{total}</span>}
      {session && <span className="plugin-logs-links">
        <button type="button" className="plugin-logs-link"
          title={`打开会话「${selected?.title ?? session.slice(0, 12)}」`}
          onClick={() => navigate(`/?session=${encodeURIComponent(session)}`)}>
          打开会话
        </button>
        <button type="button" className="plugin-logs-link" title="打开这轮会话的轨迹页"
          onClick={() => navigate(`/traces?session=${encodeURIComponent(session)}`)}>
          看这轮的轨迹
        </button>
        <button type="button" className="plugin-logs-link" title={session}
          onClick={() => copySessionId(session)}>
          {copied === session ? '已复制' : '复制会话 id'}
        </button>
      </span>}
    </h3>
    <p className="plugins-hint">
      插件调用 <code>host_call(&quot;log&quot;)</code> 时宿主落的库：每插件最多留 2000 条，这里显示最近 200 条。{orphanNote}
    </p>

    <div className="plugin-logs-head">
      <div className="plugin-logs-sessions">
        <label className="plugin-logs-session-pick">
          <span>会话</span>
          <select value={session} aria-label="按会话筛选日志"
            onChange={event => { setSession(event.target.value); setCopied(''); }}>
            <option value="">全部会话</option>
            {visibleSessions.map(item => <option key={item.sessionId} value={item.sessionId}>
              {item.title}（{item.total}{isAbnormal(item) ? ` · 异常 ${item.warn + item.error}` : ''}）
            </option>)}
          </select>
        </label>
        <div className="plugin-logs-chips" role="group" aria-label="会话范围">
          <button type="button" className="plugin-logs-chip"
            data-active={scope === 'all' ? 'true' : undefined}
            aria-pressed={scope === 'all'} onClick={() => chooseScope('all')}>
            全部会话<span className="plugin-logs-count">{summaries.length}</span>
          </button>
          <button type="button" className="plugin-logs-chip"
            title="只列出有 warn / error 的会话"
            data-active={scope === 'abnormal' ? 'true' : undefined}
            aria-pressed={scope === 'abnormal'} onClick={() => chooseScope('abnormal')}>
            只看异常<span className="plugin-logs-count">{abnormalCount}</span>
          </button>
        </div>
        <div className="plugin-logs-time-chips" role="group" aria-label="时间范围">
          {TIME_RANGES.map(item => <button key={item.key} type="button" className="plugin-logs-chip"
            title={item.hours ? `只看最近 ${item.hours} 小时的日志` : '不按时间筛选'}
            data-active={timeRange === item.key ? 'true' : undefined}
            aria-pressed={timeRange === item.key}
            onClick={() => chooseTimeRange(item.key)}>
            {item.label}
          </button>)}
        </div>
      </div>
      <div className="plugin-logs-filters" role="group" aria-label="按等级筛选日志">
        {FILTERS.map(item => <button key={item.key} type="button" className="plugin-logs-filter"
          data-active={filter === item.key ? 'true' : undefined}
          aria-pressed={filter === item.key}
          onClick={() => setFilter(item.key)}>
          {item.label}<span className="plugin-logs-count">{counts[item.key]}</span>
        </button>)}
      </div>
      <div className="plugin-logs-actions">
        <button type="button" className="plugins-button is-tiny" disabled={!data} onClick={retry}>
          <RefreshCw size={12}/> 刷新
        </button>
        <button type="button" className="plugins-button is-tiny" disabled={entries.length === 0}
          onClick={() => setConfirming(true)}>
          <Trash2 size={12}/> 清空
        </button>
      </div>
    </div>

    {!data
      ? <p className="plugins-hint" role={error ? 'alert' : undefined}>
          {error ? `日志没读出来：${errorMessage(error)}` : '正在读日志…'}
        </p>
      : entries.length === 0
        ? <p className="plugins-hint">
            {timeRange !== 'all'
              ? '这个时间范围内没有日志'
              : session ? '这个会话还没有该插件的日志' : '这个插件还没有输出日志'}
          </p>
        : shown.length === 0
          ? <p className="plugins-hint">没有「{FILTERS.find(item => item.key === filter)?.label}」级别的日志。</p>
          : <ul className="plugin-logs-list">{shown.map(entry =>
              <LogRow key={entry.id} entry={entry} titles={titles}/>)}</ul>}

    {data && entries.length > 0 && <p className="plugin-logs-foot">
      {filter === 'all' ? `显示最近 ${entries.length} 条` : `匹配 ${shown.length} 条`}
      {total > entries.length ? ` · 当前筛选共 ${total} 条，更早的没显示` : ''}
    </p>}

    {confirming && <DeleteConfirmation title="清空插件日志"
      description={session
        ? `清空「${pluginId}」的全部日志（含其它会话）？当前筛选 ${entries.length} 条，删掉之后不会补写。`
        : `清空「${pluginId}」的 ${total || entries.length} 条日志？删掉之后不会补写。`}
      action={clearAction}
      onClose={() => setConfirming(false)}
      onConfirm={async () => {
        const cleared = await api.clearPluginLogs(pluginId);
        // 清空后这个插件的会话汇总也归零，选中项不再存在。
        setSession('');
        retry();
        return `已清空 ${cleared.removed} 条日志`;
      }}/>}
  </section>;
}