/**
 * 定时任务页：一张列表 + 一条新建表单，没有弹窗。
 *
 * 这一页刻意只做「排期」这一件事。`POST /api/session-schedules/{id}/run` 在后端
 * 只把 `nextRunAt` 拉到当下，真正的执行交给服务端 tick——所以按钮叫「立即执行」，
 * 但成功后的文案是「已排入下一轮 · 15 秒内」：说成「已执行」会让用户盯着 `runs`
 * 不动，以为坏了。
 */
import { CalendarClock, CircleAlert, Play, Plus, Power, RefreshCw, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api } from '../../lib/api';
import type { NewSessionSchedule, Session, SessionSchedule } from '../../lib/types';
import './schedules.css';

/**
 * 间隔候选：从「一分钟」到「一天」，覆盖「看一眼」到一个工作节律。
 * 后端收 60–2592000 秒，这里不放开手填，是因为常用值就这几个——
 * 真要 47 分钟，`lumen schedule add` 比一个数字框更好用。
 */
const EVERY_CHOICES = [60, 300, 600, 1800, 3600, 21600, 86400] as const;
const DEFAULT_EVERY = 600;

/** 列表空态就一句话：告诉人「这里现在是空的，以及空着的时候该做什么」。 */
const EMPTY_NOTE = '还没有定时任务。新建一条，让 Lumen 按节奏自己干活。';

const pad = (value: number) => String(value).padStart(2, '0');

/**
 * 时间显示口径（本页专用）：今天只给 `HH:mm`，跨天补上 `MM-DD`。
 *
 * 不复用插件设置页那个 `formatTime`（它打印完整本地时间戳，一行能占掉半个表格），
 * 也不复用 `format.time`（它不区分今天）：列表里最常看的就是「今天几点」，
 * 每条都带日期反而看不到重点。
 */
function formatTime(value: string) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '—';
  const now = new Date();
  const sameDay = date.getFullYear() === now.getFullYear()
    && date.getMonth() === now.getMonth()
    && date.getDate() === now.getDate();
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  return sameDay ? clock : `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${clock}`;
}

/** 「每 N 分钟 / 小时 / 天」：只说人话，不显示秒数。 */
function everyLabel(secs: number) {
  if (secs % 86400 === 0) return secs === 86400 ? '每天' : `每 ${secs / 86400} 天`;
  if (secs % 3600 === 0) return secs === 3600 ? '每小时' : `每 ${secs / 3600} 小时`;
  if (secs % 60 === 0) return secs === 60 ? '每分钟' : `每 ${secs / 60} 分钟`;
  return `每 ${secs} 秒`;
}

/** 排序与后端一致：`next_run_at ASC, id ASC`——马上要跑的在前。 */
const sortSchedules = (items: SessionSchedule[]) =>
  [...items].sort((left, right) => left.nextRunAt.localeCompare(right.nextRunAt) || left.id.localeCompare(right.id));

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}

/** 排期中的行在本地亮 8 秒：「已排入下一轮」是这一页最需要说清的一句话。 */
const PENDING_MS = 8000;

export function SchedulesPage({ onNotice }: { onNotice?: (text: string) => void }) {
  const [sessions, setSessions] = useState<Session[]>([]);
  const [items, setItems] = useState<SessionSchedule[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [reloadKey, setReloadKey] = useState(0);
  const [pending, setPending] = useState<Record<string, true>>({});
  const [busy, setBusy] = useState<Record<string, true>>({});
  const [creating, setCreating] = useState(false);
  const [formError, setFormError] = useState('');
  const [sessionId, setSessionId] = useState('');
  const [name, setName] = useState('');
  const [prompt, setPrompt] = useState('');
  const [everySecs, setEverySecs] = useState<number>(DEFAULT_EVERY);
  const [startDisabled, setStartDisabled] = useState(false);
  const timers = useRef<number[]>([]);

  const notify = useCallback((text: string) => { onNotice?.(text); }, [onNotice]);

  useEffect(() => {
    const registered = timers.current;
    return () => { for (const timer of registered) window.clearTimeout(timer); };
  }, []);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    Promise.allSettled([api.sessions(), api.sessionSchedules()]).then(([sessionResult, scheduleResult]) => {
      if (!alive) return;
      if (sessionResult.status === 'fulfilled') {
        const rows = sessionResult.value.filter(session => session.status !== 'archived');
        setSessions(rows);
        setSessionId(current => current || rows[0]?.id || '');
      } else setSessions([]);
      if (scheduleResult.status === 'fulfilled') {
        setItems(sortSchedules(scheduleResult.value.items));
        setLoadError('');
      } else {
        // 会话表读不到不算致命（下拉会空着并提示），但任务列表读不到必须让人看见。
        setLoadError(errorText(scheduleResult.reason));
      }
    }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [reloadKey]);

  const titleOf = useMemo(() => {
    const map = new Map(sessions.map(session => [session.id, session.title || session.id]));
    return (id: string) => map.get(id) ?? id;
  }, [sessions]);

  /** 8 秒后重拉一次：让「已排入下一轮」回到真实的 `nextRunAt`（tick 已经把它领走或推后）。 */
  const scheduleRefresh = useCallback(() => {
    const timer = window.setTimeout(() => {
      setPending({});
      setReloadKey(key => key + 1);
    }, PENDING_MS);
    timers.current.push(timer);
  }, []);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (creating) return;
    if (!sessionId) { setFormError('先选一个会话：提示词要送进去，得有个去处。'); return; }
    if (!name.trim()) { setFormError('给这条任务起个名字，列表里才认得出。'); return; }
    if (!prompt.trim()) { setFormError('提示词不能为空。'); return; }
    const input: NewSessionSchedule = {
      sessionId, name: name.trim(), prompt: prompt.trim(), everySecs, enabled: !startDisabled,
    };
    setCreating(true); setFormError('');
    try {
      const created = await api.createSessionSchedule(input);
      setItems(current => sortSchedules([created, ...current.filter(item => item.id !== created.id)]));
      setName(''); setPrompt(''); setStartDisabled(false);
      notify(`已新建「${created.name}」· ${everyLabel(created.everySecs)}`);
    } catch (cause) { setFormError(errorText(cause)); }
    finally { setCreating(false); }
  };

  const run = async (item: SessionSchedule) => {
    if (busy[item.id]) return;
    setBusy(current => ({ ...current, [item.id]: true }));
    try {
      const result = await api.runSessionSchedule(item.id);
      setItems(current => sortSchedules(current.map(row => row.id === item.id ? result.schedule : row)));
      setPending(current => ({ ...current, [item.id]: true }));
      notify(`「${item.name}」已排入下一轮 · 15 秒内执行`);
      scheduleRefresh();
    } catch (cause) { notify(`排期失败：${errorText(cause)}`); }
    finally { setBusy(current => { const next = { ...current }; delete next[item.id]; return next; }); }
  };

  const toggle = async (item: SessionSchedule) => {
    if (busy[item.id]) return;
    setBusy(current => ({ ...current, [item.id]: true }));
    try {
      const next = await api.patchSessionSchedule(item.id, { enabled: !item.enabled });
      setItems(current => sortSchedules(current.map(row => row.id === item.id ? next : row)));
      notify(next.enabled ? `「${next.name}」已启用` : `「${next.name}」已停用`);
    } catch (cause) { notify(errorText(cause)); }
    finally { setBusy(current => { const copy = { ...current }; delete copy[item.id]; return copy; }); }
  };

  const remove = async (item: SessionSchedule) => {
    // 二次确认就用浏览器自带的：这一页没有自己的弹窗系统，为此造一个不值。
    if (!window.confirm(`删除定时任务「${item.name}」？删除后这个会话不会再被它叫醒。`)) return;
    if (busy[item.id]) return;
    setBusy(current => ({ ...current, [item.id]: true }));
    try {
      await api.deleteSessionSchedule(item.id);
      setItems(current => current.filter(row => row.id !== item.id));
      notify(`已删除「${item.name}」`);
    } catch (cause) { notify(errorText(cause)); }
    finally { setBusy(current => { const copy = { ...current }; delete copy[item.id]; return copy; }); }
  };

  const empty = !loading && !loadError && items.length === 0;

  return <section className="schedules-page" data-schedules-page>
    <div className="page-inner schedules-inner">
      <header className="schedules-hero">
        <div className="schedules-heading">
          <span className="schedules-kicker"><CalendarClock size={14} aria-hidden="true"/> 会话节奏</span>
          <h1>定时任务</h1>
          <p>按固定间隔，把一段提示词送进指定会话；服务端每分钟检查，最多同时跑两条。</p>
        </div>
      </header>

      <form className="schedules-create" data-schedule-create onSubmit={submit}>
        <label className="field schedules-field-session">会话
          <select
            aria-label="目标会话"
            value={sessionId}
            disabled={!sessions.length}
            onChange={event => setSessionId(event.target.value)}
          >
            {sessions.length === 0
              ? <option value="">没有可用会话</option>
              : sessions.map(session => <option key={session.id} value={session.id}>{session.title || session.id}</option>)}
          </select>
        </label>
        <label className="field schedules-field-name">名称
          <input
            aria-label="任务名称"
            value={name}
            maxLength={80}
            placeholder="晨间摘要"
            onChange={event => setName(event.target.value)}
          />
        </label>
        <label className="field schedules-field-prompt">提示词
          <textarea
            aria-label="提示词"
            value={prompt}
            rows={2}
            placeholder="用三句话总结最近的进展，并列出今天最值得做的一件事。"
            onChange={event => setPrompt(event.target.value)}
          />
        </label>
        <label className="field schedules-field-every">间隔
          <select aria-label="间隔" value={everySecs} onChange={event => setEverySecs(Number(event.target.value))}>
            {EVERY_CHOICES.map(secs => <option key={secs} value={secs}>{everyLabel(secs)}</option>)}
          </select>
        </label>
        <label className="schedules-flag">
          <input type="checkbox" checked={startDisabled} onChange={event => setStartDisabled(event.target.checked)}/>
          <span>先禁用</span>
        </label>
        <button className="button primary schedules-submit" type="submit" disabled={creating || !sessions.length}>
          <Plus size={15} aria-hidden="true"/>{creating ? '正在新建…' : '新建'}
        </button>
        {!sessions.length && <p className="schedules-hint">还没有会话，先去新建一个对话，再回来排节奏。</p>}
        {formError && <p className="schedules-form-error" role="alert">{formError}</p>}
      </form>

      {loadError && <div className="schedules-error" id="schedules-load-error" role="alert">
        <CircleAlert size={15} aria-hidden="true"/>
        <span>读取定时任务失败：{loadError}</span>
        <button type="button" className="button secondary" onClick={() => setReloadKey(key => key + 1)}>
          <RefreshCw size={14} aria-hidden="true"/> 重试
        </button>
      </div>}

      {loading && !items.length && <p className="schedules-loading" role="status">正在读取定时任务…</p>}

      {empty && <div className="schedules-empty" data-schedules-empty>
        <span className="schedules-empty-icon"><CalendarClock size={18} aria-hidden="true"/></span>
        <div><strong>这里还没有节奏</strong><p>{EMPTY_NOTE}</p></div>
      </div>}

      {items.length > 0 && <div className="schedules-panel">
        <div className="schedules-head" aria-hidden="true">
          <span>名称</span><span>节奏</span><span>下次</span><span>上次 / 次数</span><span>状态</span><span className="schedules-head-actions">操作</span>
        </div>
        <ol className="schedules-list">
          {items.map(item => {
            const isPending = pending[item.id] === true;
            const running = busy[item.id] === true;
            return <li
              className="schedules-row"
              key={item.id}
              data-schedule-card=""
              data-schedule-row={item.id}
              data-enabled={item.enabled ? 'true' : 'false'}
            >
              <div className="schedules-cell schedules-cell-name">
                <strong>{item.name}</strong>
                <small title={item.sessionId}>{titleOf(item.sessionId)}</small>
                {item.lastError && <p className="schedules-row-error" data-schedule-error title={item.lastError}>{item.lastError}</p>}
              </div>
              <div className="schedules-cell" data-label="节奏">
                <span className="schedules-every">{everyLabel(item.everySecs)}</span>
              </div>
              <div className="schedules-cell" data-label="下次">
                <span
                  className="schedules-next"
                  data-schedule-next={isPending ? 'pending' : 'scheduled'}
                  title={isPending ? '服务端下一轮 tick 会领走它' : `排定于 ${new Date(item.nextRunAt).toLocaleString('zh-CN', { hour12: false })}`}
                >{isPending ? '已排入下一轮 · 15 秒内' : formatTime(item.nextRunAt)}</span>
              </div>
              <div className="schedules-cell" data-label="上次 / 次数">
                <span className="schedules-last">
                  {item.lastRunAt ? formatTime(item.lastRunAt) : '还没跑过'} · {item.runs} 次
                </span>
              </div>
              <div className="schedules-cell" data-label="状态">
                <span className={`schedules-chip ${item.enabled ? 'is-on' : 'is-off'}`}>{item.enabled ? '启用' : '禁用'}</span>
              </div>
              <div className="schedules-cell schedules-actions">
                <button
                  type="button"
                  className="button secondary schedules-action"
                  data-schedule-run=""
                  disabled={running}
                  // 「只是排期」写在 title 里：按钮不提「跑完」，因为这一下确实不会跑完。
                  title="只置到期：服务端下一轮 tick（15 秒内）才会真正执行"
                  onClick={() => void run(item)}
                ><Play size={13} aria-hidden="true"/> 立即执行</button>
                <button
                  type="button"
                  className="button secondary schedules-action"
                  data-schedule-toggle=""
                  disabled={running}
                  onClick={() => void toggle(item)}
                ><Power size={13} aria-hidden="true"/> {item.enabled ? '停用' : '启用'}</button>
                <button
                  type="button"
                  className="button secondary schedules-action is-danger"
                  data-schedule-delete=""
                  disabled={running}
                  onClick={() => void remove(item)}
                ><Trash2 size={13} aria-hidden="true"/> 删除</button>
              </div>
            </li>;
          })}
        </ol>
      </div>}
    </div>
  </section>;
}