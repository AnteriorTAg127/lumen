/**
 * 跨插件日志：一个页面看「所有插件最近的 warn/error」，不用逐个插件点开。
 *
 * 和 `/plugins` 详情里的 `PluginLogs` 的分工：那边是**一个插件**的全貌（会话下拉、
 * 未归属回合、清空），这边是**全部插件的同一个时间窗**——排在一起才看得出「谁在
 * 这个点刷错」，逐个点进去反而会丢掉先后顺序。
 *
 * 四个刻意的取舍：
 * - 状态全写进 URL（`?level=&range=&plugin=`），刷新/收藏/贴给别人都能还原同一个视图；
 *   用 `replaceState` 而不是 pushState——切换筛选不该在浏览器里堆出一串历史；
 * - 四张计数卡来自 `levels`：它**不吃**级别阈值（只跟时间窗和插件集合走），所以切到
 *   「≥ warn」时 debug/info 仍然显示这个窗口里各有多少条，卡片不会自己变成 0；
 * - 「按插件」那条来自 `plugins`：它**吃**当前阈值，于是它读起来就是「在这个筛选下
 *   谁在刷错」；用了插件过滤后这一条只剩选中的插件，右侧给了一个显式的「取消只看」；
 * - 「加载更早」用上一页最后一条的 id 当游标（`(at, id)` 全序，跨插件也成立），
 *   而不是按时间戳猜——同一毫秒里不同插件的两条靠 id 决胜负。
 */
import { CircleAlert, RefreshCw, ScrollText, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { errorMessage } from '../../components/settings/common';
import { api } from '../../lib/api';
import type { AggregateLogEntry, AggregateLogPage, PluginLogLevel } from '../../lib/types';
import './plugins.css';

/** 一页多少条：和单插件面板一致，表格滚一屏刚好。 */
const LIMIT = 200;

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

/** 写回 URL：只动这三个键，其余参数原样保留；默认值不落键，URL 才短。 */
function syncUrl(level: LevelChoice, range: TimeRange, plugin: string | null): void {
  const next = search();
  if (level === 'all') next.delete('level');
  else next.set('level', level);
  if (range === 'all') next.delete('range');
  else next.set('range', range);
  if (plugin) next.set('plugin', plugin);
  else next.delete('plugin');
  const query = next.toString();
  history.replaceState(null, '', `${window.location.pathname}${query ? `?${query}` : ''}`);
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
  const [page, setPage] = useState<AggregateLogPage>();
  const [rows, setRows] = useState<AggregateLogEntry[]>([]);
  // 第一页取数时把 `since` 定死，后面翻页沿用同一个下界——否则翻着翻着窗口会往前滑。
  const [since, setSince] = useState<string | undefined>(() => sinceFor(rangeFromUrl()));
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const [reloading, setReloading] = useState(0);
  const [olderRunning, setOlderRunning] = useState(false);
  const [olderHasMore, setOlderHasMore] = useState(false);
  const [olderError, setOlderError] = useState('');

  // 三个筛选条件一变就重取第一页；同时把状态写回 URL（刷新/前进后退都能恢复）。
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
    syncUrl(level, range, plugin);
    void api
      .aggregateLogs({
        level: level === 'all' ? undefined : level,
        since: window,
        plugins: plugin ? [plugin] : undefined,
        limit: LIMIT,
      })
      .then(value => {
        if (!active) return;
        setPage(value);
        setRows(value.items);
        setOlderHasMore(value.hasMore);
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
  }, [level, range, plugin, reloading]);

  // 浏览器前进/后退：URL 变了就照 URL 还原（写回时用的键一一对应）。
  useEffect(() => {
    const restore = () => {
      setLevel(levelFromUrl());
      setRange(rangeFromUrl());
      setPlugin(pluginFromUrl());
    };
    window.addEventListener('popstate', restore);
    return () => window.removeEventListener('popstate', restore);
  }, []);

  const loadOlder = useCallback(() => {
    const last = rows[rows.length - 1];
    if (!last || olderRunning) return;
    setOlderRunning(true);
    setOlderError('');
    void api
      .aggregateLogs({
        level: level === 'all' ? undefined : level,
        since,
        plugins: plugin ? [plugin] : undefined,
        beforeId: last.id,
        limit: LIMIT,
      })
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
  }, [level, olderRunning, plugin, rows, since]);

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
  const filtered = level !== 'all' || range !== 'all' || plugin !== null;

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

        {/* 四张计数卡：全部来自 `levels`，即当前时间窗 + 插件集合下的四级全量。 */}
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
              {loading ? '正在读取…' : `匹配 ${matched} 条，已显示 ${rows.length} 条`}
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
                  ? `这个时间窗里有 ${anything} 条日志，只是都被当前筛选挡住了：换个级别阈值、把时间范围放宽到「全部」，或取消插件过滤。`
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