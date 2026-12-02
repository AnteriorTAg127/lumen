import { useEffect, useRef } from 'react';
import { X } from 'lucide-react';
import type { AgentPreset, PresetChangeValue, PresetPreview } from '../lib/types';

export type PresetPreviewDialogProps = {
  /** 用户点中的那一条预设（标题用它的名字；预览没回来时也能显示）。 */
  target: AgentPreset;
  /** 预览结果；`undefined` 表示还在算。 */
  data: PresetPreview | undefined;
  /** 预览请求进行中。 */
  loading: boolean;
  /** 预览请求失败：弹窗内显示这段文字，只留「关闭」。 */
  loadError: string;
  /** 真正套用失败：弹窗不关，在底部显示这段文字。 */
  applyError: string;
  /** 套用请求进行中：按钮变「正在套用…」，同时锁住关闭动作。 */
  busy: boolean;
  onClose: () => void;
  onConfirm: () => void;
};

/** 值渲染：`null` → `—`，数组 → 逗号连接（空数组 → `（空）`），数字/字符串原样。 */
function asText(value: PresetChangeValue): string {
  if (value === null || value === undefined) return '—';
  if (Array.isArray(value)) return value.length ? value.join(', ') : '（空）';
  return String(value);
}

/**
 * 「套用预设」确认弹窗：先展示 `before → after` 的差异，用户点「确认套用」才写会话。
 * 自己管 role=dialog / aria-label 与焦点（`Modal` 只支持 aria-labelledby，且 Enter 会直通确认）。
 */
export function PresetPreviewDialog({
  target, data, loading, loadError, applyError, busy, onClose, onConfirm,
}: PresetPreviewDialogProps) {
  const boxRef = useRef<HTMLDivElement>(null);
  const confirmRef = useRef<HTMLButtonElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  // 打开期间记住原来的焦点位置，卸载时还回去（由 ChatPage 传进来的触发按钮接）。
  const previous = useRef<Element | null>(typeof document === 'undefined' ? null : document.activeElement);

  // 有结果就把焦点送进「确认套用」；还在算或失败时先落在关闭按钮上，键盘不会掉到弹窗外面。
  useEffect(() => {
    if (loading) closeRef.current?.focus();
    else if (loadError) closeRef.current?.focus();
    else confirmRef.current?.focus();
  }, [loading, loadError, data]);

  useEffect(() => {
    const previousElement = previous.current;
    return () => {
      const node = previousElement as HTMLElement | null;
      if (node && typeof node.focus === 'function' && node.isConnected) node.focus();
    };
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopImmediatePropagation();
        onClose();
        return;
      }
      if (event.key !== 'Tab' || !boxRef.current) return;
      // 焦点圈在弹窗里，别 Tab 到背后的会话列表去。
      const focusable = [...boxRef.current.querySelectorAll<HTMLElement>('button:not([disabled])')];
      if (!focusable.length) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      } else if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      }
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [onClose]);

  const changes = data?.changes ?? [];
  const hasChanges = changes.length > 0;

  return (
    <div
      className="modal-overlay preset-preview-overlay"
      onMouseDown={event => {
        // 点空白关闭；套用进行中不许溜走。
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div
        className="modal glass preset-preview"
        role="dialog"
        aria-label="套用预设预览"
        aria-modal="true"
        ref={boxRef}
      >
        <header className="preset-preview-head">
          <h2 className="preset-preview-title">套用「{target.name}」</h2>
          <button
            type="button"
            className="icon-button"
            aria-label="关闭预设预览"
            ref={closeRef}
            onClick={onClose}
            disabled={busy}
          >
            <X size={14} aria-hidden />
          </button>
        </header>
        <p className="preset-preview-note">下面是这次会改的配置，确认后才会写进会话</p>
        {loading && <p className="preset-preview-loading" role="status">正在算差异…</p>}
        {!loading && loadError && <p className="preset-preview-error" role="alert">{loadError}</p>}
        {!loading && !loadError && data && (
          <>
            {data.notice && <p className="preset-preview-notice">{data.notice}</p>}
            {hasChanges ? (
              <div className="preset-preview-table-wrap">
                <table className="preset-preview-table">
                  <thead>
                    <tr>
                      <th scope="col">配置项</th>
                      <th scope="col">变化</th>
                    </tr>
                  </thead>
                  <tbody>
                    {changes.map(change => (
                      <tr key={`${change.field}:${change.label}`} data-preset-change={change.field}>
                        <th scope="row" className="preset-preview-field">{change.label}</th>
                        <td className="preset-preview-value">
                          <span className="preset-preview-before">{asText(change.before)}</span>
                          <span className="preset-preview-arrow" aria-hidden>→</span>
                          <span className="preset-preview-after">{asText(change.after)}</span>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <p className="preset-preview-empty" data-preset-empty>这套配置和当前会话一致，套用不会改动任何东西</p>
            )}
          </>
        )}
        {applyError && <p className="preset-preview-error" role="alert">{applyError}</p>}
        <div className="modal-actions preset-preview-actions">
          {loadError && !data ? (
            <button type="button" className="button secondary" onClick={onClose}>关闭</button>
          ) : (
            <>
              <button type="button" className="button secondary" onClick={onClose} disabled={busy}>取消</button>
              <button
                type="button"
                className="button primary"
                data-preset-confirm
                ref={confirmRef}
                onClick={onConfirm}
                disabled={busy || loading || !data}
              >
                {busy ? '正在套用…' : '确认套用'}
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
