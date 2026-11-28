import { useEffect, useState } from 'react';
import { Activity, Globe, Loader2, Save } from 'lucide-react';

import { api } from '../../lib/api';
import type { NetworkProbe, NetworkSettings as NetSettings, NetworkStatus } from '../../lib/types';
import { SettingsNotice, useSettingsAction } from './common';

/** 常见代理写法，点一下就填进输入框；用户也可以自己敲 socks5。 */
const PRESETS: { label: string; proxy: string; hint: string }[] = [
  { label: 'Clash / Mihomo', proxy: 'http://127.0.0.1:7890', hint: '默认混合端口' },
  { label: 'V2RayN', proxy: 'http://127.0.0.1:10809', hint: 'HTTP 入站' },
  { label: 'Shadowsocks', proxy: 'socks5://127.0.0.1:1080', hint: '本地 SOCKS5' },
  { label: '直连', proxy: 'direct', hint: '不用代理，也不跟随环境变量' },
];

export function NetworkPanel() {
  const [status, setStatus] = useState<NetworkStatus | null>(null);
  const [draft, setDraft] = useState<NetSettings>({});
  const [probe, setProbe] = useState<NetworkProbe | null>(null);
  const [probing, setProbing] = useState(false);
  const [target, setTarget] = useState('');
  const action = useSettingsAction();

  useEffect(() => {
    let alive = true;
    api.network().then(next => {
      if (!alive) return;
      setStatus(next);
      setDraft({ proxy: next.proxy, noProxy: next.noProxy, connectTimeoutSecs: next.connectTimeoutSecs });
      setTarget(next.defaultProbeUrl);
    }).catch(() => setStatus(null));
    return () => { alive = false; };
  }, []);

  async function runProbe() {
    setProbing(true);
    setProbe(null);
    try {
      setProbe(await api.testNetwork(target.trim() || undefined));
    } catch (err) {
      setProbe({
        ok: false, status: 0, latencyMs: 0, url: target, description: status?.description ?? '',
        usesProxy: status?.usesProxy ?? false, error: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setProbing(false);
    }
  }

  const effective = status?.description ?? '未知';

  return (
    <section className="settings-card">
      <header className="settings-card-head">
        <div>
          <h2>网络与代理</h2>
          <p>
            出网请求（对话、模型列表、生成、决策、MCP、插件下载）统一走这里配置的客户端。
            当前生效：<strong>{effective}</strong>
            {status?.envProxy ? `；环境变量里还有 ${status.envProxy}（填了代理就不再用它）` : ''}
          </p>
        </div>
        <span className={`network-chip${status?.usesProxy ? ' is-proxy' : ''}`}>
          <Globe size={13} /> {status?.usesProxy ? '走代理' : '直连'}
        </span>
      </header>

      <div className="network-grid">
        <label className="field">
          <span className="field-label">代理地址</span>
          <input
            className="input mono"
            value={draft.proxy ?? ''}
            placeholder="http://127.0.0.1:7890 或 socks5://127.0.0.1:1080"
            onChange={event => setDraft({ ...draft, proxy: event.target.value })}
          />
          <span className="settings-hint">
            留空表示跟随环境变量（HTTPS_PROXY 等）；填 <code>direct</code> 表示强制直连。
            socks5 需要本机 reqwest 支持，握手失败时错误会直接显示在下面的探测结果里。
          </span>
        </label>
        <label className="field">
          <span className="field-label">不走代理的地址</span>
          <input
            className="input mono"
            value={draft.noProxy ?? ''}
            placeholder="localhost,127.0.0.1,*.internal"
            onChange={event => setDraft({ ...draft, noProxy: event.target.value })}
          />
          <span className="settings-hint">逗号或空格分隔；局域网模型、内网 MCP 建议加进来。</span>
        </label>
        <label className="field">
          <span className="field-label">连接超时（秒）</span>
          <input
            className="input"
            type="number"
            min={3}
            max={120}
            value={draft.connectTimeoutSecs ?? 20}
            onChange={event => setDraft({ ...draft, connectTimeoutSecs: Number(event.target.value) || 20 })}
          />
          <span className="settings-hint">只影响建连；等首字节另有 20 秒、整步另有 180 秒的上限。</span>
        </label>
      </div>

      <div className="network-presets">
        {PRESETS.map(preset => (
          <button
            key={preset.label}
            type="button"
            className={`network-preset${(draft.proxy ?? '') === preset.proxy ? ' is-active' : ''}`}
            onClick={() => setDraft({ ...draft, proxy: preset.proxy })}
            title={preset.hint}
          >
            {preset.label}
            <em>{preset.hint}</em>
          </button>
        ))}
      </div>

      <div className="network-actions">
        <button
          className="btn primary"
          disabled={action.busy}
          onClick={() => action.run(async () => {
            const next = await api.updateSettings({ network: draft });
            setDraft(next.network ?? draft);
            setStatus(await api.network());
            return '网络设置已保存，立即生效';
          })}
        >
          {action.busy ? <Loader2 size={14} className="spin" /> : <Save size={14} />} 保存
        </button>
        <button className="btn" disabled={probing} onClick={runProbe}>
          {probing ? <Loader2 size={14} className="spin" /> : <Activity size={14} />} 测一次
        </button>
        <input
          className="input mono network-target"
          value={target}
          onChange={event => setTarget(event.target.value)}
          placeholder="https://api.minimax.io/v1/models"
        />
      </div>

      {probe ? (
        <div className={`network-probe${probe.ok ? ' is-ok' : ' is-bad'}`}>
          <strong>{probe.ok ? `通了 · HTTP ${probe.status}` : '不通'}</strong>
          <span>{probe.latencyMs} ms</span>
          <span className="mono">{probe.url}</span>
          <span>{probe.ok ? probe.detail : probe.error}</span>
          <span className="network-probe-mode">{probe.description}</span>
        </div>
      ) : null}

      <SettingsNotice notice={action.notice} />
    </section>
  );
}
