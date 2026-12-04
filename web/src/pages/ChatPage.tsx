import { ArrowDown, ArrowUp, ChevronDown, CircleAlert, FileText, ImagePlus, Layers3, LockKeyhole, Mic, PanelRight, Paperclip, RotateCcw, Shield, Sparkles, Square, X } from 'lucide-react';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Inspector } from '../components/Inspector';
import { MessageView, type MessageTool } from '../components/MessageView';
import { Modal } from '../components/Modal';
import { PresetPreviewDialog } from '../components/PresetPreviewDialog';
import { Welcome } from '../components/Welcome';
import { api } from '../lib/api';
import { onDraft } from '../lib/composer';
import { formatBytes, MAX_IMAGES_PER_MESSAGE, readImageFile, type LoadedImage } from '../lib/image';
import { useShortcuts } from '../lib/shortcuts';
import { canRecognize, recognize, type SpeechHandle } from '../lib/speech';
import type { AgentPreset, AppSettings, ApprovalMode, ChatBody, ContentPartInput, Message, ModelRow, Persona, PluginCommandInfo, PresetPreview, Session, SkillSummary } from '../lib/types';
import { errorText, type ApprovalsSync, type ChatController, type LiveTool, type TurnDiagnostic } from '../store/useChat';

const modes: { id: ApprovalMode; name: string }[] = [{ id: 'auto', name: '自动' }, { id: 'ask', name: '询问审批' }, { id: 'read_only', name: '只读' }];
/** 审批队列现在靠什么同步：一行小字，够看清是事件驱动还是轮询兜底。 */
const syncLabel: Record<ApprovalsSync, string> = { stream: '· 审批事件推送', poll: '· 审批轮询兜底', idle: '· 审批空闲' };
const syncTitle: Record<ApprovalsSync, string> = {
  stream: 'SSE 事件驱动：审批的新增与移除由流推送，10 秒轮询只对一遍 id',
  poll: '没有事件通道：只剩每 10 秒一次的 id 兜底（收件箱为空时不起定时请求）',
  idle: '没有待确认的审批，也没有进行中的回合：不轮询',
};
const imageBudget = 20 * 1024 * 1024;
const modeOf = (): ApprovalMode => { const saved = localStorage.getItem('lumen_approval_mode'); return modes.find(m => m.id === saved)?.id ?? 'auto'; };
export const modelKey = (providerId: string, modelId: string) => JSON.stringify([providerId, modelId]);
export function saveDownload(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a'); link.href = url; link.download = name.replace(/[\\/:*?"<>|]/g, '_');
  document.body.append(link); link.click(); link.remove(); setTimeout(() => URL.revokeObjectURL(url), 1500);
}
function associate(messages: Message[], liveTools: LiveTool[]) {
  const owned = new Map<string, MessageTool[]>();
  const represented = new Map<number, number>();
  const liveByOwner = new Map<string, LiveTool[]>();
  for (const log of liveTools) { const list = liveByOwner.get(log.ownerId) ?? []; list.push(log); liveByOwner.set(log.ownerId, list); }
  let current: Message | undefined;
  for (const m of messages) {
    if (m.role === 'user') current = undefined;
    if (m.role === 'assistant') {
      current = m;
      const live = liveByOwner.get(m.id) ?? [];
      const tools: MessageTool[] = m.toolCalls.map((call, index) => ({ call, live: live.find(item => item.index === index) }));
      for (const item of live) if (item.index >= m.toolCalls.length) tools.push({ call: { id: item.callId, name: item.name, arguments: '' }, live: item });
      owned.set(m.id, tools);
    }
    if (m.role === 'tool' && m.toolCallId && current && current.foldedBlockId === m.foldedBlockId) {
      const tool = owned.get(current.id)?.find(t => !t.output && ((t.call.id || t.live?.callId) === m.toolCallId) && (!m.name || m.name === t.call.name || m.name === t.live?.name));
      if (tool) { tool.output = m; represented.set(m.seq, current.seq); }
    }
  }
  return { owned, represented };
}

/** 粘底判据用的流快照：助手消息条数 + 最后一条的内容长度。 */
type FlowStats = { count: number; lastId: string; lastSize: number };
const textSize = (message: Message) => message.parts.reduce((sum, part) => sum + ('text' in part ? part.text.length : 0), 0);
function flowStats(messages: Message[]): FlowStats {
  let stats: FlowStats = { count: 0, lastId: '', lastSize: 0 };
  for (const message of messages) if (message.role === 'assistant') stats = { count: stats.count + 1, lastId: message.id, lastSize: textSize(message) };
  return stats;
}
/** 上滚之后未读的助手内容条数：新增的助手消息各算 1 条，上滚时刻那条消息的持续增长也算 1 条。 */
const unreadOf = (base: FlowStats, current: FlowStats) =>
  Math.max(0, current.count - base.count) + (base.lastId && current.lastId === base.lastId && current.lastSize > base.lastSize ? 1 : 0);

function diagnosticText(event: TurnDiagnostic): string {
  switch (event.type) {
    case 'routeChosen': return `${event.degraded ? '降级' : event.fromProviderId ? '换路' : '选路'}：${event.providerId} / ${event.modelId} · ${event.reason}`;
    case 'routeChanged': return `${event.degraded ? '降级' : '换路'}：${event.to.providerId} / ${event.to.modelId} · ${event.reason}`;
    case 'attemptFailed': {
      const delay = event.delayMs ?? event.retryInMs;
      const next = delay != null ? `；${delay} ms 后重试` : event.nextProviderId ? `；切换到 ${event.nextProviderId}${event.nextModelId ? ` / ${event.nextModelId}` : ''}` : '';
      return `${event.providerId} / ${event.modelId}：${event.message}${next}`;
    }
    case 'retryScheduled': return `第 ${event.retryIndex} 次重试，${event.delayMs} ms 后 · ${event.providerId} · ${event.reason}`;
    case 'budgetNotice': return `${event.message}（${budgetScope(event.scope)} · ${event.percent.toFixed(1)}%）`;
    case 'budgetWarning': return event.limit > 0 ? `${budgetScope(event.scope)}预算已用 ${Math.round(100 * event.used / event.limit)}%（含预留 ${Math.round(100 * (event.used + event.reserved) / event.limit)}%） · ${event.action}` : `${budgetScope(event.scope)}预算已达上限 · ${event.action}`;
    case 'streamInterrupted': return `${event.partial ? '流已中断，已保留部分输出' : '流已中断'} · ${event.reason}`;
  }
}
const budgetScope = (scope: string) => ({ day: '日', month: '月', session: '会话' })[scope as 'day' | 'month' | 'session'] ?? scope;
const persistedTrace = (message: Message) => message.meta && typeof message.meta === 'object' && !Array.isArray(message.meta) && typeof message.meta.traceId === 'string' ? message.meta.traceId || undefined : undefined;
/** 定时任务落库的 user 消息在 `meta` 上带 `scheduleId` / `scheduleName`；正文同样的字段是历史消息，照旧按普通消息渲染。 */
type ScheduleBadge = { text: string; title: string };
const scheduleBadge = (message: Message): ScheduleBadge | undefined => {
  const meta = message.meta;
  if (!meta || typeof meta !== 'object' || Array.isArray(meta) || typeof meta.scheduleId !== 'string') return undefined;
  const scheduleId = meta.scheduleId.trim();
  if (!scheduleId) return undefined;
  // 名称缺失就退回 id 前 8 位——宁可显示半个 id，也不要一个没有名字的圆点。
  const name = typeof meta.scheduleName === 'string' && meta.scheduleName.trim() ? meta.scheduleName.trim() : scheduleId.slice(0, 8);
  return { text: `定时任务 · ${name}`, title: `由定时任务「${name}」触发，不是人打的` };
};

type Props = {
  session?: Session; chat: ChatController; right: boolean; onRight: (open: boolean) => void; models: ModelRow[]; personas: Persona[]; settings?: AppSettings;
  configurationError: string; onRetryConfiguration: () => void; onSession: (session: Session) => void;
  onCreate: (draft?: ChatBody) => Promise<void>; creating: boolean; approvalOpen: boolean;
  loading: boolean; initialError: string; onRetry: () => void; focusSeq?: number; onConsumeFocus: () => void; onNotice: (message: string) => void;
};
export function ChatPage({ session, chat, right, onRight, models, personas, settings, configurationError, onRetryConfiguration, onSession, onCreate, creating, approvalOpen, loading, initialError, onRetry, focusSeq, onConsumeFocus, onNotice }: Props) {
  const id = session?.id;
  const [text, setText] = useState('');
  const [attachments, setAttachments] = useState<ContentPartInput[]>([]);
  const [images, setImages] = useState<LoadedImage[]>([]);
  const [dragging, setDragging] = useState(false);
  const [recording, setRecording] = useState(false);
  const [recognizable] = useState(canRecognize);
  const [modelOverride, setModelOverride] = useState('');
  const [personaOverride, setPersonaOverride] = useState('');
  const [mode, setMode] = useState<ApprovalMode>(modeOf);
  const [error, setError] = useState('');
  // 侧栏建完会话后回落取会话失败时的原文（见下面的补取 effect）。
  const [hydrateError, setHydrateError] = useState('');
  const [requestedTrace, setRequestedTrace] = useState<{ id: string; sessionId?: string }>();
  const traceSelection = requestedTrace?.sessionId === id ? requestedTrace : undefined;
  const selectTrace = useCallback((traceId: string | undefined) => {
    if (!traceId) return;
    setRequestedTrace({ id: traceId, sessionId: id });
    const search = new URLSearchParams({ trace: traceId });
    if (id) search.set('session', id);
    history.pushState({}, '', `/traces?${search.toString()}`);
    dispatchEvent(new PopStateEvent('popstate'));
  }, [id]);
  const [readingFiles, setReadingFiles] = useState(false);
  // 底部粘附的界面状态：up = 用户已脱离底部（显示「回到底部」），unread = 上滚后新增的助手内容条数。
  const [flowUi, setFlowUi] = useState({ up: false, unread: 0 });
  const [confirm, setConfirm] = useState<{ message: Message; action: 'remove' | 'regenerate' }>();
  // 插件斜杠指令：清单只在进页面时取一次；取不到就当没有，输入框行为完全不变。
  const [commands, setCommands] = useState<PluginCommandInfo[]>([]);
  const [commandClosed, setCommandClosed] = useState(false);
  const [removing, setRemoving] = useState(false);
  // 会话预设：清单在挂载时取一次（会话头要靠它把 meta.presetId 翻成名字），点开浮层再刷新一次。
  const [presets, setPresets] = useState<AgentPreset[]>([]);
  const [presetError, setPresetError] = useState('');
  const [presetOpen, setPresetOpen] = useState(false);
  const [presetBusy, setPresetBusy] = useState(false);
  const presetBox = useRef<HTMLDivElement>(null);
  const presetTrigger = useRef<HTMLButtonElement>(null);
  // 套用前先看差异：target = 弹窗开着（还没写会话），preview 是后端算出的 changes；
  // loadError（预览失败）与 applyError（确认后失败）分开记，前者只留「关闭」。
  const [previewTarget, setPreviewTarget] = useState<AgentPreset>();
  const [preview, setPreview] = useState<PresetPreview>();
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewLoadError, setPreviewLoadError] = useState('');
  const [previewApplyError, setPreviewApplyError] = useState('');
  // 撤销上次套用：只回退一步，按钮只在会话真的带 `meta.presetUndo` 时出现。
  const [undoBusy, setUndoBusy] = useState(false);
  // 会话技能白名单：只管本会话（`session.meta.skills`）；套用预设会重写它，前端只如实刷新。
  const [skillsOpen, setSkillsOpen] = useState(false);
  const [skillItems, setSkillItems] = useState<SkillSummary[]>([]);
  const [skillPicked, setSkillPicked] = useState<string[]>([]);
  const [skillError, setSkillError] = useState('');
  const [skillBusy, setSkillBusy] = useState(false);
  const [skillLoading, setSkillLoading] = useState(false);
  const skillWrap = useRef<HTMLDivElement>(null);
  const skillTrigger = useRef<HTMLButtonElement>(null);
  const skillFirst = useRef<HTMLInputElement>(null);
  const loadPresets = useCallback(async () => {
    try { setPresets((await api.presets()).items); setPresetError(''); }
    catch (cause) { setPresets([]); setPresetError(errorText(cause)); }
  }, []);
  /** 关技能浮层并把焦点交回触发按钮：Escape / 点空白 / 取消 / 保存成功后都走这里。 */
  const closeSkills = useCallback(() => {
    const wrap = skillWrap.current;
    const active = document.activeElement;
    const inside = !!wrap && active instanceof Node && wrap.contains(active);
    setSkillsOpen(false);
    if (inside || !active || active === document.body) requestAnimationFrame(() => skillTrigger.current?.focus());
  }, []);
  const busy = useRef(false);
  const writingSelection = useRef(false);
  const reading = useRef(false);
  const recognition = useRef<SpeechHandle>();
  const area = useRef<HTMLTextAreaElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const flow = useRef<HTMLDivElement>(null);
  // 粘底状态机：pinned = 是否跟随最新内容；programmatic = 此刻的 scrollTop 赋值是否由代码发起。
  const pinned = useRef(true);
  const programmatic = useRef(false);
  const stickFrame = useRef<number>();
  const releaseFrame = useRef<number>();
  const touchY = useRef<number>();
  const unreadValue = useRef(0);
  const latestStats = useRef<FlowStats>({ count: 0, lastId: '', lastSize: 0 });
  const unreadBase = useRef<FlowStats>({ count: 0, lastId: '', lastSize: 0 });
  const lastFocused = useRef<number>();
  const { owned, represented } = useMemo(() => associate(chat.messages, chat.tools), [chat.messages, chat.tools]);
  useEffect(() => { void loadPresets(); }, [loadPresets]);
  /**
   * 侧栏「新建对话」直接调 `api.createSession`（带 presetId），只把 session id 交给上层的 `onSelect`；
   * 上层此刻还没把新会话塞进列表（App 的 createSession 路径不在这一轮的改动范围里）。
   * 侧栏建完会留一个一次性的 `lumen_pending_session` 标记，这里按它把会话补回来：拿到后走
   * `onSession`（即 sessions.upsert），列表与 `sessions.active` 一起就位，徽标与消息流随后照常渲染。
   * 没有标记就不去捞：启动时停在「空聊天」是正常状态，不该拿旧的 localStorage id 硬拉一个会话出来。
   */
  useEffect(() => {
    if (id || loading) return;
    let alive = true;
    let timer: number | undefined;
    let tries = 0;
    const activeCandidate = () => {
      // 直接认标记里的 id：App.select 在已处于聊天页时不会改写 URL，localStorage 又晚一拍，
      // 拿它们做匹配会把刚建好的会话漏掉。
      try { return sessionStorage.getItem('lumen_pending_session') || ''; } catch { return ''; }
    };
    const attempt = () => {
      if (!alive) return;
      const target = activeCandidate();
      if (!target) { if (tries++ < 6) timer = window.setTimeout(attempt, 80); return; }
      void api.session(target).then(session => {
        if (!alive) return;
        try { sessionStorage.removeItem('lumen_pending_session'); } catch { /* 隐私模式没有 sessionStorage */ }
        onSession(session);
      }).catch(cause => {
        if (!alive) return;
        // 创建刚落地时列表里可能还查不到，给几次重试；仍旧不行就把原文摆出来，别静默留个空页面。
        if (tries++ < 6) timer = window.setTimeout(attempt, 80); else setHydrateError(errorText(cause));
      });
    };
    timer = window.setTimeout(attempt, 0);
    return () => { alive = false; if (timer) window.clearTimeout(timer); };
  }, [id, loading, onSession]);
  useEffect(() => {
    let alive = true;
    void api.commands()
      .then(view => { if (alive) setCommands(view.pluginAvailable ? view.items : []); })
      .catch(() => { if (alive) setCommands([]); });
    return () => { alive = false; };
  }, []);
  // 浮层自管键盘与点空白：捕获阶段先关浮层并吃掉事件，别让它顺手把正在流式的那轮停掉。
  useEffect(() => {
    if (!presetOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing) return;
      event.preventDefault(); event.stopPropagation(); setPresetOpen(false);
    };
    const onDown = (event: MouseEvent) => {
      const box = presetBox.current;
      if (box && event.target instanceof Node && box.contains(event.target)) return;
      setPresetOpen(false);
    };
    window.addEventListener('keydown', onKey, true);
    document.addEventListener('mousedown', onDown, true);
    return () => { window.removeEventListener('keydown', onKey, true); document.removeEventListener('mousedown', onDown, true); };
  }, [presetOpen]);
  // 切会话就把预览收掉：差异是相对上一个会话算的，留着只会误导。
  useEffect(() => {
    setPreviewTarget(undefined);
    setPreview(undefined);
    setPreviewLoadError('');
    setPreviewApplyError('');
  }, [id]);
  // 技能白名单浮层：同一套「Escape / 点空白收起」的规矩，收起时把焦点还给触发按钮。
  useEffect(() => {
    if (!skillsOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing) return;
      event.preventDefault(); event.stopPropagation(); closeSkills();
    };
    const onDown = (event: MouseEvent) => {
      const wrap = skillWrap.current;
      if (wrap && event.target instanceof Node && wrap.contains(event.target)) return;
      closeSkills();
    };
    window.addEventListener('keydown', onKey, true);
    document.addEventListener('mousedown', onDown, true);
    return () => { window.removeEventListener('keydown', onKey, true); document.removeEventListener('mousedown', onDown, true); };
  }, [skillsOpen, closeSkills]);
  // 打开后焦点进第一个 checkbox；等清单回来再进（列表没到之前没有可聚焦的项）。
  useEffect(() => {
    if (!skillsOpen || skillLoading || !skillItems.length) return;
    // 已经在勾选框里（保存失败后重渲染）就别抢焦点，打开那一刻焦点还在触发按钮上。
    if (document.activeElement instanceof HTMLInputElement) return;
    skillFirst.current?.focus();
  }, [skillsOpen, skillLoading, skillItems.length]);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.repeat || approvalOpen || confirm) return;
      if (id && chat.streaming && !chat.stopping) { event.preventDefault(); void chat.stop(id); }
      else if (window.matchMedia('(max-width: 1120px)').matches) onRight(false);
    };
    window.addEventListener('keydown', onKey); return () => window.removeEventListener('keydown', onKey);
  }, [approvalOpen, chat.streaming, chat.stopping, chat.stop, confirm, id, onRight]);
  useLayoutEffect(() => { if (area.current) { area.current.style.height = 'auto'; area.current.style.height = `${Math.min(area.current.scrollHeight, 200)}px`; } }, [text]);
  /** 恢复跟随：只改状态，真正的滚动交给 scheduleStick/stickToBottom。 */
  const pin = useCallback(() => {
    pinned.current = true;
    unreadValue.current = 0;
    setFlowUi(prev => (prev.up || prev.unread ? { up: false, unread: 0 } : prev));
  }, []);
  /** 用户意图向上：同步解除跟随，不等异步 scroll 事件，避免与下一个流式增量抢位置。 */
  const unpin = useCallback(() => {
    if (!pinned.current) return;
    const el = flow.current;
    if (!el || el.scrollHeight - el.clientHeight < 48) return;
    pinned.current = false;
    unreadBase.current = latestStats.current;
    unreadValue.current = 0;
    setFlowUi(prev => (prev.up && !prev.unread ? prev : { up: true, unread: 0 }));
  }, []);
  /** 唯一允许写 scrollTop 的入口：先标记程序化滚动，rAF 里复位，避免污染 pinned 判定。 */
  const stickToBottom = useCallback(() => {
    const el = flow.current;
    if (!el) return;
    programmatic.current = true;
    el.scrollTop = el.scrollHeight;
    if (releaseFrame.current !== undefined) cancelAnimationFrame(releaseFrame.current);
    releaseFrame.current = requestAnimationFrame(() => { releaseFrame.current = undefined; programmatic.current = false; });
  }, []);
  /** 流式增量的滚动合批：一个 frame 最多粘一次底。 */
  const scheduleStick = useCallback(() => {
    if (stickFrame.current !== undefined) return;
    stickFrame.current = requestAnimationFrame(() => { stickFrame.current = undefined; if (pinned.current) stickToBottom(); });
  }, [stickToBottom]);
  useEffect(() => () => {
    if (stickFrame.current !== undefined) cancelAnimationFrame(stickFrame.current);
    if (releaseFrame.current !== undefined) cancelAnimationFrame(releaseFrame.current);
  }, []);
  // 切换会话：重新贴住底部。
  useLayoutEffect(() => {
    pinned.current = true;
    unreadValue.current = 0;
    setFlowUi(prev => (prev.up || prev.unread ? { up: false, unread: 0 } : prev));
  }, [id]);
  useLayoutEffect(() => {
    const stats = flowStats(chat.messages);
    latestStats.current = stats;
    if (!pinned.current) {
      const next = unreadOf(unreadBase.current, stats);
      if (next !== unreadValue.current) {
        unreadValue.current = next;
        setFlowUi(prev => (prev.up && prev.unread === next ? prev : { up: true, unread: next }));
      }
      return;
    }
    scheduleStick();
  }, [chat.messages, chat.failure, chat.tools, chat.queuePosition, chat.diagnostics, scheduleStick]);
  // 键盘回看（PageUp / ↑ / Home）同样视为「我要往上看」。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      if (event.key !== 'PageUp' && event.key !== 'ArrowUp' && event.key !== 'Home') return;
      const target = event.target;
      if (target instanceof Element && target.closest('input, textarea, select, [contenteditable="true"]')) return;
      unpin();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [unpin]);
  const flashTimer = useRef<number>();
  const anchorTimer = useRef<number>();
  /** 定位并高亮一条消息，返回命中的元素；目标没渲染出来（折叠块以外找不到）时返回 `null`。 */
  const jump = useCallback((seq: number) => {
    const message = chat.messages.find(m => m.seq === seq);
    const target = (message ? flow.current?.querySelector<HTMLElement>(`[data-message-id="${message.id}"]`) : null)
      ?? flow.current?.querySelector<HTMLElement>(`#message-${represented.get(seq) ?? seq}`)
      ?? (message?.foldedBlockId ? [...(flow.current?.querySelectorAll<HTMLElement>('[data-folded-id]') ?? [])].find(el => el.dataset.foldedId === message.foldedBlockId) : undefined);
    if (!target) return null;
    pinned.current = false;
    unreadBase.current = latestStats.current;
    unreadValue.current = 0;
    setFlowUi(prev => (prev.up && !prev.unread ? prev : { up: true, unread: 0 }));
    // 跳到目标消息是一次程序化滚动：标记住，别让 onScroll 把它误判成「用户已回到底部」。
    programmatic.current = true;
    target.scrollIntoView({ block: 'center' }); target.focus({ preventScroll: true });
    if (releaseFrame.current !== undefined) cancelAnimationFrame(releaseFrame.current);
    releaseFrame.current = requestAnimationFrame(() => { releaseFrame.current = undefined; programmatic.current = false; });
    target.classList.remove('message-jump-flash');
    void target.offsetWidth;
    target.classList.add('message-jump-flash');
    window.clearTimeout(flashTimer.current);
    flashTimer.current = window.setTimeout(() => target.classList.remove('message-jump-flash'), 2000);
    return target;
  }, [represented, chat.messages]);
  useEffect(() => {
    if (focusSeq === undefined) { lastFocused.current = undefined; return; }
    if (lastFocused.current === focusSeq || chat.loading) return;
    if (jump(focusSeq)) { lastFocused.current = focusSeq; onConsumeFocus(); }
  }, [focusSeq, chat.loading, jump, onConsumeFocus]);
  /**
   * `?message=<id>` 定位：消息加载完之后只试一次，命中的元素打上 `data-message-anchor`（随高亮一起撤），
   * 然后把 `message` 从地址栏摘掉——`session` / `demo` 等其它参数按 `URL` 原样保留。
   * 找不到这条 id 就什么都不做：会话可能已折叠、消息可能已删，地址栏也不改（没有可跳的目标就别留个假参数）。
   */
  const anchoredId = useRef<string>();
  useEffect(() => () => window.clearTimeout(anchorTimer.current), []);
  useEffect(() => {
    if (chat.loading || !chat.messages.length) return;
    const wanted = new URLSearchParams(location.search).get('message');
    if (!wanted || anchoredId.current === wanted) return;
    anchoredId.current = wanted;
    const message = chat.messages.find(m => m.id === wanted);
    if (!message) return;
    const target = jump(message.seq);
    if (target) {
      target.dataset.messageAnchor = '1';
      window.clearTimeout(anchorTimer.current);
      anchorTimer.current = window.setTimeout(() => { delete target.dataset.messageAnchor; }, 2000);
    }
    const url = new URL(location.href);
    url.searchParams.delete('message');
    history.replaceState(history.state, '', url);
  }, [chat.loading, chat.messages, jump]);
  /**
   * 定时任务来源徽标：`meta` 只有页面能读（MessageView 只吃 message），所以由页面把
   * `span.message-schedule` 挂到那条 user 消息的头部行上，增量同步：有就补、字段变了就改、来源没了就撤。
   */
  useEffect(() => {
    const root = flow.current;
    if (!root) return;
    const scheduled = new Map<string, ScheduleBadge>();
    for (const message of chat.messages) {
      if (message.role !== 'user') continue;
      const badge = scheduleBadge(message);
      if (badge) scheduled.set(message.id, badge);
    }
    for (const node of root.querySelectorAll<HTMLElement>('[data-message-id]')) {
      const author = node.querySelector<HTMLElement>('.message-author');
      if (!author) continue;
      const badge = scheduled.get(node.dataset.messageId ?? '');
      const existing = author.querySelector<HTMLElement>('[data-message-schedule]');
      if (!badge) { existing?.remove(); continue; }
      if (existing) {
        if (existing.textContent !== badge.text) existing.textContent = badge.text;
        if (existing.title !== badge.title) existing.title = badge.title;
        continue;
      }
      const tag = document.createElement('span');
      tag.className = 'message-schedule';
      tag.dataset.messageSchedule = '';
      tag.textContent = badge.text;
      tag.title = badge.title;
      // 头部行的顺序是「时间 · 锚点 · 角色名」，徽标插在角色名前面，贴着时间读。
      const name = author.querySelector('strong');
      if (name) author.insertBefore(tag, name); else author.append(tag);
    }
  }, [chat.messages]);
  useEffect(() => onDraft(insert => {
    setText(current => insert.mode === 'prepend'
      ? `${insert.text}${current}`
      : insert.mode === 'append' ? `${current}${current ? '\n\n' : ''}${insert.text}` : `${current}${insert.text}`);
    requestAnimationFrame(() => {
      const element = area.current;
      if (!element) return;
      element.focus();
      element.selectionStart = element.selectionEnd = element.value.length;
      element.scrollTop = element.scrollHeight;
    });
  }), []);
  const personaId = personaOverride || session?.personaId || settings?.defaultPersonaId || personas.find(p => p.isDefault)?.id || '';
  const persona = personas.find(p => p.id === personaId);
  const available = models.filter(m => m.enabled);
  const configuredProvider = session?.providerId || persona?.providerId || settings?.defaultProviderId;
  const configuredModel = session?.modelId || persona?.modelId || settings?.defaultModelId;
  const selected = available.find(m => modelKey(m.providerId, m.spec.id) === modelOverride)
    ?? available.find(m => m.providerId === configuredProvider && m.spec.id === configuredModel)
    ?? available.find(m => m.providerId === configuredProvider) ?? available[0];
  const archived = session?.status === 'archived';
  const pending = loading || chat.loading || chat.streaming || chat.recovering || chat.ownTurn || creating || removing;
  const blocked = pending || !!(chat.error || initialError || hydrateError) || archived;
  // 只有「以 / 开头且还没打空格」才算在挑指令；命中一条都没有时不显示下拉。
  const slash = text.startsWith('/') && !/\s/.test(text) ? text.slice(1) : null;
  const commandMatches = slash === null ? [] : commands.filter(item => item.name.startsWith(slash.toLowerCase()));
  const commandOpen = !commandClosed && !blocked && commandMatches.length > 0;
  const applyCommand = (name: string) => { setText(`/${name} `); setCommandClosed(true); area.current?.focus(); };
  // 会话头徽标：优先用预设清单里的名字（预设可能改名），查不到退回会话 meta 记下的名字，再退回 id 前 8 位。
  const presetMeta = session?.meta && typeof session.meta === 'object' && !Array.isArray(session.meta) ? session.meta as Record<string, unknown> : {};
  const presetId = typeof presetMeta.presetId === 'string' ? presetMeta.presetId : '';
  const presetMetaName = typeof presetMeta.presetName === 'string' ? presetMeta.presetName : '';
  const presetLabel = presets.find(item => item.id === presetId)?.name || presetMetaName || presetId.slice(0, 8);
  // 套用预设后会话 meta 会带技能白名单（空数组 = 不限）：只拼进徽标 title，不动 DOM 结构。
  const presetSkills = Array.isArray(presetMeta.skills)
    ? presetMeta.skills.filter((name): name is string => typeof name === 'string' && !!name.trim())
    : [];
  const presetTitle = `当前会话套用了预设「${presetLabel}」 · ${presetSkills.length ? `技能 ${presetSkills.length} 项` : '技能不限'}`;
  // 只有真的留了底才给撤销按钮：旧会话/被手改过的会话可能没有这条快照。
  const undoable = !!presetMeta.presetUndo && typeof presetMeta.presetUndo === 'object';
  const undoPresetName = undoable && typeof (presetMeta.presetUndo as Record<string, unknown>).presetName === 'string'
    ? String((presetMeta.presetUndo as Record<string, unknown>).presetName) : presetLabel;
  // 技能白名单只管本会话：勾选集合以 `session.meta.skills` 为初值，保存后由 `onSession` 刷回来。
  const sessionSkills = presetSkills;
  /** 打开浮层：先把勾选状态摆成会话现状，再去取技能清单（取失败也开着，红字留在浮层里）。 */
  const openSkills = async () => {
    if (!id) return;
    setSkillsOpen(true);
    setSkillError('');
    setSkillPicked([...sessionSkills]);
    setSkillLoading(true);
    try { setSkillItems((await api.listSkills()).items); }
    catch (cause) { setSkillItems([]); setSkillError(errorText(cause)); }
    finally { setSkillLoading(false); }
  };
  const toggleSkill = (name: string) => setSkillPicked(picked => (picked.includes(name) ? picked.filter(item => item !== name) : [...picked, name]));
  /** 保存：提交按字母序的数组（全不勾 = `[]`，后端据此移除 `meta.skills`）；失败不关浮层，原文留在里面。 */
  const saveSkills = async () => {
    if (!id || skillBusy) return;
    setSkillBusy(true); setSkillError('');
    const next = [...new Set(skillPicked.map(name => name.trim()).filter(Boolean))]
      .sort((left, right) => left.localeCompare(right));
    try {
      const updated = await api.updateSession(id, { skills: next });
      onSession(updated);
      closeSkills();
      onNotice(next.length ? `本会话技能白名单已保存：${next.length} 项` : '本会话不再限制技能');
    } catch (cause) { setSkillError(errorText(cause)); }
    finally { setSkillBusy(false); }
  };
  /**
   * 点预设项：先向 `GET .../preset/{id}/preview` 要差异（**不落库**），拿到后才让用户确认；
   * 菜单立刻收起，弹窗接棒，避免两层面板叠着。
   */
  const openPreview = async (item: AgentPreset) => {
    if (!id) return;
    setPresetOpen(false);
    setPreviewTarget(item);
    setPreview(undefined);
    setPreviewLoadError('');
    setPreviewApplyError('');
    setPresetError('');
    setPreviewLoading(true);
    try { setPreview(await api.previewPreset(id, item.id)); }
    catch (cause) { setPreviewLoadError(errorText(cause)); }
    finally { setPreviewLoading(false); }
  };
  /** 关弹窗并把焦点交回「套用预设」按钮：菜单项已经随浮层卸载，只能回到触发按钮。 */
  // 焦点还给触发按钮：rAF 会和弹窗卸载时的「还焦点」抢，改成「渲染后再还」，
  // 由下面那个 effect 统一做，且只在真的关开过一次时才抢（不在普通重渲染里偷焦点）。
  const restoreFocus = useRef(false);
  const closePreview = useCallback(() => {
    if (presetBusy) return;
    restoreFocus.current = true;
    setPreviewTarget(undefined);
  }, [presetBusy]);
  useEffect(() => {
    if (previewTarget || !restoreFocus.current) return;
    restoreFocus.current = false;
    presetTrigger.current?.focus();
  }, [previewTarget]);
  /** 确认套用：这里才真正写会话（`POST .../preset`），成功后关弹窗 + 刷新会话 + 冒一条提示。 */
  const confirmPreset = async () => {
    if (!id || !previewTarget || presetBusy) return;
    const item = previewTarget;
    setPresetBusy(true);
    setPreviewApplyError('');
    try {
      const result = await api.applyPreset(id, item.id);
      onSession(result.session);
      setPersonaOverride(result.session.personaId ?? '');
      setModelOverride('');
      setPresetError('');
      restoreFocus.current = true;
      setPreviewTarget(undefined);
      onNotice(result.notice || `已套用预设「${item.name}」`);
    } catch (cause) { setPreviewApplyError(errorText(cause)); }
    finally { setPresetBusy(false); }
  };
  /** 撤销上次套用：成功后把后端返回的会话整条换回 store，失败原文留在页面错误条上。 */
  const undoPreset = async () => {
    if (!id || undoBusy) return;
    setUndoBusy(true);
    try {
      const result = await api.undoPreset(id);
      onSession(result.session);
      restoreFocus.current = true;
      onNotice(result.notice);
    } catch (cause) { setError(errorText(cause)); }
    finally { setUndoBusy(false); }
  };
  const persist = async (input: { providerId?: string; modelId?: string; personaId?: string }) => {
    if (!id) return;
    writingSelection.current = true;
    try { onSession(await api.updateSession(id, input)); }
    catch (cause) { setModelOverride(''); setPersonaOverride(''); setError(errorText(cause)); }
    finally { writingSelection.current = false; }
  };
  const options = (): ChatBody => ({ providerId: selected?.providerId, modelId: selected?.spec.id, personaId: personaId || undefined, approvalMode: mode });
  const imageParts = (list: LoadedImage[]): ContentPartInput[] => list.map(image => ({ type: 'image', mime: image.mime, data: image.dataUrl, name: image.name }));
  const send = async () => {
    if (busy.current || blocked || reading.current || !(text.trim() || images.length || attachments.length)) return;
    busy.current = true;
    setError(''); pin();
    const originalText = text;
    const originalParts = attachments;
    const originalImages = images;
    const input: ChatBody = { ...options(), text: text.trim(), parts: [...imageParts(originalImages), ...originalParts] };
    setText(''); setImages([]); setAttachments([]);
    const restore = () => {
      setText(current => current ? `${originalText}${originalText ? '\n\n' : ''}${current}` : originalText);
      setAttachments(current => [...originalParts, ...current]);
      setImages(current => [...originalImages, ...current]);
    };
    try {
      const accepted = id ? await chat.run(id, input) : (await onCreate(input), true);
      if (!accepted) restore();
    } catch (cause) { restore(); setError(errorText(cause)); }
    finally { busy.current = false; }
  };
  const removeImage = (index: number) => setImages(current => current.filter((_, i) => i !== index));
  const toggleRecording = () => {
    if (recognition.current) { recognition.current.stop(); return; }
    if (blocked || archived) return;
    const prefix = text ? (/(^|\s)$/.test(text) ? text : `${text} `) : '';
    const handle = recognize({
      lang: 'zh-CN',
      onText: value => setText(`${prefix}${value}`),
      onEnd: () => { recognition.current = undefined; setRecording(false); area.current?.focus(); },
      onError: message => onNotice(message),
    });
    if (!handle) { onNotice('当前浏览器不支持语音输入'); return; }
    recognition.current = handle; setRecording(true); area.current?.focus();
  };
  useEffect(() => () => { recognition.current?.stop(); recognition.current = undefined; }, []);
  useEffect(() => {
    const prevent = (event: DragEvent) => { if (event.dataTransfer?.types.includes('Files')) event.preventDefault(); };
    window.addEventListener('dragover', prevent); window.addEventListener('drop', prevent);
    return () => { window.removeEventListener('dragover', prevent); window.removeEventListener('drop', prevent); };
  }, []);
  useShortcuts([{ combo: 'Mod+Enter', allowInInput: true, when: () => !approvalOpen && !confirm, run: () => { void send(); } }]);
  const regenerate = (message: Message) => {
    if (blocked || !id) return;
    if (chat.messages.some(m => m.seq > message.seq && m.role === 'user')) setConfirm({ message, action: 'regenerate' });
    else { pin(); void chat.run(id, { ...options(), messageId: message.id }, true); }
  };
  const confirmAction = async () => {
    if (!confirm || !id || blocked || busy.current) return;
    const { message, action } = confirm;
    if (action === 'regenerate') { setConfirm(undefined); pin(); void chat.run(id, { ...options(), messageId: message.id }, true); return; }
    busy.current = true; setRemoving(true);
    try { await chat.remove(id, message.id); setConfirm(undefined); }
    catch (cause) { setError(errorText(cause)); }
    finally { setRemoving(false); busy.current = false; }
  };
  const attachFiles = async (files: File[]) => {
    if (reading.current || blocked || !files.length) return;
    reading.current = true; setReadingFiles(true); setError('');
    const nextImages: LoadedImage[] = [];
    const failures: string[] = [];
    const pendingFiles: File[] = [];
    const isImage = (file: File) => /^image\//i.test(file.type) || (!file.type && /\.(png|jpe?g|webp|gif)$/i.test(file.name));
    let slots = MAX_IMAGES_PER_MESSAGE - images.length;
    let bytes = images.reduce((sum, image) => sum + image.bytes, 0);
    try {
      for (const file of files) {
        if (!isImage(file)) { pendingFiles.push(file); continue; }
        if (slots <= 0) { failures.push(`每条消息最多 ${MAX_IMAGES_PER_MESSAGE} 张图片，已跳过 ${file.name}`); continue; }
        try {
          const image = await readImageFile(file);
          if (bytes + image.bytes > imageBudget) throw new Error(`${file.name} 使图片总量超过 20 MB`);
          bytes += image.bytes; slots -= 1; nextImages.push(image);
        } catch (cause) { failures.push(errorText(cause)); }
      }
      const parts: ContentPartInput[] = [];
      for (const file of pendingFiles) {
        try {
          if (!file.size) throw new Error(`${file.name} 是空文件`);
          if (file.size > 64 * 1024 * 1024) throw new Error(`${file.name} 超过 64 MiB`);
          const uploaded = await api.uploadFile(file);
          parts.push({ type: 'file', name: uploaded.name, path: uploaded.id, size: uploaded.size, mime: uploaded.mime });
        } catch (cause) { failures.push(errorText(cause)); }
      }
      if (nextImages.length) setImages(current => [...current, ...nextImages]);
      if (parts.length) setAttachments(current => [...current, ...parts]);
      if (failures.length) { setError(failures.join('；')); onNotice(failures[0]); }
    } finally { reading.current = false; setReadingFiles(false); }
  };
  const download = useCallback((path: string, name: string) => { void api.downloadFile(path).then(blob => saveDownload(blob, name)).catch(cause => setError(errorText(cause))); }, []);
  const showWelcome = !chat.messages.length && !pending && !initialError && !chat.error;
  const folded = new Set<string>();
  return <div className={`chat-layout ${right ? 'right-open' : ''}`}>
    <section className={`conversation ${dragging ? 'is-dragging' : ''}`} aria-label="对话"
      onDragOver={event => { if (!event.dataTransfer.types.includes('Files')) return; event.preventDefault(); event.dataTransfer.dropEffect = 'copy'; if (!dragging) setDragging(true); }}
      onDragLeave={event => { const next = event.relatedTarget; if (next instanceof Node && event.currentTarget.contains(next)) return; setDragging(false); }}
      onDrop={event => { event.preventDefault(); setDragging(false); void attachFiles(Array.from(event.dataTransfer.files)); }}>
      <div className="conversation-bar"><div><span className="section-index"><Layers3 size={15}/></span><strong>对话</strong><span className="muted convo-slash">/</span><span className="muted convo-title">{session?.title ?? '新对话'}</span>{presetId && <span className="convo-preset-badge" data-preset-id={presetId} aria-label={`当前预设 ${presetLabel}`} title={presetTitle}>预设 · {presetLabel}</span>}<span className="muted approval-sync" data-mode={chat.approvalsSync} title={syncTitle[chat.approvalsSync]}>{syncLabel[chat.approvalsSync]}</span></div><div className="conversation-options">
        <div className="preset-menu-wrap" ref={presetBox}>
          <button ref={presetTrigger} type="button" className="button secondary preset-trigger" aria-haspopup="menu" aria-expanded={presetOpen} aria-label="套用预设" disabled={!id || pending} title="把一套人格、模型与工具白名单套到这个会话" onClick={() => { setPresetOpen(open => !open); if (!presetOpen) void loadPresets(); }}><Sparkles size={14}/> 套用预设</button>
          {presetOpen && <div className="preset-menu" role="menu" aria-label="会话预设">
            {presets.map(item => <button key={item.id} type="button" role="menuitem" className="preset-option" data-preset-id={item.id} disabled={presetBusy} onClick={() => void openPreview(item)}>
              <strong>{item.name}</strong><small>{item.providerId ? (item.modelId ? `${item.providerId}/${item.modelId}` : item.providerId) : '跟随会话'}{` · 温度 ${item.temperature}`}{item.allowedTools.length ? ` · 工具 ${item.allowedTools.length} 个` : ' · 工具不限制'}</small>
            </button>)}
            {presetError && <p className="preset-menu-empty error-label" role="alert">{presetError}</p>}
            {!presets.length && !presetError && <><p className="preset-menu-empty">还没有预设，去「设置 → 会话预设」建一个</p>
              <a className="preset-menu-link" href="/settings?tab=presets" onClick={event => { event.preventDefault(); history.pushState({}, '', '/settings?tab=presets'); dispatchEvent(new PopStateEvent('popstate')); }}>前往「设置 → 会话预设」</a></>}
          </div>}
        </div>
        {undoable && <button type="button" className="button secondary preset-undo" data-preset-undo disabled={!id || pending || undoBusy} title={`回退上次套用「${undoPresetName}」改过的配置（只回退一步）`} onClick={() => void undoPreset()}>{undoBusy ? '正在撤销…' : '撤销上次套用'}</button>}
        <div className="session-skills-wrap" ref={skillWrap}>
          <button ref={skillTrigger} type="button" className="button secondary session-skills-trigger" data-session-skills aria-haspopup="dialog" aria-expanded={skillsOpen} disabled={!id} title="本会话可用的技能白名单：不勾选 = 不限" onClick={() => { if (skillsOpen) closeSkills(); else void openSkills(); }}>{sessionSkills.length ? `技能 ${sessionSkills.length} 项` : '技能不限'}</button>
          {skillsOpen && <div className="session-skills-popover" role="dialog" aria-label="会话技能白名单">
            <p className="session-skills-note">不勾选 = 不限技能；这里只管本会话，套用预设会被覆盖。</p>
            {skillError && <p className="session-skills-note error-label" role="alert">{skillError}</p>}
            {/* 重开时保留上一份清单（别闪成空白），只有第一次没有任何清单时才显示「正在读取」。 */}
            {skillLoading && !skillItems.length && <p className="session-skills-note">正在读取技能…</p>}
            {!!skillItems.length && <div className="session-skills-list">
              {skillItems.map((item, index) => <label className="session-skills-row" key={item.name} title={item.description || item.name}>
                <input type="checkbox" data-session-skill={item.name} ref={index === 0 ? skillFirst : undefined} checked={skillPicked.includes(item.name)} onChange={() => toggleSkill(item.name)}/>
                <span className="session-skills-name">{item.name}</span>
                {item.description && <small>{item.description}</small>}
              </label>)}
            </div>}
            {!skillLoading && !skillItems.length && <p className="session-skills-note">{skillError ? '技能清单没取到，稍后再试。' : '技能库里还没有技能：先去「技能」页建一个。'}</p>}
            <div className="session-skills-actions">
              <button type="button" className="button secondary" disabled={skillBusy} onClick={closeSkills}>取消</button>
              <button type="button" className="button primary" disabled={skillBusy || skillLoading} onClick={() => void saveSkills()}>{skillBusy ? '正在保存…' : '保存'}</button>
            </div>
          </div>}
        </div>
        <label className="select-control persona-top"><select aria-label="人设" value={personaId} disabled={pending} onChange={event => { if (writingSelection.current) return; setPersonaOverride(event.target.value); setError(''); void persist({ personaId: event.target.value }); }}>
          {!persona && <option value={personaId}>默认人设</option>}{personas.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}</select><ChevronDown size={12}/></label>
        <button className="icon-button inspect-toggle" onClick={() => onRight(!right)} title={right ? '收起检查器' : '打开检查器'} aria-expanded={right}><PanelRight size={17}/></button>
      </div></div>
      {dragging && <div className="drop-zone" aria-hidden="true"><ImagePlus size={22}/><strong>松开即可添加图片</strong><small>png / jpeg / webp / gif · 单张 ≤ 8 MB · 每条最多 6 张</small></div>}
      <div className={`chat-flow ${showWelcome ? 'empty-flow' : ''}`} ref={flow} onScroll={event => {
        if (programmatic.current) return; // 代码写入的 scrollTop 不参与 pinned 判定
        const el = event.currentTarget;
        if (el.scrollHeight - el.scrollTop - el.clientHeight < 48) pin(); else unpin();
      }} onWheel={event => { if (event.deltaY < 0) unpin(); }} onTouchStart={event => { touchY.current = event.touches[0]?.clientY; }} onTouchMove={event => {
        const y = event.touches[0]?.clientY;
        if (y === undefined) return;
        const start = touchY.current;
        touchY.current = y;
        if (start !== undefined && y > start + 1) unpin();
      }}>
        {showWelcome && <Welcome onPrompt={value => { setText(value); area.current?.focus(); }}/>}
        {(chat.loading || loading) && <div className="flow-status" aria-label="载入消息"><div className="skeleton"/><div className="skeleton"/><div className="skeleton"/></div>}
        {(initialError || hydrateError || chat.error) && <div className="message-error" role="alert"><CircleAlert size={16}/><span>{initialError || hydrateError || chat.error}</span><button className="button secondary" onClick={initialError || hydrateError ? onRetry : () => { if (id) void chat.reload(id); }}><RotateCcw size={14}/> 重新读取</button></div>}
        <div className="message-stack" aria-label="消息记录">{chat.messages.map(message => {
          if (message.foldedBlockId) {
            if (folded.has(message.foldedBlockId)) return null;
            folded.add(message.foldedBlockId);
            const block = chat.context?.blocks.find(b => b.startSeq <= message.seq && b.endSeq >= message.seq);
            return <button key={message.foldedBlockId} data-folded-id={message.foldedBlockId} className="chat-folded" onClick={() => onRight(true)}><Layers3 size={15}/><span>{block ? `上下文摘要 ${block.ref}` : '部分消息已折叠'}</span><small>{block ? `m${String(block.startSeq).padStart(5,'0')} – m${String(block.endSeq).padStart(5,'0')}` : '在检查器中展开'}</small></button>;
          }
          return represented.has(message.seq) ? null : <MessageView key={message.id} message={message} tools={owned.get(message.id)} traceId={persistedTrace(message) ?? chat.traceByMessage[message.id]} onTrace={selectTrace} showReasoning={settings?.showReasoning ?? true} canEdit={!blocked} onRegenerate={regenerate} onDelete={m => { setError(''); setConfirm({ message: m, action: 'remove' }); }} onDownload={download}/>;
        })}</div>
        {(chat.queuePosition !== undefined || chat.diagnostics.length > 0 || (chat.failure && chat.activeTraceId)) && <div className="trace-chat-diagnostics" role="log" aria-label="回合诊断">
          {chat.queuePosition !== undefined && <p className="trace-notice">排队中 · 位置 {chat.queuePosition}</p>}
          {chat.diagnostics.map((event, index) => <p key={`${event.turnId}-${index}`} className="trace-notice">{diagnosticText(event)}</p>)}
          {chat.activeTraceId && <button className="trace-message-link" type="button" onClick={() => selectTrace(chat.activeTraceId)}>查看回合 Trace</button>}
        </div>}
        {chat.failure && <div className="message-error" role="status"><CircleAlert size={16}/><span>{chat.failure}</span>{id && !chat.ownTurn && <button className="button secondary" onClick={() => void chat.reload(id)}><RotateCcw size={14}/> 重新读取</button>}</div>}
        {(chat.stopping || chat.recovering) && <div className="chat-progress" role="status"><span className="online-dot"/>{chat.stopping ? '已请求停止，正在等待确认…' : '正在核对已保存的消息…'}</div>}
      </div>
      <div className="composer-wrap">
        {flowUi.up && <button type="button" className={`chat-jump-bottom button secondary ${flowUi.unread > 0 ? 'has-unread' : ''}`} onClick={() => { pin(); stickToBottom(); }}><ArrowDown size={14}/> <span aria-live="polite">{flowUi.unread > 0 ? `回到底部 · ${flowUi.unread} 条` : '回到底部'}</span></button>}
        {configurationError && <p className="chat-config-error error-label">{configurationError}<button type="button" className="button secondary" onClick={onRetryConfiguration}>重新读取模型与人设</button></p>}
        {commandOpen && <div className="composer-commands" role="listbox" aria-label="插件指令">
          {commandMatches.map(item => <button key={`${item.plugin}/${item.name}`} type="button" role="option" aria-selected={false} className="composer-command" title={item.description || item.tool}
            onMouseDown={event => { event.preventDefault(); applyCommand(item.name); }}>
            <span className="composer-command-name">/{item.name}</span>
            {(item.args?.length ?? 0) > 0 && <span className="composer-command-args">{item.args!.map(arg => `<${arg}>`).join(' ')}</span>}
            <span className="composer-command-desc">{item.description || item.tool}</span>
            <span className="composer-command-plugin">{item.plugin}</span>
          </button>)}
        </div>}
        <form className="composer glass" onSubmit={event => { event.preventDefault(); void send(); }}>
          {(images.length > 0 || attachments.length > 0) && <div className="attachment-list composer-files">
            {images.map((image, index) => <span className="file-chip image-chip" key={`${image.name}-${index}`}>
              <img className="composer-thumb" src={image.dataUrl} alt={image.name} width={64} height={64}/>
              <span className="image-meta"><strong title={image.name}>{image.name}</strong><small>{image.width}×{image.height} · {formatBytes(image.bytes)}</small></span>
              <button type="button" className="icon-button" title={`移除 ${image.name}`} onClick={() => removeImage(index)}><X size={13}/></button>
            </span>)}
            {attachments.map((part, index) => {
              const name = 'name' in part ? part.name || '附件' : '附件';
              return <span className="file-chip" key={`${name}-${index}`}><FileText size={14}/><span>{name}</span><button type="button" className="icon-button" title={`移除 ${name}`} onClick={() => setAttachments(items => items.filter((_, i) => i !== index))}><X size={13}/></button></span>;
            })}
          </div>}
          <textarea aria-label="输入消息" placeholder={archived ? '会话已归档；恢复后可继续对话' : '输入消息，开始一个想法…支持粘贴或拖拽图片'} disabled={archived} ref={area} value={text} rows={2} onChange={event => { setText(event.target.value); setCommandClosed(false); }} onPaste={event => {
            const files = Array.from(event.clipboardData?.files ?? []);
            if (files.length) { event.preventDefault(); void attachFiles(files); }
          }} onKeyDown={event => {
            if (event.key === 'Escape' && commandOpen) { event.preventDefault(); event.stopPropagation(); setCommandClosed(true); return; }
            if (!event.nativeEvent.isComposing && event.keyCode !== 229 && !event.repeat && event.key === 'Enter' && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) { event.preventDefault(); void send(); }
          }}/>
          <div className="composer-actions"><div className="composer-controls">
            <button className="icon-button attachment-button" type="button" title="添加图片或文件" disabled={readingFiles || blocked} onClick={() => fileInput.current?.click()}><Paperclip size={17}/></button>
            <input type="file" multiple accept="image/png,image/jpeg,image/webp,image/gif,*/*" hidden ref={fileInput} onChange={event => { const files = Array.from(event.currentTarget.files ?? []); event.currentTarget.value = ''; if (files.length) void attachFiles(files); }}/>
            {recognizable && <button className={`icon-button mic-button ${recording ? 'recording' : ''}`} type="button" title={recording ? '停止语音输入' : '语音输入（中文）'} aria-pressed={recording} disabled={blocked} onClick={toggleRecording}><Mic size={17}/></button>}
            <i className="composer-divider"/>
            <label className="select-control model-select"><span className="model-dot"/><select aria-label="模型" value={selected ? modelKey(selected.providerId, selected.spec.id) : ''} disabled={pending} onChange={event => {
              if (writingSelection.current) return;
              const value = available.find(m => modelKey(m.providerId, m.spec.id) === event.target.value);
              if (value) { setModelOverride(event.target.value); setError(''); void persist({ providerId: value.providerId, modelId: value.spec.id }); }
            }}>{!available.length && <option value="">默认模型</option>}{available.map(m => <option value={modelKey(m.providerId, m.spec.id)} key={modelKey(m.providerId, m.spec.id)}>{m.spec.displayName}</option>)}</select><ChevronDown size={12}/></label>
          </div><div className="composer-controls composer-right">
            <label className="select-control approval-select" title="自动：按生效人设规则；询问审批：危险工具需确认"><Shield size={14}/><select aria-label="审批模式" value={mode} onChange={event => { const next = event.target.value as ApprovalMode; setMode(next); localStorage.setItem('lumen_approval_mode', next); }} disabled={pending}>{modes.map(m => <option key={m.id} value={m.id}>{m.name}</option>)}</select><ChevronDown size={12}/></label>
            {chat.streaming && id ? <button type="button" className="send-button stop-button" title="停止生成 (Esc)" disabled={chat.stopping} onClick={() => void chat.stop(id)}><Square size={14} fill="currentColor"/></button> : <button type="submit" className="send-button" title="发送消息 (Enter / ⌘Enter)" disabled={blocked || readingFiles || !(text.trim() || images.length || attachments.length)}><ArrowUp size={19}/></button>}
          </div></div>
        </form>{error && !confirm && <p className="error-label" role="alert">{error}</p>}<div className="composer-foot"><LockKeyhole size={11}/> {readingFiles ? '正在处理附件…' : '本地保存 · Shift + Enter 换行'}</div>
      </div>
    </section>
    {right && <><button className="drawer-backdrop right-backdrop" aria-label="关闭检查器" onClick={() => onRight(false)}/><Inspector sessionId={id} context={chat.context} usage={chat.usage} tools={chat.tools} streaming={chat.streaming || chat.recovering} contextRevision={chat.contextRevision} traceRevision={chat.traceRevision} traceSelection={traceSelection} onSelectTrace={selectTrace} onClose={() => onRight(false)} onContextChange={context => { if (id) chat.setContext(id, context); }} onRefreshMessages={async () => { if (id) await chat.refreshMessages(id); }} onJumpToMessage={seq => { jump(seq); }}/></>}
    {confirm && !approvalOpen && <Modal title={confirm.action === 'remove' ? '删除消息' : '重新生成回复'} onClose={() => { if (!removing) { setConfirm(undefined); setError(''); } }} onEnter={() => void confirmAction()}><p className="muted">{confirm.action === 'remove' ? '该消息及其后的全部消息将被删除。' : '从这条回复重新生成会替换后续对话。'}</p>{error && <p className="error-label" role="alert">{error}</p>}<div className="modal-actions"><button data-focus className="button secondary" type="button" disabled={removing} onClick={() => { setConfirm(undefined); setError(''); }}>取消</button><button className={`button ${confirm.action === 'remove' ? 'danger' : 'primary'}`} type="button" disabled={removing || blocked} onClick={() => void confirmAction()}>{confirm.action === 'remove' ? '删除' : '重新生成'}</button></div></Modal>}
    {previewTarget && <PresetPreviewDialog target={previewTarget} data={preview} loading={previewLoading} loadError={previewLoadError} applyError={previewApplyError} busy={presetBusy} onClose={closePreview} onConfirm={() => void confirmPreset()}/>}
  </div>;
}
