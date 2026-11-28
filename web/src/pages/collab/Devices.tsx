import { ArrowDownLeft, ArrowUpRight, Ban, Pencil, Plus, ShieldOff, Trash2, Wrench } from 'lucide-react';
import { useEffect, useState } from 'react';
import { collabApi } from '../../lib/collabApi';
import type { Device, DeviceEvent, DeviceScope, PairingTicket, RemoteToolsInfo } from '../../lib/types.collab';
import { PairCodeCard } from './Pairing';
import {
  Badge, ConfirmRow, Empty, ErrorLine, Field, Loading, ScopeBadges, exactTime, relativeTime,
  requestError, sizeText, useNow, useResource,
} from './shared';

const actionLabels: Record<string, string> = {
  pair: '配对',
  sync_export: '导出同步包',
  sync_import: '导入同步包',
  tool_call: '远程调用',
  revoke: '撤销设备',
};

function DeviceCard({ device, tools, onRefresh, onNotice }: {
  device: Device;
  tools: RemoteToolsInfo | undefined;
  onRefresh: () => void;
  onNotice: (text: string) => void;
}) {
  const now = useNow(5000);
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(device.name);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [confirm, setConfirm] = useState<'revoke' | 'delete' | null>(null);
  const [toolsOpen, setToolsOpen] = useState(false);
  const [selection, setSelection] = useState<string[]>([]);
  const revoked = !!device.revokedAt;

  useEffect(() => { setName(device.name); }, [device.name]);

  const run = async (label: string, action: () => Promise<void>) => {
    if (busy) return;
    setBusy(label); setError('');
    try { await action(); }
    catch (cause) { setError(requestError(cause)); }
    finally { setBusy(''); }
  };

  const rename = () => void run('rename', async () => {
    const trimmed = name.trim();
    if (!trimmed) { setError('设备名不能为空'); return; }
    await collabApi.updateDevice(device.id, { name: trimmed });
    setEditing(false);
    onNotice(`已重命名为「${trimmed}」`);
    onRefresh();
  });

  const revoke = () => void run('revoke', async () => {
    await collabApi.revokeDevice(device.id);
    setConfirm(null);
    onNotice(`已撤销「${device.name}」的同步与远程调用能力`);
    onRefresh();
  });

  const remove = () => void run('delete', async () => {
    await collabApi.deleteDevice(device.id);
    setConfirm(null);
    onNotice(`已删除设备记录「${device.name}」`);
    onRefresh();
  });

  const openTools = () => {
    const current = device.meta.remoteTools;
    setSelection(current && current.length ? [...current] : [...(tools?.defaults ?? [])]);
    setToolsOpen(value => !value);
    setError('');
  };

  const saveTools = () => void run('tools', async () => {
    await collabApi.setRemoteTools(device.id, selection);
    setToolsOpen(false);
    onNotice(`已保存「${device.name}」的远程工具（${selection.length} 项）`);
    onRefresh();
  });

  const toggle = (tool: string) => setSelection(current => current.includes(tool)
    ? current.filter(item => item !== tool)
    : [...current, tool]);

  const scopes: DeviceScope[] = device.scopes ?? [];

  return <article className={`collab-card collab-device${revoked ? ' revoked' : ''}`}>
    <header className="collab-device-head">
      <div className="collab-device-title">
        <h3>{device.name}</h3>
        {device.role === 'self' && <Badge tone="accent">本机</Badge>}
        {revoked && <Badge tone="danger">已撤销</Badge>}
      </div>
      <span className="muted collab-platform">{device.platform || '未知平台'}</span>
    </header>

    <dl className="collab-meta">
      <div><dt>{device.role === 'self' ? '身份' : '最后活跃'}</dt><dd>{device.role === 'self' ? '本机身份（无法删除）' : relativeTime(device.lastSeenAt, now)}</dd></div>
      <div><dt>能力</dt><dd><ScopeBadges scopes={scopes}/></dd></div>
      <div><dt>地址</dt><dd>{device.baseUrl ? <code>{device.baseUrl}</code> : <span className="muted">未填写</span>}</dd></div>
      <div><dt>设备 ID</dt><dd><code className="collab-id">{device.id}</code></dd></div>
      {device.role === 'peer' && <div><dt>同步密钥</dt><dd>{device.meta.syncKey ? <Badge tone="success">已协商</Badge> : <Badge tone="warning">缺失（需重新配对）</Badge>}</dd></div>}
      <div><dt>远程工具</dt><dd>{device.role === 'self' ? <span className="muted">不适用（本机）</span> : device.meta.remoteTools?.length ? <span>{device.meta.remoteTools.length} 项</span> : <span className="muted">仅默认只读</span>}</dd></div>
    </dl>

    {editing && <div className="collab-inline-edit">
      <input value={name} onChange={event => setName(event.target.value)} maxLength={64} aria-label="设备名称" autoFocus/>
      <button type="button" className="button primary" disabled={busy === 'rename'} onClick={rename}>{busy === 'rename' ? '保存中…' : '保存'}</button>
      <button type="button" className="button secondary" onClick={() => { setEditing(false); setName(device.name); }}>取消</button>
    </div>}

    {toolsOpen && <div className="collab-tools-panel">
      <div className="collab-between"><strong>对端可调用的工具</strong><span className="muted">{tools?.note ?? '默认只有只读五项'}</span></div>
      {!tools && <Loading label="正在读取工具清单…"/>}
      {tools && <div className="collab-tools">
        {tools.available.map(tool => <label key={tool} className="collab-tool">
          <input type="checkbox" checked={selection.includes(tool)} onChange={() => toggle(tool)}/>
          <code>{tool}</code>
        </label>)}
      </div>}
      <div className="collab-actions">
        <button type="button" className="button primary" disabled={busy === 'tools'} onClick={saveTools}>{busy === 'tools' ? '保存中…' : '保存工具'}</button>
        <button type="button" className="button secondary" onClick={() => setSelection([...(tools?.defaults ?? [])])}>恢复默认</button>
        <button type="button" className="button secondary" onClick={() => setToolsOpen(false)}>收起</button>
      </div>
    </div>}

    {confirm === 'revoke' && <ConfirmRow
      message={<>撤销后「{device.name}」立即失去同步与远程调用能力，需要重新配对才能恢复。</>}
      confirmLabel="确认撤销"
      busy={busy === 'revoke'}
      onConfirm={revoke}
      onCancel={() => setConfirm(null)}
    />}
    {confirm === 'delete' && <ConfirmRow
      message={<>删除后本机将移除「{device.name}」的记录与共享密钥（对端数据不受影响）。</>}
      confirmLabel="确认删除"
      busy={busy === 'delete'}
      onConfirm={remove}
      onCancel={() => setConfirm(null)}
    />}

    <ErrorLine message={error}/>
    <footer className="collab-device-actions">
      <button type="button" className="button secondary" onClick={() => { setEditing(true); setConfirm(null); }}><Pencil size={14}/>重命名</button>
      {device.role === 'peer' && !revoked && <>
        <button type="button" className="button secondary" onClick={openTools}><Wrench size={14}/>远程工具</button>
        <button type="button" className="button secondary" onClick={() => { setConfirm('revoke'); setToolsOpen(false); }}><Ban size={14}/>撤销</button>
      </>}
      {device.role === 'peer' && <button type="button" className="button secondary danger-text" onClick={() => { setConfirm('delete'); setToolsOpen(false); }}><Trash2 size={14}/>删除</button>}
    </footer>
  </article>;
}

function AddDevice({ onDone, onCancel }: { onDone: (name: string) => void; onCancel: () => void }) {
  const [name, setName] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [syncKey, setSyncKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const submit = async () => {
    if (busy) return;
    setError('');
    const trimmed = name.trim();
    if (!trimmed) { setError('设备名不能为空'); return; }
    const key = syncKey.trim();
    if (key && key.length < 32) { setError('共享密钥至少 32 个字符（通常由配对流程自动协商）'); return; }
    setBusy(true);
    try {
      const created = await collabApi.createDevice({
        name: trimmed,
        baseUrl: baseUrl.trim() || undefined,
        syncKey: key || undefined,
      });
      onDone(created.device.name);
    } catch (cause) {
      setError(requestError(cause));
    } finally {
      setBusy(false);
    }
  };

  return <form className="collab-card collab-add" onSubmit={event => { event.preventDefault(); void submit(); }}>
    <header className="collab-card-head"><div><h2>添加设备</h2><p className="muted">手动登记一台对端。共享密钥留空时只能先同步导出，等配对后再推送。</p></div></header>
    <div className="collab-form-grid">
      <Field label="名称"><input value={name} onChange={event => setName(event.target.value)} maxLength={64} placeholder="例如：书房的台式机" autoFocus/></Field>
      <Field label="地址" hint="可留空"><input value={baseUrl} onChange={event => setBaseUrl(event.target.value)} placeholder="http://127.0.0.1:7787" spellCheck={false}/></Field>
      <Field label="共享密钥" hint="可选，≥32 字符"><input value={syncKey} onChange={event => setSyncKey(event.target.value)} placeholder="配对时自动协商" spellCheck={false}/></Field>
    </div>
    <ErrorLine message={error}/>
    <div className="collab-actions">
      <button type="submit" className="button primary" disabled={busy}><Plus size={14}/>{busy ? '添加中…' : '添加设备'}</button>
      <button type="button" className="button secondary" onClick={onCancel}>取消</button>
    </div>
  </form>;
}

export function Devices({ devices, platform, events, ticket, onTicket, onRefresh, onNotice }: {
  devices: Device[];
  platform: string;
  events: DeviceEvent[];
  ticket?: PairingTicket;
  onTicket: (ticket: PairingTicket) => void;
  onRefresh: () => void;
  onNotice: (text: string) => void;
}) {
  const [adding, setAdding] = useState(false);
  const [showCode, setShowCode] = useState(false);
  const now = useNow(5000);
  const tools = useResource('collab:remote-tools', signal => collabApi.remoteTools(signal));
  const self = devices.find(item => item.role === 'self');
  const peers = devices.filter(item => item.role !== 'self');

  return <div className="collab-stack">
    <div className="collab-toolbar">
      <div className="collab-toolbar-text">
        <strong>已知设备 {devices.length} 台{peers.length ? `（含 ${peers.length} 台对端）` : ''}</strong>
        <span className="muted">本机 {platform} · 密钥只在配对时协商，不会传给对端</span>
      </div>
      <div className="collab-actions">
        <button type="button" className="button secondary" onClick={() => { setAdding(value => !value); setShowCode(false); }}><Plus size={14}/>添加设备</button>
        <button type="button" className="button primary" onClick={() => setShowCode(value => !value)}><ShieldOff size={14}/>生成配对码</button>
      </div>
    </div>

    {showCode && <div className="collab-card collab-code-panel">
      <header className="collab-card-head"><div><h2>配对码</h2><p className="muted">在另一台机器的「配对」页输入这 6 位数字。</p></div>
        <button type="button" className="collab-link" onClick={() => setShowCode(false)}>收起</button></header>
      <PairCodeCard ticket={ticket} onTicket={onTicket}/>
    </div>}

    {adding && <AddDevice onCancel={() => setAdding(false)} onDone={name => { setAdding(false); onNotice(`已添加设备「${name}」`); onRefresh(); }}/>}

    {devices.length === 0 ? <Empty title="还没有设备" hint="本机身份会在首次启动时自动登记，稍后刷新即可。"/> : <div className="collab-device-grid">
      {[...(self ? [self] : []), ...peers].map(device => <DeviceCard
        key={device.id}
        device={device}
        tools={tools.data}
        onRefresh={onRefresh}
        onNotice={onNotice}
      />)}
    </div>}
    <ErrorLine message={tools.error} onRetry={tools.reload}/>

    <section className="collab-card collab-audit">
      <header className="collab-card-head">
        <div><h2>审计</h2><p className="muted">最近 {events.length} 条设备事件（配对、同步、远程调用、撤销）</p></div>
      </header>
      {events.length === 0 ? <Empty title="暂无设备事件" hint="配对或同步之后，这里会按时间倒序列出。"/> : <ul className="collab-events">
        {events.map(event => <li key={event.id}>
          <span className={`collab-event-dir ${event.direction}`} title={event.direction === 'in' ? '接收' : '发送'}>
            {event.direction === 'in' ? <ArrowDownLeft size={14}/> : <ArrowUpRight size={14}/>}
          </span>
          <span className="collab-event-action">{actionLabels[event.action] ?? event.action}</span>
          <span className="collab-event-target" title={event.target}>{event.target || '—'}</span>
          <span className={`collab-event-status ${event.status}`}>{event.status === 'ok' ? '成功' : event.status === 'denied' ? '被拒绝' : '出错'}</span>
          <span className="collab-event-size">{typeof event.bytes === 'number' ? sizeText(event.bytes) : ''}</span>
          <time className="muted" title={exactTime(event.createdAt)}>{relativeTime(event.createdAt, now)}</time>
        </li>)}
      </ul>}
    </section>
  </div>;
}