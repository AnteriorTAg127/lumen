/**
 * 按天台账：重启之后还看得到的「昨天谁崩了多少次」。
 *
 * 和上面那张运行时台账的分工：
 *
 * - `RuntimeLedger` 读的是宿主**内存**里的累计值（`GET /api/plugins/stats`），重启清零；
 * - 这张表读的是 `plugin_stats_daily`（`GET /api/plugins/stats/history`）：宿主每 60 秒
 *   把内存增量按 UTC 日期**累加**落库，保留 90 天。所以它回答的是趋势问题，
 *   而不是「当前进程跑成什么样」。
 *
 * 行按天分组（最近的在上），每天先给一行小标题：日期 + 当天合计。窗口由顶部三个
 * chip 控制，`onDaysChange` 去重新拉数据；`days` 用后端返回的夹取结果回填。
 */
import { Fragment } from 'react';
import { CalendarDays, ExternalLink } from 'lucide-react';
import type { PluginStatsDaily } from '../../lib/types';

/** 三个常用窗口：一周看异常、两周看节奏、一个月看趋势。 */
const RANGES = [7, 14, 30];

/**
 * 毫秒：和 `RuntimeLedger` 同一套口径——亚毫秒保留两位小数，超过一秒换成秒。
 */
function ms(value: number): string {
  if (value >= 1000) return `${(value / 1000).toFixed(2)} s`;
  return `${value.toFixed(2)} ms`;
}

/** 一天的合计：只用于小标题，四舍五入到整数，别让标题比表格还长。 */
function totalsOf(rows: PluginStatsDaily[]): { calls: number; failures: number; timeouts: number } {
  return rows.reduce(
    (sum, row) => ({
      calls: sum.calls + row.calls,
      failures: sum.failures + row.failures,
      timeouts: sum.timeouts + row.timeouts,
    }),
    { calls: 0, failures: 0, timeouts: 0 },
  );
}

export function StatsHistory({ rows, days, onDaysChange, loading = false, pluginName }: {
  /** 后端给的行：按 `day` 升序、同天按 `pluginId` 升序（这里再按天倒序分组显示）。 */
  rows: PluginStatsDaily[];
  /** 当前窗口（后端夹取之后的实际值），用来点亮 chip。 */
  days: number;
  /** 换窗口：上层去重新拉 `api.pluginStatsHistory(next)`。 */
  onDaysChange: (days: number) => void;
  /** 正在拉这一份数据：只在还没有行的时候显示骨架，别让已有趋势闪一下。 */
  loading?: boolean;
  /** 选中插件的显示名：写进说明文案，避免「这个表到底是谁的」要靠猜。 */
  pluginName?: string;
}): JSX.Element {
  // 按天分组：Map 保持插入顺序，最后把日期倒过来排（最近的先说）。
  const grouped = new Map<string, PluginStatsDaily[]>();
  for (const row of rows) {
    const bucket = grouped.get(row.day);
    if (bucket) bucket.push(row);
    else grouped.set(row.day, [row]);
  }
  const dayGroups = [...grouped.entries()].sort(([left], [right]) => right.localeCompare(left));

  return <section className="plugins-card stats-history" aria-label="插件台账按天留存">
    <header className="plugins-card-head">
      <div>
        <h2>按天台账{pluginName ? <span className="stats-history-who"> · {pluginName}</span> : null}</h2>
        <p>
          宿主每 60 秒把内存里的增量按 UTC 日期累加进 <code>plugin_stats_daily</code>，所以重启之后这些数字还在；
          保留 90 天。平均的分母是调用 + 钩子，和上面的台账同口径。
        </p>
      </div>
      <div className="stats-history-ranges" role="group" aria-label="台账时间窗口">
        {RANGES.map(range => <button key={range} type="button"
          className={`stats-history-chip${days === range ? ' is-on' : ''}`}
          aria-pressed={days === range}
          title={`看最近 ${range} 天（按天累加，含今天）`}
          onClick={() => onDaysChange(range)}>
          {range} 天
        </button>)}
      </div>
    </header>

    {rows.length === 0 && loading
      ? <p className="plugins-empty-line" aria-live="polite">正在读这一份按天台账…</p>
      : rows.length === 0
      ? <p className="plugins-empty-line">
          最近 {days} 天还没有落库记录——宿主跑起来之后每分钟写一次；如果一直空着，看看
          <code>LUMEN_STATS_FLUSH_SECS</code> 是不是被设成了 0。
        </p>
      : <div className="stats-history-table" role="table" aria-label="插件台账按天历史">
          <div className="stats-history-row stats-history-head" role="row">
            <span role="columnheader">插件</span>
            <span role="columnheader" title="工具 / 页面动作 / 斜杠指令的调用次数">调用</span>
            <span role="columnheader" title="失败的调用数（宿主拒单、guest trap、超时都算）">失败</span>
            <span role="columnheader" title="钩子回调次数：tool.before / tool.after / turn.before / turn.after">钩子</span>
            <span role="columnheader" title="钩子返回 deny 的次数（正常工作，不算失败）">拒绝</span>
            <span role="columnheader" title="撞上宿主或钩子硬超时的次数，同时计入失败">超时</span>
            <span role="columnheader" title="当天平均一次调用/钩子的耗时">平均</span>
            <span role="columnheader" title="当天最慢一次的耗时">最长</span>
            <span role="columnheader">最后错误</span>
          </div>

          {dayGroups.map(([day, dayRows]) => {
            const totals = totalsOf(dayRows);
            return <Fragment key={day}>
              <div className="stats-history-day" role="row">
                <span role="cell" className="stats-history-day-label">
                  <CalendarDays size={11}/> {day}
                </span>
                <span role="cell" className="stats-history-day-total">
                  {totals.calls} 次调用 · {totals.failures} 次失败
                  {totals.timeouts > 0 ? ` · ${totals.timeouts} 次超时` : ''}
                </span>
              </div>
              {dayRows.map(row => <div key={`${day}:${row.pluginId}`} role="row"
                className={`stats-history-row${row.failures > 0 ? ' is-bad' : ''}`}>
                <code className="stats-history-plugin" role="cell"
                  title={`最后落库：${new Date(row.updatedAt).toLocaleString('zh-CN')}`}>
                  {row.pluginId}
                </code>
                <span className="stats-history-num" role="cell" data-label="调用">{row.calls}</span>
                <span className={`stats-history-num${row.failures > 0 ? ' is-bad' : ''}`} role="cell" data-label="失败">{row.failures}</span>
                <span className="stats-history-num" role="cell" data-label="钩子">{row.hookRuns}</span>
                <span className={`stats-history-num${row.hookDenials > 0 ? ' is-warn' : ''}`} role="cell" data-label="拒绝">{row.hookDenials}</span>
                <span className={`stats-history-num${row.timeouts > 0 ? ' is-bad' : ''}`} role="cell" data-label="超时">{row.timeouts}</span>
                <span className="stats-history-num is-dim" role="cell" data-label="平均">
                  {row.calls + row.hookRuns > 0 ? ms(row.avgMs) : '—'}
                </span>
                <span className="stats-history-num is-dim" role="cell" data-label="最长">
                  {row.calls + row.hookRuns > 0 ? ms(row.maxMs) : '—'}
                </span>
                <span className="stats-history-error" role="cell"
                  title={row.lastError ?? '这一天没有失败'}>
                  {row.lastError ?? <span className="stats-history-off">没有失败</span>}
                </span>
              </div>)}
            </Fragment>;
          })}
        </div>}

    <p className="stats-history-foot">
      按天表只记数字、不留调用明细，所以没有「清零」——想从头数就换一台数据目录。
      每天一行由多次 flush 累加而成，<code>max_micros</code> 取当天最大，错误取当天最近一次。
      <a className="stats-history-link" href={`/api/plugins/stats/history?days=${days}`} target="_blank" rel="noreferrer">
        <ExternalLink size={11}/> 原始 JSON
      </a>
    </p>
  </section>;
}
