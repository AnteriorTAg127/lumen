import { KeyRound } from 'lucide-react';
import { useState } from 'react';
import { api } from '../../lib/api';
import type { AppSettings, ModelRow, Persona } from '../../lib/types';
import { themeLabels, themeModes, type ThemeMode } from '../../store/useTheme';
import { SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsAction, useSettingsResource } from './common';

const load = async () => {
  const [settings, models, personas] = await Promise.all([api.settings(), api.models(), api.personas()]);
  return { settings, models, personas };
};
const tokenKey = 'lumen_token';
const readToken = () => { try { return localStorage.getItem(tokenKey) ?? ''; } catch { return ''; } };
const toggles = [
  ['memoryEnabled', '启用记忆'], ['memoryAutoExtract', '自动提取记忆'], ['timeAwareness', '时间感知'],
  ['showReasoning', '显示思考内容'], ['telemetry', '允许遥测'],
] as const;

type Callbacks = { theme: ThemeMode; onTheme: (value: ThemeMode) => void; onSettingsChange?: (value: AppSettings) => void; onConfigurationChange?: () => void; onAuthChange?: () => void };

export function GeneralSettings({ onAuthChange, ...callbacks }: Callbacks) {
  const { data, setData, error, retry } = useSettingsResource(load);
  const [credentialVersion, setCredentialVersion] = useState(0);
  return <div className="settings-stack">
    {error ? <SettingsError error={error} retry={retry}/> : data ? <GeneralForm key={credentialVersion} initial={data.settings} models={data.models} personas={data.personas} {...callbacks}
      onSettingsChange={value => { setData(current => current && ({ ...current, settings: value })); callbacks.onSettingsChange?.(value); }}/>
      : <SettingsLoading label="正在加载工作台偏好"/>}
    <LocalAccess onChange={() => { setCredentialVersion(version => version + 1); setData(undefined); retry(); onAuthChange?.(); }}/>
  </div>;
}

function GeneralForm({ initial, models, personas, theme, onTheme, onSettingsChange, onConfigurationChange }: Callbacks & { initial: AppSettings; models: ModelRow[]; personas: Persona[] }) {
  const [baseline, setBaseline] = useState(initial);
  const [draft, setDraft] = useState(initial);
  const [chosenTheme, setChosenTheme] = useState<ThemeMode>();
  const action = useSettingsAction();
  const edit = (value: Partial<AppSettings>) => setDraft(prev => ({ ...prev, ...value }));
  const providerChoices = new Map(models.map(row => [row.providerId, { name: row.providerName, enabled: row.enabled }]));
  const modelChoices = new Map(models.filter(row => !draft.defaultProviderId || row.providerId === draft.defaultProviderId).map(row => [row.spec.id, row]));
  const save = () => action.run(async () => {
    const timezone = draft.timezone.trim();
    if (!timezone) throw Error('请输入时区');
    try { new Intl.DateTimeFormat('zh-CN', { timeZone: timezone }); } catch { throw Error('请输入有效的 IANA 时区，例如 Asia/Shanghai'); }
    if (!Number.isInteger(draft.compactKeepRecent) || !Number.isInteger(draft.maxTurnSteps)) throw Error('请填写有效的保留条数与回合步数');
    const next = { ...draft, timezone, theme: chosenTheme ?? baseline.theme, language: draft.language.trim(), workspaceRoot: draft.workspaceRoot?.trim() || null };
    const patch = Object.fromEntries(Object.entries(next).filter(([key, value]) => baseline[key as keyof AppSettings] !== value)) as Partial<AppSettings>;
    if (typeof patch.defaultPersonaId === 'string') {
      const marked = await api.setDefaultPersona(patch.defaultPersonaId);
      patch.defaultPersonaId = marked.defaultPersonaId;
      onConfigurationChange?.();
    }
    let saved: AppSettings;
    try { saved = Object.keys(patch).length ? await api.updateSettings(patch) : baseline; }
    catch (error) {
      if (typeof patch.defaultPersonaId === 'string') throw Error(`人设表已更新，工作台设置尚未保存：${errorMessage(error)}。请重试保存。`);
      throw error;
    }
    setBaseline(saved); setDraft(saved); setChosenTheme(undefined);
    onSettingsChange?.(saved);
    if (chosenTheme) onTheme(chosenTheme);
    return '通用设置已保存';
  });
  return <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); void save(); }}>
    <h2>通用偏好</h2>
    <fieldset className="settings-fields" disabled={action.busy}>
      <h3>工作台默认项</h3>
      <div className="settings-columns">
        <label className="field">默认提供商<select value={draft.defaultProviderId ?? ''} onChange={event => { const id = event.target.value; edit({ defaultProviderId: id || null, defaultModelId: models.some(row => (!id || row.providerId === id) && row.spec.id === draft.defaultModelId) ? draft.defaultModelId : null }); }}>
          <option value="">自动选择</option>{draft.defaultProviderId && !providerChoices.has(draft.defaultProviderId) && <option value={draft.defaultProviderId}>{draft.defaultProviderId}（当前配置）</option>}
          {[...providerChoices].map(([id, info]) => <option key={id} value={id}>{info.name}{!info.enabled ? '（已停用）' : ''}</option>)}
        </select></label>
        <label className="field">默认模型<select value={draft.defaultModelId ?? ''} onChange={event => edit({ defaultModelId: event.target.value || null })}>
          <option value="">自动选择</option>{draft.defaultModelId && !modelChoices.has(draft.defaultModelId) && <option value={draft.defaultModelId}>{draft.defaultModelId}（当前配置）</option>}
          {[...modelChoices].map(([id, row]) => <option key={id} value={id}>{row.spec.displayName}{!row.enabled ? '（已停用）' : ''}</option>)}
        </select></label>
        <label className="field">默认人设<select value={draft.defaultPersonaId ?? ''} onChange={event => edit({ defaultPersonaId: event.target.value || null })}>
          <option value="">不指定</option>{draft.defaultPersonaId && !personas.some(persona => persona.id === draft.defaultPersonaId) && <option value={draft.defaultPersonaId}>{draft.defaultPersonaId}（当前配置）</option>}
          {personas.map(persona => <option key={persona.id} value={persona.id}>{persona.name}</option>)}
        </select></label>
        <label className="field">工作区根目录<input value={draft.workspaceRoot ?? ''} onChange={event => edit({ workspaceRoot: event.target.value || null })} placeholder="留空使用服务端启动目录"/></label>
      </div>
      <h3>上下文与回合</h3>
      <label className="field settings-range">自动折叠阈值 <output>{Math.round(draft.autoCompactThreshold * 100)}%</output><input type="range" min="0.5" max="0.9" step="0.01" value={draft.autoCompactThreshold} onChange={event => edit({ autoCompactThreshold: event.target.valueAsNumber })}/></label>
      <div className="settings-columns">
        <label className="field">保留最近消息<input type="number" required min="0" max="4294967295" value={Number.isNaN(draft.compactKeepRecent) ? '' : draft.compactKeepRecent} onChange={event => edit({ compactKeepRecent: event.target.valueAsNumber })}/></label>
        <label className="field">单回合最大步数<input type="number" required min="1" max="4294967295" value={Number.isNaN(draft.maxTurnSteps) ? '' : draft.maxTurnSteps} onChange={event => edit({ maxTurnSteps: event.target.valueAsNumber })}/></label>
      </div>
      <h3>记忆节奏</h3>
      <p className="settings-hint">自动抽取不再每轮触发：攒够若干轮用户消息、或空闲超过 5 分钟时才让模型整理一次，省下来的 token 就是省下来的钱。</p>
      <div className="settings-columns">
        <label className="field">每几轮抽取一次<input type="number" required min="1" max="20" value={Number.isNaN(draft.memoryExtractEvery) ? '' : draft.memoryExtractEvery} onChange={event => edit({ memoryExtractEvery: event.target.valueAsNumber })}/></label>
        <label className="field">最低重要度<output>{draft.memoryMinImportance.toFixed(2)}</output><input type="range" min="0" max="0.9" step="0.05" value={draft.memoryMinImportance} onChange={event => edit({ memoryMinImportance: event.target.valueAsNumber })}/></label>
      </div>
      <div className="settings-toggles">{toggles.map(([key, text]) => <label key={key} className="toggle-field"><input type="checkbox" checked={draft[key]} onChange={event => edit({ [key]: event.target.checked })}/> {text}</label>)}</div>
      <h3>外观与区域</h3>
      <div className="settings-columns">
        <label className="field">时区<input required value={draft.timezone} onChange={event => edit({ timezone: event.target.value })} placeholder="Asia/Shanghai"/></label>
        <label className="field">主题<select aria-label="主题" value={chosenTheme ?? theme} onChange={event => setChosenTheme(event.target.value as ThemeMode)}>{themeModes.map(mode => <option key={mode} value={mode}>{themeLabels[mode]}</option>)}</select><small className="settings-help">跟随系统会随设备外观实时切换。</small></label>
        <label className="field">语言设置<input required value={draft.language} onChange={event => edit({ language: event.target.value })} placeholder="zh-CN"/><small className="settings-help">当前工作台固定显示简体中文。</small></label>
      </div>
    </fieldset>
    <SettingsNotice notice={action.notice}/>
    <div className="form-actions"><button className="button primary" disabled={action.busy}>{action.busy ? '正在保存…' : '保存'}</button></div>
  </form>;
}

function LocalAccess({ onChange }: { onChange: () => void }) {
  const [hasToken, setHasToken] = useState(() => !!readToken());
  const [token, setToken] = useState('');
  const action = useSettingsAction();
  const store = (value: string) => action.run(async () => {
    if (/\s/.test(value)) throw Error('访问令牌不能含空白字符');
    try { if (value) localStorage.setItem(tokenKey, value); else localStorage.removeItem(tokenKey); }
    catch { throw Error('浏览器未允许本地存储'); }
    setHasToken(!!value); setToken(''); onChange();
    return value ? '令牌已保存在当前浏览器' : '已清除本地令牌';
  });
  return <form className="page-card settings-form" onSubmit={event => { event.preventDefault(); if (token.trim()) void store(token.trim()); }}>
    <header className="settings-panel-header"><h2>本地访问</h2><KeyRound size={16}/></header>
    <label className="field">服务端访问令牌<input type="password" autoComplete="new-password" value={token} onChange={event => setToken(event.target.value)} placeholder={hasToken ? '已保存，填写以替换' : '仅在服务器要求认证时填写'}/></label>
    <SettingsNotice notice={action.notice}/>
    <div className="form-actions">{hasToken && <button type="button" className="button secondary" disabled={action.busy} onClick={() => void store('')}>清除令牌</button>}<button className="button secondary" disabled={action.busy || !token.trim()}>保存令牌</button></div>
  </form>;
}
