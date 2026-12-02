import { Copy, Download, Pencil, Play, Plus, SlidersHorizontal, Trash2, Upload } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api } from '../../lib/api';
import { costApi } from '../../lib/costApi';
import type { AgentPreset, ApprovalMode, MemoryScope, ModelRow, PresetImport, PresetImported, PresetInput, Provider, Session, SkillListResult, SkillSummary, ToolSpec } from '../../lib/types';
import { DeleteConfirmation, errorMessage, SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from './common';

/**
 * 提示词模板名：`GET /api/prompt-templates` 只按名字分页，这里取一页去重当选项。
 * 取不到就当空列表——后端没装模板不该连累整个预设面板。
 */
const templateNames = async () => {
  try {
    const page = await costApi.templates(undefined, { limit: 100 });
    return [...new Set(page.versions.map(item => item.name))].sort((left, right) => left.localeCompare(right));
  } catch {
    return [];
  }
};
/**
 * 技能库：打开面板时读一次。失败不算致命（老后端 / 演示模式），把原文交给表单里的
 * `SettingsNotice`，别把整套预设一起顶掉——没有技能列表也还能改别的字段。
 * 兼容两种键名：0.69 的 `{ items }` 与正在换的 `{ skills, total }`。
 */
const skillChoices = async (): Promise<{ items: SkillSummary[]; error: string }> => {
  try {
    const result = await api.listSkills() as SkillListResult & { skills?: SkillSummary[] };
    const items = Array.isArray(result.items) ? result.items : Array.isArray(result.skills) ? result.skills : [];
    return { items: [...items].sort((left, right) => left.name.localeCompare(right.name)), error: '' };
  } catch (cause) {
    return { items: [], error: errorMessage(cause) };
  }
};
const load = async () => {
  const [list, models, tools, providers, sessions, templates, skills] = await Promise.all([
    api.presets(), api.models(), api.tools(), api.providers(), api.sessions(true), templateNames(), skillChoices(),
  ]);
  return { list, models, tools, providers, sessions, templates, skills };
};
const approvals: Record<ApprovalMode, string> = { auto: '自动', ask: '询问', read_only: '只读' };
const scopes: Record<MemoryScope, string> = { off: '关闭', session: '会话', global: '全局' };
/** 契约校验：`workspaceDir` 非空时必须是绝对路径（`/`、盘符或 UNC 开头）。 */
const absolutePath = (value: string) => /^(\/|[A-Za-z]:[\\/]|\\\\)/.test(value);
/** 技能白名单上限：与后端同一条规则。 */
const SKILL_LIMIT = 32;
const summaryOf = (item: AgentPreset) => [
  item.providerId ? (item.modelId ? `${item.providerId}/${item.modelId}` : item.providerId) : '跟随会话',
  `温度 ${item.temperature}`,
  item.allowedTools.length ? `工具 ${item.allowedTools.length} 个` : '工具不限制',
  item.skills?.length ? `技能白名单 ${item.skills.length} 项` : '不限技能',
].join(' · ');
const draftFor = (preset?: AgentPreset) => ({
  name: preset?.name ?? '', description: preset?.description ?? '', systemPrompt: preset?.systemPrompt ?? '',
  providerId: preset?.providerId ?? '', modelId: preset?.modelId ?? '',
  temperature: preset?.temperature ?? 0.7, topP: preset?.topP ?? 1, maxTokens: preset?.maxTokens ?? 4096,
  approval: preset?.approval ?? 'ask', allowedTools: preset?.allowedTools ?? [], skills: preset?.skills ?? [],
  memoryScope: preset?.memoryScope ?? 'session',
  timeAwareness: preset?.timeAwareness ?? true, autoCompact: preset?.autoCompact ?? true,
  promptTemplate: preset?.promptTemplate ?? '', workspaceDir: preset?.workspaceDir ?? '',
});

/** 后端没给文件名时的兜底：`lumen-preset-<name>.json`（名字里的空格与标点压成连字符）。 */
const slugOf = (name: string) => name.trim().toLowerCase().replace(/[^a-z0-9\u4e00-\u9fa5]+/g, '-').replace(/^-+|-+$/g, '') || 'preset';
/**
 * 导入反馈：后端的 `notice` 优先；老后端只会说预设的事，技能条数就得自己按 `skills` 拼。
 * `skillConflict` 固定 rename（分享过来先能用），所以只报「落地 / 重命名 / 跳过」三项。
 */
const skillSummary = (base: string, result: PresetImported) => {
  const counts = result.skills;
  if (!counts || /技能/.test(base)) return base;
  const landed = counts.imported + counts.renamed + counts.overwritten;
  const parts = [
    landed ? `${landed} 项技能已落地` : '',
    counts.renamed ? `${counts.renamed} 项重命名` : '',
    counts.skipped ? `${counts.skipped} 项跳过` : '',
  ].filter(Boolean);
  return parts.length ? `${base}；技能：${parts.join('、')}` : base;
};
/** 导出走隐藏的 `<a download>`：和聊天页 saveDownload 同一套做法，但这里不引页面模块。 */
const saveBlob = (blob: Blob, name: string) => {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url; link.download = name.replace(/[\\/:*?"<>|]/g, '_');
  document.body.append(link); link.click(); link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1500);
};
/** 设置页「会话预设」：列表 + 行内套用/编辑/删除 + 复制/导出，顶部可导入 JSON。 */
export function PresetsPanel({ onChange }: { onChange?: () => void }) {
  const { data, setData, error, retry } = useSettingsResource(load);
  const [selected, select] = useState<string | null>();
  const [create, setCreate] = useState(false);
  const [status, setStatus] = useState('');
  const [confirm, setConfirm] = useState<AgentPreset | null>(null);
  const [targets, setTargets] = useState<Record<string, string>>({});
  // 导出浮层：只有带技能的预设才停一下问「要不要连技能一起打包」。
  const [exporting, setExporting] = useState<{ item: AgentPreset; withSkills: boolean } | null>(null);
  const action = useSettingsAction();
  const removal = useSettingsAction();
  // 复制/导出/导入共用一条反馈：结果和原文错误都落在 `.settings-feedback` 上。
  const transfer = useSettingsAction();
  const importInput = useRef<HTMLInputElement>(null);
  // 成功提示是轻量的：3 秒后自己消失，别把整页顶出一条常驻绿条。
  useEffect(() => {
    if (!status) return;
    const timer = setTimeout(() => setStatus(''), 3000);
    return () => clearTimeout(timer);
  }, [status]);
  if (error) return <SettingsError error={error} retry={retry}/>;
  if (!data) return <SettingsLoading label="正在加载会话预设"/>;
  const preset = data.list.items.find(item => item.id === selected);
  const activeSessions = data.sessions.filter(item => item.status === 'active');
  const targetOf = (id: string) => targets[id] ?? activeSessions[0]?.id ?? '';
  const upsert = (item: AgentPreset, notice: string) => {
    setData(current => current && ({ ...current, list: current.list.items.some(row => row.id === item.id)
      ? { items: current.list.items.map(row => row.id === item.id ? item : row), count: current.list.count }
      : { items: [item, ...current.list.items], count: current.list.count + 1 } }));
    select(item.id); setCreate(false); setStatus(notice); onChange?.();
  };
  const apply = (item: AgentPreset) => {
    const sessionId = targetOf(item.id);
    const session = activeSessions.find(row => row.id === sessionId);
    void (async () => {
      const ok = await action.run(async () => {
        if (!sessionId) throw Error('还没有可套用的会话');
        const result = await api.applyPreset(sessionId, item.id);
        setData(current => current && ({ ...current, sessions: current.sessions.map(row => row.id === result.session.id ? result.session : row) }));
        onChange?.();
        return result.notice || `已套用预设「${item.name}」`;
      });
      if (ok) setStatus(`${item.name} 已套用到「${session?.title ?? sessionId.slice(0, 8)}」`);
    })();
  };
  /** 复制：后端生成「原名 副本」并在 notice 里说明；列表插一行、选中它。 */
  const duplicate = (item: AgentPreset) => {
    void (async () => {
      let text = '';
      const ok = await action.run(async () => {
        const result = await api.duplicatePreset(item.id);
        setData(current => current && ({ ...current, list: { items: [result.preset, ...current.list.items], count: current.list.count + 1 } }));
        select(result.preset.id); setCreate(false); onChange?.();
        text = result.notice || `已复制为「${result.preset.name}」`;
        return text;
      });
      if (ok && text) setStatus(text);
    })();
  };
  /** 真正落盘：`withSkills` 时后端回 `lumen-preset/2`（带各技能正文），否则还是 `/1`。 */
  const download = (item: AgentPreset, withSkills: boolean) => {
    void transfer.run(async () => {
      const { blob, filename } = await api.exportPreset(item.id, { withSkills });
      saveBlob(blob, filename || `lumen-preset-${slugOf(item.name)}.json`);
      return withSkills && item.skills?.length ? `已导出「${item.name}」与 ${item.skills.length} 项技能` : `已导出「${item.name}」`;
    });
  };
  /** 导出：带技能的先弹勾选浮层；没有技能白名单就保持一键直下。 */
  const exportOne = (item: AgentPreset) => {
    transfer.clear();
    if (item.skills?.length) { setExporting({ item, withSkills: true }); return; }
    download(item, false);
  };
  /** 导入：读文件原文 → JSON.parse → 交给后端；解析与 400/409 的原文都挂到 `.settings-feedback`。 */
  const importFile = (file: File) => {
    void transfer.run(async () => {
      const text = await file.text();
      let parsed: unknown;
      try { parsed = JSON.parse(text); }
      catch (cause) { throw new Error(`JSON 解析失败：${errorMessage(cause)}`); }
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('导入文件必须是一个 JSON 对象（lumen-preset/1）');
      // 技能重名一律 rename：分享过来的包先能用起来，改名（而不是覆盖别人正文）风险最小。
      const result = await api.importPreset(parsed as PresetImport, { renameOnConflict: true, skillConflict: 'rename' });
      setData(current => current && ({ ...current, list: { items: [result.preset, ...current.list.items], count: current.list.count + 1 } }));
      select(result.preset.id); setCreate(false); onChange?.();
      return skillSummary(result.notice || (result.renamed ? `已重命名为「${result.preset.name}」并导入` : `已导入预设「${result.preset.name}」`), result);
    });
  };
  return <>
    <header className="settings-panel-header"><h2>会话预设</h2><SlidersHorizontal size={16}/></header>
    <p className="settings-help">把常用的模型、人设、工具白名单存成一套，新会话一键套上。</p>
    {status && <SettingsNotice notice={{ text: status, error: false }}/>}
    {transfer.notice && <SettingsNotice notice={transfer.notice}/>}
    <div className="settings-grid">
      <div className="page-card provider-list settings-preset-list">
        <div className="settings-preset-toolbar">
          <h2>预设列表</h2>
          <button type="button" className="button secondary" data-preset-import disabled={transfer.busy} onClick={() => importInput.current?.click()}><Upload size={14}/> 导入预设…</button>
          <input ref={importInput} type="file" accept="application/json,.json" aria-label="导入预设文件" data-preset-import-input hidden onChange={event => { const file = event.target.files?.[0]; event.target.value = ''; if (file) importFile(file); }} />
        </div>
        {data.list.items.map(item => <div key={item.id} className={`settings-preset${item.id === selected ? ' selected' : ''}`} data-preset-id={item.id}>
          <div className="settings-preset-head">
            <strong>{item.name}</strong>
            {item.autoCompact && <small className="settings-tag">自动压缩</small>}
          </div>
          <p className="settings-meta">{summaryOf(item)}{item.workspaceDir ? ` · ${item.workspaceDir}` : ''}</p>
          <p className="settings-meta preset-usage" data-preset-usage={item.id}>{usageOf(item)}</p>
          <div className="settings-preset-actions">
            <select className="settings-preset-target" aria-label={`「${item.name}」套用到哪个会话`} value={targetOf(item.id)} disabled={!activeSessions.length} onChange={event => setTargets(current => ({ ...current, [item.id]: event.target.value }))}>
              {!activeSessions.length && <option value="">没有会话</option>}
              {activeSessions.map(row => <option key={row.id} value={row.id}>{row.title}</option>)}
            </select>
            <button type="button" className="button secondary" data-preset-apply={item.id} aria-label={`套用预设 ${item.name}`} disabled={action.busy || !activeSessions.length} onClick={() => apply(item)}><Play size={14}/> 套用</button>
            <button type="button" className="button secondary" data-preset-duplicate={item.id} aria-label={`复制预设 ${item.name}`} disabled={action.busy} onClick={() => duplicate(item)}><Copy size={14}/> 复制</button>
            <button type="button" className="button secondary" data-preset-export={item.id} aria-label={`导出预设 ${item.name}`} disabled={transfer.busy} onClick={() => exportOne(item)}><Download size={14}/> 导出</button>
            <button type="button" className="button secondary" data-preset-edit={item.id} aria-label={`编辑预设 ${item.name}`} onClick={() => { select(item.id); setCreate(false); action.clear(); }}><Pencil size={14}/> 编辑</button>
            <button type="button" className="button secondary settings-danger" data-preset-delete={item.id} aria-label={`删除预设 ${item.name}`} disabled={removal.busy} onClick={() => { removal.clear(); setConfirm(item); }}><Trash2 size={14}/> 删除</button>
          </div>
        </div>)}
        {!data.list.items.length && <><p className="panel-empty">还没有预设。把它存成一套，下一个会话就能直接套上。</p>
          <button type="button" className="button secondary" aria-pressed={create} onClick={() => { select(null); setCreate(true); action.clear(); }}><Plus size={15}/> 新建预设</button></>}
        {action.notice?.error && <SettingsNotice notice={action.notice}/>}
      </div>
      {(preset || create) && <PresetEditor key={preset?.id ?? 'new'} preset={preset} data={data} onSave={upsert}
        onDelete={id => { setData(current => current && ({ ...current, list: { items: current.list.items.filter(row => row.id !== id), count: Math.max(0, current.list.count - 1) } })); select(undefined); setCreate(false); setStatus('预设已删除'); onChange?.(); }}/>}
    </div>
    {confirm && <DeleteConfirmation title="删除会话预设" description={`删除「${confirm.name}」？已套用到会话上的人设不受影响。`} action={removal}
      onClose={() => { removal.clear(); setConfirm(null); }}
      onConfirm={async () => { await api.deletePreset(confirm.id); setData(current => current && ({ ...current, list: { items: current.list.items.filter(row => row.id !== confirm.id), count: Math.max(0, current.list.count - 1) } })); if (selected === confirm.id) select(undefined); setCreate(false); setStatus('预设已删除'); onChange?.(); return '预设已删除'; }}/>}
    {exporting && <ExportDialog preset={exporting.item} withSkills={exporting.withSkills} busy={transfer.busy}
      onToggle={value => setExporting(current => current && { ...current, withSkills: value })}
      onCancel={() => { transfer.clear(); setExporting(null); }}
      onConfirm={() => { const { item, withSkills } = exporting; setExporting(null); download(item, withSkills); }}/>}
  </>;
}

/**
 * 「导出会话预设」浮层。自己写而不是复用通用 Modal：那个会把 `aria-label` 换成自己的标题、
 * 还会在捕获阶段吞掉 Enter，e2e 与键盘用户都不好按。这里只有说明 + 勾选框 + 两个按钮。
 */
function ExportDialog({ preset, withSkills, busy, onToggle, onCancel, onConfirm }: {
  preset: AgentPreset;
  withSkills: boolean;
  busy: boolean;
  onToggle: (value: boolean) => void;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const count = preset.skills?.length ?? 0;
  return <div className="settings-export-backdrop"
    onClick={event => { if (event.target === event.currentTarget) onCancel(); }}
    onKeyDown={event => { if (event.key === 'Escape') { event.stopPropagation(); onCancel(); } }}>
    <div className="settings-export-dialog" role="dialog" aria-modal="true" aria-label="导出会话预设">
      <h2>导出「{preset.name}」</h2>
      <p className="settings-help">勾上会把技能正文写进 `lumen-preset/2` 文件，对方导入时技能随预设一起落地；不勾只导预设本身。</p>
      <label className="toggle-field settings-export-option">
        <input type="checkbox" data-preset-export-skills checked={withSkills} onChange={event => onToggle(event.target.checked)}/>
        连同 {count} 项技能一起导出
      </label>
      <div className="form-actions settings-actions">
        <button type="button" className="button secondary" data-preset-export-cancel onClick={onCancel}>取消</button>
        <button type="button" className="button primary" data-preset-export-confirm autoFocus disabled={busy} onClick={onConfirm}>{busy ? '正在导出…' : '导出'}</button>
      </div>
    </div>
  </div>;
}

/**
 * 用量一行：计数是「被真正套用过几次」的历史事实（预览与撤销都不加），
 * 没用过就只说「还没被套用过」，不显示 0 次这种噪音。
 */
function usageOf(preset: AgentPreset): string {
  const count = preset.useCount ?? 0;
  if (!count) return '还没被套用过';
  const at = preset.lastUsedAt ? new Date(preset.lastUsedAt) : null;
  const when = at && !Number.isNaN(at.getTime())
    ? `最近 ${at.toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false })}`
    : '最近时间未知';
  return `用过 ${count} 次 · ${when}`;
}

function PresetEditor({ preset, data, onSave, onDelete }: {
  preset?: AgentPreset;
  data: Awaited<ReturnType<typeof load>>;
  onSave: (preset: AgentPreset, notice: string) => void;
  onDelete: (id: string) => void;
}) {
  const [draft, setDraft] = useState(() => draftFor(preset));
  const [confirm, setConfirm] = useState(false);
  const action = useSettingsAction();
  const edit = (value: Partial<typeof draft>) => setDraft(prev => ({ ...prev, ...value }));
  const providerChoices: Provider[] = data.providers;
  const modelChoices: ModelRow[] = data.models.filter(model => !draft.providerId || model.providerId === draft.providerId);
  const toolNames = [...new Set([...data.tools.map((tool: ToolSpec) => tool.name), ...draft.allowedTools])].sort((left, right) => left.localeCompare(right));
  // 技能名取「库里的 ∪ 预设里已有的」：导入的预设可能带着本机没有的技能，编辑时别把它悄悄丢掉。
  const skillNames = [...new Set([...data.skills.items.map(item => item.name), ...draft.skills])].sort((left, right) => left.localeCompare(right));
  const atSkillLimit = draft.skills.length >= SKILL_LIMIT;
  const skillHint = (name: string) => data.skills.items.find(item => item.name === name)?.description ?? '';
  const templates = [...new Set([...data.templates, draft.promptTemplate].filter(Boolean))].sort((left, right) => left.localeCompare(right));
  const save = () => action.run(async () => {
    const name = draft.name.trim();
    if (!name) throw Error('请输入预设名称');
    if (name.length > 40) throw Error('预设名称最多 40 个字符');
    if (!Number.isFinite(draft.temperature) || draft.temperature < 0 || draft.temperature > 2) throw Error('温度必须在 0–2 之间');
    if (!Number.isFinite(draft.topP) || draft.topP < 0 || draft.topP > 1) throw Error('top_p 必须在 0–1 之间');
    if (!Number.isFinite(draft.maxTokens) || draft.maxTokens < 1 || draft.maxTokens > 200000) throw Error('最大输出必须在 1–200000 之间');
    const workspaceDir = draft.workspaceDir.trim();
    if (workspaceDir && !absolutePath(workspaceDir)) throw Error('工作区必须是绝对路径（以 / 或盘符开头）');
    // 与后端同一套规则：工具去重、最多 64 个；空数组 = 不限制。
    const allowedTools = [...new Set(draft.allowedTools.map(tool => tool.trim()).filter(Boolean))].slice(0, 64);
    // 技能白名单同一套：去重、最多 32 项、按字母序提交（后端去重保序，前端先排好便于对齐）。
    const skills = [...new Set(draft.skills.map(name => name.trim()).filter(Boolean))]
      .slice(0, SKILL_LIMIT).sort((left, right) => left.localeCompare(right));
    const input: PresetInput = {
      name, description: draft.description.trim() || null, systemPrompt: draft.systemPrompt,
      providerId: draft.providerId || null, modelId: draft.modelId || null,
      temperature: draft.temperature, topP: draft.topP, maxTokens: Math.round(draft.maxTokens),
      approval: draft.approval, allowedTools, skills, memoryScope: draft.memoryScope,
      timeAwareness: draft.timeAwareness, autoCompact: draft.autoCompact,
      promptTemplate: draft.promptTemplate || null, workspaceDir: workspaceDir || null,
    };
    const saved = preset ? await api.updatePreset(preset.id, input) : await api.createPreset(input);
    setDraft(draftFor(saved.preset));
    onSave(saved.preset, saved.notice || `已保存预设「${name}」`);
    return saved.notice || '预设已保存';
  });
  return <>
    <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void save(); }}>
      <header className="settings-panel-header"><h2>{preset ? '编辑预设' : '新建预设'}</h2>{preset && <small className="settings-tag">{preset.id.slice(0, 8)}</small>}</header>
      <fieldset disabled={action.busy} className="settings-fields">
        <div className="settings-columns">
          <label className="field">名称<input required aria-label="预设名称" maxLength={40} value={draft.name} onChange={event => edit({ name: event.target.value })}/></label>
          <label className="field">说明<input aria-label="预设说明" value={draft.description} onChange={event => edit({ description: event.target.value })}/></label>
        </div>
        <label className="field">系统提示词<textarea aria-label="系统提示词" rows={6} value={draft.systemPrompt} onChange={event => edit({ systemPrompt: event.target.value })}/></label>
        <div className="settings-columns">
          <label className="field">提供商<select aria-label="提供商" value={draft.providerId} onChange={event => { const providerId = event.target.value; edit({ providerId, modelId: data.models.some(row => row.providerId === providerId && row.spec.id === draft.modelId) ? draft.modelId : '' }); }}>
            <option value="">跟随会话</option>{providerChoices.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
          </select></label>
          <label className="field">模型<select aria-label="模型" value={draft.modelId} onChange={event => edit({ modelId: event.target.value })}>
            <option value="">跟随会话</option>{draft.modelId && !modelChoices.some(row => row.spec.id === draft.modelId) && <option value={draft.modelId}>{draft.modelId}（当前配置）</option>}
            {[...new Map(modelChoices.map(row => [row.spec.id, row.spec.displayName]))].map(([id, name]) => <option key={id} value={id}>{name}</option>)}
          </select></label>
        </div>
        <h3>生成与执行</h3>
        <label className="field settings-range">温度 <output>{draft.temperature}</output><input aria-label="温度" type="range" min="0" max="2" step="0.1" value={Number.isNaN(draft.temperature) ? 0.7 : draft.temperature} onChange={event => edit({ temperature: event.target.valueAsNumber })}/></label>
        <label className="field settings-range">Top P <output>{draft.topP}</output><input aria-label="Top P" type="range" min="0" max="1" step="0.05" value={Number.isNaN(draft.topP) ? 1 : draft.topP} onChange={event => edit({ topP: event.target.valueAsNumber })}/></label>
        <div className="settings-columns">
          <label className="field">最大输出 (Token)<input aria-label="最大输出" type="number" required min="1" max="200000" value={Number.isNaN(draft.maxTokens) ? '' : draft.maxTokens} onChange={event => edit({ maxTokens: event.target.valueAsNumber })}/></label>
          <label className="field">审批模式<select aria-label="审批模式" value={draft.approval} onChange={event => edit({ approval: event.target.value as ApprovalMode })}>{Object.entries(approvals).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
          <label className="field">记忆范围<select aria-label="记忆范围" value={draft.memoryScope} onChange={event => edit({ memoryScope: event.target.value as MemoryScope })}>{Object.entries(scopes).map(([value, name]) => <option key={value} value={value}>{name}</option>)}</select></label>
          <label className="field">提示词模板<select aria-label="提示词模板" value={draft.promptTemplate} onChange={event => edit({ promptTemplate: event.target.value })}>
            <option value="">不绑定模板</option>{templates.map(name => <option key={name} value={name}>{name}</option>)}
          </select></label>
        </div>
        <div className="settings-toggles">
          <label className="toggle-field"><input type="checkbox" checked={draft.timeAwareness} onChange={event => edit({ timeAwareness: event.target.checked })}/> 时间感知</label>
          <label className="toggle-field"><input type="checkbox" checked={draft.autoCompact} onChange={event => edit({ autoCompact: event.target.checked })}/> 自动压缩</label>
        </div>
        <label className="field">工作区<input aria-label="工作区" placeholder="/home/baifeng/projects" value={draft.workspaceDir} onChange={event => edit({ workspaceDir: event.target.value })}/></label>
        <details className="settings-disclosure" open><summary>工具白名单 <span className="muted">{draft.allowedTools.length || '不限制'}</span></summary>
          <div className="settings-subfields"><p className="settings-help">一个都不选 = 不限制工具。可多选，最多 64 个。</p>
            {toolNames.length ? <div className="settings-tool-list">{toolNames.map(name => <label key={name} className="toggle-field" title={data.tools.find((tool: ToolSpec) => tool.name === name)?.description}><input type="checkbox" checked={draft.allowedTools.includes(name)} onChange={event => edit({ allowedTools: event.target.checked ? [...draft.allowedTools, name] : draft.allowedTools.filter(item => item !== name) })}/> <code>{name}</code></label>)}</div> : <p className="panel-empty">暂无可选工具</p>}
          </div>
        </details>
        <fieldset className="settings-preset-skills" data-preset-skills>
          <legend>技能白名单 <span className="muted">{draft.skills.length ? `已选 ${draft.skills.length} / ${SKILL_LIMIT}` : '不限技能'}</span></legend>
          <p className="settings-help">不勾选 = 不限技能。勾中后会话里的 `skill_list` / `skill_read` 只认这些技能，最多 {SKILL_LIMIT} 个。</p>
          {data.skills.error && <SettingsNotice notice={{ text: data.skills.error, error: true }}/>}
          {skillNames.length ? <div className="settings-preset-skill-list">
            {skillNames.map(name => {
              const checked = draft.skills.includes(name);
              const description = skillHint(name);
              return <label key={name} className="settings-preset-skill" title={description || undefined}>
                <input type="checkbox" data-preset-skill={name} aria-label={`技能 ${name}`} checked={checked} disabled={!checked && atSkillLimit}
                  onChange={event => edit({ skills: event.target.checked ? [...draft.skills, name] : draft.skills.filter(item => item !== name) })}/>
                <code>{name}</code>
                {description && <small>{description}</small>}
              </label>;
            })}
          </div> : !data.skills.error && <p className="panel-empty">技能库还没有技能：先去「设置 → 技能」建一个，或从导入的预设里继承名字。</p>}
          {atSkillLimit && skillNames.some(name => !draft.skills.includes(name)) && <p className="settings-help">已选满 {SKILL_LIMIT} 个：取消一个已勾选项才能再选。</p>}
        </fieldset>
      </fieldset>
      {!confirm && <SettingsNotice notice={action.notice}/>}
      <div className="form-actions settings-actions">
        {preset && <button type="button" className="button secondary settings-danger" disabled={action.busy} onClick={() => { action.clear(); setConfirm(true); }}><Trash2 size={15}/> 删除</button>}
        <button className="button primary" disabled={action.busy}>{action.busy ? '正在处理…' : '保存'}</button>
      </div>
    </form>
    {confirm && preset && <DeleteConfirmation title="删除会话预设" description={`删除「${preset.name}」？已套用到会话上的人设不受影响。`} action={action}
      onClose={() => { action.clear(); setConfirm(false); }}
      onConfirm={async () => { await api.deletePreset(preset.id); onDelete(preset.id); return '预设已删除'; }}/>}
  </>;
}
