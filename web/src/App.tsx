import { ChevronDown, Folder, Menu, Monitor, Moon, PanelLeft, ShieldAlert, Sun, X } from 'lucide-react';
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import { DiffTitle, FileDiffView } from './components/FileDiffView';
import { Modal } from './components/Modal';
import { Sidebar, urlFor, type Page, type SessionAction } from './components/Sidebar';
import { api, ApiError } from './lib/api';
import type { PaletteActionId } from './components/CommandPalette';
import { insertDraft } from './lib/composer';
import { demoRequested } from './lib/mock-data';
import { useShortcuts } from './lib/shortcuts';
import type { AppSettings, ApprovalInputDecision, ApprovalRequest, ChatBody, ExportFormat, ModelRow, Persona, Session } from './lib/types';
import { ChatPage, saveDownload } from './pages/ChatPage';

import { errorText, useChat } from './store/useChat';
import { useSessions } from './store/useSessions';
import { adoptServerTheme, themeLabels, themeModes, useTheme, type ThemeMode } from './store/useTheme';
import './pages/chat.css';

const SettingsPage = lazy(() => import('./pages/SettingsPage').then(module => ({ default: module.SettingsPage })));
const CostPage = lazy(() => import('./pages/cost/CostPage').then(module => ({ default: module.CostPage })));
const TracesPage = lazy(() => import('./pages/traces/TracesPage').then(module => ({ default: module.TracesPage })));
const AuditPage = lazy(() => import('./pages/audit/AuditPage').then(module => ({ default: module.AuditPage })));
const ModelsPage = lazy(() => import('./pages/models/ModelsPage').then(module => ({ default: module.ModelsPage })));
const SkillsPage = lazy(() => import('./pages/skills/SkillsPage').then(module => ({ default: module.SkillsPage })));
const SchedulesPage = lazy(() => import('./pages/schedules/SchedulesPage').then(module => ({ default: module.SchedulesPage })));
const PluginsPage = lazy(() => import('./pages/plugins/PluginsPage').then(module => ({ default: module.PluginsPage })));
const LogsPage = lazy(() => import('./pages/plugins/LogsPage').then(module => ({ default: module.LogsPage })));
const StatsPage = lazy(() => import('./pages/StatsPage').then(module => ({ default: module.StatsPage })));
const TeamsPage = lazy(() => import('./pages/teams/TeamsPage').then(module => ({ default: module.TeamsPage })));
const KnowledgePage = lazy(() => import('./pages/knowledge/KnowledgePage').then(module => ({ default: module.KnowledgePage })));
const CollabPage = lazy(() => import('./pages/collab/CollabPage').then(module => ({ default: module.CollabPage })));
const CommandPalette = lazy(() => import('./components/CommandPalette').then(module => ({ default: module.CommandPalette })));
const ShortcutHelp = lazy(() => import('./components/ShortcutHelp').then(module => ({ default: module.ShortcutHelp })));
const getPage = (): Page => /^\/teams\/?$/.test(location.pathname) ? 'teams'
  : /^\/knowledge\/?$/.test(location.pathname) ? 'knowledge'
  : /^\/collab\/?$/.test(location.pathname) ? 'collab'
  : /^\/cost\/?$/.test(location.pathname) ? 'cost'
  : /^\/traces\/?$/.test(location.pathname) ? 'traces'
  : /^\/audit\/?$/.test(location.pathname) ? 'audit'
  : /^\/models\/?$/.test(location.pathname) ? 'models'
  : /^\/skills\/?$/.test(location.pathname) ? 'skills'
  : /^\/schedules\/?$/.test(location.pathname) ? 'schedules'
  : /^\/plugins\/?$/.test(location.pathname) ? 'plugins'
  : /^\/logs\/?$/.test(location.pathname) ? 'logs'
  : /^\/stats\/?$/.test(location.pathname) ? 'stats'
  : /^\/settings\/?$/.test(location.pathname) ? 'settings'
  : 'chat';
const pageTitles: Record<Page, string> = { chat: '工作台', teams: '多智能体编排', knowledge: '知识库', collab: '协作与远程', stats: '用量统计', cost: '成本与可靠性', traces: '回合轨迹', audit: '审批日志', models: '模型与能力', skills: '技能', schedules: '定时任务', plugins: '插件', logs: '插件日志', settings: '工作台设置' };

function ApprovalDialog({ request, session, onResolved }: { request: ApprovalRequest; session?: Session; onResolved: () => void }) {
  const pending = useRef(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const decide = async (decision: ApprovalInputDecision) => {
    if (pending.current) return;
    pending.current = true; setSaving(true); setError('');
    try { await api.decideApproval(request.id, decision); onResolved(); }
    catch (cause) {
      if (cause instanceof ApiError && cause.status === 404) onResolved();
      else setError(errorText(cause));
    } finally { pending.current = false; setSaving(false); }
  };
  const preview = request.preview;
  const remaining = preview ? preview.expiresAt - Date.now() : 0;
  const expiry = remaining <= 0 ? '已过期' : remaining < 60_000 ? '不到 1 分钟后过期' : `${Math.floor(remaining / 60_000)} 分钟后过期`;
  return <Modal title="工具执行审批" explicit className={preview ? 'approval-diff-modal' : undefined} onClose={() => void decide('deny')} onEnter={() => void decide('allow')}>
    <div className="approval-summary"><span className="feature-icon violet"><ShieldAlert size={17}/></span><div><strong><code>{request.tool}</code></strong><small>{session?.title ?? '其它会话'} · 等待确认</small></div></div>
    <p className="muted approval-reason">{request.reason ?? '此工具需要确认后才能执行。'}</p>
    {preview ? <section className="approval-diff" aria-label="写入预览">
      <DiffTitle path={preview.path} added={preview.added} removed={preview.removed} expiry={expiry}/>
      <FileDiffView key={preview.stageId} diff={preview.diff}/>
    </section> : <div className="field">调用参数<pre tabIndex={0}>{JSON.stringify(request.arguments, null, 2)}</pre></div>}
    <p className="approval-scope muted">始终允许仅适用于当前进程中的此会话与工具。</p>
    {error && <p className="error-label" role="alert">{error}</p>}
    <div className="modal-actions"><button type="button" className="button secondary" disabled={saving} onClick={() => void decide('deny')}>拒绝<kbd>Esc</kbd></button><button type="button" className="button secondary" disabled={saving} onClick={() => void decide('always_allow')}>始终允许</button><button type="button" data-focus className="button primary" disabled={saving} onClick={() => void decide('allow')}>批准<kbd>Enter</kbd></button></div>
  </Modal>;
}

type Dialog = { action: 'create' } | { action: 'rename' | 'delete' | 'export'; session: Session };
const themeIcons = { system: Monitor, light: Sun, dark: Moon } as const;
function ThemeControl({ theme, onChange }: { theme: ThemeMode; onChange: (mode: ThemeMode) => void }) {
  const Icon = themeIcons[theme];
  return <label className="theme-control" title={`外观：${themeLabels[theme]}`}>
    <Icon size={16} aria-hidden="true"/><ChevronDown size={12} aria-hidden="true"/>
    <select aria-label="外观主题" value={theme} onChange={event => onChange(event.target.value as ThemeMode)}>
      {themeModes.map(mode => <option key={mode} value={mode}>{themeLabels[mode]}</option>)}
    </select>
  </label>;
}

export default function App() {
  const [authRevision, setAuthRevision] = useState(0);
  const sessions = useSessions(authRevision);
  const chat = useChat(sessions.active?.id, sessions.upsert, authRevision);
  const [page, setPage] = useState<Page>(getPage);
  const [theme, setTheme] = useTheme();
  const [left, setLeft] = useState(() => !window.matchMedia('(max-width: 760px)').matches);
  const [right, setRight] = useState(() => !window.matchMedia('(max-width: 1120px)').matches);
  const [demo, setDemo] = useState(import.meta.env.VITE_MOCK === '1');
  const [notice, setNotice] = useState('');
  const [dialog, setDialog] = useState<Dialog>();
  const [dialogError, setDialogError] = useState('');
  const [name, setName] = useState('');
  const [workspace, setWorkspace] = useState('');
  const [creating, setCreating] = useState(false);
  const [saving, setSaving] = useState(false);
  const [settings, setSettings] = useState<AppSettings>();
  const [personas, setPersonas] = useState<Persona[]>([]);
  const [models, setModels] = useState<ModelRow[]>([]);
  const [configError, setConfigError] = useState('');
  const [configRevision, setConfigRevision] = useState(0);
  const [focus, setFocus] = useState<{ id: string; seq: number }>();
  const [palette, setPalette] = useState(false);
  const [help, setHelp] = useState(false);
  const actionLock = useRef(false);
  const createLock = useRef(false);
  const demoStarted = useRef(false);
  const approval = chat.approvals[0];
  const activeId = sessions.active?.id;
  useEffect(() => {
    if (!demoRequested || demoStarted.current || !activeId || chat.loading || chat.error) return;
    demoStarted.current = true;
    void chat.run(activeId, { text: '帮我写个文件 notes/weekly.md', approvalMode: 'ask' });
  }, [activeId, chat.loading, chat.error, chat.run]);
  const showLeft = useCallback((open: boolean) => { if (open && window.matchMedia('(max-width: 760px)').matches) setRight(false); setLeft(open); }, []);
  const showRight = useCallback((open: boolean) => { if (open && window.matchMedia('(max-width: 760px)').matches) setLeft(false); setRight(open); }, []);
  useEffect(() => {
    const narrow = window.matchMedia('(max-width: 760px)');
    const sync = () => { if (narrow.matches) { setLeft(false); setRight(false); } };
    narrow.addEventListener('change', sync); return () => narrow.removeEventListener('change', sync);
  }, []);
  const configurationChanged = useCallback(() => setConfigRevision(n => n + 1), []);
  const authChanged = useCallback(() => setAuthRevision(n => n + 1), []);
  useEffect(() => { const pop = () => setPage(getPage()); addEventListener('popstate', pop); return () => removeEventListener('popstate', pop); }, []);
  useEffect(() => {
    let current = true;
    void api.mode().then(mode => { if (current) setDemo(mode === 'mock'); }).catch(() => undefined);
    return () => { current = false; };
  }, [authRevision]);
  useEffect(() => {
    let current = true;
    setConfigError('');
    void Promise.allSettled([api.settings(), api.personas(), api.models()] as const).then(([settingsResult, personaResult, modelResult]) => {
      if (settingsResult.status === 'fulfilled') adoptServerTheme((settingsResult.value as { theme?: string }).theme);
      if (!current) return;
      if (settingsResult.status === 'fulfilled') setSettings(settingsResult.value);
      if (personaResult.status === 'fulfilled') setPersonas(personaResult.value);
      if (modelResult.status === 'fulfilled') setModels(modelResult.value);
      const errors = [settingsResult, personaResult, modelResult].filter(result => result.status === 'rejected').map(result => errorText(result.reason));
      if (errors.length) setConfigError([...new Set(errors)].join('；'));
    });
    return () => { current = false; };
  }, [authRevision, configRevision]);
  useEffect(() => { if (!notice) return; const timer = setTimeout(() => setNotice(''), 5200); return () => clearTimeout(timer); }, [notice]);
  const closeMobile = () => { if (window.matchMedia('(max-width: 760px)').matches) setLeft(false); };
  const navigate = (target: Page) => { if (target !== page) history.pushState({}, '', urlFor(target)); setPage(target); closeMobile(); };
  const select = (id: string, seq?: number) => { setFocus(seq === undefined ? undefined : { id, seq }); sessions.setActiveId(id); navigate('chat'); };
  const openCreate = () => { if (createLock.current) return; setName(''); setWorkspace(''); setDialogError(''); setDialog({ action: 'create' }); };
  const closeDialog = () => { if (!actionLock.current && !createLock.current) { setDialog(undefined); setDialogError(''); } };
  const create = async (draft?: ChatBody) => {
    if (createLock.current) throw new Error('正在创建会话');
    createLock.current = true; setCreating(true); setDialogError('');
    try {
      const result = await api.createSession(draft ? { providerId: draft.providerId, modelId: draft.modelId, personaId: draft.personaId } : { title: name.trim() || undefined, workspaceDir: workspace.trim() || undefined });
      sessions.upsert(result); select(result.id); setDialog(undefined);
      if (draft) void chat.run(result.id, draft);
    } catch (cause) {
      if (draft) throw cause;
      setDialogError(errorText(cause));
    } finally { createLock.current = false; setCreating(false); }
  };
  const action = async (kind: SessionAction, session: Session) => {
    setDialogError('');
    if (kind === 'rename' || kind === 'delete' || kind === 'export') { setName(session.title); setDialog({ action: kind, session }); return; }
    try {
      if (kind === 'pin') sessions.upsert(await api.updateSession(session.id, { pinned: !session.pinned }));
      if (kind === 'archive') {
        const next = await api.updateSession(session.id, { archived: session.status === 'active' });
        sessions.upsert(next); if (next.status === 'archived') sessions.deselect(next.id);
        setNotice(next.status === 'archived' ? '会话已归档' : '会话已恢复');
      }
      if (kind === 'fork') { const fork = await api.forkSession(session.id); sessions.upsert(fork); select(fork.id); }
    } catch (cause) { setNotice(errorText(cause)); }
  };
  const confirm = async (format?: ExportFormat) => {
    if (!dialog || actionLock.current || !('session' in dialog) || (dialog.action === 'rename' && !name.trim()) || (dialog.action === 'export' && !format)) return;
    actionLock.current = true; setSaving(true); setDialogError('');
    const { session } = dialog;
    try {
      if (dialog.action === 'rename') sessions.upsert(await api.updateSession(session.id, { title: name.trim() }));
      else if (dialog.action === 'delete') {
        if (chat.isBusy(session.id)) throw new Error('请先结束正在生成的回合。');
        await api.deleteSession(session.id); sessions.remove(session.id); setNotice('会话已删除');
      } else if (format) saveDownload(await api.exportSession(session.id, format), `${session.title || 'lumen-chat'}.${format === 'markdown' ? 'md' : 'json'}`);
      setDialog(undefined);
    } catch (cause) { setDialogError(errorText(cause)); }
    finally { actionLock.current = false; setSaving(false); }
  };

  const stepSession = (delta: number) => {
    const list = sessions.sessions.filter(item => item.status !== 'archived');
    if (list.length === 0) return;
    const index = list.findIndex(item => item.id === sessions.active?.id);
    const next = list[(index + delta + list.length) % list.length];
    if (next) select(next.id);
  };
  const compactActive = async () => {
    const id = sessions.active?.id;
    if (!id) { setNotice('请先选择一个会话'); return; }
    if (chat.isBusy(id)) { setNotice('请先结束正在生成的回合'); return; }
    try {
      const result = await api.compact(id, {});
      chat.setContext(id, result.context);
      setNotice(`已压缩上下文：${result.block.ref} · ${result.block.tokens} tokens`);
    } catch (cause) { setNotice(errorText(cause)); }
  };
  const exportActive = async () => {
    const session = sessions.active;
    if (!session) { setNotice('请先选择一个会话'); return; }
    try {
      saveDownload(await api.exportSession(session.id, 'markdown'), `${session.title || 'lumen-chat'}.md`);
      setNotice('会话已导出');
    } catch (cause) { setNotice(errorText(cause)); }
  };
  const refreshModels = async () => {
    try {
      const rows = await api.models();
      setModels(rows);
      setNotice(`模型列表已刷新：${rows.length} 个`);
    } catch (cause) { setNotice(errorText(cause)); }
  };
  const paletteAction = (id: PaletteActionId) => {
    switch (id) {
      case 'new': openCreate(); break;
      case 'theme': setTheme(themeModes[(themeModes.indexOf(theme) + 1) % themeModes.length]); break;
      case 'compact': void compactActive(); break;
      case 'export': void exportActive(); break;
      case 'models': void refreshModels(); break;
      case 'help': setHelp(true); break;
      default: navigate(id); break;
    }
  };
  const togglePalette = () => {
    if (palette) { setPalette(false); return; }
    if (approval || dialog || saving || creating) return;
    setHelp(false);
    setPalette(true);
  };
  useShortcuts([
    { combo: 'Mod+K', allowInInput: true, run: togglePalette },
    { combo: 'Mod+B', allowInInput: true, when: () => !palette && !help, run: () => showLeft(!left) },
    { combo: 'Mod+J', allowInInput: true, when: () => !palette && !help, run: () => showRight(!right) },
    { combo: 'Mod+,', allowInInput: true, when: () => !palette && !help, run: () => navigate('settings') },
    { combo: 'Alt+ArrowUp', when: () => !palette && !help, run: () => stepSession(-1) },
    { combo: 'Alt+ArrowDown', when: () => !palette && !help, run: () => stepSession(1) },
    { combo: '?', when: () => !palette, run: () => setHelp(true) },
  ]);

  return <div className={`app-shell ${left ? 'left-open' : 'left-closed'}`}>
    {left && <><button className="drawer-backdrop left-backdrop" onClick={() => setLeft(false)} aria-label="关闭会话侧栏"/><Sidebar sessions={sessions.sessions} activeId={sessions.active?.id} page={page} demo={demo} loading={sessions.loading} creating={creating} onNavigate={navigate} onSelect={select} onCreate={openCreate} onSearch={() => setPalette(true)} onAction={(kind, session) => void action(kind, session)} onClose={() => setLeft(false)}/></>}
    <main className="app-main">
      <header className="topbar"><div className="topbar-left"><button className="icon-button sidebar-toggle" title={left ? '收起会话侧栏' : '打开会话侧栏'} aria-expanded={left} onClick={() => showLeft(!left)}>{left ? <PanelLeft size={17}/> : <Menu size={18}/>}</button><span className="topbar-divider"/><span className="breadcrumb">{page === 'chat' ? '工作台' : '管理'}</span><span className="breadcrumb slash">/</span><strong>{page === 'chat' ? sessions.active?.title ?? '对话' : pageTitles[page]}</strong></div><div className="topbar-end">{demo && <span className="badge top-demo"><span className="online-dot"/> 演示模式</span>}<ThemeControl theme={theme} onChange={setTheme}/></div></header>
      {page === 'chat' && <ChatPage key={sessions.active?.id ?? 'empty'} session={sessions.active} chat={chat} right={right} onRight={showRight} models={models} personas={personas} settings={settings} configurationError={configError} onRetryConfiguration={configurationChanged} onSession={sessions.upsert} onCreate={create} creating={creating} approvalOpen={!!approval || !!dialog} loading={sessions.loading} initialError={sessions.error} onRetry={sessions.reload} focusSeq={focus?.id === sessions.active?.id ? focus?.seq : undefined} onConsumeFocus={() => setFocus(undefined)} onNotice={setNotice}/>}
      {page !== 'chat' && <Suspense fallback={<div className="page-inner muted" role="status">正在加载…</div>}>
        {page === 'teams' ? <TeamsPage/> : page === 'knowledge' ? <KnowledgePage settings={settings} onSettingsChange={setSettings}/> : page === 'collab' ? <CollabPage/> : page === 'stats' ? <StatsPage/> : page === 'cost' ? <CostPage/> : page === 'traces' ? <TracesPage/> : page === 'audit' ? <AuditPage/> : page === 'models' ? <ModelsPage/> : page === 'skills' ? <SkillsPage/> : page === 'schedules' ? <SchedulesPage onNotice={setNotice}/> : page === 'plugins' ? <PluginsPage/> : page === 'logs' ? <LogsPage/> : <SettingsPage theme={theme} onTheme={setTheme} settings={settings} onSettingsChange={setSettings} onConfigurationChange={configurationChanged} onAuthChange={authChanged}/>}
      </Suspense>}
    </main>
    {notice && <div className="toast" role="status">{notice}<button className="icon-button" title="关闭提示" onClick={() => setNotice('')}><X size={15}/></button></div>}
    {approval ? <ApprovalDialog key={approval.id} request={approval} session={sessions.sessions.find(item => item.id === approval.sessionId)} onResolved={() => { chat.hideApproval(approval.id); void chat.refreshApprovals(); }}/>
      : dialog?.action === 'create' ? <Modal title="新建对话" onClose={closeDialog} onEnter={() => { if (!creating) void create(); }}>
        <div className="session-form"><label className="field">会话名称<input data-focus value={name} onChange={event => setName(event.target.value)} placeholder="自动命名" maxLength={100}/></label><label className="field"><span><Folder size={14}/> 工作区目录 <small>可选</small></span><input value={workspace} onChange={event => setWorkspace(event.target.value)} placeholder={settings?.workspaceRoot || '跟随默认工作区'}/></label><p className="muted">可填写绝对路径，或相对于启动工作区的路径。</p></div>
        {dialogError && <p className="error-label" role="alert">{dialogError}</p>}<div className="modal-actions"><button className="button secondary" disabled={creating} onClick={closeDialog}>取消</button><button className="button primary" disabled={creating} onClick={() => void create()}>{creating ? '正在创建…' : '创建对话'}</button></div>
      </Modal> : dialog && 'session' in dialog ? <Modal title={dialog.action === 'rename' ? '重命名会话' : dialog.action === 'export' ? '导出会话' : '删除会话'} onClose={closeDialog} onEnter={() => void confirm(dialog.action === 'export' ? 'json' : undefined)}>
        {dialog.action === 'rename' ? <label className="field">会话名称<input data-focus value={name} onChange={event => setName(event.target.value)} maxLength={100}/></label> : <p className="muted">{dialog.action === 'export' ? `选择「${dialog.session.title}」的导出格式。` : `将永久删除「${dialog.session.title}」及其消息。`}</p>}
        {dialogError && <p className="error-label" role="alert">{dialogError}</p>}<div className="modal-actions"><button data-focus={dialog.action === 'delete' || undefined} className="button secondary" disabled={saving} onClick={closeDialog}>取消</button>{dialog.action === 'export' ? <><button className="button secondary" disabled={saving} onClick={() => void confirm('markdown')}>Markdown</button><button className="button primary" disabled={saving} onClick={() => void confirm('json')}>JSON</button></> : <button className={`button ${dialog.action === 'delete' ? 'danger' : 'primary'}`} disabled={saving || (dialog.action === 'rename' && !name.trim())} onClick={() => void confirm()}>{dialog.action === 'rename' ? '保存' : '删除'}</button>}</div>
      </Modal> : null}
    {palette && !approval && <Suspense fallback={null}>
      <CommandPalette
        sessions={sessions.sessions}
        activeSessionId={sessions.active?.id}
        activeSessionTitle={sessions.active?.title}
        theme={theme}
        onClose={() => setPalette(false)}
        onAction={paletteAction}
        onSelectSession={session => select(session.id)}
        onSelectHit={hit => select(hit.sessionId, hit.seq)}
        onInsertMemory={content => { if (page !== 'chat') navigate('chat'); insertDraft(content, 'append'); }}
      />
    </Suspense>}
    {help && <Suspense fallback={null}><ShortcutHelp onClose={() => setHelp(false)}/></Suspense>}
  </div>;
}