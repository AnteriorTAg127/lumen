import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../lib/api';
import { errorText } from './useChat';
import type { Session } from '../lib/types';

const newest = (a: Session, b: Session) => Number(b.pinned) - Number(a.pinned) || b.updatedAt.localeCompare(a.updatedAt);
const firstActive = (items: Session[]) => items.filter(item => item.status === 'active').sort(newest)[0]?.id ?? '';
export function useSessions(authRevision: number) {
  const [sessions, setSessions] = useState<Session[]>([]);
  const sessionsRef = useRef<Session[]>([]);
  const removed = useRef(new Set<string>());
  const [activeId, setActiveId] = useState(() => new URLSearchParams(window.location.search).get('session') || localStorage.getItem('lumen_session') || '');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [attempt, retry] = useState(0);
  const commit = useCallback((items: Session[]) => { sessionsRef.current = items; setSessions(items); }, []);
  const upsert = useCallback((session: Session) => {
    if (removed.current.has(session.id)) return;
    const items = sessionsRef.current;
    const existing = items.find(item => item.id === session.id);
    if (existing && existing.updatedAt > session.updatedAt) return;
    commit(existing ? items.map(item => item === existing ? session : item) : [session, ...items]);
  }, [commit]);
  useEffect(() => {
    let current = true;
    const starting = new Map(sessionsRef.current.map(session => [session.id, session]));
    setLoading(true); setError('');
    void api.sessions(true).then(items => {
      if (!current) return;
      const byId = new Map(items.filter(item => !removed.current.has(item.id)).map(item => [item.id, item]));
      for (const local of sessionsRef.current) {
        const result = byId.get(local.id);
        if ((result && local.updatedAt > result.updatedAt) || (!result && starting.get(local.id) !== local)) byId.set(local.id, local);
      }
      const next = [...byId.values()];
      commit(next);
      setActiveId(id => next.some(item => item.id === id) ? id : firstActive(next));
    }).catch(error => { if (current) setError(errorText(error)); }).finally(() => { if (current) setLoading(false); });
    return () => { current = false; };
  }, [attempt, authRevision, commit]);
  useEffect(() => {
    if (activeId) localStorage.setItem('lumen_session', activeId);
    else localStorage.removeItem('lumen_session');
  }, [activeId]);
  const deselect = useCallback((id: string) => {
    setActiveId(current => current === id ? firstActive(sessionsRef.current.filter(item => item.id !== id)) : current);
  }, []);
  const remove = useCallback((id: string) => {
    removed.current.add(id);
    commit(sessionsRef.current.filter(item => item.id !== id));
    deselect(id);
  }, [commit, deselect]);
  return { sessions, active: sessions.find(item => item.id === activeId), setActiveId, upsert, loading, error, reload: () => retry(n => n + 1), remove, deselect };
}
