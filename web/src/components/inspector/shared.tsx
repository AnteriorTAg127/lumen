import { useEffect, useState, type ComponentProps } from 'react';
import { createPortal } from 'react-dom';
import { Modal } from '../Modal';

const localizedNumber = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 2 });
export function errorText(error: unknown) { return error instanceof Error ? error.message : '请求失败，请重试。'; }
export function count(value: number) { return localizedNumber.format(value); }
export function percentText(value: number) { return `${count(value)}%`; }
export function timestamp(value: string) { return new Date(value).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false }); }
export function orderedRef(seq: number) { return `m${String(seq).padStart(5, '0')}`; }
export function pretty(value: unknown) { return JSON.stringify(value, null, 2) ?? '—'; }

export function useResource<T>(key: string | undefined, revision: number, fetcher: (() => Promise<T>) | undefined) {
  const [result, setResult] = useState<{ key: string; value?: T; error?: string }>();
  const [retry, setRetry] = useState(0);
  const [pending, setPending] = useState(false);
  useEffect(() => {
    if (!key || !fetcher) return;
    let active = true;
    setPending(true);
    setResult(previous => previous?.key === key ? { key, value: previous.value } : undefined);
    // Defer one microtask so a StrictMode effect replay does not issue a duplicate request.
    void Promise.resolve().then(async () => {
      if (!active) return;
      try { const value = await fetcher(); if (active) setResult({ key, value }); }
      catch (cause) { if (active) setResult(previous => ({ key, value: previous?.key === key ? previous.value : undefined, error: errorText(cause) })); }
      finally { if (active) setPending(false); }
    });
    return () => { active = false; };
  }, [key, revision, fetcher, retry]);
  const current = result?.key === key ? result : undefined;
  return { value: current?.value, error: current?.error, loading: Boolean(key) && (pending || current === undefined), retry: () => setRetry(value => value + 1) };
}

export function InspectorDialog(props: ComponentProps<typeof Modal>) {
  return createPortal(<Modal {...props}/>, document.body);
}

export function Skeleton({ label }: { label: string }) {
  return <div className="ri-skeleton" role="status" aria-label={label}><span className="skeleton"/><span className="skeleton"/><span className="skeleton"/></div>;
}

export function Notice({ error, onRetry }: { error?: string; onRetry?: () => void }) {
  return error ? <div className="ri-notice" role="alert"><span>{error}</span>{onRetry && <button type="button" className="button secondary" onClick={onRetry}>重试</button>}</div> : null;
}
