import { MonitorSmartphone, RefreshCw, Server } from 'lucide-react';
import { useEffect, useState } from 'react';
import { collabApi } from '../../lib/collabApi';
import type { PairingTicket } from '../../lib/types.collab';
import { Conflicts } from './Conflicts';
import { Devices } from './Devices';
import { Pairing } from './Pairing';
import { SyncPanel } from './Sync';
import { ErrorLine, Loading, Tabs, relativeTime, requestError } from './shared';
import './collab.css';

type TabId = 'devices' | 'pairing' | 'sync' | 'conflicts';

export function CollabPage() {
  const [tab, setTab] = useState<TabId>(() => {
    const value = new URLSearchParams(location.search).get('tab');
    return value === 'pairing' || value === 'sync' || value === 'conflicts' ? value : 'devices';
  });
  const [ticket, setTicket] = useState<PairingTicket>();
  const [notice, setNotice] = useState('');
  const [revision, setRevision] = useState(0);
  const [overview, setOverview] = useState<{
    self: Awaited<ReturnType<typeof collabApi.self>>;
    list: Awaited<ReturnType<typeof collabApi.devices>>;
    info: Awaited<ReturnType<typeof collabApi.syncInfo>>;
    events: Awaited<ReturnType<typeof collabApi.events>>;
  }>();
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    const abort = new AbortController();
    let alive = true;
    setLoading(true);
    Promise.all([
      collabApi.self(abort.signal),
      collabApi.devices(true, abort.signal),
      collabApi.syncInfo(abort.signal),
      collabApi.events(undefined, 20, abort.signal),
    ]).then(([self, list, info, events]) => {
      if (!alive) return;
      setOverview({ self, list, info, events });
      setError('');
    }).catch(cause => {
      if (!alive) return;
      const message = requestError(cause);
      setError(message || '读取协作信息失败');
    }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; abort.abort(); };
  }, [revision]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(''), 4500);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const reload = () => setRevision(value => value + 1);
  const self = overview?.self;
  const pending = overview?.list.pendingConflicts ?? 0;

  return <section className="section-page collab-page">
    <div className="page-inner collab-stack">
      <header className="collab-hero">
        <div className="collab-hero-text">
          <span className="collab-kicker">协作与远程</span>
          <h1>多台机器，一份工作现场</h1>
          <p>配对设备、按会话搬运上下文包、逐条裁决冲突；远程工具只在你勾选的范围内开放。</p>
        </div>
        <div className="collab-hero-side">
          <button type="button" className="button secondary" onClick={reload} disabled={loading}>
            <RefreshCw size={14} className={loading ? 'spin' : ''}/>{loading ? '刷新中…' : '刷新'}
          </button>
          {self && <dl className="collab-self-card">
            <div className="collab-self-head"><span className="collab-self-icon"><MonitorSmartphone size={16}/></span>
              <div><strong>{self.device.name}</strong><small>{self.platform}</small></div>
            </div>
            <div className="collab-self-line"><Server size={13}/><code>{self.serverUrl || '未上报服务地址'}</code></div>
            <div className="collab-self-line"><span className="muted">密钥指纹</span><code>{overview?.info.secretFingerprint || '—'}</code></div>
            <div className="collab-self-line"><span className="muted">最近活跃</span><span>{relativeTime(self.device.lastSeenAt)}</span></div>
          </dl>}
        </div>
      </header>

      <ErrorLine message={error} onRetry={reload}/>

      <Tabs<TabId>
        active={tab}
        onChange={setTab}
        items={[
          { id: 'devices', label: '设备' },
          { id: 'pairing', label: '配对' },
          { id: 'sync', label: '同步' },
          { id: 'conflicts', label: '冲突', badge: pending },
        ]}
      />

      {loading && !overview && <Loading label="正在读取设备与同步状态…"/>}

      {overview && tab === 'devices' && <Devices
        devices={overview.list.devices}
        platform={overview.list.platform || overview.self.platform}
        events={overview.events}
        ticket={ticket}
        onTicket={setTicket}
        onRefresh={reload}
        onNotice={setNotice}
      />}
      {overview && tab === 'pairing' && <Pairing
        self={overview.self}
        platform={overview.self.platform}
        fingerprint={overview.info.secretFingerprint}
        ticket={ticket}
        onTicket={setTicket}
        onPaired={reload}
      />}
      {overview && tab === 'sync' && <SyncPanel devices={overview.list.devices} onNotice={setNotice}/>}
      {overview && tab === 'conflicts' && <Conflicts onNotice={setNotice} onResolved={reload}/>}

      {notice && <div className="collab-notice" role="status">{notice}</div>}
    </div>
  </section>;
}