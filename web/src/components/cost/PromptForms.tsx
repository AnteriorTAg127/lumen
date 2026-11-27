import { Plus, Trash2 } from 'lucide-react';
import { useRef, useState } from 'react';
import { costApi } from '../../lib/costApi';
import type { PromptTemplate, PromptVariable } from '../../lib/types.cost';
import { SettingsNotice, useSettingsAction } from '../settings/common';

const kindLabels: Record<PromptVariable['kind'], string> = { string: '字符串', integer: '整数', boolean: '布尔值' };
export const systemKeys = new Set(['session_id', 'persona_name', 'today', 'timezone']);
const identifier = /^[a-z][a-z0-9_]{0,31}$/;
const bytes = (value: string) => new TextEncoder().encode(value).length;

type VariableRow = PromptVariable & { rowId: number };

export function PromptCreateForm({ source, onCreated, onCancel }: {
  source?: PromptTemplate; onCreated: (value: PromptTemplate) => void; onCancel: () => void;
}) {
  const [name, setName] = useState(source?.name ?? '');
  const [content, setContent] = useState(source?.content ?? '');
  const [rows, setRows] = useState<VariableRow[]>(() => (source?.variables ?? []).map((variable, rowId) => ({ ...variable, rowId })));
  const nextId = useRef(rows.length);
  const action = useSettingsAction();
  const change = (rowId: number, edit: Partial<PromptVariable>) => setRows(current => current.map(row => row.rowId === rowId ? { ...row, ...edit } : row));
  const save = () => action.run(async () => {
    const templateName = name.trim();
    if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(templateName)) throw Error('模板名称须以英文字母或数字开头，最多 128 个字符，可包含点、下划线和连字符。');
    const variables = rows.map(({ name, kind, required, default: fallback }) => ({ name, kind, required, default: fallback }));
    if (bytes(content) > 64 * 1024 || bytes(JSON.stringify(variables)) > 64 * 1024) throw Error('模板正文和变量声明分别限 64 KiB（UTF-8）。');
    if (variables.some(variable => !identifier.test(variable.name))) throw Error('变量名须以小写字母开头，最多 32 个字符，可包含小写字母、数字和下划线。');
    if (new Set(variables.map(variable => variable.name)).size !== variables.length) throw Error('变量名重复。');
    const placeholders = new Set<string>();
    const pattern = /\{\{|\}\}/g;
    let delimiter: RegExpExecArray | null;
    while ((delimiter = pattern.exec(content)) !== null) {
      if (delimiter[0] === '}}') throw Error('正文包含多余的 }}。');
      const end = content.indexOf('}}', pattern.lastIndex);
      if (end < 0) throw Error('正文有未闭合的占位符。');
      const placeholder = content.slice(pattern.lastIndex, end);
      if (!identifier.test(placeholder)) throw Error('占位符格式应为 {{identifier}}，名称内不留空格。');
      placeholders.add(placeholder);
      pattern.lastIndex = end + 2;
    }
    const declared = new Set(variables.map(variable => variable.name));
    const missing = [...placeholders].filter(placeholder => !declared.has(placeholder));
    const unused = variables.filter(variable => !placeholders.has(variable.name)).map(variable => variable.name);
    if (missing.length) throw Error(`请声明这些占位符：${missing.join('、')}`);
    if (unused.length) throw Error(`以下变量声明未用于正文：${unused.join('、')}`);
    if (variables.some(variable => variable.kind === 'string' && variable.default != null && bytes(variable.default) > 4096)) throw Error('字符串默认值限 4 KiB（UTF-8）。');
    onCreated(await costApi.createTemplate({ name: templateName, content, variables }));
    return '已创建草稿版本';
  });
  return <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void save(); }}>
    <h2>{source ? `从 v${source.version} 创建新版本` : '新建 Prompt 模板'}</h2>
    <fieldset disabled={action.busy} className="settings-fields">
      <label className="field">模板名称<input required maxLength={128} readOnly={!!source} value={name} onChange={event => setName(event.target.value)}/></label>
      <label className="field">正文<textarea rows={9} value={content} onChange={event => setContent(event.target.value)} placeholder={'例如：请用 {{language}} 回答。'}/></label>
      <h3>变量声明</h3>
      <p className="settings-help">为正文中的每个 {'{{变量名}}'} 声明类型。系统变量 session_id、persona_name、today 和 timezone 也要声明，由服务端填写。</p>
      {rows.map(row => {
        const system = systemKeys.has(row.name);
        return <div className="settings-model" key={row.rowId}>
          <div className="settings-columns">
            <label className="field">变量名<input required maxLength={32} value={row.name} onChange={event => {
              const name = event.target.value;
              change(row.rowId, systemKeys.has(name) ? { name, kind: 'string', default: null } : { name });
            }}/></label>
            <label className="field">类型<select value={row.kind} disabled={system} onChange={event => change(row.rowId, { kind: event.target.value as PromptVariable['kind'], default: null })}>
              {Object.entries(kindLabels).map(([kind, label]) => <option key={kind} value={kind}>{label}</option>)}
            </select></label>
          </div>
          <div className="settings-toolbar">
            <label className="toggle-field"><input type="checkbox" checked={row.required} onChange={event => change(row.rowId, event.target.checked ? { required: true, default: null } : { required: false })}/> 必填</label>
            {!system && !row.required && <label className="toggle-field"><input type="checkbox" checked={row.default !== null} onChange={event => change(row.rowId, { default: event.target.checked ? row.kind === 'boolean' ? 'false' : row.kind === 'integer' ? '0' : '' : null })}/> 使用默认值</label>}
            <button type="button" className="button secondary settings-danger" aria-label={`移除变量 ${row.name || rows.indexOf(row) + 1}`} onClick={() => setRows(current => current.filter(item => item.rowId !== row.rowId))}><Trash2 size={14}/> 移除</button>
          </div>
          {!system && !row.required && row.default !== null && <label className="field">默认值
            {row.kind === 'boolean' ? <select value={row.default} onChange={event => change(row.rowId, { default: event.target.value })}><option value="true">true</option><option value="false">false</option></select>
              : <input required={row.kind === 'integer'} pattern={row.kind === 'integer' ? '[+-]?[0-9]+' : undefined} value={row.default} onChange={event => change(row.rowId, { default: event.target.value })}/>}
          </label>}
        </div>;
      })}
      <button type="button" className="button secondary" onClick={() => {
        const rowId = nextId.current++;
        setRows(current => [...current, { rowId, name: '', kind: 'string', required: false, default: null }]);
      }}><Plus size={15}/> 添加变量</button>
    </fieldset>
    <SettingsNotice notice={action.notice}/>
    <div className="form-actions settings-actions">
      <button type="button" className="button secondary" disabled={action.busy} onClick={onCancel}>取消</button>
      <button className="button primary" disabled={action.busy}>{action.busy ? '正在保存…' : '保存为新版本'}</button>
    </div>
  </form>;
}

export type PromptValues = Record<string, string>;

export function collectPromptValues(variables: PromptVariable[], values: PromptValues) {
  const entries: Array<[string, string | number | boolean]> = [];
  for (const variable of variables) {
    const value = Object.hasOwn(values, variable.name) ? values[variable.name] : undefined;
    if (systemKeys.has(variable.name)) continue;
    if (value === undefined) {
      if (variable.required) throw Error(`请填写变量 ${variable.name}`);
      continue;
    }
    switch (variable.kind) {
      case 'string':
        if (bytes(value) > 4096) throw Error(`变量 ${variable.name} 超过 4 KiB（UTF-8）`);
        entries.push([variable.name, value]);
        break;
      case 'integer':
        if (!/^[+-]?\d+$/.test(value) || !Number.isSafeInteger(Number(value))) throw Error(`变量 ${variable.name} 须为可精确表示的整数`);
        entries.push([variable.name, Number(value)]);
        break;
      case 'boolean':
        if (value !== 'true' && value !== 'false') throw Error(`请选择变量 ${variable.name} 的布尔值`);
        entries.push([variable.name, value === 'true']);
    }
  }
  return Object.fromEntries(entries);
}

export function PromptValueFields({ variables, values, onChange }: { variables: PromptVariable[]; values: PromptValues; onChange: (next: PromptValues) => void }) {
  return <>{variables.filter(variable => !systemKeys.has(variable.name)).map(({ name, kind, required, default: fallback }) => {
    const included = Object.hasOwn(values, name);
    const value = included ? values[name] : '';
    const update = (next: string) => onChange({ ...values, [name]: next });
    return <div className="settings-model" key={name}>
      {!required && <label className="toggle-field"><input type="checkbox" checked={included} onChange={event => {
        if (event.target.checked) update(fallback ?? '');
        else { const next = { ...values }; delete next[name]; onChange(next); }
      }}/> 为 {name} 指定值（{fallback != null ? `默认：${JSON.stringify(fallback)}` : '省略时为空'}）</label>}
      {(required || included) && <label className="field">{name}（{kindLabels[kind]}{required ? '，必填' : ''}）
        {kind === 'boolean' ? <select required value={value} onChange={event => update(event.target.value)}><option value="">选择布尔值</option><option value="true">true</option><option value="false">false</option></select>
          : <input required={kind === 'integer'} value={value} inputMode={kind === 'integer' ? 'numeric' : undefined} onChange={event => update(event.target.value)} onBlur={() => { if (kind === 'string' && required && !included) update(''); }}/>}
      </label>}
    </div>;
  })}</>;
}
