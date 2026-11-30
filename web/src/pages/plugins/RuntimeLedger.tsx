/**
 * 运行时台账：宿主自己数出来的「谁跑了多少、错在哪」。
 *
 * 只读一张表：插件 / 调用 / 失败 / 钩子 / 拒绝 / 超时 / 平均 / 最长 / 最后一次错误，
 * 行尾给一个「清零」。数据来自 `GET /api/plugins/stats`，只活在宿主内存里：
 * 重启清零、没跑过的插件不出现（不是 0，是「没有记录」）。
 *
 * 和日志卡片的分工：那边是**插件自己写的**（落库、重启还在），这边是**宿主数的**。
 * 所以清零也不动日志。
 */
import { AlertTriangle, ExternalLink, RotateCcw, Timer } from 'lucide-react';
import { time } from '../../lib/format';
import type { PluginStats } from '../../lib/types';

/**
 * 毫秒：亚毫秒调用（空转一次 wasm 也就几十微秒）保留两位小数，否则整数会把它们抹成 0；
 * 超过一秒换成秒，免得一列里出现五位数字。
 */
function ms(value: number): string {
  if (value >= 1000) return `${(value / 1000).toFixed(2)} s`;
  return `${value.toFixed(2)} ms`;
}

export function RuntimeLedger({ stats, loading, onReset }: {
  /** 只有「有记录」的插件会进来，顺序由后端给（按 id 升序）。 */
  stats: PluginStats[];
  /** 正在拉数据：空表时显示「读取中」，有旧数据时保持旧数据、只把按钮按下去。 */
  loading?: boolean;
  /** 清空一个插件的台账；后端幂等，重复点也不会报错。 */
  onReset: (id: string) => void;
}): JSX.Element {
  const calls = stats.reduce((sum, row) => sum + row.calls, 0);
  const failures = stats.reduce((sum, row) => sum + row.failures, 0);
  const timeouts = stats.reduce((sum, row) => sum + row.timeouts, 0);
  const denials = stats.reduce((sum, row) => sum + row.hookDenials, 0);

  return <section className="plugins-card runtime-ledger" aria-label="插件运行时台账">
    <header className="plugins-card-head">
      <div>
        <h2>运行时台账</h2>
        <p>宿主数出来的：调用多少次、失败几次、钩子跑了几趟、最慢一次多久、最近一次错在哪。数据只在宿主进程内存里，重启清零；没跑过的插件不出现。</p>
      </div>
      <div className="runtime-ledger-summary">
        <span className="runtime-ledger-pill">{stats.length} 个插件有记录</span>
        <span className="runtime-ledger-pill">{calls} 次调用</span>
        {denials > 0 && <span className="runtime-ledger-pill is-warn"><Timer size={13}/> {denials} 次被钩子拦下</span>}
        {failures > 0 && <span className="runtime-ledger-pill is-bad"><AlertTriangle size={13}/> {failures} 次失败</span>}
        {timeouts > 0 && <span className="runtime-ledger-pill is-bad"><Timer size={13}/> {timeouts} 次超时</span>}
      </div>
    </header>

    <div className="runtime-ledger-table" role="table" aria-label="插件运行时台账">
      <div className="runtime-ledger-row runtime-ledger-head" role="row">
        <span role="columnheader">插件</span>
        <span role="columnheader" title="工具 / 页面动作 / 斜杠指令的调用次数">调用</span>
        <span role="columnheader" title="宿主拒单（没声明的工具）、guest trap、超时都算失败">失败</span>
        <span role="columnheader" title="钩子回调次数：tool.before / tool.after / turn.before / turn.after">钩子</span>
        <span role="columnheader" title="钩子返回 deny 的次数（拦下来是正常工作，不算失败）">拒绝</span>
        <span role="columnheader" title="撞上宿主硬超时（8.5 s）或钩子超时（5 s）的次数，同时计入失败">超时</span>
        <span role="columnheader" title="平均一次调用或钩子的耗时">平均</span>
        <span role="columnheader" title="最慢一次的耗时">最长</span>
        <span role="columnheader">最后一次错误</span>
        <span role="columnheader" aria-label="操作"/>
      </div>

      {stats.map(row => <div key={row.id} role="row"
        className={`runtime-ledger-row${row.failures > 0 ? ' is-bad' : ''}`}>
        <span className="runtime-ledger-plugin" role="cell">
          <code title={row.lastCallAt ? `最后一次调用：${new Date(row.lastCallAt).toLocaleString('zh-CN')}` : '还没有调用过'}>{row.id}</code>
          {row.timeouts > 0 && <span className="runtime-ledger-tag" title={`${row.timeouts} 次超时`}>超时</span>}
        </span>
        <span className="runtime-ledger-num" role="cell" data-label="调用">{row.calls}</span>
        <span className={`runtime-ledger-num${row.failures > 0 ? ' is-bad' : ''}`} role="cell" data-label="失败">{row.failures}</span>
        <span className="runtime-ledger-num" role="cell" data-label="钩子">{row.hookRuns}</span>
        <span className={`runtime-ledger-num${row.hookDenials > 0 ? ' is-warn' : ''}`} role="cell" data-label="拒绝">{row.hookDenials}</span>
        <span className={`runtime-ledger-num${row.timeouts > 0 ? ' is-bad' : ''}`} role="cell" data-label="超时">{row.timeouts}</span>
        <span className="runtime-ledger-num is-dim" role="cell" data-label="平均">{row.calls + row.hookRuns > 0 ? ms(row.avgMs) : '—'}</span>
        <span className="runtime-ledger-num is-dim" role="cell" data-label="最长">{row.calls + row.hookRuns > 0 ? ms(row.maxMs) : '—'}</span>
        <span className="runtime-ledger-error" role="cell"
          title={row.lastError ? `${row.lastErrorAt ? new Date(row.lastErrorAt).toLocaleString('zh-CN') : ''} ${row.lastError}`.trim() : '还没有失败过'}>
          {row.lastError
            ? <><span className="runtime-ledger-when">{row.lastErrorAt ? time(row.lastErrorAt) : '—'}</span> {row.lastError}</>
            : <span className="runtime-ledger-off">没有失败过</span>}
        </span>
        <span className="runtime-ledger-actions" role="cell">
          <button type="button" className="plugins-button is-tiny" disabled={loading}
            title="清空这个插件的台账。插件自己写的日志不受影响。"
            onClick={() => onReset(row.id)}>
            <RotateCcw size={12}/> 清零
          </button>
        </span>
      </div>)}

      {loading && stats.length === 0 && <p className="plugins-empty-line">正在读台账…</p>}
      {!loading && stats.length === 0 && <p className="plugins-empty-line">还没有调用记录。</p>}
    </div>

    <p className="runtime-ledger-foot">
      「失败」包含宿主拒单、guest trap 与超时；钩子返回 deny 是正常工作，只算「拒绝」不算失败。
      台账不会自己过期，想从头数就点「清零」——它不会动插件自己写的日志（那张卡片在上面）。
      <a className="runtime-ledger-link" href="/api/plugins/stats" target="_blank" rel="noreferrer">
        <ExternalLink size={11}/> 原始 JSON
      </a>
    </p>
  </section>;
}