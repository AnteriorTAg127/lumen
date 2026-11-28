import { CheckCircle2, RefreshCw } from 'lucide-react';
import { useState } from 'react';
import { collabApi } from '../../lib/collabApi';
import type { Json } from '../../lib/types';
import type { SyncConflict } from '../../lib/types.collab';
import { Badge, Empty, ErrorLine, Loading, relativeTime, requestError, useNow, useResource } from './shared';

const entityLabels: Record<string, string> = { message: '消息', block: '上下文块', document: '知识文档', session: '会话' };

function jsonText(value: Json | undefined): string {
  if (value === undefined) return '—';
  if (value === null) return 'null';
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (trimmed.startsWith('{') || trimmed.startsWith('[')) {
      try { return JSON.stringify(JSON.parse(trimmed) as unknown, null, 2); } catch { /* 原样显示 */ }
    }
    return value;
  }
  try { return JSON.stringify(value, null, 2); } catch { return String(value); }
}

export function Conflicts({ onNotice, onResolved }: { onNotice: (text: string) => void; onResolved: () => void }) {
  const [pendingOnly, setPendingOnly] = useState(true);
  const conflicts = useResource(`collab:conflicts:${pendingOnly}`, signal => collabApi.conflicts(undefined, pendingOnly, signal));
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [handled, setHandled] = useState<string[]>([]);
  const now = useNow(10_000);
  const items = (conflicts.data ?? []).filter(item => !handled.includes(item.id));

  const resolve = async (conflict: SyncConflict, resolution: 'local' | 'remote' | 'dismissed') => {
    if (busy) return;
    setBusy(`${conflict.id}:${resolution}`); setError('');
    try {
      const updated = await collabApi.resolveConflict(conflict.id, resolution);
      setHandled(previous => [...previous, conflict.id]);
      onNotice(resolution === 'local' ? '冲突已按本地内容裁决' : resolution === 'remote' ? '冲突已按远端内容裁决' : `冲突已忽略（后端按 ${updated.resolution} 记录）`);
      onResolved();
      conflicts.reload();
    } catch (cause) {
      setError(requestError(cause));
    } finally {
      setBusy('');
    }
  };

  return <div className="collab-stack">
    <div className="collab-toolbar">
      <div className="collab-toolbar-text">
        <strong>冲突 {items.length} 条</strong>
        <span className="muted">同一条消息在两边被改写时产生；逐条选一边为准。</span>
      </div>
      <label className="collab-switch">
        <input type="checkbox" checked={pendingOnly} onChange={event => setPendingOnly(event.target.checked)}/>
        只看待处理
      </label>
      <button type="button" className="button secondary" onClick={conflicts.reload} disabled={conflicts.loading}><RefreshCw size={14}/>刷新</button>
    </div>

    <ErrorLine message={error || conflicts.error} onRetry={conflicts.reload}/>
    {conflicts.loading && <Loading label="正在读取冲突…"/>}
    {!conflicts.loading && items.length === 0 && <div className="collab-card">
      <Empty title="没有待处理的冲突" hint="两边都没改过同一条内容。导入同步包后若有冲突，会出现在这里。"/>
    </div>}

    <div className="collab-conflicts">
      {items.map(conflict => <article className="collab-card collab-conflict" key={conflict.id}>
        <header className="collab-card-head">
          <div>
            <h3>{entityLabels[conflict.entity] ?? conflict.entity} <code className="collab-id">{conflict.entityId}</code></h3>
            <p className="muted">会话 {conflict.sessionId} · 产生于 {relativeTime(conflict.createdAt, now)}
              {conflict.resolution !== 'pending' && <> · <Badge tone="neutral">{conflict.resolution}</Badge></>}</p>
          </div>
        </header>
        <div className="collab-diff">
          <section className="collab-diff-side local">
            <h4><span className="collab-swatch local"/>本地</h4>
            <pre tabIndex={0}>{jsonText(conflict.local)}</pre>
          </section>
          <section className="collab-diff-side remote">
            <h4><span className="collab-swatch remote"/>远端</h4>
            <pre tabIndex={0}>{jsonText(conflict.remote)}</pre>
          </section>
        </div>
        <div className="collab-actions">
          <button type="button" className="button primary" disabled={!!busy} onClick={() => void resolve(conflict, 'local')}>
            {busy === `${conflict.id}:local` ? '处理中…' : '用本地'}
          </button>
          <button type="button" className="button secondary" disabled={!!busy} onClick={() => void resolve(conflict, 'remote')}>
            {busy === `${conflict.id}:remote` ? '处理中…' : '用远端'}
          </button>
          <button type="button" className="button secondary" disabled={!!busy} onClick={() => void resolve(conflict, 'dismissed')} title="当前后端不支持 dismissed：会退化成两边都保留（merged）">
            {busy === `${conflict.id}:dismissed` ? '处理中…' : '忽略'}
          </button>
          {handled.length > 0 && handled.includes(conflict.id) && <span className="collab-ok"><CheckCircle2 size={14}/>已处理</span>}
        </div>
      </article>)}
    </div>
  </div>;
}