import { Boxes, GitBranch, ScrollText, Archive, BarChart3, ChevronDown, Gauge, CircleHelp, Ellipsis, GitFork, Library, MessageSquare, Pencil, Pin, Plus, Search, Settings2, MonitorSmartphone, Trash2, Download, Users, Wand2, Puzzle, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { localDay } from '../lib/format';
import type { Session } from '../lib/types';

export type Page = 'chat' | 'teams' | 'knowledge' | 'collab' | 'models' | 'skills' | 'plugins' | 'logs' | 'stats' | 'cost' | 'traces' | 'audit' | 'settings';
export const urlFor = (page: Page) => page === 'chat' ? '/' : `/${page}`;
export type SessionAction = 'pin' | 'rename' | 'fork' | 'archive' | 'export' | 'delete';
export function LumenMark({ large = false }: { large?: boolean }) {
  return <svg className={large ? 'lumen-mark large' : 'lumen-mark'} viewBox="0 0 40 40" fill="none" aria-hidden="true"><path d="M20 5c1.8 9.2 5.8 13.2 15 15-9.2 1.8-13.2 5.8-15 15-1.8-9.2-5.8-13.2-15-15 9.2-1.8 13.2-5.8 15-15Z" fill="currentColor"/><path d="M20 13v14M13 20h14" stroke="white" opacity=".55" strokeWidth=".7"/></svg>;
}
export function Sidebar({ sessions, activeId, page, demo, loading, creating, onNavigate, onSelect, onCreate, onSearch, onAction, onClose }: { sessions: Session[]; activeId?: string; page: Page; demo: boolean; loading: boolean; creating: boolean; onNavigate: (page: Page) => void; onSelect: (id: string) => void; onCreate: () => void; onSearch: () => void; onAction: (action: SessionAction, session: Session) => void; onClose: () => void }) {
  const [archived, setArchived] = useState(false);
  const [menu, setMenu] = useState('');
  useEffect(() => { if (activeId) setArchived(sessions.find(s => s.id === activeId)?.status === 'archived'); }, [activeId]);
  useEffect(() => {
    const key = (event: KeyboardEvent) => { if (event.key === 'Escape') setMenu(''); };
    const outside = (event: MouseEvent) => { if (event.target instanceof Element && !event.target.closest('.session-row')) setMenu(''); };
    document.addEventListener('keydown', key); document.addEventListener('click', outside);
    return () => { document.removeEventListener('keydown', key); document.removeEventListener('click', outside); };
  }, []);
  const filtered = sessions.filter(s => (s.status === 'archived') === archived).sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
  const today = new Date(); const yesterday = new Date(); yesterday.setDate(yesterday.getDate() - 1);
  const groupFor = (s: Session) => archived ? '已归档' : s.pinned ? '置顶' : localDay(new Date(s.updatedAt)) === localDay(today) ? '今天' : localDay(new Date(s.updatedAt)) === localDay(yesterday) ? '昨天' : '更早';
  return <aside className="sidebar" aria-label="会话侧栏">
    <div className="brand"><span className="brand-tile"><LumenMark /></span><div><strong>Lumen</strong><small>个人工作台</small></div><button className="icon-button sidebar-close" title="关闭侧栏" onClick={onClose}><X size={16} /></button></div>
    <div className="side-controls"><button className="button primary new-chat" onClick={onCreate} disabled={creating}><Plus size={17} /> 新建对话<kbd>＋</kbd></button>
      <button className="session-search" onClick={onSearch}><Search size={15}/> 搜索会话和消息<kbd>⌘ K</kbd></button>
    </div>
    <div className="session-list">
      {['置顶', '今天', '昨天', '更早', '已归档'].map(group => {
        const items = filtered.filter(item => groupFor(item) === group);
        return items.length > 0 && <section key={group}><h2>{group === '置顶' && <Pin size={11}/>} {group}</h2>{items.map(session => <div className={`session-row ${activeId === session.id && page === 'chat' ? 'selected' : ''}`} key={session.id} onContextMenu={event => { event.preventDefault(); setMenu(session.id); }}>
          <button className="session-select" aria-current={activeId === session.id && page === 'chat' ? 'page' : undefined} title={session.lastMessagePreview || session.title} onClick={() => { setMenu(''); onSelect(session.id); }}>{session.parentSessionId ? <GitFork size={15}/> : <MessageSquare size={15}/>}<span>{session.title || '未命名会话'}</span></button>
          <button className="icon-button session-more" aria-label={`${session.title}的操作`} aria-expanded={menu === session.id} onClick={() => setMenu(menu === session.id ? '' : session.id)}><Ellipsis size={16}/></button>
          {menu === session.id && <div className="session-menu">{([
            ['pin', Pin, session.pinned ? '取消置顶' : '置顶'], ['rename', Pencil, '重命名'], ['fork', GitFork, '创建分支'], ['export', Download, '导出会话'], ['archive', Archive, session.status === 'archived' ? '取消归档' : '归档'], ['delete', Trash2, '删除'],
          ] as const).map(([action, Icon, label]) => <button className={action === 'delete' ? 'danger-text' : ''} key={action} onClick={() => {setMenu('');onAction(action, session);}}><Icon size={14}/>{label}</button>)}</div>}
        </div>)}</section>;
      })}
      {filtered.length === 0 && <p className="side-empty">{loading ? '正在读取会话…' : archived ? '暂无归档' : '暂无会话'}</p>}
    </div>
    <div className="side-bottom"><button className={`side-link ${archived ? 'selected' : ''}`} onClick={() => setArchived(a => !a)}><Archive size={16}/>{archived ? '返回会话列表' : '已归档'}<ChevronDown size={13} className={archived ? 'rotate' : ''}/></button>
      <a href="/teams" className={`side-link ${page === 'teams' ? 'selected' : ''}`} onClick={event => { event.preventDefault(); onNavigate('teams'); }}><Users size={16}/> 多智能体编排</a>
      <a href="/knowledge" className={`side-link ${page === 'knowledge' ? 'selected' : ''}`} onClick={event => { event.preventDefault(); onNavigate('knowledge'); }}><Library size={16}/> 知识库</a>
      <a href="/collab" className={`side-link ${page === 'collab' ? 'selected' : ''}`} aria-current={page === 'collab' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('collab'); }}><MonitorSmartphone size={16}/> 协作与远程</a>
      <a href="/stats" className={`side-link ${page === 'stats' ? 'selected' : ''}`} onClick={event => { event.preventDefault(); onNavigate('stats'); }}><BarChart3 size={16}/> 用量统计</a>
      <a href="/cost" className={`side-link ${page === 'cost' ? 'selected' : ''}`} aria-current={page === 'cost' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('cost'); }}><Gauge size={16}/> 成本与可靠性</a>
      <a href="/models" className={`side-link ${page === 'models' ? 'selected' : ''}`} aria-current={page === 'models' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('models'); }}><Boxes size={16}/> 模型与能力</a>
      <a href="/skills" className={`side-link ${page === 'skills' ? 'selected' : ''}`} aria-current={page === 'skills' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('skills'); }}><Wand2 size={16}/> 技能</a>
      <a href="/plugins" className={`side-link ${page === 'plugins' ? 'selected' : ''}`} aria-current={page === 'plugins' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('plugins'); }}><Puzzle size={16}/> 插件</a>
      <a href="/logs" className={`side-link ${page === 'logs' ? 'selected' : ''}`} aria-current={page === 'logs' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('logs'); }}><ScrollText size={16}/> 插件日志</a>
      <a href="/traces" className={`side-link ${page === 'traces' ? 'selected' : ''}`} aria-current={page === 'traces' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('traces'); }}><GitBranch size={16}/> 回合轨迹</a>
      <a href="/audit" className={`side-link ${page === 'audit' ? 'selected' : ''}`} aria-current={page === 'audit' ? 'page' : undefined} onClick={event => { event.preventDefault(); onNavigate('audit'); }}><ScrollText size={16}/> 审批日志</a>
      <a href="/settings" className={`side-link ${page === 'settings' ? 'selected' : ''}`} onClick={event => { event.preventDefault(); onNavigate('settings'); }}><Settings2 size={16}/> 工作台设置</a>
      <div className="workspace-status"><span className="online-dot"/><div><strong>{demo ? '演示工作区' : '本地工作区'}</strong><small>{demo ? 'Mock 模式' : '本地优先'}</small></div><CircleHelp size={16} className="muted" aria-hidden="true"/></div>
    </div>
  </aside>;
}
