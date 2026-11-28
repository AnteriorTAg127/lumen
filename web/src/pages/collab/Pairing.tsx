import { Check, Copy, KeyRound, Link2, RefreshCw } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { collabApi, newSyncKey, sha256Hex } from '../../lib/collabApi';
import type { DeviceScope, DeviceSelf, PairingTicket } from '../../lib/types.collab';
import { ErrorLine, Field, countdown, requestError, useNow } from './shared';

/// 6 位大字配对码 + 有效期 + 复制。
export function PairCodeCard({ ticket, onTicket }: { ticket?: PairingTicket; onTicket: (ticket: PairingTicket) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [copied, setCopied] = useState(false);
  const now = useNow();
  const remaining = ticket ? new Date(ticket.expiresAt).getTime() - now : 0;
  useEffect(() => { if (!copied) return; const timer = window.setTimeout(() => setCopied(false), 1800); return () => window.clearTimeout(timer); }, [copied]);
  const generate = async () => {
    if (busy) return;
    setBusy(true); setError('');
    try { onTicket(await collabApi.pairingCode()); }
    catch (cause) { setError(requestError(cause)); }
    finally { setBusy(false); }
  };
  const auto = useRef(false);
  useEffect(() => {
    if (ticket || auto.current) return;
    auto.current = true;
    void generate();
  }, [ticket]);
  const copy = async () => {
    if (!ticket) return;
    try { await navigator.clipboard.writeText(ticket.code); setCopied(true); }
    catch { setError('浏览器不允许自动复制，请手动选中这 6 位数字'); }
  };
  const alive = !!ticket && remaining > 0;
  return <div className="collab-code-card">
    {alive && ticket
      ? <div className="collab-code" aria-label={`配对码 ${ticket.code}`}>{ticket.code.split('').map((digit, index) => <span key={index}>{digit}</span>)}</div>
      : <p className="collab-code-empty muted">{ticket ? '配对码已过期，重新生成一个。' : '还没有配对码。'}</p>}
    <div className="collab-code-meta">
      {ticket && <span className={alive ? 'collab-code-timer' : 'collab-code-timer expired'}>
        {alive ? `剩余 ${countdown(remaining)}` : '已过期'}
      </span>}
      <span>· 有效期 {Math.round((ticket?.ttlSecs ?? 600) / 60)} 分钟 · 一次性</span>
    </div>
    <div className="collab-actions">
      <button type="button" className="button secondary" onClick={() => void generate()} disabled={busy}>
        <RefreshCw size={14} className={busy ? 'spin' : ''}/>{busy ? '生成中…' : ticket ? '重新生成' : '生成配对码'}
      </button>
      {alive && <button type="button" className="button secondary" onClick={() => void copy()}>
        {copied ? <Check size={14}/> : <Copy size={14}/>}{copied ? '已复制' : '复制'}
      </button>}
    </div>
    <ErrorLine message={error}/>
  </div>;
}

/// 「用配对码加入另一台机器」：先向对方 claim，再在本地登记对端。
function JoinCard({ self, platform, onPaired }: { self: DeviceSelf; platform: string; onPaired: () => void }) {
  const [url, setUrl] = useState('http://127.0.0.1:7787');
  const [code, setCode] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [done, setDone] = useState('');
  const [steps, setSteps] = useState<string[]>([]);
  const push = (line: string) => setSteps(previous => [...previous, line]);

  const pair = async () => {
    if (busy) return;
    setError(''); setDone(''); setSteps([]);
    const base = url.trim().replace(/\/+$/, '');
    const trimmed = code.replace(/\s+/g, '');
    if (!/^https?:\/\//i.test(base)) { setError('对方地址需要以 http:// 或 https:// 开头（含端口）'); return; }
    if (!/^\d{6}$/.test(trimmed)) { setError('配对码是对方显示的 6 位数字'); return; }
    setBusy(true);
    try {
      const syncKey = newSyncKey();
      const secretHash = sha256Hex(syncKey);
      push(`生成 48 位共享密钥，向 ${base} 认领配对码…`);
      const grant = await collabApi.claim(base, {
        code: trimmed,
        name: self.device.name,
        platform,
        secretHash,
        baseUrl: self.serverUrl || base,
        syncKey,
        scopes: ['sync', 'remote_tools'] as DeviceScope[],
      });
      push(`对方已确认本机，发回 ${grant.peer.name}（${grant.peer.id}）`);
      const created = await collabApi.createDevice({
        id: grant.peer.id,
        name: grant.peer.name,
        platform: grant.peer.platform,
        baseUrl: grant.peer.baseUrl || base,
        syncKey,
        scopes: grant.scopes,
      });
      push('已在本地设备表登记对端，可以开始同步');
      setDone(`配对完成，已登记 ${created.device.name}`);
      setCode('');
      onPaired();
    } catch (cause) {
      setError(requestError(cause));
    } finally {
      setBusy(false);
    }
  };

  return <div className="collab-card collab-join">
    <header className="collab-card-head">
      <div><h2><Link2 size={16}/> 用配对码加入另一台机器</h2><p className="muted">对端先生成配对码：我们用自己的共享密钥去认领，密钥本身不会传过去。</p></div>
    </header>
    <form className="collab-form" onSubmit={event => { event.preventDefault(); void pair(); }}>
      <Field label="对方地址" hint="对端服务的地址与端口">
        <input value={url} onChange={event => setUrl(event.target.value)} placeholder="http://127.0.0.1:7787" spellCheck={false} inputMode="url"/>
      </Field>
      <Field label="6 位配对码" hint="对端界面上显示">
        <input className="collab-code-input" value={code} onChange={event => setCode(event.target.value.replace(/[^\d]/g, '').slice(0, 6))} placeholder="000000" inputMode="numeric" autoComplete="one-time-code" maxLength={6}/>
      </Field>
      <div className="collab-actions">
        <button type="submit" className="button primary" disabled={busy || code.length !== 6}><KeyRound size={14}/>{busy ? '配对中…' : '配对'}</button>
      </div>
    </form>
    {steps.length > 0 && <ol className="collab-steps">{steps.map((step, index) => <li key={index}>{step}</li>)}</ol>}
    {done && <p className="collab-ok" role="status"><Check size={14}/>{done}</p>}
    <ErrorLine message={error}/>
  </div>;
}

export function Pairing({ self, platform, fingerprint, ticket, onTicket, onPaired }: {
  self: DeviceSelf;
  platform: string;
  fingerprint?: string;
  ticket?: PairingTicket;
  onTicket: (ticket: PairingTicket) => void;
  onPaired: () => void;
}) {
  return <div className="collab-pair-grid">
    <div className="collab-card collab-pair-local">
      <header className="collab-card-head">
        <div><h2>在这台机器生成配对码</h2><p className="muted">把 6 位数字念给另一台机器，10 分钟内有效，用掉即作废。</p></div>
      </header>
      <PairCodeCard ticket={ticket} onTicket={onTicket}/>
      <ul className="collab-hints">
        <li>本机：{self.device.name} · {platform}</li>
        <li>地址：<code>{self.serverUrl || '未上报（对端会使用请求来源）'}</code></li>
        <li>密钥指纹：<code>{fingerprint || self.device.secretHash.slice(0, 12) || '—'}</code></li>
      </ul>
    </div>
    <JoinCard self={self} platform={platform} onPaired={onPaired}/>
  </div>;
}