/** 权限审计：把清单里的 `permissions` 摊成人能读的一张表，并汇总「谁能出网」。 */
import { Clock, Globe, KeyRound, ScrollText } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import type { PluginCapability, PluginInfo, PluginPermissionSummary } from '../../lib/types';

type CapabilitySpec = {
  key: PluginCapability;
  /** 徽标上写「能做什么」，而不是权限叫什么——权限名只留在图例里。 */
  badge: string;
  /** 一句人话解释：给不看代码的人。 */
  hint: string;
  icon: LucideIcon;
  /** 唯一能出网的能力：审计里标红，并单独汇总插件数。 */
  network: boolean;
  /** 能改写本地持久数据的能力：单独标一个「可写」。 */
  write: boolean;
};

/** 顺序照 `crates/lumen-plugins/src/abi.rs` 的能力表；不多不少就这四类。 */
const CAPABILITIES: readonly CapabilitySpec[] = [
  { key: 'log', badge: '写日志', icon: ScrollText, network: false, write: false,
    hint: '把调试信息写进宿主日志，和 `lumen` 自己的日志混在一起看。' },
  { key: 'kv', badge: '可写本地键值', icon: KeyRound, network: false, write: true,
    hint: '读写插件自己的键值存储（键有前缀隔离），看不到别的插件存了什么。' },
  { key: 'http', badge: '可访问网络', icon: Globe, network: true, write: false,
    hint: '可以请求任意 http(s) 地址，包括 127.0.0.1 和内网——数据可能离开本机。' },
  { key: 'time', badge: '读时间', icon: Clock, network: false, write: false,
    hint: '读当前时间与时区，用来算间隔、写时间戳；改不了本机时钟。' },
];

const KNOWN = new Set<string>(CAPABILITIES.map(capability => capability.key));

/** 能力的一句话说明：授权卡片与审计矩阵共用，避免两处各写一份越写越偏。 */
export function capabilityHint(capability: string): string {
  return CAPABILITIES.find(item => item.key === capability)?.hint ?? '宿主不认识的能力，不会被授予。';
}

/** 清单里的 `permissions` 是字符串数组；`null` / `{}`（老数据、mock）一律当没申请。 */
export function capabilitiesOf(plugin: PluginInfo): { known: PluginCapability[]; other: string[] } {
  const raw: unknown = plugin.permissions;
  if (!Array.isArray(raw)) return { known: [], other: [] };
  const strings = raw.filter((item): item is string => typeof item === 'string' && item.trim() !== '');
  return {
    known: CAPABILITIES.map(capability => capability.key).filter(key => strings.includes(key)),
    other: strings.filter(item => !KNOWN.has(item)),
  };
}

/** 汇总成「每类能力 → 申请它的插件」；面板的顶部数字和标红都从这里来。 */
export function summarizePermissions(plugins: PluginInfo[]): PluginPermissionSummary[] {
  return CAPABILITIES.map(({ key, network }) => ({
    capability: key,
    network,
    plugins: plugins
      .filter(plugin => capabilitiesOf(plugin).known.includes(key))
      .map(plugin => plugin.id)
      .sort((left, right) => left.localeCompare(right)),
  }));
}

/**
 * 权限审计面板。
 *
 * 只读：这一屏回答「谁申请了什么」。真要授予/撤销去详情里的「能力授权」卡片，
 * 那里写的是 `plugin_grants` 表（持久化），授权后宿主会就地重载该插件。
 */
export function PermissionAudit({ plugins, selectedId }: { plugins: PluginInfo[]; selectedId?: string }): JSX.Element {
  const summary = summarizePermissions(plugins);
  const summaryOf = (key: PluginCapability) => summary.find(item => item.capability === key)?.plugins ?? [];
  const network = summaryOf('http');
  const kv = summaryOf('kv');
  const quiet = plugins.filter(plugin => capabilitiesOf(plugin).known.length === 0).length;

  return <section className="plugins-card permission-audit" aria-label="权限审计">
    <header className="plugins-card-head">
      <div>
        <h2>权限审计</h2>
        <p>下面这些能力只能由清单声明，放不放行由宿主的授权闸门决定。这一屏只读；要授予或撤销，去右侧详情的「能力授权」卡片。</p>
      </div>
      <div className="permission-summary">
        <span className={`permission-pill${network.length ? ' is-network' : ''}`}>
          <Globe size={13}/> 共 {network.length} 个插件申请网络权限
        </span>
        <span className={`permission-pill${kv.length ? ' is-write' : ''}`}>
          <KeyRound size={13}/> {kv.length} 个可写本地键值
        </span>
        <span className="permission-pill">{quiet} 个不申请额外能力</span>
      </div>
    </header>

    <div className="permission-matrix" role="table" aria-label="插件权限矩阵">
      <div className="permission-row permission-head" role="row">
        <span role="columnheader">插件</span>
        {CAPABILITIES.map(capability => <span key={capability.key} role="columnheader" title={capability.hint}><code>{capability.key}</code></span>)}
      </div>
      {plugins.map(plugin => {
        const { known, other } = capabilitiesOf(plugin);
        return <div key={plugin.id} role="row" className={`permission-row${plugin.id === selectedId ? ' is-selected' : ''}`}>
          <span className="permission-plugin" role="cell">
            <b>{plugin.name}</b><code>{plugin.id}</code>
            {other.length > 0 && <span className="permission-unknown" title={`清单里有宿主不认识的能力：${other.join('、')}（不会被放行）`}>未知 {other.length}</span>}
          </span>
          {CAPABILITIES.map(capability => {
            const on = known.includes(capability.key);
            const tone = on ? capability.network ? ' is-network' : capability.write ? ' is-write' : ' is-on' : '';
            const CapabilityIcon = capability.icon;
            return <span key={capability.key} role="cell" className={`permission-cell${tone}`}
              title={on ? `${capability.key} · ${capability.hint}` : `${capability.key} · 未申请`}>
              {on ? <><CapabilityIcon size={12}/> {capability.badge}</> : <span className="permission-off" aria-label="未申请">—</span>}
            </span>;
          })}
        </div>;
      })}
      {plugins.length === 0 && <p className="plugins-empty-line">还没有插件，所以没有权限可审计。</p>}
    </div>

    <ul className="permission-legend">
      {CAPABILITIES.map(capability => <li key={capability.key}>
        <code>{capability.key}</code>
        <b>{capability.badge}</b>
        <span>{capability.hint}</span>
      </li>)}
    </ul>
  </section>;
}