/**
 * 插件日志卡：插件调 `host_call("log")` 时宿主落库的那些行，按会话/等级/时间筛着看。
 *
 * 口径与 `GET /api/plugins/{id}/logs` 一致：新的在前、每页 200 行，`total` 是当前筛选下
 * 的总量（库里每插件最多留 2000 条）。三个筛选都**在服务端**（0.58 起）：
 * 级别是阈值（「≥ warn」= warn + error），时间是闭区间，`beforeId` 是「更早一页」的游标。
 * 所以「加载更早」是**追加**，不是替换：拿当前最后一条的 id 当游标继续往前翻，
 * 同毫秒的多条由后端的 `(at, id)` 排序保证不重不漏。
 *
 * `levels` 是该插件的**全量**四级计数，不受当前筛选影响——两数相减就能在级别下拉里
 * 显示「≥ warn（7）」，而不会出现「筛了 warn 之后数字跟着变小」的怪事。
 *
 * 「清空」清的是整个插件的日志（后端没有按会话/等级删的入口），所以走一次确认弹窗。
 *
 * 会话这一层仍用 `GET /api/plugins/{id}/logs/sessions` 的汇总（total/warn/error/首末时间），
 * 于是下拉里能直接标出「哪一轮出过事」；选中会话后卡头给出打开会话、看轨迹、复制 id
 * 三个出口，把「看日志」接到「去那一轮」。
 *
 * 等级与时间窗写进地址栏（`?logLevel=warn&logRange=24h`），刷新/分享都能还原同一个视图；
 * 搜索词同样落进地址栏（`?logSearch=`），与聚合页的 `?q=` 同义、不同键——两个页面各自
 * 的链接互不干扰。
 *
 * 搜索按**消息内容**做子串匹配（`%`/`_` 按字面、ASCII 大小写不敏感、超 200 字截断），
 * 与等级/时间/会话是 AND：级别下拉里的数字仍来自**全量** `levels`（不吃搜索词），
 * 明细与 `total` 吃——否则搜一个没命中的词，下拉数字会一起归零，「真没日志」与
 * 「都被筛掉了」就分不开了。
 */
import { RefreshCw, Search, Trash2, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  DeleteConfirmation, errorMessage, useSettingsAction, useSettingsResource,
} from '../../components/settings/common';
import { api } from '../../lib/api';
import type {
  PluginLogEntry, PluginLogLevel, PluginLogSessionSummary,
} from '../../lib/types';

/** 一页最多显示 200 行：后端上限 500，这里按「够看清最近出了什么事」取值。 */
const LOG_LIMIT = 200;

/** 搜索框防抖：和聚合页同一个 250ms——打字停顿即出结果，又不会一个字一次请求。 */
const SEARCH_DEBOUNCE = 250;

/**
 * 级别下拉的取值：`all` 不筛，其余都是**阈值**（「≥ 该级别」）。
 * `error` 的阈值等于只留 error，所以它同时是「只要错误」那一档。
 */
type LevelChoice = 'all' | PluginLogLevel;
const LEVELS: { key: LevelChoice; label: string }[] = [
  { key: 'all', label: '全部级别' },
  { key: 'debug', label: '≥ debug' },
  { key: 'info', label: '≥ info' },
  { key: 'warn', label: '≥ warn' },
  { key: 'error', label: 'error' },
];

/** 会话范围：全部会话 / 只看有 warn+error 的会话。 */
type SessionScope = 'all' | 'abnormal';
const isAbnormal = (session: PluginLogSessionSummary) => session.warn + session.error > 0;

/** 时间范围：`hours` 为 undefined 表示不筛。 */
type TimeRange = 'all' | '1h' | '24h' | '7d';
const TIME_RANGES: { key: TimeRange; label: string; hours?: number }[] = [
  { key: 'all', label: '全部时间' },
  { key: '1h', label: '近 1 小时', hours: 1 },
  { key: '24h', label: '近 24 小时', hours: 24 },
  { key: '7d', label: '近 7 天', hours: 24 * 7 },
];

const LEVEL_KEYS = LEVELS.map(item => item.key);
const RANGE_KEYS = TIME_RANGES.map(item => item.key);

/** 时间 chip → 接口的 `since`（RFC3339 UTC 毫秒串）；「全部时间」不传。 */
function sinceFor(range: TimeRange): string | undefined {
  const hours = TIME_RANGES.find(item => item.key === range)?.hours;
  return hours ? new Date(Date.now() - hours * 3_600_000).toISOString() : undefined;
}

/** 地址栏里的等级（非法/缺省一律 `all`，别让一条坏链接把页面搞空）。 */
function levelFromUrl(): LevelChoice {
  const raw = new URLSearchParams(location.search).get('logLevel');
  return LEVEL_KEYS.includes(raw as LevelChoice) ? raw as LevelChoice : 'all';
}

/** 地址栏里的时间窗（同上）。 */
function rangeFromUrl(): TimeRange {
  const raw = new URLSearchParams(location.search).get('logRange');
  return RANGE_KEYS.includes(raw as TimeRange) ? raw as TimeRange : 'all';
}

/** 地址栏里的搜索词：`?logSearch=`（与聚合页的 `?q=` 同义，键名分开免得两页互相覆盖）。 */
function searchFromUrl(): string {
  return new URLSearchParams(location.search).get('logSearch')?.trim() ?? '';
}

/**
 * 把等级、时间窗与搜索词写回地址栏：`replaceState` 不重挂页面，只让「刷新 / 复制链接」能
 * 还原同一个视图。其它查询参数（比如 `PluginsPage` 自己的 `?plugin=`）原样保留。
 */
function syncUrl(level: LevelChoice, range: TimeRange, q: string) {
  const search = new URLSearchParams(location.search);
  if (level === 'all') search.delete('logLevel'); else search.set('logLevel', level);
  if (range === 'all') search.delete('logRange'); else search.set('logRange', range);
  if (q) search.set('logSearch', q); else search.delete('logSearch');
  const query = search.toString();
  history.replaceState(null, '', `${location.pathname}${query ? `?${query}` : ''}${location.hash}`);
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
  // `typed` 是输入框里当下这串字，`q` 是防抖之后真正发出去的那个词——和聚合页同一套，
  // 打字时输入框才不会被「等一会儿才更新」的请求状态拖住。
  const [typed, setTyped] = useState<string>(searchFromUrl);
  const [q, setQ] = useState<string>(searchFromUrl);
  // 换插件时把筛选清掉：上一个插件的会话 id / 搜索词 / 游标对新插件没有意义
  // （渲染期调整，避免多拉一次）。
  const [loadedPlugin, setLoadedPlugin] = useState(pluginId);
  if (loadedPlugin !== pluginId) {
    setLoadedPlugin(pluginId);
    setSession('');
    setTyped('');
    setQ('');
  }
  // 等级、时间窗、搜索词从地址栏起步：分享出去的链接能直接落到同一个视图。
  const [level, setLevel] = useState<LevelChoice>(levelFromUrl);
  const [timeRange, setTimeRange] = useState<TimeRange>(rangeFromUrl);
  // 250ms 防抖：`typed` 停下来才变成 `q`（撞上 `q` 就不重设，免得空转一轮请求）。
  useEffect(() => {
    const next = typed.trim();
    if (next === q) return;
    const timer = window.setTimeout(() => setQ(next), SEARCH_DEBOUNCE);
    return () => window.clearTimeout(timer);
  }, [q, typed]);
  useEffect(() => { syncUrl(level, timeRange, q); }, [level, q, timeRange]);
  // 浏览器前进/后退时页面不重挂，手动把三个可分享参数追回来。
  useEffect(() => {
    const restore = () => {
      setLevel(levelFromUrl());
      setTimeRange(rangeFromUrl());
      setTyped(searchFromUrl());
      setQ(searchFromUrl());
    };
    window.addEventListener('popstate', restore);
    return () => window.removeEventListener('popstate', restore);
  }, []);

  // 明细与汇总一起取：一个是当前筛选下的第一页，一个是（同一时间范围内）全部会话的汇总。
  const load = useCallback(async () => {
    const since = sinceFor(timeRange);
    const [page, summaries] = await Promise.all([
      api.pluginLogs(pluginId, LOG_LIMIT, {
        sessionId: session || undefined,
        level: level === 'all' ? undefined : level,
        since,
        search: q || undefined,
      }),
      api.pluginLogSessions(pluginId, since),
    ]);
    return { page, summaries };
  }, [pluginId, session, level, q, timeRange]);
  const { data, error, retry } = useSettingsResource(load);

  // 「加载更早」追加的页与它自己的 hasMore。筛选一变（`load` 换了身份）立刻作废，
  // 否则上一个筛选的行会混进新列表。
  const [older, setOlder] = useState<PluginLogEntry[]>([]);
  const [olderHasMore, setOlderHasMore] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [olderError, setOlderError] = useState('');
  useEffect(() => {
    setOlder([]);
    setOlderHasMore(false);
    setOlderError('');
  }, [load]);

  const [scope, setScope] = useState<SessionScope>('all');
  const [copied, setCopied] = useState('');
  const [confirming, setConfirming] = useState(false);
  const clearAction = useSettingsAction();

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(''), 1600);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const firstPage: PluginLogEntry[] = data?.page.items ?? [];
  const total = data?.page.total ?? 0;
  // 按 id 去重后再拼：后端游标保证不重复，但「刷新」与「加载更早」并发时同一行
  // 可能两边都拿到，显示两遍比丢一行更糟。
  const entries = useMemo(() => {
    if (older.length === 0) return firstPage;
    const seen = new Set(firstPage.map(entry => entry.id));
    return [...firstPage, ...older.filter(entry => !seen.has(entry.id))];
  }, [firstPage, older]);
  const hasMore = older.length > 0 ? olderHasMore : Boolean(data?.page.hasMore);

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

  /** 级别下拉里每一项的数字：由**全量** `levels` 算，和当前筛选取值无关。 */
  const levelCounts = data?.page.levels;
  const countFor = (choice: LevelChoice): number => {
    if (!levelCounts) return 0;
    const all = levelCounts.debug + levelCounts.info + levelCounts.warn + levelCounts.error;
    switch (choice) {
      case 'all':
      case 'debug': return all;
      case 'info': return levelCounts.info + levelCounts.warn + levelCounts.error;
      case 'warn': return levelCounts.warn + levelCounts.error;
      case 'error': return levelCounts.error;
    }
  };
  // 「插件一条都没写过」与「写过但被筛掉了」是两个结论：`levels` 是**全量**计数（不吃任何
  // 筛选），它的四级之和为 0 才说明这个插件真的没输出过日志。「清空」删的是整个插件的
  // 日志，所以确认弹窗里报的也必须是这个全量数，而不是当前筛选下的 `total`。
  const storedTotal = levelCounts
    ? levelCounts.debug + levelCounts.info + levelCounts.warn + levelCounts.error
    : 0;
  const everLogged = levelCounts ? storedTotal > 0 : total > 0;
  const narrowed = level !== 'all' || timeRange !== 'all' || session !== '';

  const chooseScope = (next: SessionScope) => {
    setScope(next);
    // 只看异常时，当前选中的会话若没有异常就不该继续筛着（下拉里已经没有它了）。
    const nextVisible = next === 'abnormal' ? summaries.filter(isAbnormal) : summaries;
    if (session && !nextVisible.some(item => item.sessionId === session)) setSession('');
  };
  const chooseRange = (next: TimeRange) => {
    setTimeRange(next);
    // 换了时间窗，上一轮选中的会话可能已经不在范围内：回到「全部会话」，别让下拉悬空。
    setSession('');
  };
  const chooseLevel = (next: LevelChoice) => {
    setLevel(next);
  };
  const copySessionId = async (id: string) => {
    setCopied(await copyText(id) ? id : '');
  };

  /** 追加更早的一页：游标是当前**最后一条**的 id（同毫秒靠 `(at, id)` 排序决胜）。 */
  const loadOlder = async () => {
    const cursor = entries[entries.length - 1]?.id;
    if (!cursor || loadingOlder) return;
    setLoadingOlder(true);
    setOlderError('');
    try {
      const next = await api.pluginLogs(pluginId, LOG_LIMIT, {
        sessionId: session || undefined,
        level: level === 'all' ? undefined : level,
        since: sinceFor(timeRange),
        beforeId: cursor,
        // 翻页必须带同一个搜索词，否则第 2 页会混进不命中的行（和 `since` 同一条理由）。
        search: q || undefined,
      });
      setOlder(prev => [...prev, ...next.items]);
      setOlderHasMore(next.hasMore);
    } catch (cause) {
      setOlderError(errorMessage(cause));
    } finally {
      setLoadingOlder(false);
    }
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
      插件调用 <code>host_call(&quot;log&quot;)</code> 时宿主落的库：每插件最多留 2000 条，
      这里每页 200 条，按等级、时间与消息内容在服务端筛，更早的点「加载更早」往下翻。{orphanNote}
    </p>

    <div className="plugin-logs-head">
      <div className="plugins-search plugin-logs-search" role="search">
        <Search size={13} aria-hidden="true" />
        <input
          type="search"
          value={typed}
          placeholder="搜索消息内容"
          aria-label="按消息内容搜索插件日志"
          onChange={event => setTyped(event.target.value)}
          onKeyDown={event => {
            // 回车跳过防抖：明确要立刻看结果的人不该再等 250ms。
            if (event.key === 'Enter') setQ(typed.trim());
          }}
        />
        {typed ? (
          <button
            type="button"
            className="logs-clear"
            aria-label="清空搜索"
            title="清空搜索"
            onClick={() => {
              // 清空不走防抖：按钮是明确动作，等 250ms 会让人以为没生效。
              setTyped('');
              setQ('');
            }}
          >
            <X size={12} />
          </button>
        ) : null}
      </div>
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
        <label className="plugin-logs-session-pick">
          <span>级别</span>
          <select value={level} aria-label="按等级筛选日志（阈值：≥ 该级别）"
            onChange={event => chooseLevel(event.target.value as LevelChoice)}>
            {LEVELS.map(item => <option key={item.key} value={item.key}>
              {item.label}（{countFor(item.key)}）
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
            onClick={() => chooseRange(item.key)}>
            {item.label}
          </button>)}
        </div>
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

    {q ? <p className="plugins-hint">
      搜索只筛下面的明细与合计；级别下拉里的数字仍是这个插件的全量（否则搜一个没命中的词，
      它们会一起变成 0，「真没日志」和「都被筛掉了」就分不开了）。
      {data?.page.searchTruncated ? '（搜索词超过 200 字，只按前 200 字匹配）' : ''}
    </p> : null}

    {!data
      ? <p className="plugins-hint" role={error ? 'alert' : undefined}>
          {error ? `日志没读出来：${errorMessage(error)}` : '正在读日志…'}
        </p>
      : entries.length === 0
        ? <p className="plugins-hint">
            {!everLogged
              ? '这个插件还没有输出日志'
              : q
                ? `没有消息内容含「${q}」的日志${narrowed ? '（与当前级别 / 时间 / 会话筛选叠加后）' : ''}。`
                : `当前筛选（${LEVELS.find(item => item.key === level)?.label ?? '全部级别'}${
                  timeRange === 'all' ? '' : ` · ${TIME_RANGES.find(item => item.key === timeRange)?.label}`}${
                  session ? ' · 指定会话' : ''}）下没有日志。`}
          </p>
        : <ul className="plugin-logs-list">{entries.map(entry =>
            <LogRow key={entry.id} entry={entry} titles={titles}/>)}</ul>}

    {data && entries.length > 0 && <p className="plugin-logs-foot" role={olderError ? 'alert' : undefined}>
      {`显示 ${entries.length} 条`}
      {total > entries.length ? ` · 当前筛选共 ${total} 条` : ''}
      {olderError ? ` · 加载更早失败：${olderError}` : ''}
      {hasMore && <button type="button" className="plugins-button is-tiny"
        disabled={loadingOlder} onClick={() => void loadOlder()}>
        {loadingOlder ? '正在加载…' : '加载更早'}
      </button>}
    </p>}

    {confirming && <DeleteConfirmation title="清空插件日志"
      description={session
        ? `清空「${pluginId}」的全部日志（含其它会话）？当前筛选 ${entries.length} 条，删掉之后不会补写。`
        : `清空「${pluginId}」的 ${storedTotal || total || entries.length} 条日志？删掉之后不会补写。`}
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
