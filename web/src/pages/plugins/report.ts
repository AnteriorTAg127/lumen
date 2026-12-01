/**
 * 插件状态报告：把插件页已经拿到的数据拼成一份 Markdown，贴 issue 或存档都够用。
 *
 * 纯函数：不请求接口、不读 DOM。配置里的 secret 字段一律写掩码，值本身不进报告。
 */
import { hookDetailsOf, manifestDependencies, satisfiesVersion } from '../../components/settings/PluginsSettings';
import { formatMs } from '../../lib/format';
import type { PluginConfigField, PluginConfigKind, PluginConfigView, PluginGrants, PluginInfo, PluginLogList, PluginPageInfo, PluginStats } from '../../lib/types';

/** 密钥字段的占位：后端本来就不会把值放进 `values`，这里再兜一层。 */
export const SECRET_MASK = '••••';
/** 常规能力：首次加载由宿主自动授予，报告里单独标成「默认授予」。 */
const DEFAULT_GRANTED = new Set(['kv', 'log', 'time']);
/** 最近日志只留这么多条：够定位问题，又不会把报告撑成日志文件。 */
export const REPORT_LOG_LIMIT = 20;

export type PluginReportInput = {
  plugin: PluginInfo;
  /** 全量插件列表：只用来解析依赖声明的实际版本。 */
  plugins: PluginInfo[];
  /** 插件页面（`GET /plugins/{id}/pages`）；拿不到时退回清单里的 `[[pages]]`。 */
  pages?: PluginPageInfo[];
  /** 配置视图（`GET /plugins/{id}/config`）。 */
  config?: PluginConfigView;
  /** 能力授权视图（列表端点里的 `grants`）。 */
  grants?: PluginGrants;
  /** 运行时台账（`GET /plugins/stats` 里该插件那一行）。 */
  stats?: PluginStats;
  /** 最近日志（`GET /plugins/{id}/logs`，新到旧）。 */
  logs?: PluginLogList;
  /** 报告生成时刻；测试里可以固定。 */
  generatedAt?: Date;
  /** Lumen 版本（`GET /meta`）；没有就省略这一行。 */
  lumenVersion?: string;
};

/** 多行内容压成一行：报告里的每条记录都应当能单独复制。 */
const oneLine = (value: string) => value.replace(/\r?\n/g, ' ').replace(/\s+/g, ' ').trim();

/** Markdown 行内代码：值里本来就有反引号时退化成双反引号包夹。 */
function code(value: string): string {
  return value.includes('`') ? `\`\` ${value} \`\`` : `\`${value}\``;
}

/** 配置值的展示形态：字符串原样，对象/数组走 JSON，空值给一个破折号。 */
function valueText(value: unknown): string {
  if (value === undefined || value === null) return '—';
  if (typeof value === 'string') return oneLine(value) || '（空串）';
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  try {
    return oneLine(JSON.stringify(value)) || '—';
  } catch {
    return String(value);
  }
}

/** 清单是 `serde_json::Value`：只认对象，其它形状一律当空。 */
function objectOf(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

function stringList(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((item): item is string => typeof item === 'string' && item.trim() !== '')
    : [];
}

type CommandRow = { name: string; description: string; tool: string; args: string[] };

/** 清单 `[[commands]]`：后端没有单独的指令端点，报告直接读清单。 */
function commandsOf(plugin: PluginInfo): CommandRow[] {
  const raw = objectOf(plugin.manifest).commands;
  if (!Array.isArray(raw)) return [];
  return raw.map(item => objectOf(item)).map(item => ({
    name: typeof item.name === 'string' ? item.name : '',
    description: typeof item.description === 'string' ? item.description : '',
    tool: typeof item.tool === 'string' ? item.tool : '',
    args: stringList(item.args),
  })).filter(row => row.name !== '');
}

/** 页面优先用宿主实际服务的列表（含标题），拿不到再退回清单声明。 */
function pageRowsOf(pages: PluginPageInfo[] | undefined, plugin: PluginInfo): Array<{ name: string; title: string; entry: string }> {
  const served = (pages ?? []).filter(page => page.name);
  if (served.length > 0) {
    return served.map(page => ({ name: page.name, title: page.title ?? '', entry: page.entry ?? '' }));
  }
  const raw = objectOf(plugin.manifest).pages;
  if (!Array.isArray(raw)) return [];
  return raw.map(item => objectOf(item)).map(item => ({
    name: typeof item.name === 'string' ? item.name : '',
    title: typeof item.title === 'string' ? item.title : '',
    entry: typeof item.entry === 'string' ? item.entry : '',
  })).filter(row => row.name !== '');
}

/** 能力清单：授权视图里的 declared 是宿主认识的子集，没有视图时退回清单声明。 */
function declaredCapabilities(plugin: PluginInfo, grants?: PluginGrants): string[] {
  if (grants && grants.declared.length > 0) return grants.declared;
  return stringList(plugin.permissions);
}

/** 与「能力授权」卡片同一套三种状态：默认授予 / 已授权 / 待授权。 */
function grantStatus(capability: string, grants?: PluginGrants): string {
  if (!grants) return DEFAULT_GRANTED.has(capability) ? '默认授予' : '待授权';
  if (grants.pending.includes(capability)) return '待授权';
  if (!grants.granted.includes(capability)) return '待授权';
  return DEFAULT_GRANTED.has(capability) ? '默认授予' : '已授权';
}

/** 宿主认识的四种能力：`http` 是唯一需要用户手动授予的风险能力。 */
const KNOWN_CAPABILITIES = new Set<string>([...DEFAULT_GRANTED, 'http']);

/**
 * 总览只有清单，没有 `GET /plugins/{id}/config`：按 `[[config]]` 声明还原字段，
 * 保存值一律回退默认值（secret 字段仍只写掩码）。
 */
function declaredConfig(plugin: PluginInfo): PluginConfigView | undefined {
  const raw = objectOf(plugin.manifest).config;
  if (!Array.isArray(raw)) return undefined;
  const fields: PluginConfigField[] = [];
  for (const item of raw) {
    const row = objectOf(item);
    const key = typeof row.key === 'string' ? row.key.trim() : '';
    if (!key) continue;
    fields.push({
      key,
      kind: (typeof row.kind === 'string' ? row.kind : 'string') as PluginConfigKind,
      label: typeof row.label === 'string' ? row.label : null,
      description: typeof row.description === 'string' ? row.description : null,
      default: row.default,
      options: stringList(row.options),
      min: typeof row.min === 'number' ? row.min : null,
      max: typeof row.max === 'number' ? row.max : null,
      maxChars: typeof row.max_chars === 'number' ? row.max_chars : null,
      maxBytes: typeof row.max_bytes === 'number' ? row.max_bytes : null,
      secret: row.secret === true,
      hasValue: false,
    });
  }
  return fields.length > 0 ? { id: plugin.id, fields, values: {} } : undefined;
}

/**
 * 总览没有列表端点里的 `grants`：按状态语义还原一份视图。
 * `blocked` 的待授权清单由宿主写进 `lastError`（`需要授权：a、b（…）`），优先按它还原；
 * 解析不到才退回「非默认能力」。`loaded` 说明声明的能力都已放行。
 * 停用 / 出错的状态看不出授权面，留给正文里的兜底文案。
 */
function grantsOf(plugin: PluginInfo): PluginGrants | undefined {
  if (plugin.status !== 'loaded' && plugin.status !== 'blocked') return undefined;
  const declared = stringList(plugin.permissions).filter(capability => KNOWN_CAPABILITIES.has(capability));
  const pending = plugin.status === 'blocked' ? pendingCapabilities(plugin) : [];
  return { id: plugin.id, declared, granted: declared.filter(capability => !pending.includes(capability)), pending };
}

/** 从 `blocked` 的 lastError 里取待授权能力；格式变了就退回「非默认能力」。 */
function pendingCapabilities(plugin: PluginInfo): string[] {
  const marked = /需要授权：([^（(]+)/.exec(plugin.lastError ?? '');
  const listed = (marked?.[1] ?? '').split(/[、,，\s]+/).map(item => item.trim()).filter(Boolean);
  if (listed.length > 0) return listed;
  return stringList(plugin.permissions).filter(capability => !DEFAULT_GRANTED.has(capability));
}

/** 下载文件名：`lumen-plugin-<id>-<YYYY-MM-DD>.md`。 */
export function pluginReportFilename(id: string, date: Date = new Date()): string {
  const safe = id.replace(/[^A-Za-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '') || 'plugin';
  return `lumen-plugin-${safe}-${date.toISOString().slice(0, 10)}.md`;
}

/** 下载文件名：`lumen-plugins-all-<YYYY-MM-DD>.md`。 */
export function allPluginsReportFilename(date: Date = new Date()): string {
  return `lumen-plugins-all-${date.toISOString().slice(0, 10)}.md`;
}

/** 单插件正文的小节层级：单插件报告用 `##`，总览里的每节降一级用 `###`。 */
type SectionHeading = '##' | '###';

/** 单插件正文（清单 → 最近日志）：单插件报告与总览共用这一份拼装逻辑。 */
function pluginReportSections(input: PluginReportInput, heading: SectionHeading): string[] {
  const { plugin, plugins, pages, config, grants, stats, logs } = input;
  const versions: Record<string, string> = Object.fromEntries(plugins.map(item => [item.id, item.version]));
  const manifest = objectOf(plugin.manifest);
  const minLumen = typeof manifest.min_lumen === 'string' ? manifest.min_lumen.trim() : '';
  const permissions = stringList(plugin.permissions);
  const hooks = hookDetailsOf(plugin);
  const commands = commandsOf(plugin);
  const pageRows = pageRowsOf(pages, plugin);
  const deps = manifestDependencies(plugin.manifest);
  const lines: string[] = [];

  lines.push('', `${heading} 清单`, '');
  lines.push(`- 版本：${code(plugin.version)}`);
  lines.push(`- minLumen：${minLumen ? code(minLumen) : '未声明'}`);
  lines.push(permissions.length > 0 ? `- 权限：${permissions.map(code).join('、')}` : '- 权限：无');

  if (plugin.tools.length === 0) {
    lines.push('- 工具：无');
  } else {
    lines.push('- 工具：');
    for (const tool of plugin.tools) {
      const flags = [tool.readOnly ? '只读' : '可写'];
      if (tool.dangerous) flags.push('敏感操作');
      const description = tool.description ? ` — ${oneLine(tool.description)}` : '';
      lines.push(`  - ${code(tool.name)} · ${flags.join(' · ')}${description}`);
    }
  }

  if (pageRows.length === 0) {
    lines.push('- 页面：无');
  } else {
    lines.push('- 页面：');
    for (const page of pageRows) {
      const title = page.title ? ` · ${oneLine(page.title)}` : '';
      lines.push(`  - ${code(page.name)} · ${code(page.entry)}${title}`);
    }
  }

  if (hooks.length === 0) {
    lines.push('- 钩子：无');
  } else {
    lines.push('- 钩子：');
    for (const hook of hooks) {
      const kind = hook.kind === 'gate' ? '拦截' : '通知';
      const reads = hook.reads.length > 0 ? hook.reads.map(code).join('、') : '无';
      const writes = hook.writes.length > 0 ? hook.writes.map(code).join('、') : '无';
      lines.push(`  - ${code(hook.name)} · ${kind} · 读：${reads} · 写：${writes}`);
    }
  }

  if (commands.length === 0) {
    lines.push('- 指令：无');
  } else {
    lines.push('- 指令：');
    for (const command of commands) {
      const args = command.args.map(arg => ` <${arg}>`).join('');
      const tail = [command.tool ? `工具 ${code(command.tool)}` : '', command.description ? oneLine(command.description) : '']
        .filter(Boolean).join(' · ');
      lines.push(`  - ${code(`/${command.name}${args}`)}${tail ? ` · ${tail}` : ''}`);
    }
  }

  if (deps.length === 0) {
    lines.push('- 依赖：无');
  } else {
    lines.push('- 依赖：');
    for (const [key, constraint] of deps) {
      const have = versions[key];
      const state = satisfiesVersion(have, constraint)
        ? `✓ 已装 ${code(have ?? '')}`
        : have ? `缺失 · 当前 ${code(have)}，不满足约束` : '缺失 · 未安装';
      lines.push(`  - ${code(`${key} ${constraint}`)} · ${state}`);
    }
  }

  lines.push('', `${heading} 配置`, '');
  const fields = config?.fields ?? [];
  if (fields.length === 0) {
    lines.push('- 清单没有声明配置字段。');
  } else {
    const values = config?.values ?? {};
    for (const field of fields) {
      if (field.secret) {
        lines.push(`- ${code(field.key)} = ${SECRET_MASK}`);
        continue;
      }
      const hasValue = Object.prototype.hasOwnProperty.call(values, field.key);
      const value = hasValue ? values[field.key] : field.default;
      const note = !hasValue && field.default !== undefined && field.default !== null ? '（默认值）' : '';
      lines.push(`- ${code(field.key)} = ${valueText(value)}${note}`);
    }
  }

  lines.push('', `${heading} 能力授权`, '');
  const capabilities = declaredCapabilities(plugin, grants);
  if (capabilities.length === 0) {
    lines.push('- 清单没有声明任何能力。');
  } else {
    for (const capability of capabilities) lines.push(`- ${code(capability)}：${grantStatus(capability, grants)}`);
  }

  lines.push('', `${heading} 运行时台账`, '');
  if (!stats) {
    lines.push('- 暂无运行时台账（该插件还没被调用，或统计尚未加载）。');
  } else {
    lines.push(
      `- calls：${stats.calls}`,
      `- failures：${stats.failures}`,
      `- hookRuns：${stats.hookRuns}`,
      `- hookDenials：${stats.hookDenials}`,
      `- timeouts：${stats.timeouts}`,
      `- 平均耗时：${formatMs(stats.avgMs)}`,
      `- 最慢：${formatMs(stats.maxMs)}`,
    );
    if (stats.lastError) {
      const at = stats.lastErrorAt ? `（${stats.lastErrorAt}）` : '';
      lines.push(`- 最近一次错误：${oneLine(stats.lastError)}${at}`);
    }
  }

  // 崩溃记录：trap 与 panic 的处置不同（trap 只是这次调用坏了，panic 会把实例停用），
  // 报告要一眼看出「哪种、什么时候、挂在哪」。
  if (plugin.lastCrash) {
    const kind = plugin.lastCrash.kind === 'panic' ? '宿主线程 panic' : 'wasm trap';
    lines.push(
      '',
      `${heading} 最近一次崩溃`,
      '',
      `- ${kind} · \`${plugin.lastCrash.op}\` · ${plugin.lastCrash.at}`,
      `- ${oneLine(plugin.lastCrash.detail)}`,
      ...(plugin.lastCrash.stack?.length
        ? ['- 调用栈：', ...plugin.lastCrash.stack.map(frame => `  - \`${oneLine(frame)}\``)]
        : []),
      ...(plugin.lastCrash.argsPreview ? [`- 参数：\`${oneLine(plugin.lastCrash.argsPreview)}\``] : []),
    );
  }

  lines.push('', `${heading} 加载警告`, '');
  const warnings = plugin.warnings ?? [];
  if (warnings.length === 0) {
    lines.push('- 无');
  } else {
    for (const warning of warnings) lines.push(`- ${oneLine(warning)}`);
  }

  lines.push('', `${heading} 最近日志`, '');
  const entries = (logs?.entries ?? []).slice(0, REPORT_LOG_LIMIT);
  if (entries.length === 0) {
    lines.push('- 无');
  } else {
    for (const entry of entries) lines.push(`- ${entry.at} ${entry.level} ${oneLine(entry.message)}`);
  }

  return lines;
}

/** 拼单插件报告。所有小节顺序固定，空集合写「无」，方便贴进 issue 后一眼扫到底。 */
export function buildPluginReport(input: PluginReportInput): string {
  const generatedAt = input.generatedAt ?? new Date();
  const lines: string[] = [`# 插件状态报告：${input.plugin.name} (${input.plugin.id})`, ''];
  lines.push(`- 生成时间：${generatedAt.toISOString()}`);
  if (input.lumenVersion) lines.push(`- Lumen 版本：${input.lumenVersion}`);
  lines.push(...pluginReportSections(input, '##'));
  lines.push('', '（本报告由 Lumen 生成，密钥与配置值已脱敏）', '');
  return lines.join('\n');
}

/**
 * 拼全部插件总览：抬头 + 摘要 + 每个插件一节。
 *
 * 总览只拿到列表端点的 `PluginInfo`（没有 config/grants/stats/logs），每节正文退到
 * 「清单声明 + 状态语义」：配置值取清单默认值，能力授权按 status 还原。
 */
export function buildAllPluginsReport(plugins: PluginInfo[], generatedAt: string, lumenVersion?: string): string {
  const lines: string[] = [];
  lines.push('# 插件状态总览', '');
  lines.push(`- 生成时间：${generatedAt}`);
  if (lumenVersion) lines.push(`- Lumen 版本：${lumenVersion}`);

  const loaded = plugins.filter(plugin => plugin.status === 'loaded').length;
  const disabled = plugins.filter(plugin => !plugin.enabled || plugin.status === 'disabled' || plugin.status === 'error').length;
  // 闸门只拦风险能力，而风险能力目前只有 http：blocked + 声明过 http 就是「网络没授权」。
  const pendingNetwork = plugins.filter(plugin => plugin.status === 'blocked' && pendingCapabilities(plugin).includes('http')).length;
  lines.push('', '## 摘要', '');
  lines.push(`- 插件总数：${plugins.length}`);
  lines.push(`- 已加载：${loaded}`);
  lines.push(`- 被禁用或出错：${disabled}`);
  lines.push(`- 网络权限未授权：${pendingNetwork}`);
  lines.push('', '> 总览只读插件清单：配置取清单默认值，能力授权按插件状态还原，运行时台账与日志不逐插件拉取。');

  for (const plugin of plugins) {
    lines.push('', `## ${plugin.name}（${plugin.id}）`);
    lines.push(...pluginReportSections({
      plugin,
      plugins,
      config: declaredConfig(plugin),
      grants: grantsOf(plugin),
    }, '###'));
  }

  lines.push('', '（本报告由 Lumen 生成，密钥与配置值已脱敏）', '');
  return lines.join('\n');
}
