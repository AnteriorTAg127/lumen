import { Info, Plug, Puzzle, Server, Settings, UserRound } from 'lucide-react';
import { useState } from 'react';
import { GeneralSettings } from '../components/settings/GeneralSettings';
import { McpSettings } from '../components/settings/McpSettings';
import { PersonasSettings } from '../components/settings/PersonasSettings';
import { PluginsSettings } from '../components/settings/PluginsSettings';
import { ProvidersSettings } from '../components/settings/ProvidersSettings';
import { SettingsError, useSettingsResource } from '../components/settings/common';
import { api } from '../lib/api';
import { number } from '../lib/format';
import type { AppSettings } from '../lib/types';
import type { ThemeMode } from '../store/useTheme';
import '../components/settings/settings.css';

const sections = [
  { id: 'providers', label: '提供商', icon: Server }, { id: 'personas', label: '人设', icon: UserRound },
  { id: 'general', label: '通用', icon: Settings }, { id: 'plugins', label: '插件', icon: Puzzle },
  { id: 'mcp', label: 'MCP 服务', icon: Plug }, { id: 'about', label: '关于', icon: Info },
] as const;

type SettingsPageProps = {
  theme: ThemeMode; onTheme: (value: ThemeMode) => void; settings?: AppSettings;
  onSettingsChange?: (value: AppSettings) => void; onConfigurationChange?: () => void; onAuthChange?: () => void;
};

export function SettingsPage({ theme, onTheme, onSettingsChange, onConfigurationChange, onAuthChange }: SettingsPageProps) {
  const [section, setSection] = useState<(typeof sections)[number]['id']>('providers');
  return <div className="section-page settings-page"><div className="page-inner">
    <header className="page-intro"><div><span className="hero-kicker"><Settings size={13}/> 工作区</span><h1>工作台设置</h1><p>管理模型、人设和本地工作区偏好。</p></div></header>
    <nav className="settings-tabs" aria-label="设置导航">{sections.map(({ id, label, icon: Icon }) => <button key={id} type="button" className={section === id ? 'selected' : ''} aria-pressed={section === id} onClick={() => setSection(id)}><Icon size={15}/>{label}</button>)}</nav>
    {section === 'providers' && <ProvidersSettings onChange={onConfigurationChange}/>}
    {section === 'personas' && <PersonasSettings onChange={onConfigurationChange} onSettingsChange={onSettingsChange}/>}
    {section === 'general' && <GeneralSettings theme={theme} onTheme={onTheme} onSettingsChange={onSettingsChange} onConfigurationChange={onConfigurationChange} onAuthChange={onAuthChange}/>}
    {section === 'plugins' && <PluginsSettings onChange={onConfigurationChange}/>}
    {section === 'mcp' && <McpSettings onChange={onConfigurationChange}/>}
    {section === 'about' && <About/>}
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
