import { useEffect, useRef, useState, type ReactNode } from 'react';
import { AlertCircle, Loader2 } from 'lucide-react';
import { ApiError } from '../../lib/api';
import type { DeviceScope } from '../../lib/types.collab';

export function requestError(cause: unknown): string {
  if (cause instanceof ApiError) return cause.message || `请求失败（HTTP ${cause.status}）`;
  if (cause instanceof TypeError) return '网络请求失败，请检查连接后重试。';
  return cause instanceof Error ? cause.message : '未知错误';
}

/// 带 key 的资源读取：key 变化时丢弃旧值并重新请求，卸载时 abort。
export function useResource<T>(key: string, load: (signal: AbortSignal) => Promise<T>) {
  const loader = useRef(load);
  loader.current = load;
  const [revision, setRevision] = useState(0);
  const [state, setState] = useState<{ key: string; data?: T; error: string }>();
  useEffect(() => {
    const abort = new AbortController();
    let alive = true;
    setState(previous => ({ key, data: previous?.key === key ? previous.data : undefined, error: '' }));
    loader.current(abort.signal)
      .then(data => { if (alive) setState({ key, data, error: '' }); })
      .catch(cause => {
        if (alive) {
          setState(previous => ({
            key,
            data: previous?.key === key ? previous.data : undefined,
            error: requestError(cause),
          }));
        }
      });
    return () => { alive = false; abort.abort(); };
  }, [key, revision]);
  const current = state?.key === key ? state : undefined;
  return {
    data: current?.data,
    error: current?.error ?? '',
    loading: !current,
    reload: () => setRevision(value => value + 1),
  };
}

/// 每秒跳一次的「现在」，用于倒计时与相对时间。
export function useNow(interval = 1000) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), interval);
    return () => window.clearInterval(timer);
  }, [interval]);
  return now;
}

export function relativeTime(value: string | null | undefined, now = Date.now()): string {
  if (!value) return '从未';
  const time = new Date(value).getTime();
  if (!Number.isFinite(time)) return '—';
  const diff = now - time;
  const abs = Math.abs(diff);
  if (abs < 20_000) return diff >= 0 ? '刚刚' : '即将';
  const text = abs < 60_000 ? `${Math.round(abs / 1000)} 秒`
    : abs < 3_600_000 ? `${Math.round(abs / 60_000)} 分钟`
      : abs < 86_400_000 ? `${Math.round(abs / 3_600_000)} 小时`
        : abs < 2_592_000_000 ? `${Math.round(abs / 86_400_000)} 天`
          : `${Math.round(abs / 2_592_000_000)} 个月`;
  return diff >= 0 ? `${text}前` : `${text}后`;
}

export function countdown(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000));
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return `${minutes}:${String(seconds).padStart(2, '0')}`;
}

export function exactTime(value: string | null | undefined): string {
  if (!value) return '—';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toLocaleString('zh-CN', { hour12: false });
}

export function sizeText(bytes: number | null | undefined): string {
  if (!bytes || bytes < 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

export const scopeLabels: Record<DeviceScope, string> = {
  sync: '同步',
  remote_tools: '远程工具',
  admin: '管理',
};

export function Badge({ tone = 'neutral', children }: { tone?: 'neutral' | 'accent' | 'success' | 'warning' | 'danger'; children: ReactNode }) {
  return <span className={`collab-badge ${tone}`}>{children}</span>;
}

export function ScopeBadges({ scopes }: { scopes: DeviceScope[] }) {
  if (!scopes.length) return <span className="muted">无能力</span>;
  return <span className="collab-badges">{scopes.map(scope => <Badge key={scope} tone={scope === 'admin' ? 'warning' : 'neutral'}>{scopeLabels[scope] ?? scope}</Badge>)}</span>;
}

export function Tabs<T extends string>({ items, active, onChange }: {
  items: { id: T; label: string; badge?: number }[];
  active: T;
  onChange: (id: T) => void;
}) {
  return <div className="settings-tabs collab-tabs" role="tablist" aria-label="协作视图">
    {items.map(item => <button
      key={item.id}
      type="button"
      role="tab"
      aria-selected={item.id === active}
      className={item.id === active ? 'selected' : ''}
      onClick={() => onChange(item.id)}
    >
      {item.label}
      {item.badge ? <span className="collab-tab-count">{item.badge}</span> : null}
    </button>)}
  </div>;
}

export function Loading({ label = '正在加载…' }: { label?: string }) {
  return <p className="collab-loading" role="status"><Loader2 size={14} className="spin"/>{label}</p>;
}

export function Empty({ title, hint }: { title: string; hint?: string }) {
  return <div className="collab-empty"><p>{title}</p>{hint && <small>{hint}</small>}</div>;
}

export function ErrorLine({ message, onRetry }: { message: string; onRetry?: () => void }) {
  if (!message) return null;
  return <p className="error-label collab-error" role="alert">
    <AlertCircle size={14}/><span>{message}</span>
    {onRetry && <button type="button" className="collab-link" onClick={onRetry}>重试</button>}
  </p>;
}

/// 危险操作的行内二次确认，不用 alert / 弹窗。
export function ConfirmRow({ message, confirmLabel, busy, onConfirm, onCancel }: {
  message: ReactNode;
  confirmLabel: string;
  busy?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  return <div className="collab-confirm" role="group" aria-label="确认危险操作">
    <p>{message}</p>
    <div className="collab-actions">
      <button type="button" className="button danger" disabled={busy} onClick={onConfirm}>{busy ? '处理中…' : confirmLabel}</button>
      <button type="button" className="button secondary" disabled={busy} onClick={onCancel}>取消</button>
    </div>
  </div>;
}

export function Field({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return <label className="field collab-field"><span>{label}{hint && <small>{hint}</small>}</span>{children}</label>;
}
