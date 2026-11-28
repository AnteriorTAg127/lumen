/** 页内确认对话框（替代 window.confirm）：Esc / 取消按钮关闭，移除时显示错误。 */
import { CircleAlert, Trash2 } from 'lucide-react';
import { Modal } from '../../components/Modal';

export function ConfirmDialog({ title, description, confirmLabel, busy, error, onCancel, onConfirm }: {
  title: string;
  description: string;
  confirmLabel: string;
  busy: boolean;
  error: string;
  onCancel: () => void;
  onConfirm: () => void;
}): JSX.Element {
  const close = () => { if (!busy) onCancel(); };
  return <Modal title={title} onClose={close} className="models-dialog">
    <p className="models-dialog-copy">{description}</p>
    {error && <div className="models-banner is-error" role="alert"><CircleAlert size={15}/><span>{error}</span></div>}
    <div className="models-dialog-actions">
      <button type="button" className="models-button" data-focus disabled={busy} onClick={close}>取消</button>
      <button type="button" className="models-button is-danger" disabled={busy} onClick={onConfirm}>
        <Trash2 size={14}/>{busy ? '正在移除…' : confirmLabel}
      </button>
    </div>
  </Modal>;
}