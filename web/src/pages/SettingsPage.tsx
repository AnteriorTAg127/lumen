import { FileText, Info, Plug, Puzzle, Server, Settings, SlidersHorizontal, UserRound } from 'lucide-react';
import { useId, useState } from 'react';
import { PromptSettings } from '../components/cost/PromptSettings';
import { CapabilityModels } from '../components/settings/CapabilityModels';
import { NetworkPanel } from '../components/settings/NetworkPanel';
import { GeneralSettings } from '../components/settings/GeneralSettings';
import { McpSettings } from '../components/settings/McpSettings';
import { PersonasSettings } from '../components/settings/PersonasSettings';
import { PluginsSettings } from '../components/settings/PluginsSettings';
import { PresetsPanel } from '../components/settings/PresetsPanel';
import { ProvidersSettings } from '../components/settings/ProvidersSettings';
import { SettingsError, useSettingsResource } from '../components/settings/common';
import { api } from '../lib/api';
import { number } from '../lib/format';
import type { AppSettings } from '../lib/types';
import type { ThemeMode } from '../store/useTheme';
import '../components/settings/settings.css';

const sections = [
  { id: 'providers', label: '提供商', icon: Server }, { id: 'personas', label: '人设', icon: UserRound },
  { id: 'presets', label: '会话预设', icon: SlidersHorizontal },
  { id: 'general', label: '通用', icon: Settings }, { id: 'plugins', label: '插件', icon: Puzzle },
  { id: 'mcp', label: 'MCP 服务', icon: Plug }, { id: 'prompts', label: 'Prompt 模板', icon: FileText }, { id: 'about', label: '关于', icon: Info },
] as const;

type SectionId = (typeof sections)[number]['id'];
/** `?tab=presets` 深链：聊天页空态里那个「去设置 → 会话预设」的链接靠它落到正确的 Tab。 */
const sectionFromUrl = (): SectionId => {
  const wanted = new URLSearchParams(window.location.search).get('tab');
  return sections.find(item => item.id === wanted)?.id ?? 'providers';
};

type SettingsPageProps = {
  theme: ThemeMode; onTheme: (value: ThemeMode) => void; settings?: AppSettings;
  onSettingsChange?: (value: AppSettings) => void; onConfigurationChange?: () => void; onAuthChange?: () => void;
};

export function SettingsPage({ theme, onTheme, onSettingsChange, onConfigurationChange, onAuthChange }: SettingsPageProps) {
  const [section, setSection] = useState<SectionId>(sectionFromUrl);
  const tabId = useId();
  return <div className="section-page settings-page"><div className="page-inner">
    <header className="page-intro"><div><span className="hero-kicker"><Settings size={13}/> 工作区</span><h1>工作台设置</h1><p>管理模型、人设、Prompt 模板和本地工作区偏好。</p></div></header>
    <div className="settings-tabs" role="tablist" aria-label="设置导航">{sections.map(({ id, label, icon: Icon }, index) => <button key={id} id={`${tabId}-${id}`} type="button" role="tab" aria-controls={`${tabId}-${id}-panel`} aria-selected={section === id} tabIndex={section === id ? 0 : -1} className={section === id ? 'selected' : ''} onClick={() => setSection(id)} onKeyDown={event => {
      const next = event.key === 'ArrowRight' ? (index + 1) % sections.length : event.key === 'ArrowLeft' ? (index + sections.length - 1) % sections.length : event.key === 'Home' ? 0 : event.key === 'End' ? sections.length - 1 : -1;
      if (next < 0) return;
      event.preventDefault();
      setSection(sections[next].id);
      document.getElementById(`${tabId}-${sections[next].id}`)?.focus();
    }}><Icon size={15} aria-hidden="true"/>{label}</button>)}</div>
    {sections.map(({ id }) => <div key={id} id={`${tabId}-${id}-panel`} role="tabpanel" aria-labelledby={`${tabId}-${id}`} hidden={section !== id}>
      {section === id && (id === 'providers' ? <ProvidersSettings onChange={onConfigurationChange}/>
        : id === 'personas' ? <PersonasSettings onChange={onConfigurationChange} onSettingsChange={onSettingsChange}/>
        : id === 'presets' ? <PresetsPanel onChange={onConfigurationChange}/>
        : id === 'general' ? <><GeneralSettings theme={theme} onTheme={onTheme} onSettingsChange={onSettingsChange} onConfigurationChange={onConfigurationChange} onAuthChange={onAuthChange}/><CapabilityModels/><NetworkPanel/></>
        : id === 'plugins' ? <PluginsSettings onChange={onConfigurationChange}/>
        : id === 'mcp' ? <McpSettings onChange={onConfigurationChange}/>
        : id === 'prompts' ? <PromptSettings/> : <About/>)}
    </div>)}
  </div></div>;
}

function About() {
  const { data, error, retry } = useSettingsResource(api.meta);
  return <div className="settings-stack"><section className="page-card settings-form">
    <span className="feature-icon violet"><Info size={18}/></span><h2>Lumen</h2><p className="muted">本地优先的 AI 对话与工作服务。</p>
    {data ? <><code>服务端 {data.version}</code><dl className="settings-meta">
      <dt>会话</dt><dd>{number(data.counts.sessions)}</dd><dt>记忆</dt><dd>{number(data.counts.memories)}</dd>
      <dt>提供商</dt><dd>{number(data.counts.providers)}</dd><dt>插件</dt><dd>{number(data.counts.plugins)}</dd>
      <dt>可用工具</dt><dd>{number(data.toolCount)}</dd><dt>上下文管理</dt><dd>{data.features.contextManagement ? '支持' : '未启用'}</dd>
      <dt>WASM 插件</dt><dd>{data.features.wasmPlugins ? '支持' : '未启用'}</dd>
    </dl></> : !error && <div className="skeleton" aria-label="正在读取工作台信息"/>}
  </section>{error && <SettingsError error={error} retry={retry}/>}</div>;
}
