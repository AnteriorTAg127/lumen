import { CheckCircle2, RefreshCw, Trash2 } from 'lucide-react';
import { useState } from 'react';
import { applySyncConflict } from '../../lib/api';
import { collabApi } from '../../lib/collabApi';
import type { Json } from '../../lib/types';
import type { SyncConflict } from '../../lib/types.collab';
import { Badge, ConfirmRow, Empty, ErrorLine, Loading, relativeTime, requestError, useNow, useResource } from './shared';

const entityLabels: Record<string, string> = { message: '消息', block: '上下文块', document: '知识文档', session: '会话', plugin: '插件' };

/** 后端把密钥类配置换成这个占位；展示原样、永不写回。 */
const SECRET_MASK = '••••';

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

function isRecord(value: Json | undefined): value is Record<string, Json> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

/** 插件冲突的一侧：`{ enabled, config }`，`config` 里的密钥已被后端抹成占位。 */
function pluginSide(value: Json | undefined): { enabled: boolean | null; entries: [string, Json][] } {
  if (!isRecord(value)) return { enabled: null, entries: [] };
  const entries = isRecord(value.config)
    ? Object.entries(value.config).sort(([left], [right]) => left.localeCompare(right))
    : [];
  return { enabled: typeof value.enabled === 'boolean' ? value.enabled : null, entries };
}

function masked(value: Json): boolean {
  return typeof value === 'string' && value.includes(SECRET_MASK);
}

function scalarText(value: Json): string {
  if (value === null) return '—';
  if (typeof value === 'string') return value;
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return String(value);
  try { return JSON.stringify(value); } catch { return String(value); }
}

/** 一栏插件状态：启用与否 + 配置键值（掩码值只显示，不给任何交互）。 */
function PluginSide({ label, tone, value }: { label: string; tone: 'local' | 'remote'; value: Json }) {
  const { enabled, entries } = pluginSide(value);
  return <section className={`collab-diff-side ${tone}`}>
    <h4><span className={`collab-swatch ${tone}`}/>{label}</h4>
    <dl className="collab-meta">
      <div><dt>启用</dt><dd>{enabled === null ? '—' : enabled ? '是' : '否'}</dd></div>
      {entries.map(([key, item]) => <div key={key}>
        <dt>{key}{masked(item) && <span className="muted"> · 密钥</span>}</dt>
        <dd>{masked(item) ? <span className="muted">{SECRET_MASK}</span> : scalarText(item)}</dd>
      </div>)}
      {entries.length === 0 && <div><dt>配置</dt><dd className="muted">（包里没有这一侧的值）</dd></div>}
    </dl>
  </section>;
}

export function Conflicts({ onNotice, onResolved }: { onNotice: (text: string) => void; onResolved: () => void }) {
  const [pendingOnly, setPendingOnly] = useState(true);
  const conflicts = useResource(`collab:conflicts:${pendingOnly}`, signal => collabApi.conflicts(undefined, pendingOnly, signal));
  const stats = useResource('collab:conflict-stats', signal => collabApi.conflictStats(signal));
  const [busy, setBusy] = useState('');
  const [pruneConfirm, setPruneConfirm] = useState(false);
  const [error, setError] = useState('');
  const [handled, setHandled] = useState<string[]>([]);
  const now = useNow(10_000);
  const items = (conflicts.data ?? []).filter(item => !handled.includes(item.id));

  const resolve = async (conflict: SyncConflict, resolution: 'local' | 'remote' | 'dismissed') => {
    if (busy) return;
    setBusy(`${conflict.id}:${resolution}`); setError('');
    try {
      if (conflict.entity === 'plugin') {
        const result = await applySyncConflict(conflict.id, resolution);
        onNotice(resolution === 'local'
          ? '插件状态：已保留本机值'
          : resolution === 'remote'
            ? (result.applied ? '插件状态：已按包里的值覆盖本机' : '插件状态：本机已与包里一致，无需改动')
            : '插件冲突已忽略，本机保持导入后的状态');
      } else {
        await collabApi.resolveConflict(conflict.id, resolution);
        onNotice(resolution === 'local' ? '冲突已按本地内容裁决' : resolution === 'remote' ? '冲突已按远端内容裁决' : '冲突已忽略，两边内容都保留');
      }
      setHandled(previous => [...previous, conflict.id]);
      onResolved();
      conflicts.reload();
      stats.reload();
    } catch (cause) {
      setError(requestError(cause));
    } finally {
      setBusy('');
    }
  };

  const prune = async () => {
    if (busy) return;
    setBusy('prune'); setError('');
    try {
      const result = await collabApi.pruneConflicts(30);
      setPruneConfirm(false);
      onNotice(result.removed > 0
        ? `已清理 ${result.removed} 条已裁决冲突`
        : '没有可清理的已裁决冲突（30 天内的裁决会保留）');
      onResolved();
      conflicts.reload();
      stats.reload();
    } catch (cause) {
      setError(requestError(cause));
    } finally {
      setBusy('');
    }
  };

  return <div className="collab-stack">
    <div className="collab-toolbar">
      <div className="collab-toolbar-text">
        <strong>{stats.data
          ? `${stats.data.pending} 条待处理 · ${stats.data.resolved} 条已裁决`
          : `冲突 ${items.length} 条`}</strong>
        <span className="muted">同一条消息在两边被改写、或插件状态导入覆盖了本机配置时产生；逐条选一边为准。</span>
      </div>
      <label className="collab-switch">
        <input type="checkbox" checked={pendingOnly} onChange={event => setPendingOnly(event.target.checked)}/>
        只看待处理
      </label>
      <button type="button" className="button secondary" onClick={() => setPruneConfirm(true)} disabled={!!busy || !stats.data || stats.data.resolved === 0} title="删除 30 天前已裁决的冲突；待处理的冲突永远保留">
        <Trash2 size={14}/>清理已裁决
      </button>
      <button type="button" className="button secondary" onClick={conflicts.reload} disabled={conflicts.loading}><RefreshCw size={14}/>刷新</button>
    </div>

    {pruneConfirm && <ConfirmRow
      message={<>清理 <strong>30 天前</strong>已裁决的冲突？待处理的冲突永远不会被删除。</>}
      confirmLabel="确认清理"
      busy={busy === 'prune'}
      onConfirm={() => void prune()}
      onCancel={() => setPruneConfirm(false)}
    />}

    <ErrorLine message={error || conflicts.error || stats.error} onRetry={conflicts.reload}/>
    {conflicts.loading && <Loading label="正在读取冲突…"/>}
    {!conflicts.loading && items.length === 0 && <div className="collab-card">
      <Empty title="没有待处理的冲突" hint="两边都没改过同一条内容。导入同步包后若有冲突，会出现在这里。"/>
    </div>}

    <div className="collab-conflicts">
      {items.map(conflict => {
        const plugin = conflict.entity === 'plugin';
        return <article className="collab-card collab-conflict" key={conflict.id}>
          <header className="collab-card-head">
            <div>
              <h3>
                {entityLabels[conflict.entity] ?? conflict.entity}
                {plugin && <> <Badge tone="accent">插件</Badge></>}
                {' '}<code className="collab-id">{conflict.entityId}</code>
              </h3>
              <p className="muted">
                {plugin ? '设备级（不属于任何会话）' : <>会话 {conflict.sessionId}</>} · 产生于 {relativeTime(conflict.createdAt, now)}
                {conflict.resolution !== 'pending' && <> · <Badge tone="neutral">{conflict.resolution}</Badge></>}
              </p>
            </div>
          </header>
          {plugin && <p className="muted">插件状态：选「本机」保留本地值，选「对方」按包里的值覆盖</p>}
          <div className="collab-diff">
            {plugin
              ? <>
                  <PluginSide label="本机" tone="local" value={conflict.local}/>
                  <PluginSide label="对方" tone="remote" value={conflict.remote}/>
                </>
              : <>
                  <section className="collab-diff-side local">
                    <h4><span className="collab-swatch local"/>本地</h4>
                    <pre tabIndex={0}>{jsonText(conflict.local)}</pre>
                  </section>
                  <section className="collab-diff-side remote">
                    <h4><span className="collab-swatch remote"/>远端</h4>
                    <pre tabIndex={0}>{jsonText(conflict.remote)}</pre>
                  </section>
                </>}
          </div>
          <div className="collab-actions">
            <button type="button" className="button primary" disabled={!!busy} onClick={() => void resolve(conflict, 'local')}>
              {busy === `${conflict.id}:local` ? '处理中…' : plugin ? '保留本机' : '用本地'}
            </button>
            <button type="button" className="button secondary" disabled={!!busy} onClick={() => void resolve(conflict, 'remote')}>
              {busy === `${conflict.id}:remote` ? '处理中…' : plugin ? '用对方' : '用远端'}
            </button>
            <button type="button" className="button secondary" disabled={!!busy} onClick={() => void resolve(conflict, 'dismissed')} title={plugin ? '标记为忽略：本机配置保持导入后的状态，仅从待处理列表移除' : '标记为忽略：不改动任何一边的消息，仅从待处理列表移除'}>
              {busy === `${conflict.id}:dismissed` ? '处理中…' : '忽略'}
            </button>
            {handled.length > 0 && handled.includes(conflict.id) && <span className="collab-ok"><CheckCircle2 size={14}/>已处理</span>}
          </div>
        </article>;
      })}
    </div>
  </div>;
}