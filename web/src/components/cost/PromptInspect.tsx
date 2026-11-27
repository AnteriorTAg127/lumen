import { useCallback, useState } from 'react';
import { api } from '../../lib/api';
import { costApi } from '../../lib/costApi';
import type { PromptDiff, PromptTemplate, PromptTemplateMeta } from '../../lib/types.cost';
import { SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from '../settings/common';
import { collectPromptValues, PromptValueFields, type PromptValues } from './PromptForms';

export function PromptVersion({ name, version, onUpdated, onCopy }: {
  name: string; version: number; onUpdated: (value: PromptTemplate) => void; onCopy: (value: PromptTemplate) => void;
}) {
  const load = useCallback(() => costApi.template(name, version), [name, version]);
  const detail = useSettingsResource(load);
  const action = useSettingsAction();
  if (detail.error) return <SettingsError error={detail.error} retry={detail.retry}/>;
  if (!detail.data) return <SettingsLoading label="正在加载模板详情"/>;
  const template = detail.data;
  const toggle = () => action.run(async () => {
    const updated = await costApi.enableTemplate(name, version, !template.enabled);
    detail.setData(updated); onUpdated(updated);
    return updated.enabled ? '版本已启用，可用于发布或固定绑定' : '版本已停用';
  });
  return <>
    <section className="page-card settings-form">
      <header className="settings-panel-header settings-panel-wrap"><h2>{name} · v{version}</h2><span className="settings-tag">{template.enabled ? '已启用' : '未启用'}</span></header>
      <p className="settings-help">已保存的正文与变量声明保持不变。修改时请复制为新版本。</p>
      <pre aria-label="模板正文" className="settings-json prompt-text" tabIndex={0}>{template.content || '（正文为空）'}</pre>
      <h3>变量声明</h3>
      {template.variables.length ? <ul className="prompt-variables">
        {template.variables.map(variable => <li key={variable.name}><code>{variable.name}</code> · {variable.kind} · {variable.required ? '必填' : '可选'}{variable.default != null && ` · 默认 ${JSON.stringify(variable.default)}`}</li>)}
      </ul> : <p className="settings-help">无变量声明。</p>}
      <SettingsNotice notice={action.notice}/>
      <div className="form-actions settings-actions">
        <button className="button secondary" type="button" disabled={action.busy} onClick={() => onCopy(template)}>复制为新版本</button>
        <button className="button secondary" type="button" disabled={action.busy} onClick={() => void toggle()}>{template.enabled ? '停用版本' : '启用版本'}</button>
      </div>
    </section>
    <PromptPreview template={template}/>
  </>;
}

const loadPreviewSessions = () => api.sessions();

function PromptPreview({ template }: { template: PromptTemplate }) {
  const sessions = useSettingsResource(loadPreviewSessions);
  const action = useSettingsAction();
  const [sessionId, setSession] = useState('');
  const [values, setValues] = useState<PromptValues>({});
  const [rendered, setRendered] = useState<string>();
  const preview = () => action.run(async () => {
    setRendered(undefined);
    const result = await costApi.previewTemplate({ name: template.name, version: template.version, sessionId: sessionId || undefined, vars: collectPromptValues(template.variables, values) });
    setRendered(result.rendered);
    return '预览已生成';
  });
  const invalidate = () => { action.clear(); setRendered(undefined); };
  return <details className="page-card prompt-preview">
    <summary>渲染预览</summary>
    <form className="settings-form" onSubmit={event => { event.preventDefault(); void preview(); }}>
      <p className="settings-help">预览只渲染此版本，不修改模板，并由服务端填充系统变量。选填会话用于提供会话 ID 和人设名。</p>
      {sessions.error && <SettingsError error={sessions.error} retry={sessions.retry}/>}
      <fieldset className="settings-fields" disabled={action.busy}>
        <label className="field">预览会话<select value={sessionId} onChange={event => { setSession(event.target.value); invalidate(); }}>
          <option value="">无会话（使用示例系统值）</option>{sessions.data?.map(session => <option key={session.id} value={session.id}>{session.title || session.id}</option>)}
        </select></label>
        <PromptValueFields variables={template.variables} values={values} onChange={next => { setValues(next); invalidate(); }}/>
        <button className="button primary">{action.busy ? '正在渲染…' : '生成预览'}</button>
      </fieldset>
      <SettingsNotice notice={action.notice}/>
      {rendered !== undefined && <pre className="settings-json prompt-text" aria-label="渲染预览结果" tabIndex={0}>{rendered || '（渲染结果为空）'}</pre>}
    </form>
  </details>;
}

export function PromptCompare({ name, versions }: { name: string; versions: PromptTemplateMeta[] }) {
  const [from, setFrom] = useState(versions[1]?.version ?? 0);
  const [to, setTo] = useState(versions[0]?.version ?? 0);
  const [diff, setDiff] = useState<PromptDiff>();
  const action = useSettingsAction();
  const compare = () => action.run(async () => {
    setDiff(undefined);
    setDiff(await costApi.diff(name, from, to));
    return '版本对比已更新';
  });
  const invalidate = () => { action.clear(); setDiff(undefined); };
  return <section className="page-card settings-form">
    <h2>版本对比</h2>
    {versions.length < 2 ? <p className="panel-empty">至少创建两个版本后可查看差异。</p> : <>
      <form className="settings-fields" onSubmit={event => { event.preventDefault(); void compare(); }}>
        <fieldset className="settings-fields" disabled={action.busy}>
          <div className="settings-columns">
            <label className="field">旧版本（左）<select value={from} onChange={event => { setFrom(Number(event.target.value)); invalidate(); }}>
              <option disabled value={0}>选择旧版本</option>{versions.map(version => <option key={version.version} value={version.version}>v{version.version}</option>)}
            </select></label>
            <label className="field">新版本（右）<select value={to} onChange={event => { setTo(Number(event.target.value)); invalidate(); }}>
              <option disabled value={0}>选择新版本</option>{versions.map(version => <option key={version.version} value={version.version}>v{version.version}</option>)}
            </select></label>
          </div>
          <button className="button primary" disabled={!from || !to || from === to}>{action.busy ? '正在对比…' : '对比版本'}</button>
        </fieldset>
      </form>
      <SettingsNotice notice={action.notice}/>
      {diff && <PromptDiffView diff={diff} from={from} to={to}/>}
    </>}
  </section>;
}

type DiffLine = PromptDiff['hunks'][number]['lines'][number];

function pairedLines(lines: DiffLine[]) {
  const rows: Array<[DiffLine | undefined, DiffLine | undefined]> = [];
  let removed: DiffLine[] = [];
  let added: DiffLine[] = [];
  function flush() {
    for (let index = 0; index < Math.max(removed.length, added.length); index++) rows.push([removed[index], added[index]]);
    removed = []; added = [];
  }
  for (const line of lines) {
    if (line.kind === 'removed') removed.push(line);
    else if (line.kind === 'added') added.push(line);
    else { flush(); rows.push([line, line]); }
  }
  flush();
  return rows;
}

function DiffCell({ line }: { line?: DiffLine }) {
  const marker = line?.kind === 'added' ? '+ ' : line?.kind === 'removed' ? '− ' : '  ';
  return <td className={`prompt-diff-line${line ? ` prompt-diff-${line.kind}` : ''}`}>{line ? marker + line.text.replace(/\r?\n$/, '') : null}</td>;
}

function PromptDiffView({ diff, from, to }: { diff: PromptDiff; from: number; to: number }) {
  return <>
    {diff.hunks.length ? <div className="prompt-diff" tabIndex={0} aria-label="正文差异，可滚动">
      <table aria-label="正文行级差异">
        <thead><tr><th scope="col">旧版 v{from}</th><th scope="col">新版 v{to}</th></tr></thead>
        {diff.hunks.map((hunk, hunkIndex) => <tbody key={hunkIndex}>
          <tr><th className="prompt-diff-header" scope="rowgroup" colSpan={2}>{hunk.header}</th></tr>
          {pairedLines(hunk.lines).map(([left, right], rowIndex) => <tr key={rowIndex}><DiffCell line={left}/><DiffCell line={right}/></tr>)}
        </tbody>)}
      </table>
    </div> : <p className="settings-help">正文无差异。</p>}
    <h3>变量变更</h3>
    <dl className="settings-meta">
      <dt>新增</dt><dd>{diff.variablesAdded.join('、') || '无'}</dd>
      <dt>移除</dt><dd>{diff.variablesRemoved.join('、') || '无'}</dd>
      <dt>修改</dt><dd>{diff.variablesChanged.join('、') || '无'}</dd>
    </dl>
  </>;
}
