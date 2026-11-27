import { CircleAlert } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { ApiError } from '../../lib/api';
import type { RunStatus, TaskStatus } from '../../lib/types.teams';

export const runStatuses: Record<RunStatus, string> = {
  queued: '排队中', running: '运行中', completed: '已完成', blocked: '已阻塞', failed: '失败', cancelled: '已取消',
};
export const taskStatuses: Record<TaskStatus, string> = {
  pending: '待处理', in_progress: '进行中', completed: '已完成', blocked: '已阻塞', failed: '失败', cancelled: '已取消',
};
export const money = (microusd: number) => `$${(microusd / 1_000_000).toFixed(2)}`;
const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'medium' });
export function time(value?: string | null) {
  if (!value) return '—';
  const date = new Date(value);
  return Number.isFinite(date.getTime()) ? dateFormat.format(date) : value;
}
export function errorText(error: unknown) {
  return error instanceof ApiError || error instanceof Error ? error.message : '请求失败，请重试。';
}
export function parseInput(value: string): unknown {
  if (!value.trim()) return undefined;
  try { return JSON.parse(value); } catch { throw new Error('输入需要是有效的 JSON。'); }
}
export function Badge({ status, children }: { status: string; children: ReactNode }) {
  const tone = ['completed'].includes(status) ? 'success' : ['failed', 'blocked'].includes(status) ? 'danger' :
    ['running', 'in_progress'].includes(status) ? 'accent' : 'neutral';
  return <span className="teams-badge" data-tone={tone}>{children}</span>;
}
export function Notice({ error, retry }: { error?: string; retry?: () => void }) {
  return error ? <div className="teams-notice" role="alert"><CircleAlert size={16} aria-hidden="true"/><span>{error}</span>{retry && <button className="teams-button" onClick={retry}>重试</button>}</div> : null;
}
export function Loading({ label }: { label: string }) {
  return <div role="status" className="teams-loading">{label}…</div>;
}
export function Empty({ children }: { children: ReactNode }) {
  return <p className="teams-empty">{children}</p>;
}

/** Keep the last successful value during refresh. Abort and ignore results from superseded keys. */
export function useTeamsResource<T>(key: string | undefined, load: (signal: AbortSignal) => Promise<T>, interval = 0) {
  const loader = useRef(load);
  loader.current = load;
  const [result, setResult] = useState<{ key: string; value?: T; error?: string }>();
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (key === undefined) return;
    const controller = new AbortController();
    let timer: number | undefined;
    async function refresh() {
      if (controller.signal.aborted) return;
      try {
        const value = await loader.current(controller.signal);
        if (!controller.signal.aborted) setResult({ key: key!, value });
      } catch (error) {
        if (!controller.signal.aborted) setResult(old => ({ key: key!, value: old?.key === key ? old?.value : undefined, error: errorText(error) }));
      } finally {
        if (!controller.signal.aborted && interval) timer = window.setTimeout(() => void refresh(), interval);
      }
    }
    queueMicrotask(() => void refresh());
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [key, interval, revision]);
  const current = result?.key === key ? result : undefined;
  return { value: current?.value, error: current?.error, loading: key !== undefined && !current, refresh: () => setRevision(n => n + 1) };
}
