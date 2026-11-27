import { FileText, Plus, RefreshCw } from 'lucide-react';
import { useState } from 'react';
import { costApi } from '../../lib/costApi';
import type { PromptReleaseView, PromptTemplate, TemplateList } from '../../lib/types.cost';
import { SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsResource } from '../settings/common';
import { PromptBindingForm } from './PromptBindingForm';
import { PromptCreateForm } from './PromptForms';
import { PromptCompare, PromptVersion } from './PromptInspect';
import { PromptRelease } from './PromptRelease';
import './PromptSettings.css';

async function loadCatalog(): Promise<TemplateList> {
  const limit = 200;
  const versions = new Map<string, TemplateList['versions'][number]>();
  const releases = new Map<string, PromptReleaseView>();
  for (let offset = 0; ; offset += limit) {
    const page = await costApi.templates(undefined, { limit, offset });
    for (const version of page.versions) versions.set(`${version.name}:${version.version}`, version);
    for (const release of page.releases) releases.set(release.name, release);
    if (page.versions.length < limit) return { versions: [...versions.values()], releases: [...releases.values()] };
  }
}

export function PromptSettings() {
  const resource = useSettingsResource(loadCatalog);
  const [selectedName, setName] = useState('');
  const [selectedVersion, setVersion] = useState(0);
  const [editor, setEditor] = useState<{ source?: PromptTemplate }>();
  const [notice, setNotice] = useState<{ text: string; error: boolean }>();
  const [refreshing, setRefreshing] = useState(false);
  const [refreshCount, setRefreshCount] = useState(0);

  if (resource.error) return <SettingsError error={resource.error} retry={resource.retry}/>;
  if (!resource.data) return <SettingsLoading label="正在加载 Prompt 模板"/>;
  const data = resource.data;
  const names = [...new Set(data.versions.map(version => version.name))].sort((a, b) => a.localeCompare(b));
  const name = names.includes(selectedName) ? selectedName : names[0] ?? '';
  const versions = data.versions.filter(version => version.name === name).sort((a, b) => b.version - a.version);
  const version = versions.find(item => item.version === selectedVersion)?.version ?? versions[0]?.version;
  const release = data.releases.find(item => item.name === name);
  const select = (item: string) => { setName(item); setVersion(0); setEditor(undefined); setNotice(undefined); };
  const upsert = ({ content: _content, ...meta }: PromptTemplate) => resource.setData(current => current && ({ ...current, versions: [meta, ...current.versions.filter(item => item.name !== meta.name || item.version !== meta.version)] }));
  const reload = async () => {
    if (refreshing) return;
    setRefreshing(true); setNotice(undefined);
    try {
      resource.setData(await loadCatalog());
      setRefreshCount(current => current + 1);
      setNotice({ text: '版本与发布状态已刷新', error: false });
    } catch (error) { setNotice({ text: errorMessage(error), error: true }); }
    finally { setRefreshing(false); }
  };
  return <div className="settings-stack prompt-settings" aria-busy={refreshing}>
    <section className="page-card settings-form">
      <header className="settings-panel-header settings-panel-wrap"><h2>Prompt 模板</h2>
        <div className="settings-toolbar">
          <button className="button secondary" type="button" disabled={refreshing} onClick={() => void reload()}><RefreshCw size={15}/> {refreshing ? '正在刷新…' : '刷新'}</button>
          <button className="button primary" type="button" aria-pressed={!!editor && !editor.source} onClick={() => { setEditor({}); setNotice(undefined); }}><Plus size={15}/> 新建模板</button>
        </div>
      </header>
      <p className="settings-help">以不可变版本维护系统提示，先启用版本，再选择固定绑定或发布到会话与人设。</p>
      <SettingsNotice notice={notice}/>
    </section>
    <div className="settings-grid">
      <nav className="page-card provider-list" aria-label="Prompt 模板列表"><h2>模板列表</h2>
        {names.length ? names.map(item => <button key={item} type="button" className={!editor && item === name ? 'selected' : ''} aria-pressed={!editor && item === name} onClick={() => select(item)}>
          <FileText size={15}/><strong>{item}</strong>
        </button>) : <p className="panel-empty">尚无模板。新建模板后可启用、发布并绑定。</p>}
      </nav>
      <div className="settings-stack prompt-detail">
        {editor ? <PromptCreateForm key={editor.source ? `${editor.source.name}:${editor.source.version}` : 'new'} source={editor.source} onCancel={() => setEditor(undefined)} onCreated={template => {
          upsert(template); setName(template.name); setVersion(template.version); setEditor(undefined);
          setNotice({ text: `模板 ${template.name} v${template.version} 已创建，尚未启用。`, error: false });
        }}/>
          : name && version ? <>
            <section className="page-card settings-form"><label className="field">查看版本<select value={version} onChange={event => setVersion(Number(event.target.value))}>
              {versions.map(item => <option key={item.version} value={item.version}>v{item.version} · {item.enabled ? '已启用' : '未启用'}</option>)}
            </select></label></section>
            <PromptVersion key={`detail:${name}:${version}:${refreshCount}`} name={name} version={version} onUpdated={upsert} onCopy={source => setEditor({ source })}/>
            <PromptCompare key={`diff:${name}:${versions.length < 2}`} name={name} versions={versions}/>
            <PromptRelease key={`release:${name}:${release?.revision ?? 0}:${refreshCount}`} name={name} versions={versions} current={release} onReload={() => void reload()} onSaved={saved => {
              resource.setData(current => current && ({ ...current, releases: [...current.releases.filter(item => item.name !== saved.name), saved] }));
              setNotice({ text: `模板 ${saved.name} 的发布配置已更新（修订 ${saved.revision}）。`, error: false });
            }}/>
          </> : null}
      </div>
    </div>
    <PromptBindingForm catalog={data} selectedName={name}/>
  </div>;
}
