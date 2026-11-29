import { useEffect, useRef, useState } from 'react';
import { X } from 'lucide-react';
import { api } from '../../lib/api';
import type { PluginInfo, PluginPageSession, PluginPageStats } from '../../lib/types';

/**
 * 宿主提供给插件页面的只读数据键。
 *
 * 安全边界：桥只给元数据，不给内容/密钥——`sessions` 只回标题与计数（无消息正文、无 `meta`），
 * `config` 只回结构（无取值），`stats` 只回聚合数字。新增键必须守同一条线。
 */
type PageKey = 'self' | 'config' | 'tools' | 'sessions' | 'stats';

/** 白名单顺序也是错误文案里的可用键顺序。 */
const PAGE_KEYS: readonly PageKey[] = ['self', 'tools', 'config', 'sessions', 'stats'];

interface PageMessage {
  type?: string;
  requestId?: string | number;
  key?: PageKey;
}

/**
 * 插件页面（AstrBot plugin pages 的等价物）。
 *
 * iframe 用 `sandbox="allow-scripts"` 打开，没有 `allow-same-origin`：页面跑在**不透明源**里，
 * 拿不到宿主的 DOM、Cookie 和接口；它要数据只能 `postMessage` 求宿主代取，而宿主只按白名单回只读元数据。
 */
export function PluginPage({ plugin, page, title, onClose }: {
  plugin: PluginInfo;
  page: string;
  title: string;
  onClose: () => void;
}) {
  const frame = useRef<HTMLIFrameElement>(null);
  const [error, setError] = useState('');
  // 页面在**不透明源**里，宿主读不到它的 DOM；桥是否真的通，只能由「收到过请求」证明。
  const [bridge, setBridge] = useState<'idle' | 'ready'>('idle');

  useEffect(() => {
    const onMessage = (event: MessageEvent) => {
      if (event.source !== frame.current?.contentWindow) return;
      const data = event.data as PageMessage | null;
      if (!data || data.type !== 'lumen:request') return;
      void answer(data);
    };
    const answer = async (data: PageMessage) => {
      const requestId = data.requestId;
      setBridge('ready');
      const reply = (ok: boolean, payload: unknown) => {
        // 失败时 `error` 是规范字段；`data` 保留同样文本，旧页面仍按 data 读错误。
        const body = ok ? { data: payload } : { data: payload, error: String(payload) };
        frame.current?.contentWindow?.postMessage({ type: 'lumen:data', requestId, ok, ...body }, '*');
      };
      try {
        if (data.key === 'self') reply(true, { id: plugin.id, name: plugin.name, version: plugin.version, kind: plugin.kind, status: plugin.status });
        else if (data.key === 'tools') reply(true, plugin.tools);
        else if (data.key === 'config') {
          const view = await api.pluginConfig(plugin.id);
          reply(true, view.fields.map(field => ({ key: field.key, kind: field.kind, label: field.label, hasValue: field.hasValue })));
        } else if (data.key === 'sessions') {
          // 只投影白名单字段：标题与计数可见，消息正文、最后一条预览和 meta 一律不出桥。
          const rows: PluginPageSession[] = [...await api.sessions()]
            .sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updatedAt.localeCompare(a.updatedAt))
            .slice(0, 10)
            .map(session => ({
              id: session.id, title: session.title, messageCount: session.messageCount,
              updatedAt: session.updatedAt, pinned: session.pinned, archived: session.status === 'archived',
            }));
          reply(true, rows);
        } else if (data.key === 'stats') {
          const report = await api.stats(7);
          const base = report.lifetime ?? report;
          const stats: PluginPageStats = {
            requests: base.requests, promptTokens: base.promptTokens, cachedTokens: base.cachedTokens,
            completionTokens: base.completionTokens, costUsd: base.costUsd,
            cacheHitRate: base.cacheHitRate, avgTokensPerSec: base.avgTokensPerSec,
          };
          reply(true, stats);
        } else reply(false, `不支持的 key: ${String(data.key)}；可用 ${PAGE_KEYS.join(' / ')}`);
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
        reply(false, '读取失败');
      }
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [plugin]);

  return <div className="plugin-page-backdrop" role="dialog" aria-modal="true" aria-label={`${plugin.name} · ${title}`}>
    <div className="plugin-page-shell">
      <header className="plugin-page-head">
        <div><strong>{title}</strong><small>{plugin.name} · <code>{page}</code> · sandbox iframe</small></div>
        <span className="plugin-page-bridge" data-bridge={bridge}>{bridge === 'ready' ? '桥已连通' : '等待页面'}</span>
        <button type="button" className="icon-button" onClick={onClose} aria-label="关闭插件页面"><X size={15}/></button>
      </header>
      {error && <p className="error-label" role="alert">{error}</p>}
      <iframe
        ref={frame}
        title={`${plugin.name} ${title}`}
        className="plugin-page-frame"
        sandbox="allow-scripts"
        src={`/api/plugins/${encodeURIComponent(plugin.id)}/pages/${encodeURIComponent(page)}`}
        onLoad={() => frame.current?.contentWindow?.postMessage({ type: 'lumen:init', plugin: { id: plugin.id, name: plugin.name, version: plugin.version } }, '*')}
      />
    </div>
  </div>;
}
