/**
 * 能力授权卡片：把「清单声明了什么」和「宿主真的放行了什么」摆在一行里，就地授予/撤销。
 *
 * 与只读的权限审计不同，这张卡片会写库（`plugin_grants` 表）并让宿主立刻重载该插件：
 * 授权 = 生效，撤销 = 下一次调用就被 `check_permission` 拦住。
 */
import { ShieldAlert, ShieldCheck } from 'lucide-react';
import type { PluginGrants, PluginInfo } from '../../lib/types';
import { capabilityHint } from './PermissionAudit';

/** 常规能力：宿主首次加载就默认授予（并留一条 `auto` 审计），所以徽标写得不一样。 */
const DEFAULT_GRANTED = new Set(['kv', 'log', 'time']);

/** 待授权里最该被看见的那一项：能出网的能力单独点名。 */
function pendingLead(pending: string[]): string {
  return pending.includes('http')
    ? '该插件申请了网络权限，授权后才会加载'
    : '该插件还有能力没授权，授权后才会加载';
}

export function CapabilityGrants({ plugin, view, busy, onGrant }: {
  plugin: PluginInfo;
  /** 授权视图来自列表端点（`GET /api/plugins/grants`），父组件统一刷新，这里不自己取。 */
  view?: PluginGrants;
  busy: boolean;
  onGrant: (capability: string, grant: boolean) => void;
}) {
  const declared = view?.declared ?? [];
  const granted = view?.granted ?? [];
  const pending = view?.pending ?? [];

  return <section className="plugins-block grants" aria-label={`${plugin.name} 的能力授权`}>
    <h3><ShieldCheck size={14}/> 能力授权
      <span className="plugins-count">{granted.length}/{declared.length}</span>
    </h3>

    {pending.length > 0 && <p className="grants-alert" role="alert">
      <ShieldAlert size={14}/>
      <span>{pendingLead(pending)}：<code>{pending.join('、')}</code></span>
    </p>}

    {declared.length === 0
      ? <p className="plugins-hint">清单没有声明任何能力：闸门不会拦它，这个插件也不需要授权。</p>
      : <ul className="grants-list">
          {declared.map(capability => {
            const on = granted.includes(capability);
            const tone = on ? (DEFAULT_GRANTED.has(capability) ? 'is-default' : 'is-granted') : 'is-pending';
            const label = on ? (DEFAULT_GRANTED.has(capability) ? '默认授予' : '已授权') : '待授权';
            return <li key={capability} className="grants-row" data-capability={capability}>
              <code className="grants-name">{capability}</code>
              <span className="grants-hint">{capabilityHint(capability)}</span>
              <span className={`grants-badge ${tone}`}>{label}</span>
              <button type="button" className={`plugins-button is-tiny${on ? '' : ' is-primary'}`} disabled={busy}
                aria-label={`${on ? '撤销' : '授予'} ${plugin.name} 的 ${capability} 能力`}
                onClick={() => onGrant(capability, !on)}>{busy ? '处理中…' : on ? '撤销' : '授权'}</button>
            </li>;
          })}
        </ul>}

    <p className="plugins-hint">
      风险能力（<code>http</code>）默认不授予：授权后才注册工具、才开放页面，撤销立刻生效（正在跑的那一次调用不打断）。
      <code>kv</code> / <code>log</code> / <code>time</code> 首次加载自动授予并留一条 <code>auto</code> 审计。
    </p>
  </section>;
}