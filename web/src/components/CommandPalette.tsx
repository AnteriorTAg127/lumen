import {
  BarChart3,
  Download,
  Gauge,
  Keyboard,
  Library,
  Loader2,
  MessageSquare,
  Plus,
  RefreshCw,
  Search,
  Settings2,
  SunMoon,
  Users,
  type LucideIcon,
} from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { api } from '../lib/api';
import { errorText } from '../store/useChat';
import { themeLabels, type ThemeMode } from '../store/useTheme';
import type { MemoryHit, MessageHit, Session } from '../lib/types';
import './palette.css';

export type PaletteActionId =
  | 'new'
  | 'theme'
  | 'settings'
  | 'stats'
  | 'cost'
  | 'teams'
  | 'knowledge'
  | 'compact'
  | 'export'
  | 'models'
  | 'help';

type Group = 'actions' | 'sessions' | 'search' | 'memory';

type PaletteItem = {
  key: string;
  group: Group;
  title: string;
  meta?: string;
  icon?: ReactNode;
  indices?: number[];
  run: () => void;
};

type CommandPaletteProps = {
  sessions: Session[];
  activeSessionId?: string;
  activeSessionTitle?: string;
  theme: ThemeMode;
  onClose: () => void;
  onAction: (id: PaletteActionId) => void;
  onSelectSession: (session: Session) => void;
  onSelectHit: (hit: MessageHit) => void;
  onInsertMemory: (content: string) => void;
};

const GROUPS: { id: Group; label: string; prefix: string }[] = [
  { id: 'actions', label: '动作', prefix: '>' },
  { id: 'sessions', label: '会话', prefix: 'A-Z' },
  { id: 'search', label: '搜索', prefix: '/' },
  { id: 'memory', label: '记忆', prefix: '@' },
];

const ROLE_LABEL: Record<string, string> = { user: '你', assistant: '助手', system: '系统', tool: '工具' };
const MAX_ITEMS = 12;

type ActionSpec = { id: PaletteActionId; label: string; hint?: string; icon: LucideIcon };

function fuzzyIndices(query: string, text: string): number[] | null {
  if (!query) return [];
  const needle = query.toLocaleLowerCase();
  const haystack = text.toLocaleLowerCase();
  const indices: number[] = [];
  let from = 0;
  for (const char of needle) {
    const at = haystack.indexOf(char, from);
    if (at < 0) return null;
    indices.push(at);
    from = at + 1;
  }
  return indices;
}

function fuzzyScore(query: string, text: string, indices: number[]): number {
  if (!query) return 0;
  let score = 0;
  for (let index = 0; index < indices.length; index += 1) {
    score += index > 0 && indices[index] === indices[index - 1] + 1 ? 4 : 1;
  }
  // 起点越靠前越优先，标题前缀命中额外加分
  return score - indices[0] * 0.05 + (indices[0] === 0 ? 3 : 0);
}

function Highlight({ text, indices }: { text: string; indices?: number[] }) {
  if (!indices || !indices.length) return <>{text}</>;
  const parts: ReactNode[] = [];
  let cursor = 0;
  indices.forEach((at, index) => {
    if (at > cursor) parts.push(text.slice(cursor, at));
    parts.push(<mark className="palette-mark" key={`${at}-${index}`}>{text[at]}</mark>);
    cursor = at + 1;
  });
  if (cursor < text.length) parts.push(text.slice(cursor));
  return <>{parts}</>;
}

function anchorOf(seq: number): string {
  return `m${String(seq).padStart(5, '0')}`;
}

function dayLabel(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '' : date.toLocaleDateString('zh-CN', { month: 'numeric', day: 'numeric' });
}

export function CommandPalette({
  sessions,
  activeSessionId,
  activeSessionTitle,
  theme,
  onClose,
  onAction,
  onSelectSession,
  onSelectHit,
  onInsertMemory,
}: CommandPaletteProps) {
  const [query, setQuery] = useState('');
  const [forced, setForced] = useState<Group | null>(null);
  const [cursor, setCursor] = useState(0);
  const [hits, setHits] = useState<MessageHit[]>([]);
  const [memories, setMemories] = useState<MemoryHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState('');
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);

  const keyword = query.replace(/^[>/@]\s*/, '').trim();
  const prefixedGroup: Group = query.startsWith('/') ? 'search' : query.startsWith('@') ? 'memory' : query.startsWith('>') ? 'actions' : keyword ? 'sessions' : 'actions';
  const group: Group = forced ?? prefixedGroup;

  useEffect(() => {
    input.current?.focus();
  }, []);

  useEffect(() => {
    const previous = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    return () => {
      document.body.style.overflow = previous;
    };
  }, []);

  useEffect(() => {
    setCursor(0);
  }, [group, keyword]);

  useEffect(() => {
    if (group !== 'search') return;
    if (!keyword) {
      setHits([]);
      setSearchError('');
      setSearching(false);
      return;
    }
    let current = true;
    setSearching(true);
    setSearchError('');
    const timer = setTimeout(() => {
      void api.search(keyword)
        .then(items => {
          if (!current) return;
          setHits(items);
          setSearching(false);
        })
        .catch(cause => {
          if (!current) return;
          setHits([]);
          setSearching(false);
          setSearchError(errorText(cause));
        });
    }, 250);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [group, keyword]);

  useEffect(() => {
    if (group !== 'memory') return;
    if (!keyword) {
      setMemories([]);
      setSearchError('');
      setSearching(false);
      return;
    }
    let current = true;
    setSearching(true);
    setSearchError('');
    const timer = setTimeout(() => {
      void api.searchMemory(keyword, activeSessionId)
        .then(items => {
          if (!current) return;
          setMemories(items);
          setSearching(false);
        })
        .catch(cause => {
          if (!current) return;
          setMemories([]);
          setSearching(false);
          setSearchError(errorText(cause));
        });
    }, 250);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [group, keyword, activeSessionId]);

  const runAndClose = useCallback((run: () => void) => {
    onClose();
    run();
  }, [onClose]);

  const actionItems = useMemo<PaletteItem[]>(() => {
    const specs: ActionSpec[] = [
      { id: 'new', label: '新建会话', icon: Plus },
      { id: 'theme', label: `切换主题（当前：${themeLabels[theme]}）`, hint: 'system → light → dark', icon: SunMoon },
      { id: 'compact', label: '压缩当前会话上下文', hint: activeSessionTitle, icon: MessageSquare },
      { id: 'export', label: '导出当前会话（Markdown）', hint: activeSessionTitle, icon: Download },
      { id: 'models', label: '刷新模型列表', icon: RefreshCw },
      { id: 'settings', label: '打开设置', icon: Settings2 },
      { id: 'stats', label: '打开用量统计', icon: BarChart3 },
      { id: 'cost', label: '打开成本与可靠性', icon: Gauge },
      { id: 'teams', label: '打开多智能体编排', icon: Users },
      { id: 'knowledge', label: '打开知识库', icon: Library },
      { id: 'help', label: '打开快捷键说明', hint: '?', icon: Keyboard },
    ];
    return specs
      .map(spec => {
        const indices = fuzzyIndices(keyword, spec.label);
        return indices ? { spec, indices, score: fuzzyScore(keyword, spec.label, indices) } : null;
      })
      .filter((entry): entry is { spec: ActionSpec; indices: number[]; score: number } => entry !== null)
      .sort((a, b) => b.score - a.score)
      .map(({ spec, indices }) => ({
        key: `action-${spec.id}`,
        group: 'actions' as const,
        title: spec.label,
        meta: spec.hint,
        icon: <spec.icon size={16} />,
        indices,
        run: () => onAction(spec.id),
      }));
  }, [keyword, theme, activeSessionTitle, onAction]);

  const sessionItems = useMemo<PaletteItem[]>(() => {
    return sessions
      .map(session => {
        const indices = fuzzyIndices(keyword, session.title);
        if (!indices) return null;
        return { session, indices, score: fuzzyScore(keyword, session.title, indices) };
      })
      .filter((entry): entry is { session: Session; indices: number[]; score: number } => entry !== null)
      .sort((a, b) => b.score - a.score || b.session.updatedAt.localeCompare(a.session.updatedAt))
      .map(({ session, indices }) => ({
        key: `session-${session.id}`,
        group: 'sessions' as const,
        title: session.title || '未命名会话',
        meta: `${session.id === activeSessionId ? '当前 · ' : ''}${session.messageCount} 条 · ${dayLabel(session.updatedAt)}`,
        icon: <MessageSquare size={16} />,
        indices,
        run: () => onSelectSession(session),
      }));
  }, [sessions, keyword, activeSessionId, onSelectSession]);

  const searchItems = useMemo<PaletteItem[]>(() => {
    if (group !== 'search' || !keyword || searching) return [];
    return hits.map(hit => ({
      key: `hit-${hit.messageId}`,
      group: 'search' as const,
      title: hit.snippet || '查看消息',
      meta: `${hit.sessionTitle} · ${ROLE_LABEL[hit.role] ?? hit.role} · ${anchorOf(hit.seq)}${hit.blockRef ? ` · ${hit.blockRef}` : ''}`,
      icon: <Search size={16} />,
      run: () => onSelectHit(hit),
    }));
  }, [group, keyword, searching, hits, onSelectHit]);

  const memoryItems = useMemo<PaletteItem[]>(() => {
    if (group !== 'memory' || !keyword || searching) return [];
    return memories.map((hit, index) => ({
      key: `memory-${hit.id || index}`,
      group: 'memory' as const,
      title: hit.content,
      meta: `插入输入框 · 相关度 ${hit.score.toFixed(2)} · ${hit.scope === 'global' ? '全局记忆' : '会话记忆'}`,
      icon: <Library size={16} />,
      run: () => onInsertMemory(hit.content),
    }));
  }, [group, keyword, searching, memories, onInsertMemory]);

  const items = useMemo<PaletteItem[]>(() => {
    const source = group === 'actions' ? actionItems : group === 'sessions' ? sessionItems : group === 'search' ? searchItems : memoryItems;
    return source.slice(0, MAX_ITEMS);
  }, [group, actionItems, sessionItems, searchItems, memoryItems]);

  const boundedCursor = Math.min(cursor, Math.max(items.length - 1, 0));
  const active = items[boundedCursor];

  useEffect(() => {
    const node = list.current?.querySelector<HTMLElement>(`[data-index="${boundedCursor}"]`);
    node?.scrollIntoView({ block: 'nearest' });
  }, [boundedCursor, items.length]);

  const move = useCallback((delta: number) => {
    setCursor(value => {
      if (!items.length) return 0;
      const next = value + delta;
      if (next < 0) return items.length - 1;
      if (next >= items.length) return 0;
      return next;
    });
  }, [items.length]);

  const cycleGroup = useCallback((delta: number) => {
    setForced(current => {
      const index = GROUPS.findIndex(entry => entry.id === (current ?? prefixedGroup));
      const next = (index + delta + GROUPS.length) % GROUPS.length;
      return GROUPS[next].id;
    });
    setQuery(value => value.replace(/^[>/@]\s*/, ''));
  }, [prefixedGroup]);

  const execute = useCallback((item?: PaletteItem) => {
    if (!item) return;
    runAndClose(item.run);
  }, [runAndClose]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopImmediatePropagation();
        onClose();
        return;
      }
      if (event.key === 'ArrowDown') {
        event.preventDefault();
        move(1);
        return;
      }
      if (event.key === 'ArrowUp') {
        event.preventDefault();
        move(-1);
        return;
      }
      if (event.key === 'Tab') {
        event.preventDefault();
        cycleGroup(event.shiftKey ? -1 : 1);
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [onClose, move, cycleGroup]);

  const emptyLabel =
    group === 'search'
      ? keyword ? (searching ? '正在搜索…' : searchError ? searchError : '没有匹配的消息') : '输入关键词，搜索全部会话消息'
      : group === 'memory'
        ? keyword ? (searching ? '正在检索记忆…' : searchError ? searchError : '没有匹配的记忆') : '输入关键词，检索跨会话记忆'
        : group === 'sessions'
          ? keyword ? '没有匹配的会话' : '输入会话标题片段'
          : '没有匹配的动作';

  return (
    <div
      className="palette-overlay"
      onMouseDown={event => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="palette" role="dialog" aria-modal="true" aria-label="命令面板">
        <div className="palette-head">
          <span className="palette-search-icon" aria-hidden="true">
            {searching ? <Loader2 size={17} className="palette-spin" /> : <Search size={17} />}
          </span>
          <input
            ref={input}
            data-focus
            className="palette-input"
            value={query}
            aria-label="命令面板输入"
            placeholder="输入会话标题，或用 > 动作 · / 全库搜索 · @ 记忆"
            autoComplete="off"
            spellCheck={false}
            onChange={event => {
              setQuery(event.target.value);
              setForced(null);
            }}
            onKeyDown={event => {
              if (event.key === 'Enter') {
                event.preventDefault();
                execute(active);
              }
            }}
          />
          <kbd>Esc</kbd>
        </div>

        <div className="palette-tabs" role="tablist" aria-label="命令面板分组">
          {GROUPS.map(entry => (
            <button
              key={entry.id}
              type="button"
              role="tab"
              aria-selected={group === entry.id}
              className={`palette-tab ${group === entry.id ? 'active' : ''}`}
              onClick={() => {
                setForced(entry.id);
                setQuery(value => value.replace(/^[>/@]\s*/, ''));
                input.current?.focus();
              }}
            >
              {entry.label}
              <kbd>{entry.prefix}</kbd>
            </button>
          ))}
        </div>

        <div className="palette-list" ref={list} role="listbox" aria-label="命令面板结果">
          {items.length === 0 ? (
            <p className={`palette-empty ${searchError ? 'error-label' : ''}`} role="status">{emptyLabel}</p>
          ) : (
            items.map((item, index) => (
              <button
                key={item.key}
                type="button"
                role="option"
                aria-selected={index === boundedCursor}
                data-index={index}
                className={`palette-item ${index === boundedCursor ? 'active' : ''}`}
                onMouseMove={() => setCursor(index)}
                onClick={() => execute(item)}
              >
                <span className="palette-item-icon" aria-hidden="true">{item.icon}</span>
                <span className="palette-item-text">
                  <strong><Highlight text={item.title} indices={item.indices} /></strong>
                  {item.meta && <small>{item.meta}</small>}
                </span>
                {index === boundedCursor && <kbd className="palette-enter">Enter</kbd>}
              </button>
            ))
          )}
        </div>

        <footer className="palette-foot">
          <span><kbd>Up</kbd><kbd>Down</kbd> 选择</span>
          <span><kbd>Enter</kbd> 执行</span>
          <span><kbd>Tab</kbd> 切分组</span>
          <span className="palette-foot-right">{items.length ? `${boundedCursor + 1} / ${items.length}` : '0 / 0'}</span>
        </footer>
      </div>
    </div>
  );
}

export default CommandPalette;
