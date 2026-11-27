import { X } from 'lucide-react';
import { useEffect, useId, useRef, type ReactNode } from 'react';
export function Modal({ title, children, onClose, onEnter, explicit = false, className }: { title: string; children: ReactNode; onClose: () => void; onEnter?: () => void; explicit?: boolean; className?: string }) {
  const label = useId();
  const panel = useRef<HTMLDivElement>(null);
  const actions = useRef({ onClose, onEnter });
  actions.current = { onClose, onEnter };
  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    const focusable = () => [...(panel.current?.querySelectorAll<HTMLElement>('button:not([disabled]), a[href], input:not([disabled]), textarea:not([disabled]), select:not([disabled]), [tabindex="0"]') ?? [])];
    (panel.current?.querySelector<HTMLElement>('[data-focus]') ?? focusable()[0] ?? panel.current)?.focus();
    const key = (event: KeyboardEvent) => {
      if (event.isComposing || event.repeat && event.key !== 'Tab') return;
      if (event.key === 'Escape') { event.preventDefault(); event.stopImmediatePropagation(); actions.current.onClose(); }
      if (event.key === 'Enter' && actions.current.onEnter && !event.isComposing && !(event.target instanceof HTMLButtonElement || event.target instanceof HTMLTextAreaElement)) { event.preventDefault(); actions.current.onEnter(); }
      if (event.key === 'Tab') { const items = focusable(); const first = items[0]; const last = items.at(-1); if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last?.focus(); } else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first?.focus(); } }
    };
    document.addEventListener('keydown', key, true);
    return () => { document.removeEventListener('keydown', key, true); previous?.focus(); };
  }, []);
  return <div className="modal-overlay" onMouseDown={event => {if (!explicit && event.target === event.currentTarget) onClose();}}><div ref={panel} className={`modal glass${className ? ` ${className}` : ''}`} role="dialog" aria-modal="true" aria-labelledby={label} tabIndex={-1}><header><h2 id={label}>{title}</h2>{!explicit && <button className="icon-button" title="关闭弹窗" onClick={onClose}><X size={18}/></button>}</header>{children}</div></div>;
}
