import { AlertTriangle, ArrowLeftRight, RefreshCw } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ApiError, applySyncConflict } from '../../lib/api';
import { collabApi } from '../../lib/collabApi';
import type { Json } from '../../lib/types';
import type { SyncConflict } from '../../lib/types.collab';
import { errorMessage } from './common';

/** 后端把密钥类配置换成这个占位；这里只展示，永远不写回。 */
const SECRET_MASK = '••••';

type Decision = 'local' | 'remote' | 'dismissed';

type Side = { enabled: boolean | null; entries: [string, Json][] };

function isRecord(value: Json | undefined): value is Record<string, Json> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

/** 冲突某一侧的形状：`{ enabled, config }`，`config` 里的密钥已被后端抹成占位。 */
function readSide(value: Json | undefined): Side {
  if (!isRecord(value)) return { enabled: null, entries: [] };
  const entries = isRecord(value.config)
    ? Object.entries(value.config).sort(([left], [right]) => left.localeCompare(right))
    : [];
  return { enabled: typeof value.enabled === 'boolean' ? value.enabled : null, entries };
}

const isSecret = (value: Json) => typeof value === 'string' && value.includes(SECRET_MASK);

function valueText(value: Json): string {
  if (value === null) return '—';
  if (typeof value === 'string') return value;
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return String(value);
  try { return JSON.stringify(value); } catch { return String(value); }
}

function ConflictSide({ label, tone, value }: { label: string; tone: 'local' | 'remote'; value: Json }) {
  const { enabled, entries } = readSide(value);
  return <section className={`plugin-conflict-side ${tone}`}>
    <h4><span className={`plugin-conflict-swatch ${tone}`}/>{label}</h4>
    <dl className="plugin-conflict-meta">
      <div><dt>启用</dt><dd>{enabled === null ? '—' : enabled ? '是' : '否'}</dd></div>
      {entries.map(([key, item]) => <div key={key}>
        <dt>{key}{isSecret(item) && <span className="muted"> · 密钥</span>}</dt>
        <dd className={isSecret(item) ? 'muted' : undefined}>{isSecret(item) ? SECRET_MASK : valueText(item)}</dd>
      </div>)}
      {entries.length === 0 && <div><dt>配置</dt><dd className="muted">（这一侧没有配置值）</dd></div>}
    </dl>
  </section>;
}

/**
 * 设置 → 插件里的就地冲突面板：只在存在待处理插件冲突时出现。
 *
 * 数据来自 `GET /api/sync/conflicts?pendingOnly=true` 并按 `entity === 'plugin'` 过滤；
 * 裁决沿用协作页的 `POST /api/sync/conflicts/{id}/apply`：`local` 只记状态，
 * `remote` 会把包里那份启用状态与配置写回本机。
 */
export default function PluginConflictsPanel({ onChanged }: { onChanged?: () => void }) {
  const [items, setItems] = useState<SyncConflict[]>([]);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState('');
  const [loading, setLoading] = useState(false);
  const seq = useRef(0);

  const load = useCallback(async (quiet = false) => {
    const ticket = ++seq.current;
    if (!quiet) setLoading(true);
    try {
      const rows = await collabApi.conflicts(undefined, true);
      if (ticket === seq.current) setItems(rows.filter(row => row.entity === 'plugin'));
    } catch (cause) {
      if (ticket === seq.current) setError(errorMessage(cause));
    } finally {
      if (ticket === seq.current) setLoading(false);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  const decide = async (conflict: SyncConflict, decision: Decision) => {
    if (busy) return;
    setBusy(`${conflict.id}:${decision}`);
    setError(''); setNotice('');
    try {
      const result = await applySyncConflict(conflict.id, decision);
      setNotice(decision === 'local'
        ? '已保留本机的启用状态与配置'
        : decision === 'remote'
          ? (result.applied ? '已按对方的值覆盖本机' : '本机已经与对方一致，无需改动')
          : '已忽略这条冲突，本机配置保持不变');
      await load(true);
      onChanged?.();
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 409) {
        setNotice('这条冲突已经被处理过了，已刷新列表');
        await load(true);
        onChanged?.();
      } else {
        setError(errorMessage(cause));
      }
    } finally {
      setBusy('');
    }
  };

  // 没有待处理的插件冲突就不占位置：设置页不塞空卡片。
  if (items.length === 0) return null;

  return <section className="plugin-conflicts" aria-label="插件冲突" aria-busy={loading}>
    <header className="plugin-conflicts-head">
      <div>
        <strong><AlertTriangle size={15}/> 插件冲突 · {items.length} 条待处理</strong>
        <small>插件状态同步时两边都改过同一个插件：选一边为准。选「用对方的」会把包里那份启用状态与配置写回本机。</small>
      </div>
      <button type="button" className="button secondary" disabled={!!busy || loading} onClick={() => void load()}>
        <RefreshCw size={14}/> {loading ? '刷新中…' : '刷新'}
      </button>
    </header>
    {notice && <div className="settings-status plugin-conflicts-feedback" role="status">{notice}</div>}
    {error && <div className="error-label plugin-conflicts-feedback" role="alert">{error}</div>}
    <ul className="plugin-conflicts-list">
      {items.map(conflict => {
        const state = (decision: Decision) => busy === `${conflict.id}:${decision}` ? '处理中…' : null;
        return <li className="plugin-conflict" key={conflict.id}>
          <div className="plugin-conflict-head">
            <code>{conflict.entityId}</code>
            <span className="muted">产生于 {formatTime(conflict.createdAt)}</span>
          </div>
          <div className="plugin-conflict-sides">
            <ConflictSide label="本机" tone="local" value={conflict.local}/>
            <ConflictSide label="对方" tone="remote" value={conflict.remote}/>
          </div>
          <div className="plugin-conflict-actions">
            <button type="button" className="button primary" disabled={!!busy} onClick={() => void decide(conflict, 'local')}>
              {state('local') ?? '用本机的'}
            </button>
            <button type="button" className="button secondary" disabled={!!busy} onClick={() => void decide(conflict, 'remote')}>
              <ArrowLeftRight size={14}/> {state('remote') ?? '用对方的'}
            </button>
            <button type="button" className="plugin-conflict-dismiss" disabled={!!busy} onClick={() => void decide(conflict, 'dismissed')}>
              {state('dismissed') ?? '忽略'}
            </button>
          </div>
        </li>;
      })}
    </ul>
  </section>;
}

function formatTime(value: string) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString('zh-CN', { hour12: false });
}