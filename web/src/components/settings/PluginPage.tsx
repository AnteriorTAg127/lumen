import { useEffect, useMemo, useRef, useState } from 'react';
import { X } from 'lucide-react';
import { api } from '../../lib/api';
import type { Json, PluginInfo, PluginPageSession, PluginPageStats } from '../../lib/types';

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
  /** `lumen:action` 要调用的工具名（必须在该页面的 `actions` 里）。 */
  tool?: string;
  /** `lumen:action` 的参数对象。 */
  args?: Record<string, unknown>;
}

/** 从落库清单里找该页面声明的动作；详情接口会把磁盘清单的 `pages` 覆盖进来。 */
function pageActionsOf(plugin: PluginInfo, page: string): string[] {
  const pages = (plugin.manifest as { pages?: unknown } | null)?.pages;
  if (!Array.isArray(pages)) return [];
  const found = pages.find((entry) => (entry as { name?: unknown } | null)?.name === page) as { actions?: unknown } | undefined;
  const actions = found?.actions;
  return Array.isArray(actions) ? actions.filter((action): action is string => typeof action === 'string') : [];
}

/**
 * 插件页面（AstrBot plugin pages 的等价物）。
 *
 * iframe 用 `sandbox="allow-scripts"` 打开，没有 `allow-same-origin`：页面跑在**不透明源**里，
 * 拿不到宿主的 DOM、Cookie 和接口；它要数据只能 `postMessage` 求宿主代取，而宿主只按白名单回只读元数据。
 *
 * 动作（`lumen:action`）是唯一的另一条出口：页面可以调用**本插件自己声明的工具**。
 * 工具名不在该页 `actions` 里时，桥直接回 `ok:false`，连 HTTP 请求都不发。
 *
 * 只读工具直接执行；非只读工具由后端回 202，宿主在这里渲染确认层——**授权发生在这个
 * 宿主界面里，不在 iframe 里**。iframe 是插件自己的代码，它说「已确认」不算数。
 */
export function PluginPage({ plugin, page, title, onClose, actions: declared, sessionId }: {
  plugin: PluginInfo;
  page: string;
  title: string;
  onClose: () => void;
  /** 该页面声明的动作（`GET /pages` 的 `actions`）；不传就从 `plugin.manifest.pages` 里找。 */
  actions?: string[];
  /** 归属回合：只进审计与插件日志的 `session_id`，不改变能调什么。 */
  sessionId?: string;
}) {
  const frame = useRef<HTMLIFrameElement>(null);
  const [error, setError] = useState('');
  // 页面在**不透明源**里，宿主读不到它的 DOM；桥是否真的通，只能由「收到过请求」证明。
  const [bridge, setBridge] = useState<'idle' | 'ready'>('idle');
  const actions = useMemo(() => declared ?? pageActionsOf(plugin, page), [declared, plugin, page]);
  // 非只读动作：后端只回 202 + 令牌，结果要等用户在宿主界面点头。
  const [pending, setPending] = useState<{
    requestId?: string | number;
    approvalId: string;
    tool: string;
    args: Json;
    description: string;
  } | null>(null);
  const [deciding, setDeciding] = useState(false);

  useEffect(() => {
    const onMessage = (event: MessageEvent) => {
      if (event.source !== frame.current?.contentWindow) return;
      const data = event.data as PageMessage | null;
      if (!data || typeof data !== 'object') return;
      if (data.type === 'lumen:request') void answer(data);
      else if (data.type === 'lumen:action') void runAction(data);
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
    // 动作回包必须带 requestId：页面按钮常要等结果，靠它对上号。
    const runAction = async (data: PageMessage) => {
      const requestId = data.requestId;
      setBridge('ready');
      const reply = (ok: boolean, content: string, isError: boolean, extra?: Record<string, unknown>) => {
        frame.current?.contentWindow?.postMessage({ type: 'lumen:action-result', requestId, ok, content, isError, ...extra }, '*');
      };
      const tool = typeof data.tool === 'string' ? data.tool : '';
      // 不在本页 `actions` 里：桥自己就拒，不发请求（后端还会再挡一次，同一条边界）。
      if (!actions.includes(tool)) {
        reply(false, `页面 \`${page}\` 没有声明动作 \`${tool}\``, true);
        return;
      }
      try {
        const result = await api.pluginPageAction(plugin.id, page, tool, data.args, sessionId);
        if ('needsApproval' in result) {
          // 不把 202 回给 iframe：确认层属于宿主，插件页面既看不到令牌也不能自己批准。
          setPending({
            requestId,
            approvalId: result.approvalId,
            tool: result.tool,
            args: result.args,
            description: result.spec.description,
          });
          return;
        }
        reply(result.ok, result.content, result.isError);
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
        reply(false, '动作失败', true);
      }
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [plugin, page, actions, sessionId]);

  /** 宿主侧确认：允许/取消都消耗令牌，结果再通过桥回给页面。 */
  const decide = async (approve: boolean) => {
    if (!pending || deciding) return;
    setDeciding(true);
    try {
      const result = await api.pluginPageActionConfirm(plugin.id, page, pending.tool, pending.approvalId, approve);
      if (!('content' in result)) {
        frame.current?.contentWindow?.postMessage({
          type: 'lumen:action-result', requestId: pending.requestId, ok: false,
          content: '用户取消了这次动作', isError: true, cancelled: true, approvalId: pending.approvalId,
        }, '*');
      } else {
        frame.current?.contentWindow?.postMessage({
          type: 'lumen:action-result', requestId: pending.requestId, ok: result.ok,
          content: result.content, isError: result.isError, approvalId: pending.approvalId,
        }, '*');
      }
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      setError(message);
      frame.current?.contentWindow?.postMessage({
        type: 'lumen:action-result', requestId: pending.requestId, ok: false,
        content: message, isError: true, approvalId: pending.approvalId,
      }, '*');
    } finally {
      setPending(null);
      setDeciding(false);
    }
  };
  const argsPreview = pending ? JSON.stringify(pending.args ?? {}, null, 2) : '';
  const truncatedArgs = argsPreview.length > 400 ? `${argsPreview.slice(0, 400)}…（已截断）` : argsPreview;

  return <div className="plugin-page-backdrop" role="dialog" aria-modal="true" aria-label={`${plugin.name} · ${title}`}>
    <div className="plugin-page-shell">
      <header className="plugin-page-head">
        <div><strong>{title}</strong><small>{plugin.name} · <code>{page}</code> · sandbox iframe{actions.length > 0 ? ` · ${actions.length} 个动作（写操作需宿主确认）` : ''}</small></div>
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
        onLoad={() => frame.current?.contentWindow?.postMessage({ type: 'lumen:init', plugin: { id: plugin.id, name: plugin.name, version: plugin.version }, page, actions }, '*')}
      />
      {pending && <div className="plugin-page-approval" role="alertdialog" aria-modal="true" aria-label={`允许 ${pending.tool} 执行？`}>
        <div className="plugin-page-approval-card">
          <h3>插件 <code>{plugin.name}</code> 想执行 <code>{pending.tool}</code></h3>
          <p className="plugin-page-approval-warn">这会改动机器/访问网络，由你决定是否允许。</p>
          {pending.description && <p className="plugin-page-approval-desc">{pending.description}</p>}
          <pre className="plugin-page-approval-args" aria-label="动作参数">{truncatedArgs}</pre>
          <div className="plugin-page-approval-actions">
            <button type="button" onClick={() => void decide(false)} disabled={deciding}>取消</button>
            <button type="button" className="primary" onClick={() => void decide(true)} disabled={deciding}>允许执行</button>
          </div>
        </div>
      </div>}
    </div>
  </div>;
}