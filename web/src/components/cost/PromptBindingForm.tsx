import { useCallback, useState } from 'react';
import { api } from '../../lib/api';
import { costApi } from '../../lib/costApi';
import type { BindingScope, PromptBinding, PromptReleaseView, PromptTemplateMeta } from '../../lib/types.cost';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, useSettingsAction, useSettingsResource } from '../settings/common';
import { collectPromptValues, PromptValueFields, systemKeys, type PromptValues } from './PromptForms';

const loadTargets = async () => {
  const [sessions, personas] = await Promise.all([api.sessions(), api.personas()]);
  return { sessions, personas };
};

type Catalog = { versions: PromptTemplateMeta[]; releases: PromptReleaseView[] };

export function PromptBindingForm({ catalog, selectedName }: { catalog: Catalog; selectedName: string }) {
  const targets = useSettingsResource(loadTargets);
  const [scope, setScope] = useState<BindingScope>('sessions');
  const [id, setId] = useState('');
  return <section className="page-card settings-form">
    <h2>绑定模板</h2>
    <p className="settings-help">每个目标只能设置一个模板绑定。会话绑定优先于会话的纯文本覆盖和人设提示。</p>
    {targets.error ? <SettingsError error={targets.error} retry={targets.retry}/> : !targets.data ? <SettingsLoading label="正在加载会话和人设"/> : <>
      <div className="settings-columns">
        <label className="field">绑定范围<select value={scope} onChange={event => { setScope(event.target.value as BindingScope); setId(''); }}>
          <option value="sessions">会话</option><option value="personas">人设</option>
        </select></label>
        <label className="field">{scope === 'sessions' ? '会话' : '人设'}<select value={id} onChange={event => setId(event.target.value)}>
          <option value="">选择绑定目标</option>
          {scope === 'sessions' ? targets.data.sessions.map(session => <option key={session.id} value={session.id}>{session.title || session.id}{session.status === 'archived' ? '（已归档）' : ''}</option>)
            : targets.data.personas.map(persona => <option key={persona.id} value={persona.id}>{persona.name}</option>)}
        </select></label>
      </div>
      {id && <PromptTargetBinding key={`${scope}:${id}`} catalog={catalog} selectedName={selectedName} scope={scope} id={id}/>}
    </>}
  </section>;
}

function PromptTargetBinding({ scope, id, catalog, selectedName }: { scope: BindingScope; id: string; catalog: Catalog; selectedName: string }) {
  const load = useCallback(async (): Promise<PromptBinding | null> => (await costApi.bindings(scope, id)).at(0) ?? null, [scope, id]);
  const binding = useSettingsResource(load);
  if (binding.error) return <SettingsError error={binding.error} retry={binding.retry}/>;
  if (binding.data === undefined) return <SettingsLoading label="正在读取模板绑定"/>;
  return <PromptBindingEditor scope={scope} id={id} catalog={catalog} selectedName={selectedName} initial={binding.data} onSaved={binding.setData}/>;
}

function inputValues(binding: PromptBinding | null): PromptValues {
  return Object.fromEntries(Object.entries(binding?.vars ?? {}).filter(([, value]) => ['string', 'number', 'boolean'].includes(typeof value)).map(([name, value]) => [name, String(value)]));
}

function PromptBindingEditor({ scope, id, catalog, selectedName, initial, onSaved }: {
  scope: BindingScope; id: string; catalog: Catalog; selectedName: string; initial: PromptBinding | null; onSaved: (value: PromptBinding | null) => void;
}) {
  const names = [...new Set(catalog.versions.filter(version => version.enabled).map(version => version.name))].sort();
  const [name, setName] = useState(initial?.templateName ?? (names.includes(selectedName) ? selectedName : ''));
  const [version, setVersion] = useState(initial?.version ?? 0);
  const [values, setValues] = useState<PromptValues>(() => inputValues(initial));
  const [confirm, setConfirm] = useState(false);
  const action = useSettingsAction();
  const removal = useSettingsAction();
  const pinnedChoices = catalog.versions.filter(item => item.name === name && item.enabled);
  const release = catalog.releases.find(item => item.name === name && item.stableVersion > 0);
  const stable = pinnedChoices.find(item => item.version === (version || release?.stableVersion));
  const canary = version || !release?.canaryVersion ? undefined : pinnedChoices.find(item => item.version === release.canaryVersion);
  const schema = stable?.variables.filter(variable => !systemKeys.has(variable.name)) ?? [];
  const otherSchema = canary?.variables.filter(variable => !systemKeys.has(variable.name));
  const matching = (variable: typeof schema[number], other: typeof schema) => other.find(item => item.name === variable.name && item.kind === variable.kind);
  const incompatible = otherSchema && (schema.some(variable => variable.required && !matching(variable, otherSchema)) || otherSchema.some(variable => variable.required && !matching(variable, schema)));
  const variables = otherSchema ? schema.flatMap(variable => {
    const counterpart = matching(variable, otherSchema);
    return counterpart ? [{ ...variable, required: variable.required || counterpart.required, default: variable.default === counterpart.default ? variable.default : null }] : [];
  }) : schema;
  const selectVersion = (next: number) => { setVersion(next); setValues(initial?.templateName === name && (initial.version ?? 0) === next ? inputValues(initial) : {}); action.clear(); removal.clear(); };
  const save = () => action.run(async () => {
    if (!stable) throw Error('请选择已启用的固定版本或已有的发布配置。');
    if (incompatible) throw Error('发布版本的必填变量不兼容，请选择固定版本。');
    const vars = collectPromptValues(variables, values);
    onSaved(await costApi.bind(scope, id, { templateName: name, version: version || undefined, vars }));
    return '模板绑定已保存';
  });
  return <>
    <p className="settings-help">{initial ? `现有绑定：${initial.templateName} · ${initial.version ? `固定 v${initial.version}` : '跟随发布'}` : '该目标尚无直接模板绑定。'}</p>
    {!names.length && <p className="panel-empty">请先启用一个模板版本。</p>}
    <form className="settings-fields" onSubmit={event => { event.preventDefault(); void save(); }}>
      <fieldset className="settings-fields" disabled={action.busy || removal.busy}>
        <div className="settings-columns">
          <label className="field">绑定模板<select value={name} onChange={event => {
            const next = event.target.value;
            const initialVersion = next === initial?.templateName ? initial.version ?? 0 : 0;
            setName(next); setVersion(initialVersion); setValues(next === initial?.templateName ? inputValues(initial) : {}); action.clear(); removal.clear();
          }}><option value="">选择模板</option>{names.map(templateName => <option key={templateName} value={templateName}>{templateName}</option>)}</select></label>
          <label className="field">绑定版本<select value={version} disabled={!name} onChange={event => selectVersion(Number(event.target.value))}>
            <option value={0} disabled={!release}>{release ? '跟随发布（含灰度）' : '选择固定版本（未发布）'}</option>
            {pinnedChoices.map(item => <option key={item.version} value={item.version}>固定 v{item.version}</option>)}
          </select></label>
        </div>
        {incompatible ? <p className="settings-help">稳定版与灰度版的必填变量不兼容。可选择固定版本。</p> : <PromptValueFields variables={variables} values={values} onChange={setValues}/>}
        <div className="form-actions settings-actions">
          {initial && <button type="button" className="button secondary settings-danger" onClick={() => { removal.clear(); setConfirm(true); }}>解除绑定</button>}
          <button className="button primary" disabled={!stable || !!incompatible}>{action.busy ? '正在保存…' : '保存绑定'}</button>
        </div>
      </fieldset>
    </form>
    <SettingsNotice notice={action.notice}/>
    {!confirm && <SettingsNotice notice={removal.notice}/>}
    {confirm && <DeleteConfirmation title="解除模板绑定" description="解除后，会话将按原有优先级使用其它提示配置。模板版本本身不受影响。" action={removal} onClose={() => setConfirm(false)} onConfirm={async () => {
      await costApi.unbind(scope, id);
      onSaved(null); setValues({}); action.clear();
      return '模板绑定已解除';
    }}/>}
  </>;
}
