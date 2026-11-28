/** 技能编辑器：名字 / 启停 / 描述 / allowed-tools / 正文，外加 frontmatter 与磁盘路径的折叠区。 */
import { Check, CircleAlert, Copy, FileCode2, RotateCcw, Save, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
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
  toggling: boolean;
  notify: (message: string, error?: boolean) => void;
  onSaved: (detail: SkillDetail, notice: string) => void;
  onToggle: (enabled: boolean) => void;
  onDelete: () => void;
}

export function SkillEditor({ mode, detail, seed, existingNames, toggling, notify, onSaved, onToggle, onDelete }: SkillEditorProps): JSX.Element {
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
          <input value={draft.description} placeholder="一句话说明这个技能做什么" maxLength={200}
            onChange={event => patch({ description: event.target.value })}/>
          <small className="skills-hint">留空时由正文首行回落</small>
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