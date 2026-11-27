import { useEffect, useId, useState, type ReactNode } from 'react';
import type { BudgetScope } from '../../lib/types.cost';

export const scopes: BudgetScope[] = ['day', 'month', 'session'];
export const scopeLabels: Record<BudgetScope, string> = { day: '日预算', month: '月预算', session: '会话预算' };
export const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);
export function useResource<T>(load: () => Promise<T>, interval?: number) {
  const [state, setState] = useState<{ load: typeof load; data?: T; error?: string }>();
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let active = true;
    let pending = false;
    const fetchData = async () => {
      if (pending) return;
      pending = true;
      try { const data = await load(); if (active) setState({ load, data }); }
      catch (error) { if (active) setState(previous => ({ load, data: previous?.load === load ? previous.data : undefined, error: errorMessage(error) })); }
      finally { pending = false; }
    };
    const refreshVisible = () => { if (!document.hidden && document.hasFocus()) void fetchData(); };
    void fetchData();
    const timer = interval ? window.setInterval(refreshVisible, interval) : undefined;
    if (interval) window.addEventListener('focus', refreshVisible);
    return () => { active = false; window.clearInterval(timer); window.removeEventListener('focus', refreshVisible); };
  }, [load, interval, revision]);
  return { ...(state?.load === load ? state : {}), retry: () => setRevision(r => r + 1) };
}
export function Feedback({ error, retry }: { error?: string; retry?: () => void }) {
  return error ? <p className="error-label cost-feedback" role="alert">{error}{retry && <button type="button" className="button secondary" aria-label="重试加载" onClick={retry}>重试</button>}</p> : null;
}
export function Tabs<T extends string>({ items, active, onChange, label, children }: { items: readonly { id: T; label: string }[]; active: T; onChange: (id: T) => void; label: string; children: ReactNode }) {
  const base = useId();
  return <><div className="settings-tabs cost-tabs" role="tablist" aria-label={label}>{items.map((item, index) => <button key={item.id} id={`${base}-${item.id}`} aria-controls={`${base}-panel`} role="tab" type="button" aria-label={item.label} aria-selected={active === item.id} tabIndex={active === item.id ? 0 : -1} className={active === item.id ? 'selected' : ''} onClick={() => onChange(item.id)} onKeyDown={event => {
    const next = event.key === 'ArrowRight' ? (index + 1) % items.length : event.key === 'ArrowLeft' ? (index + items.length - 1) % items.length : event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1 : -1;
    if (next >= 0) { event.preventDefault(); onChange(items[next].id); document.getElementById(`${base}-${items[next].id}`)?.focus(); }
  }}>{item.label}</button>)}</div><div id={`${base}-panel`} role="tabpanel" aria-labelledby={`${base}-${active}`}>{children}</div></>;
}