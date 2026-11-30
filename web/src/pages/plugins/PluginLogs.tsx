/**
 * 插件日志卡：插件调 `host_call("log")` 时宿主落库的那些行，按等级/会话筛着看。
 *
 * 口径与 `GET /api/plugins/{id}/logs` 一致：新的在前、最多 200 行，`total` 是当前筛选下
 * 的总量（库里每插件最多留 2000 条）；`sessions` 是该插件出现过的全部会话，不受会话筛选
 * 影响。「清空」清的是整个插件的日志（后端没有按会话删的入口），所以走一次确认弹窗。
 */
import { RefreshCw, Trash2 } from 'lucide-react';
import { useCallback, useState } from 'react';
import {
  DeleteConfirmation, errorMessage, useSettingsAction, useSettingsResource,
} from '../../components/settings/common';
import { api } from '../../lib/api';
import type { PluginLogEntry, PluginLogSession } from '../../lib/types';

/** 一次最多显示 200 行：后端上限 500，这里按「够看清最近出了什么事」取值。 */
const LOG_LIMIT = 200;

type LevelFilter = 'all' | 'warn' | 'error';
const FILTERS: { key: LevelFilter; label: string }[] = [
  { key: 'all', label: '全部' },
  { key: 'warn', label: '警告' },
  { key: 'error', label: '错误' },
];

/** `at` 是 UTC ISO：卡片里只显示时分秒，完整时间挂在 `title` 上。 */
function clock(iso: string): string {
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? iso : at.toLocaleTimeString(undefined, { hour12: false });
}

/** 会话列：标题优先，没有标题（会话已删）就显示 id 前 12 位；加载期的行显示 `-`。 */
function sessionLabel(sessionId: string | null, sessions: PluginLogSession[]): string {
  if (!sessionId) return '-';
  return sessions.find(session => session.id === sessionId)?.title || sessionId.slice(0, 12);
}

function LogRow({ entry, sessions }: { entry: PluginLogEntry; sessions: PluginLogSession[] }) {
  return <li className="plugin-logs-row" data-level={entry.level}>
    <time className="plugin-logs-time" dateTime={entry.at} title={entry.at}>{clock(entry.at)}</time>
    <span className="plugin-logs-level">{entry.level}</span>
    <span className="plugin-logs-message">{entry.message}</span>
    <span className="plugin-logs-session-cell" title={entry.sessionId ?? undefined}>
      {sessionLabel(entry.sessionId, sessions)}
    </span>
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
  const load = useCallback(
    () => api.pluginLogs(pluginId, LOG_LIMIT, session || undefined),
    [pluginId, session],
  );
  const { data, error, retry } = useSettingsResource(load);
  const [filter, setFilter] = useState<LevelFilter>('all');
  const [confirming, setConfirming] = useState(false);
  const clearAction = useSettingsAction();

  const entries = data?.entries ?? [];
  const sessions = data?.sessions ?? [];
  const total = data?.total ?? 0;
  const counts: Record<LevelFilter, number> = {
    all: entries.length,
    warn: entries.filter(entry => entry.level === 'warn').length,
    error: entries.filter(entry => entry.level === 'error').length,
  };
  const shown = filter === 'all' ? entries : entries.filter(entry => entry.level === filter);

  return <section className="plugins-block">
    <h3>日志 {total > 0 && <span className="plugins-count">{total}</span>}</h3>
    <p className="plugins-hint">
      插件调用 <code>host_call(&quot;log&quot;)</code> 时宿主落的库：每插件最多留 2000 条，这里显示最近 200 条。
    </p>

    <div className="plugin-logs-head">
      <div className="plugin-logs-filters" role="group" aria-label="按等级筛选日志">
        {FILTERS.map(item => <button key={item.key} type="button" className="plugin-logs-filter"
          data-active={filter === item.key ? 'true' : undefined}
          aria-pressed={filter === item.key}
          onClick={() => setFilter(item.key)}>
          {item.label}<span className="plugin-logs-count">{counts[item.key]}</span>
        </button>)}
      </div>
      <label className="plugin-logs-session-pick">
        <span>会话</span>
        <select value={session} aria-label="按会话筛选日志"
          onChange={event => setSession(event.target.value)}>
          <option value="">全部会话</option>
          {sessions.map(item => <option key={item.id} value={item.id}>
            {item.title}（{item.count}）
          </option>)}
        </select>
      </label>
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
            {session ? '这个会话还没有该插件的日志' : '这个插件还没有输出日志'}
          </p>
        : shown.length === 0
          ? <p className="plugins-hint">没有「{FILTERS.find(item => item.key === filter)?.label}」级别的日志。</p>
          : <ul className="plugin-logs-list">{shown.map(entry =>
              <LogRow key={entry.id} entry={entry} sessions={sessions}/>)}</ul>}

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
        retry();
        return `已清空 ${cleared.removed} 条日志`;
      }}/>}
  </section>;
}