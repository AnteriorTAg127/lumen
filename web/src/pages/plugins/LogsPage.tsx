/**
 * 跨插件日志：一个页面看「所有插件最近的 warn/error」，不用逐个插件点开。
 *
 * 和 `/plugins` 详情里的 `PluginLogs` 的分工：那边是**一个插件**的全貌（会话下拉、
 * 未归属回合、清空），这边是**全部插件的同一个时间窗**——排在一起才看得出「谁在
 * 这个点刷错」，逐个点进去反而会丢掉先后顺序。
 *
 * 五个刻意的取舍：
 * - 状态全写进 URL（`?level=&range=&plugin=&q=`），刷新/收藏/贴给别人都能还原同一个视图；
 *   用 `replaceState` 而不是 pushState——切换筛选不该在浏览器里堆出一串历史；
 * - 「按消息内容搜索」进 URL 的是 `?q=`（不是 `?search=`）：地址栏是给人看/给人贴的，
 *   短键够用，而发给后端时照样拼成 `search=`——两边不必同名；
 * - 输入框 250ms 防抖：一个字一次请求会把聚合查询打成筛子，而且每敲一下都闪一次
 *   「正在读取…」。清空按钮不走防抖（清空是明确的动作，等 250ms 只会让人以为没生效）；
 * - 四张计数卡来自 `levels`：它**不吃**级别阈值**也不吃搜索词**（只跟时间窗和插件集合
 *   走），所以切到「≥ warn」或搜一个没命中的词时 debug/info 仍然显示这个窗口里各有多少
 *   条，卡片不会自己变成 0——「真没日志」和「都被筛掉了」必须分得开；
 * - 「按插件」那条来自 `plugins`：它**吃**当前阈值，于是它读起来就是「在这个筛选下
 *   谁在刷错」；用了插件过滤后这一条只剩选中的插件，右侧给了一个显式的「取消只看」；
 * - 「加载更早」用上一页最后一条的 id 当游标（`(at, id)` 全序，跨插件也成立），
 *   而不是按时间戳猜——同一毫秒里不同插件的两条靠 id 决胜负。
 */
import { CircleAlert, RefreshCw, ScrollText, Search, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { errorMessage } from '../../components/settings/common';
import { ApiError, api, get } from '../../lib/api';
import { demoRequested } from '../../lib/mock-data';
import type {
  AggregateLogEntry,
  AggregateLogOptions,
  AggregateLogPage,
  PluginLogLevel,
  PluginLogTally,
} from '../../lib/types';
import './plugins.css';

/** 一页多少条：和单插件面板一致，表格滚一屏刚好。 */
const LIMIT = 200;

/** 搜索框防抖：250ms。够快（打字停顿即出结果）又够慢（不会一个字一次请求）。 */
const SEARCH_DEBOUNCE = 250;

/**
 * 响应里多出来的两个搜索字段：后端在**结果集**上回显真正生效的词，以及它是否被
 * 200 字上限截过。`AggregateLogPage` 是共享类型（`lib/types.ts`），这里不往里加字段，
 * 而是就地声明成「比它多两个可选键」——老后端不返回也安全。
 */
type AggregateLogResponse = AggregateLogPage & { search?: string | null; searchTruncated?: boolean };

/** 等级名次：算「≥ 某级别」的合计用，顺序与后端 `LogLevel::rank` 一致。 */
const LEVEL_RANK: Record<PluginLogLevel, number> = { debug: 0, info: 1, warn: 2, error: 3 };
const LEVELS = ['debug', 'info', 'warn', 'error'] as const;

type LevelChoice = 'all' | PluginLogLevel;
type TimeRange = 'all' | '1h' | '24h' | '7d';

const LEVEL_CHOICES: { key: LevelChoice; label: string }[] = [
  { key: 'all', label: '全部级别' },
  { key: 'debug', label: '≥ debug' },
  { key: 'info', label: '≥ info' },
  { key: 'warn', label: '≥ warn' },
  { key: 'error', label: '仅 error' },
];

/** 时间范围：`hours` 为 `null` 表示不设下界（「全部」）。 */
const RANGES: { key: TimeRange; label: string; hours: number | null }[] = [
  { key: '1h', label: '1 小时', hours: 1 },
  { key: '24h', label: '24 小时', hours: 24 },
  { key: '7d', label: '7 天', hours: 24 * 7 },
  { key: 'all', label: '全部', hours: null },
];

function sinceFor(range: TimeRange): string | undefined {
  const hours = RANGES.find(row => row.key === range)?.hours;
  // `toISOString()` 就是 `2026-11-30T02:52:32.880Z` 这种定长 UTC 毫秒串，后端要的正是它。
  return hours ? new Date(Date.now() - hours * 3_600_000).toISOString() : undefined;
}

/** URL 是唯一的状态源：三个键各自一个读函数，非法值一律回落到默认（不报错、不留白）。 */
function search(): URLSearchParams {
  return new URLSearchParams(window.location.search);
}

function levelFromUrl(): LevelChoice {
  const raw = search().get('level')?.trim().toLowerCase();
  return raw && (LEVELS as readonly string[]).includes(raw) ? (raw as PluginLogLevel) : 'all';
}

function rangeFromUrl(): TimeRange {
  const raw = search().get('range')?.trim();
  return RANGES.some(row => row.key === raw) ? (raw as TimeRange) : 'all';
}

function pluginFromUrl(): string | null {
  const raw = search().get('plugin')?.trim();
  return raw ? raw : null;
}

function searchFromUrl(): string {
  return search().get('q')?.trim() ?? '';
}

/** 写回 URL：只动这四个键，其余参数原样保留；默认值不落键，URL 才短。 */
function syncUrl(level: LevelChoice, range: TimeRange, plugin: string | null, q: string): void {
  const next = search();
  if (level === 'all') next.delete('level');
  else next.set('level', level);
  if (range === 'all') next.delete('range');
  else next.set('range', range);
  if (plugin) next.set('plugin', plugin);
  else next.delete('plugin');
  if (q) next.set('q', q);
  else next.delete('q');
  const query = next.toString();
  history.replaceState(null, '', `${window.location.pathname}${query ? `?${query}` : ''}`);
}

/**
 * 演示态里按同一口径在内存里过滤一遍（大小写不敏感的子串，`%` / `_` 是字面量）。
 *
 * 演示数据没有后端那层 SQL，所以这里手算：`items` 只留命中行，`plugins` 那条 tally
 * **吃**搜索词（不然「命中 2 条」下面列着 12 条的插件合计），`levels` 四张卡**不吃**
 * （和后端同一个口径，否则搜不到东西时卡片会一起归零，空状态就说不清为什么空）。
 */
function demoSearch(page: AggregateLogPage, q: string, limit: number): AggregateLogResponse {
  const needle = q.toLowerCase();
  const hits = page.items.filter(row => row.message.toLowerCase().includes(needle));
  const tally = new Map<string, PluginLogTally>();
  for (const row of hits) {
    const line = tally.get(row.pluginId) ?? { id: row.pluginId, total: 0, warn: 0, error: 0 };
    line.total += 1;
    if (row.level === 'warn') line.warn += 1;
    if (row.level === 'error') line.error += 1;
    tally.set(row.pluginId, line);
  }
  const plugins = [...tally.values()].sort((left, right) => right.error - left.error
    || right.warn - left.warn || right.total - left.total || left.id.localeCompare(right.id));
  return { ...page, items: hits.slice(0, limit), plugins, hasMore: hits.length > limit, search: q };
}

/**
 * 演示态检测：显式的 `?demo=1` / `VITE_MOCK=1`（隐式「没起后端」由下面的 catch 兜）。
 */
const explicitDemo = demoRequested || import.meta.env.VITE_MOCK === '1';

/**
 * 取一页聚合日志。`api.aggregateLogs` 的选项里没有 `search`（`AggregateLogOptions` 是
 * 别的页面也在用的共享类型），所以关键词这唯一一个额外参数在这里拼进查询串，其余参数
 * 的拼法和 `api.aggregateLogs` 逐字一致。
 *
 * 演示态（`?demo=1`、或根本没起后端）没有 `/plugins/logs` 可打：退回 `api.aggregateLogs`
 * 拿内存数据再本地过滤。判断口径照抄 `via()`——**只有连不上 / 5xx 才退演示**，真实的
 * 4xx（比如另一个页面顺手把 `limit` 拼坏了）必须原样抛出来，不能被演示数据盖掉。
 */
async function aggregatePage(options: AggregateLogOptions, q: string): Promise<AggregateLogResponse> {
  if (!q) return api.aggregateLogs(options);
  const limit = options.limit ?? LIMIT;
  // 显式演示态：根本没有后端，跳过那次注定失败的请求，直接在内存里过滤。
  if (explicitDemo) {
    return demoSearch(await api.aggregateLogs({ ...options, limit: 500 }), q, limit);
  }
  const params = new URLSearchParams();
  if (options.level) params.set('level', options.level);
  if (options.since) params.set('since', options.since);
  if (options.until) params.set('until', options.until);
  if (options.plugins?.length) params.set('plugin', options.plugins.join(','));
  if (options.beforeId) params.set('beforeId', options.beforeId);
  if (options.limit !== undefined) params.set('limit', String(options.limit));
  params.set('search', q);
  try {
    return await get<AggregateLogResponse>(`/plugins/logs?${params}`);
  } catch (error) {
    if (error instanceof ApiError && error.status < 500) throw error;
    // 演示数据的量级是「每个插件几百条」，一次取满 500 条再过滤才对得上后端的语义。
    const whole = await api.aggregateLogs({ ...options, limit: 500 });
    return demoSearch(whole, q, limit);
  }
}

/** 时间列：到秒就够认先后，完整时间放 `title`（同秒的两条靠 id 区分）。 */
function clock(at: string): string {
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toLocaleString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  });
}

/** 会话列：8 位足够认人，完整 id 放 `title`；没有回合的（加载期钩子）显示占位。 */
function shortSession(sessionId: string | null): string {
  return sessionId ? sessionId.slice(0, 8) : '—';
}

export function LogsPage(): JSX.Element {
  const [level, setLevel] = useState<LevelChoice>(levelFromUrl);
  const [range, setRange] = useState<TimeRange>(rangeFromUrl);
  const [plugin, setPlugin] = useState<string | null>(pluginFromUrl);
  // `typed` 是输入框里当下这串字，`q` 是防抖之后真正发出去的那个词——两者分开，
  // 打字时输入框才不会被「等一会儿才更新」的请求状态拖住。
  const [typed, setTyped] = useState<string>(searchFromUrl);
  const [q, setQ] = useState<string>(searchFromUrl);
  const [page, setPage] = useState<AggregateLogPage>();
  const [rows, setRows] = useState<AggregateLogEntry[]>([]);
  // 第一页取数时把 `since` 定死，后面翻页沿用同一个下界——否则翻着翻着窗口会往前滑。
  const [since, setSince] = useState<string | undefined>(() => sinceFor(rangeFromUrl()));
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const [reloading, setReloading] = useState(0);
  // 后端回显的搜索口径：真正生效的词 + 是否被 200 字上限截过（截断不报错，得让人看见）。
  const [truncated, setTruncated] = useState(false);
  const [olderRunning, setOlderRunning] = useState(false);
  const [olderHasMore, setOlderHasMore] = useState(false);
  const [olderError, setOlderError] = useState('');

  // 250ms 防抖：`typed` 停下来才把它变成 `q`（撞上 `q` 就不重复设，免得空转一轮请求）。
  useEffect(() => {
    const next = typed.trim();
    if (next === q) return;
    const timer = window.setTimeout(() => setQ(next), SEARCH_DEBOUNCE);
    return () => window.clearTimeout(timer);
  }, [q, typed]);

  // 四个筛选条件一变就重取第一页；同时把状态写回 URL（刷新/前进后退都能恢复）。
  useEffect(() => {
    let active = true;
    const window = sinceFor(range);
    setSince(window);
    setPage(undefined);
    setRows([]);
    setError('');
    setOlderError('');
    setOlderHasMore(false);
    setLoading(true);
    setTruncated(false);
    syncUrl(level, range, plugin, q);
    void aggregatePage(
      {
        level: level === 'all' ? undefined : level,
        since: window,
        plugins: plugin ? [plugin] : undefined,
        limit: LIMIT,
      },
      q,
    )
      .then(value => {
        if (!active) return;
        setPage(value);
        setRows(value.items);
        setOlderHasMore(value.hasMore);
        setTruncated(value.searchTruncated === true);
        setLoading(false);
      })
      .catch((e: unknown) => {
        if (!active) return;
        setError(errorMessage(e));
        setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [level, q, range, plugin, reloading]);

  // 浏览器前进/后退：URL 变了就照 URL 还原（写回时用的键一一对应）。
  useEffect(() => {
    const restore = () => {
      setLevel(levelFromUrl());
      setRange(rangeFromUrl());
      setPlugin(pluginFromUrl());
      setTyped(searchFromUrl());
      setQ(searchFromUrl());
    };
    window.addEventListener('popstate', restore);
    return () => window.removeEventListener('popstate', restore);
  }, []);

  const loadOlder = useCallback(() => {
    const last = rows[rows.length - 1];
    if (!last || olderRunning) return;
    setOlderRunning(true);
    setOlderError('');
    void aggregatePage(
      {
        level: level === 'all' ? undefined : level,
        since,
        plugins: plugin ? [plugin] : undefined,
        beforeId: last.id,
        limit: LIMIT,
      },
      q,
    )
      .then(value => {
        // 按 id 去重再拼：游标重复（同一毫秒跨插件）也不该在列表里出现两遍。
        setRows(current => {
          const seen = new Set(current.map(row => row.id));
          return [...current, ...value.items.filter(row => !seen.has(row.id))];
        });
        setOlderHasMore(value.hasMore);
        setOlderRunning(false);
      })
      .catch((e: unknown) => {
        setOlderError(errorMessage(e));
        setOlderRunning(false);
      });
  }, [level, olderRunning, plugin, q, rows, since]);

  const levels = page?.levels;
  /** 当前阈值下的匹配条数：`levels` 是四级全量，把「≥ 阈值」的那几级加起来就是它。 */
  const matched = useMemo(() => {
    if (!levels) return 0;
    const threshold = level === 'all' ? 0 : LEVEL_RANK[level];
    return LEVELS.filter(name => LEVEL_RANK[name] >= threshold).reduce((sum, name) => sum + levels[name], 0);
  }, [level, levels]);
  const anything = useMemo(
    () => (levels ? LEVELS.reduce((sum, name) => sum + levels[name], 0) : 0),
    [levels],
  );
  const filtered = level !== 'all' || range !== 'all' || plugin !== null || q !== '';
  /** 搜索生效时的条数：聚合响应没有 `total`，如实说「已取到几条命中」而不是编一个总数。 */
  const hitNote = q
    ? `命中 ${rows.length} 条${olderHasMore ? '（还有更早的）' : ''}`
    : `匹配 ${matched} 条，已显示 ${rows.length} 条`;

  return (
    <div className="section-page logs-page">
      <div className="page-inner">
        <header className="page-intro">
          <div>
            <span className="hero-kicker">
              <ScrollText size={13} /> 观测
            </span>
            <h1>插件日志</h1>
            <p>所有插件的日志排在一个时间轴上：先看谁在刷错，再点进去看细节。</p>
          </div>
        </header>

        {/* 四张计数卡：全部来自 `levels`，即当前时间窗 + 插件集合下的四级全量——
            它们**不跟搜索词走**，所以搜不到东西时卡片仍然显示这个窗口里有多少条。 */}
        {q ? (
          <p className="logs-plugin-hint">
            搜索只筛下面的表格；四张卡仍是这个时间窗内的全量（否则搜一个没命中的词，它们会一起变成 0）。
          </p>
        ) : null}
        <section className="logs-cards" aria-label="按级别计数">
          {LEVELS.map(name => (
            <button
              key={name}
              type="button"
              className="logs-card"
              data-level={name}
              data-active={level !== 'all' && LEVEL_RANK[name] >= LEVEL_RANK[level]}
              onClick={() => setLevel(current => (current === name ? 'all' : name))}
              title={`只看 ≥ ${name}（再点一次回到全部级别）`}
            >
              <span className="logs-card-level">{name}</span>
              <span className="logs-card-count">{levels ? levels[name] : '—'}</span>
              <span className="logs-card-note">
                {name === 'error' ? '失败' : name === 'warn' ? '需要看一眼' : name === 'info' ? '常规信息' : '调试细节'}
              </span>
            </button>
          ))}
        </section>

        <section className="page-card logs-plugin-card">
          <header className="logs-plugin-head">
            <h2>按插件</h2>
            <span className="logs-plugin-hint">
              {plugin
                ? `正在只看 ${plugin}`
                : '按「谁在刷错」排（error → warn → 总数）；点一行只看这个插件'}
            </span>
            {plugin ? (
              <button type="button" className="logs-clear" onClick={() => setPlugin(null)}>
                <X size={12} /> 取消只看
              </button>
            ) : null}
          </header>
          {page?.plugins.length ? (
            <div className="logs-plugin-bar">
              {page.plugins.map(tally => (
                <button
                  key={tally.id}
                  type="button"
                  className="logs-plugin-pill"
                  data-active={plugin === tally.id}
                  onClick={() => setPlugin(current => (current === tally.id ? null : tally.id))}
                  title={`${tally.id}：共 ${tally.total} 条，warn ${tally.warn}，error ${tally.error}`}
                >
                  <span className="logs-plugin-name">{tally.id}</span>
                  <span className="logs-plugin-total">{tally.total}</span>
                  {tally.warn ? <span className="logs-plugin-warn">warn {tally.warn}</span> : null}
                  {tally.error ? <span className="logs-plugin-error">error {tally.error}</span> : null}
                </button>
              ))}
            </div>
          ) : loading ? (
            <div className="skeleton" aria-label="正在读取各插件计数" />
          ) : (
            <p className="panel-empty">这个窗口里没有插件写过日志</p>
          )}
        </section>

        <section className="page-card logs-table-card">
          <header className="logs-table-head">
            <div className="logs-filters" role="group" aria-label="日志筛选">
              <div className="plugins-search" style={{ width: 190 }} role="search">
                <Search size={13} aria-hidden="true" />
                <input
                  type="search"
                  value={typed}
                  placeholder="搜索消息内容"
                  aria-label="按消息内容搜索"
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
              {LEVEL_CHOICES.map(choice => (
                <button
                  key={choice.key}
                  type="button"
                  className="logs-chip"
                  data-active={level === choice.key}
                  onClick={() => setLevel(choice.key)}
                >
                  {choice.label}
                </button>
              ))}
              <span className="logs-chip-sep" aria-hidden="true" />
              {RANGES.map(row => (
                <button
                  key={row.key}
                  type="button"
                  className="logs-chip"
                  data-active={range === row.key}
                  onClick={() => setRange(row.key)}
                >
                  {row.label}
                </button>
              ))}
            </div>
            <span className="logs-table-meta">
              {loading ? '正在读取…' : hitNote}
              {truncated ? '（搜索词超过 200 字，只按前 200 字匹配）' : ''}
            </span>
            <button
              type="button"
              className="button secondary logs-refresh"
              onClick={() => setReloading(count => count + 1)}
              disabled={loading}
            >
              <RefreshCw size={13} /> 刷新
            </button>
          </header>

          {error ? (
            <div className="error-label" role="alert">
              <CircleAlert size={15} />
              {error}
              <button type="button" className="button secondary" onClick={() => setReloading(count => count + 1)}>
                重试
              </button>
            </div>
          ) : !page && loading ? (
            <div className="skeleton" aria-label="正在读取日志" />
          ) : rows.length ? (
            <>
              <div className="data-scroll" tabIndex={0} aria-label="跨插件日志表">
                <table className="data-table logs-table">
                  <thead>
                    <tr>
                      <th scope="col">时间</th>
                      <th scope="col">插件</th>
                      <th scope="col">级别</th>
                      <th scope="col">消息</th>
                      <th scope="col">会话</th>
                    </tr>
                  </thead>
                  <tbody>
                    {rows.map(row => (
                      <tr key={row.id} className="logs-row" data-level={row.level}>
                        <td className="logs-time" title={row.at}>
                          {clock(row.at)}
                        </td>
                        <td className="logs-plugin-cell" title={row.pluginId}>
                          {row.pluginId}
                        </td>
                        <td className="logs-level">{row.level}</td>
                        <td className="logs-message" title={row.message}>
                          {row.message}
                        </td>
                        <td className="logs-session" title={row.sessionId ?? '未归属回合'}>
                          {shortSession(row.sessionId)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              <footer className="logs-foot">
                <span>
                  {olderHasMore ? '还有更早的日志' : '已经到最早了'}
                  {since ? `（时间窗自 ${clock(since)} 起）` : '（不限时间）'}
                </span>
                {olderHasMore ? (
                  <button type="button" className="button secondary" onClick={loadOlder} disabled={olderRunning}>
                    {olderRunning ? '加载中…' : '加载更早'}
                  </button>
                ) : null}
              </footer>
              {olderError ? (
                <p className="logs-foot logs-foot-error" role="alert">
                  <CircleAlert size={13} /> {olderError}
                </p>
              ) : null}
            </>
          ) : (
            // 空态必须说清楚是「没有日志」还是「被筛掉了」——只留白会让人以为页面坏了。
            <div className="logs-empty" role="status">
              <p className="logs-empty-title">没有符合条件的日志</p>
              <p className="logs-empty-hint">
                {anything
                  ? q
                    ? `这个时间窗里有 ${anything} 条日志，但没有一条包含「${q}」：换个更短的关键词（% 和 _ 按字面匹配，不是通配符），或放宽级别与时间。`
                    : `这个时间窗里有 ${anything} 条日志，只是都被当前筛选挡住了：换个级别阈值、把时间范围放宽到「全部」，或取消插件过滤。`
                  : '这个时间窗里所有插件都还没写过日志。插件调用 host_call("log") 或直接 tracing 之后，这里就会有条目。'}
              </p>
              {filtered ? (
                <button
                  type="button"
                  className="logs-clear"
                  onClick={() => {
                    setLevel('all');
                    setRange('all');
                    setPlugin(null);
                    setTyped('');
                    setQ('');
                  }}
                >
                  <X size={12} /> 清掉筛选
                </button>
              ) : null}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}