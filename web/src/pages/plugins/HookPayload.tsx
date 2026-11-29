/**
 * 钩子试跑的「载荷」面板：三种取样方式（默认 / 手填 JSON / 当前会话里的真实调用）。
 *
 * 说明两点克制：
 * - **不提供任意 session id 输入框**：页面只认 URL 里的 `?session=` 或 `useSessions`
 *   存在 localStorage 里的那个会话，避免把「试跑」变成「读别人会话」的入口。
 * - **列表按工具名去重**：接口只带 `toolName`，所以列表里每一条都是该工具最近的一次调用，
 *   点哪条就重放哪条，不会出现「看着是旧的、实际取的是新的」。
 */
import { useCallback, useId, useMemo, useState } from 'react';
import { api } from '../../lib/api';
import type { Json, PluginHookCall, PluginHookTryInput, PluginHookTryResult } from '../../lib/types';
import './plugins.css';

/** 载荷来源的中文名（与后端 `PayloadSource::label()` 对齐）。 */
export const PAYLOAD_SOURCE_LABEL: Record<string, string> = {
  payload: '手填 JSON',
  audit: '审计记录',
  session: '会话',
  default: '默认载荷',
};

export type PayloadMode = 'default' | 'payload' | 'session';

/** 手填 JSON 的起始模板：把要测的字段一眼摆出来，比空白好写。 */
const DEFAULT_JSON = `{
  "hook": "tool.before",
  "tool": "time_now",
  "arguments": {},
  "sessionId": "cli"
}`;

/** 页面眼里的「当前会话」：`?session=` 优先，其次是 `useSessions` 写进 localStorage 的那个。 */
export function currentSessionId(): string {
  const fromUrl = new URLSearchParams(window.location.search).get('session');
  if (fromUrl) return fromUrl;
  try { return localStorage.getItem('lumen_session') ?? ''; } catch { return ''; }
}

/** 校验手填 JSON：只要求能解析；对象/数组/标量都能发（后端原样透传）。 */
function jsonProblem(text: string): string {
  if (!text.trim()) return '还没有填内容';
  try { JSON.parse(text); return ''; }
  catch (cause) { return cause instanceof Error ? cause.message : String(cause); }
}

function shortId(sessionId: string): string {
  return sessionId.slice(0, 8);
}

export function useHookPayload() {
  const sessionId = useMemo(currentSessionId, []);
  const [mode, setModeState] = useState<PayloadMode>('default');
  const [text, setText] = useState(DEFAULT_JSON);
  const [toolName, setToolName] = useState('');
  const [calls, setCalls] = useState<PluginHookCall[]>();
  const [callsError, setCallsError] = useState('');
  const [loading, setLoading] = useState(false);

  const loadCalls = useCallback(async () => {
    if (!sessionId || loading) return;
    setLoading(true); setCallsError('');
    try { setCalls((await api.pluginHookCalls(sessionId, 5)).calls); }
    catch (error) { setCalls(undefined); setCallsError(error instanceof Error ? error.message : String(error)); }
    finally { setLoading(false); }
  }, [sessionId, loading]);

  const setMode = (next: PayloadMode) => {
    setModeState(next);
    if (next === 'session' && calls === undefined && !loading) void loadCalls();
  };

  const jsonError = mode === 'payload' ? jsonProblem(text) : '';
  const invalid = Boolean(jsonError) || (mode === 'session' && !sessionId);

  /** 组装这次试跑的取样参数（`point` 决定会话取样怎么读）。 */
  const sample = (point: string): PluginHookTryInput => {
    if (mode === 'payload') return { payload: JSON.parse(text) as Json };
    if (mode === 'session') {
      return { fromSessionId: sessionId, ...(point.startsWith('tool.') && toolName ? { toolName } : {}) };
    }
    return {};
  };

  return {
    mode, setMode, text, setText, toolName, setToolName,
    sessionId, calls, callsError, loading, loadCalls,
    jsonError, invalid, sample,
  };
}

export type HookPayloadCtrl = ReturnType<typeof useHookPayload>;

/** 载荷面板本体：折叠时也能看到「这次用的来源 + 载荷开头」。 */
export function HookPayloadPanel({ ctrl, hooks, last }: {
  ctrl: HookPayloadCtrl;
  /** 插件声明的钩子点名字，用来判断有没有 `tool.*`。 */
  hooks: string[];
  /** 最近一次试跑结果：有就把来源与脱敏预览摊开。 */
  last?: PluginHookTryResult;
}) {
  const id = useId();
  const toolHooks = hooks.some(name => name.startsWith('tool.'));
  const source = last ? PAYLOAD_SOURCE_LABEL[last.source] ?? last.source : '默认载荷';
  const head = last?.payloadPreview ?? '';
  const summary = `载荷 · 来源：${source}${last?.source === 'session' && ctrl.sessionId ? ` ${shortId(ctrl.sessionId)}` : ''}${head ? ` · ${head.slice(0, 60)}${head.length > 60 ? '…' : ''}` : ''}`;

  return <details className="plugins-payload">
    <summary>{summary}</summary>
    <div className="plugins-payload-body">
      <div className="plugins-payload-modes" role="radiogroup" aria-label="载荷来源">
        <label><input type="radio" name={`${id}-mode`} checked={ctrl.mode === 'default'} onChange={() => ctrl.setMode('default')}/> 默认载荷</label>
        <label><input type="radio" name={`${id}-mode`} checked={ctrl.mode === 'payload'} onChange={() => ctrl.setMode('payload')}/> 手填 JSON</label>
        <label title={ctrl.sessionId ? '从当前会话的消息里取真实调用' : '页面没拿到当前会话'}>
          <input type="radio" name={`${id}-mode`} checked={ctrl.mode === 'session'} disabled={!ctrl.sessionId} onChange={() => ctrl.setMode('session')}/> 当前会话里的真实调用
        </label>
      </div>

      {ctrl.mode === 'payload' && <div className="plugins-payload-editor">
        <textarea className="plugins-payload-text" rows={7} spellCheck={false} aria-label="试跑载荷 JSON"
          value={ctrl.text} onChange={event => ctrl.setText(event.target.value)}/>
        {ctrl.jsonError
          ? <p className="error-label" role="alert">JSON 不合法：{ctrl.jsonError}（「试跑」按钮已禁用）</p>
          : <p className="plugins-hint">发出去的就是这段原文：对象、数组、标量都行。</p>}
      </div>}

      {ctrl.mode === 'session' && <div className="plugins-payload-session">
        {!ctrl.sessionId && <p className="plugins-hint">
          页面没拿到当前会话：URL 里没有 <code>?session=</code>，本地也没存过。先在对话页打开一个会话再来。
        </p>}
        {ctrl.sessionId && !toolHooks && <p className="plugins-hint">
          这个插件只声明了 <code>turn.*</code>：会话取样会取当前会话里最近一轮的用户 / 助手文本。
        </p>}
        {ctrl.sessionId && toolHooks && <>
          {ctrl.loading && <p className="plugins-hint">读取会话 {shortId(ctrl.sessionId)} 里的工具调用…</p>}
          {ctrl.callsError && <>
            <p className="error-label" role="alert">{ctrl.callsError}</p>
            <button type="button" className="plugins-button is-tiny" onClick={() => void ctrl.loadCalls()}>重试</button>
          </>}
          {!ctrl.loading && !ctrl.callsError && <div className="plugins-payload-calls" role="radiogroup" aria-label="选择要重放的调用">
            <label>
              <input type="radio" name={`${id}-call`} checked={!ctrl.toolName} onChange={() => ctrl.setToolName('')}/>
              最近一次任意工具调用
            </label>
            {(ctrl.calls ?? []).map(call => <label key={call.callId}>
              <input type="radio" name={`${id}-call`} checked={ctrl.toolName === call.tool} onChange={() => ctrl.setToolName(call.tool)}/>
              <code>{call.tool}</code>
              <small>m{String(call.messageSeq).padStart(5, '0')} · {call.preview}</small>
            </label>)}
          </div>}
          {!ctrl.loading && !ctrl.callsError && ctrl.calls?.length === 0 && <p className="plugins-hint">
            会话 {shortId(ctrl.sessionId)} 还没有工具调用：先在对话里真跑一次，再回来取样。
          </p>}
          {!ctrl.loading && <button type="button" className="plugins-button is-tiny" onClick={() => void ctrl.loadCalls()}>刷新列表</button>}
        </>}
      </div>}

      {last && <div className="plugins-payload-last">
        <p className="plugins-hint">这次用的是「{source}」：{last.payloadNote || '没有额外说明'}</p>
        <pre className="plugins-payload-preview">{last.payloadPreview || '（空）'}</pre>
      </div>}

      <p className="plugins-hint">
        预览已脱敏：<code>sk-…</code> 令牌与 <code>key=</code> / <code>token=</code> 的值打码成 <code>••••</code>。
        试跑只执行插件的钩子，不执行真实工具，也不写审计。
      </p>
    </div>
  </details>;
}