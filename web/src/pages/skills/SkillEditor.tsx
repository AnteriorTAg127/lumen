/** 技能编辑器：名字 / 启停 / 描述 / allowed-tools / 正文，外加 frontmatter 与磁盘路径的折叠区。 */
import { Check, CircleAlert, Copy, FileCode2, RotateCcw, Save, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { api } from '../../lib/api';
import { number } from '../../lib/format';
import type { SkillDetail } from '../../lib/types';
import {
  BODY_LIMIT, BODY_LIMIT_LABEL, EMPTY_DRAFT, SKILL_NAME_MAX, byteLength, sameDraft, sizeText,
  skillError, toDraft, usageText, validateSkillName, type SkillDraft,
} from './skillMeta';

export interface SkillEditorProps {
  /** `new` 表示草稿还没落盘：名字可编辑，没有启用/删除。 */
  mode: 'new' | 'existing';
  detail?: SkillDetail;
  /** 新建时的预填内容（模板或空白）；已有技能忽略。 */
  seed?: SkillDraft;
  /** 已存在的技能名，用来提示「保存会覆盖同名技能」。 */
  existingNames: string[];
  /**
   * 这条技能是不是「冷」的（0.92.0）：最近 7 天没被挑中、没被检索、没被读过。
   * 由页面算好传进来——判据在台账里，编辑器不该自己去猜「用没用过」。
   */
  idleHint?: boolean;
  /** 描述框的 DOM（0.92.0）：深链要把焦点送进去，页面那一层才认识地址里的名字。 */
  descriptionInputRef?: RefObject<HTMLInputElement>;
  toggling: boolean;
  notify: (message: string, error?: boolean) => void;
  onSaved: (detail: SkillDetail, notice: string) => void;
  onToggle: (enabled: boolean) => void;
  onDelete: () => void;
}

/**
 * 描述「够不够长」的门槛：与后端 `THIN_DESCRIPTION_CHARS` 同一个数（`description` trim 后 < 12 字符即偏短）。
 *
 * 为什么在编辑器里重算一遍而不是读 `SkillSummary.thinDescription`：那个布尔说的是**磁盘上**那份
 * SKILL.md，用户还在打字时没有后端结论可用。门槛值只能是 12，两边对不齐就会「编辑器说够长、保存后
 * 清单说太短」，所以这个数写死在这里并注明来源，不引第三方常量。
 */
const DESC_THIN_CHARS = 12;

/**
 * 冷提示的 id（0.92.0）。描述框用 `aria-describedby` 指过来，屏幕阅读器读完「描述」再读这段。
 *
 * 为什么还要给输入框一个显式 `aria-label`：它被包在一个 `<label>` 里，`<label>` 的文本内容
 * **整个**都是这个输入框的可访问名字——里面有实时计数（`0/200`）和下面那段 78 字的冷提示。
 * 不盖掉的话，聚焦一次要先被念完「描述 清单里显示的一行 0/200 这个技能最近 7 天没被挑中…」。
 * 名字只留「描述（清单里显示的一行）」，长的那段降级成 description。
 */
const DESC_HINT_ID = 'skill-desc-idle-hint';
const DESC_LABEL = '描述（清单里显示的一行）';

export function SkillEditor({ mode, detail, seed, existingNames, idleHint = false, descriptionInputRef, toggling, notify, onSaved, onToggle, onDelete }: SkillEditorProps): JSX.Element {
  const initial = seed ?? (detail ? toDraft(detail) : EMPTY_DRAFT);
  const [baseline, setBaseline] = useState<SkillDraft>(initial);
  const [draft, setDraft] = useState<SkillDraft>(initial);
  const [saving, setSaving] = useState(false);
  const [copied, setCopied] = useState(false);
  const copyTimer = useRef<number>();
  useEffect(() => () => window.clearTimeout(copyTimer.current), []);

  const bodyBytes = useMemo(() => byteLength(draft.body), [draft.body]);
  const nameError = mode === 'new' ? validateSkillName(draft.name) : undefined;
  const overLimit = bodyBytes > BODY_LIMIT;
  const dirty = !sameDraft(draft, baseline);
  const canSave = dirty && !nameError && !overLimit && !saving;
  const collision = mode === 'new' && !nameError && existingNames.includes(draft.name.trim());
  const enabled = mode === 'existing' ? detail?.summary.enabled ?? true : true;
  const warnings = detail?.summary.warnings ?? [];

  // 描述计数：两个数故意不同口径，别「顺手统一」——
  //  · 显示的数字按 `Array.from(...)` 数**码点**（`value.length` 会把 emoji / 代理对算成 2），
  //    且**不 trim**：屏幕上有一个空格，数字里就得有一个字，否则删字/打空格时数字纹丝不动，看着像卡住了；
  //  · 是否偏短按 `trim()` 之后的码点数判：后端的判据就是 trim 后 < 12，尾随空格不算内容，
  //    否则用户随手补个空格就会把「描述偏短」警告闪没（保存后照样被清单打回太短）。
  // 为什么不一致：正在打字的空格不算内容（判定走 trim），但也不该让光标下的数字闪（显示不走 trim）——
  // 两者各让一步，代价是「3 个空格」会显示 `3 / 12 字 · 再写 12 个字`：屏幕上确实有 3 个字符，
  // 内容确实是 0 个，两句话都是真的。
  const descChars = Array.from(draft.description).length;
  const descContentChars = Array.from(draft.description.trim()).length;
  const descThin = descContentChars < DESC_THIN_CHARS;
  /** 只剩空格也算空：后端空描述的判据同样是 trim 后为空，这里跟着它走。 */
  const descEmpty = descContentChars === 0;
  const descCountText = descThin
    ? `${descChars} / ${DESC_THIN_CHARS} 字 · 再写 ${DESC_THIN_CHARS - descContentChars} 个字，模型就更容易判断何时该用`
    : `${descChars} 字`;

  const patch = (part: Partial<SkillDraft>) => setDraft(current => ({ ...current, ...part }));

  const save = useCallback(async () => {
    if (saving) return;
    const name = draft.name.trim();
    if (mode === 'new' && validateSkillName(name)) return;
    if (byteLength(draft.body) > BODY_LIMIT) return;
    setSaving(true);
    try {
      const result = await api.saveSkill(name, {
        description: draft.description.trim() || undefined,
        body: draft.body,
        enabled: mode === 'existing' ? detail?.summary.enabled ?? true : true,
        allowedTools: draft.allowedTools.trim() || undefined,
      });
      // 后端会重排 frontmatter 并裁掉正文开头的空行，所以基线要跟着服务器版本走。
      const next = toDraft(result.skill);
      setDraft(next);
      setBaseline(next);
      onSaved(result.skill, result.notice);
    } catch (reason) {
      notify(skillError(reason), true);
    } finally {
      setSaving(false);
    }
  }, [detail, draft, mode, notify, onSaved, saving]);

  // Ctrl/Cmd+S：在编辑器里先吃掉浏览器「保存网页」，能存就存。
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (event.isComposing || !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== 's') return;
      event.preventDefault();
      if (canSave) void save();
    };
    document.addEventListener('keydown', key);
    return () => document.removeEventListener('keydown', key);
  }, [canSave, save]);

  async function copyPath(): Promise<void> {
    const path = detail?.summary.path;
    if (!path) return;
    try {
      await navigator.clipboard.writeText(path);
      setCopied(true);
      notify('已复制技能路径。');
      window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopied(false), 1600);
    } catch {
      notify('复制失败，可以手动选中路径。', true);
    }
  }

  let hint = '有未保存的修改';
  if (nameError) hint = nameError;
  else if (overLimit) hint = `正文 ${sizeText(bodyBytes)}，超过 ${BODY_LIMIT_LABEL} 上限`;
  else if (!dirty) hint = '已与磁盘上的 SKILL.md 一致';

  return <article className="skills-editor" aria-label="技能编辑器">
    <header className="skills-editor-head">
      <div className="skills-editor-title">
        <span className="skills-editor-icon"><FileCode2 size={16} aria-hidden="true"/></span>
        <div>
          <h2>{mode === 'new' ? '新建技能' : draft.name}</h2>
          <p>{mode === 'new' ? '名字即目录名，保存后写入技能库。' : '名字即目录名，改名请新建后删除旧的。'}</p>
        </div>
      </div>
      <div className="skills-editor-actions">
        {mode === 'existing' ? <label className="skills-switch" title="启停会立刻写回 SKILL.md 的 enabled 行">
          <input type="checkbox" checked={enabled} disabled={toggling} onChange={event => onToggle(event.target.checked)}/>
          <span className="skills-switch-track" aria-hidden="true"><span className="skills-switch-thumb"/></span>
          <span className="skills-switch-label">{toggling ? '正在切换…' : enabled ? '已启用' : '已停用'}</span>
        </label> : <span className="skills-new-badge">保存后可启停</span>}
        {mode === 'existing' && <button type="button" className="skills-button is-danger" onClick={onDelete}>
          <Trash2 size={14} aria-hidden="true"/> 删除
        </button>}
      </div>
    </header>

    {warnings.length > 0 && <ul className="skills-warnings" role="status">
      {warnings.map(warning => <li key={warning}><CircleAlert size={13} aria-hidden="true"/>{warning}</li>)}
    </ul>}

    <div className="skills-fields">
      <div className="skills-field-row">
        {mode === 'new' ? <label className="skills-field skills-name">
          <span>名称 <small>目录名 · {SKILL_NAME_MAX} 字符内</small></span>
          <input value={draft.name} placeholder="release-notes" spellCheck={false} autoComplete="off" maxLength={SKILL_NAME_MAX + 8}
            aria-invalid={!!nameError} onChange={event => patch({ name: event.target.value })}/>
          {nameError ? <small className="skills-invalid" role="alert">{nameError}</small>
            : collision ? <small className="skills-caution">已有同名技能，保存会覆盖它</small>
              : <small className="skills-hint">小写字母数字开头，只允许 a-z0-9_-</small>}
        </label> : <div className="skills-field skills-name-readonly">
          <span>名称</span>
          <code>{draft.name}</code>
          <small className="skills-hint">名字即目录名，改名请新建后删除旧的</small>
        </div>}
        <label className="skills-field">
          <span>描述 <small>清单里显示的一行</small></span>
          <input ref={descriptionInputRef} value={draft.description} placeholder="一句话说明这个技能做什么" maxLength={200} data-skill-desc-input
            aria-label={DESC_LABEL}
            aria-describedby={idleHint ? DESC_HINT_ID : undefined}
            onChange={event => patch({ description: event.target.value })}/>
          {/* 实时计数只在编辑态出现：它长在这个可编辑的 <label> 里，草稿「查看」浮层（只摊原文）
              和清单行都不会渲染它，所以不必再加一个 readOnly 分支。 */}
          <span className="skill-desc-count" data-skill-desc-count data-skill-desc-thin={descThin ? 'true' : 'false'}>
            {descCountText}
          </span>
          <small className="skills-hint">留空时由正文首行回落</small>
          {/* 冷技能的提示（0.92.0）。为什么非得说「白名单」这一句：补一句描述**不会**让模型看见它——
              模型看的是这一轮装配进 `<runtime_state>` 的 12 个技能，而装配名单还要经过会话/预设的技能
              白名单。只说「补描述」等于把人送到一半：改完保存、刷新、发现还是没人用，然后不再相信这条诊断。
              所以这句话长在描述框下面，说清两件事：补什么（什么时候该用）、补完还要做什么（加白名单）。
              用 <span role="note"> 而不是 <p>：它在 <label> 里（label 只允许 phrasing content），
              但排布上是一整段（CSS 给 display: block）。 */}
          {idleHint && <span className="skill-idle-hint" id={DESC_HINT_ID} data-skill-idle-hint role="note">
            这个技能最近 7 天没被挑中、没被搜到、也没被读过：补一句『什么时候该用』通常最有效；补完还要把它加进某个会话或预设的技能白名单，模型才会在提示词里看到它。
          </span>}
        </label>
      </div>

      <label className="skills-field">
        <span>allowed-tools <small>逗号分隔</small></span>
        <input value={draft.allowedTools} placeholder="fs_read, shell" spellCheck={false} autoComplete="off"
          onChange={event => patch({ allowedTools: event.target.value })}/>
        <small className="skills-hint">留空表示不限制</small>
      </label>

      <label className="skills-field skills-body">
        <span>正文 <small>Markdown，不含 frontmatter</small></span>
        <textarea value={draft.body} spellCheck={false} placeholder={'# 技能标题\n\n## 适用场景\n\n## 步骤\n1. …'}
          onChange={event => patch({ body: event.target.value })}/>
        <div className="skills-body-foot">
          <span>{number(draft.body.length)} 字符 · {usageText(bodyBytes)}</span>
          <span className={overLimit ? 'skills-invalid' : undefined}>
            {overLimit ? `超出 ${sizeText(bodyBytes - BODY_LIMIT)}` : `上限 ${BODY_LIMIT_LABEL}`}
          </span>
        </div>
      </label>
    </div>

    <div className="skills-actions">
      <span className={nameError || overLimit ? 'skills-actions-hint is-bad' : 'skills-actions-hint'}>{hint}</span>
      {/* 保存按钮旁的一句话：空 → 直说没写；太短 → 说清「存得下但没用」。两者互斥，
          共用 .skill-desc-warn / data-skill-desc-warn 一个槽位，免得同一个位置出现两句警告。
          为什么空描述不禁用保存：`PUT /api/skills` 缺省 description 时会回落到正文首行
          （见 docs/API.md 的说明），这里只提醒「按模型工具那条硬校验该填」，不挡人存盘。 */}
      {descEmpty
        ? <span className="skill-desc-warn" data-skill-desc-warn data-skill-desc-warn-kind="empty">描述不能为空</span>
        : descThin
          ? <span className="skill-desc-warn" data-skill-desc-warn data-skill-desc-warn-kind="thin">描述偏短，保存后模型仍难判断</span>
          : null}
      <button type="button" className="skills-button" disabled={!dirty || saving} onClick={() => setDraft(baseline)}>
        <RotateCcw size={14} aria-hidden="true"/> 重置
      </button>
      <button type="button" className="skills-button is-primary" disabled={!canSave} onClick={() => void save()}>
        <Save size={14} aria-hidden="true"/>{saving ? '正在保存…' : '保存'}<kbd>⌘S</kbd>
      </button>
    </div>

    {mode === 'existing' && detail && <details className="skills-meta">
      <summary>
        <FileCode2 size={13} aria-hidden="true"/> frontmatter
        <span>{Object.keys(detail.frontmatter).length} 项</span>
      </summary>
      <div className="skills-meta-body">
        <p className="skills-hint">这些是 SKILL.md 顶部的元数据；保存时后端按 name / description / enabled / allowed-tools 重写，其它键只读展示。</p>
        <dl className="skills-meta-list">
          {Object.entries(detail.frontmatter).map(([key, value]) => <div key={key}>
            <dt>{key}</dt>
            <dd>{value || '—'}</dd>
          </div>)}
          {Object.keys(detail.frontmatter).length === 0 && <p className="skills-hint">没有解析到 frontmatter。</p>}
        </dl>
        <div className="skills-path">
          <span>路径</span>
          <code title={detail.summary.path}>{detail.summary.path}</code>
          <button type="button" className="skills-icon-button" aria-label="复制技能路径" onClick={() => void copyPath()}>
            {copied ? <Check size={13} aria-hidden="true"/> : <Copy size={13} aria-hidden="true"/>}
          </button>
        </div>
      </div>
    </details>}
  </article>;
}