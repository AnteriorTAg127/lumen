import { CircleAlert, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { Modal } from '../Modal';

export const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);

export function useSettingsResource<T>(load: () => Promise<T>) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState('');
  const [retryCount, setRetry] = useState(0);
  useEffect(() => {
    let alive = true;
    setError('');
    void load().then(value => { if (alive) setData(value); }).catch(error => { if (alive) setError(errorMessage(error)); });
    return () => { alive = false; };
  }, [load, retryCount]);
  return { data, setData, error, retry: () => setRetry(n => n + 1) };
}

type Notice = { text: string; error: boolean };
export function useSettingsAction() {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Notice>();
  const running = useRef(false);
  const run = async (task: () => Promise<string>) => {
    if (running.current) return false;
    running.current = true;
    setBusy(true); setNotice(undefined);
    try {
      setNotice({ text: await task(), error: false });
      return true;
    } catch (error) {
      setNotice({ text: errorMessage(error), error: true });
      return false;
    } finally {
      running.current = false;
      setBusy(false);
    }
  };
  return { busy, notice, run, clear: () => setNotice(undefined) };
}

export function SettingsNotice({ notice }: { notice?: Notice }) {
  return notice && <div className={`settings-status settings-feedback${notice.error ? ' error-label' : ''}`} role={notice.error ? 'alert' : 'status'}>{notice.error && <CircleAlert size={15}/>}{notice.text}</div>;
}

export function SettingsLoading({ label }: { label: string }) {
  return <div className="page-card" aria-busy="true" aria-label={label}><div className="skeleton"/></div>;
}

export function SettingsError({ error, retry }: { error: string; retry: () => void }) {
  return <div className="page-card error-label settings-feedback" role="alert"><CircleAlert size={16}/>{error}<button type="button" className="button secondary" onClick={retry}>重试</button></div>;
}

export function DeleteConfirmation({ title, description, action, onClose, onConfirm }: {
  title: string; description: string; action: ReturnType<typeof useSettingsAction>; onClose: () => void; onConfirm: () => Promise<string>;
}) {
  const close = () => { if (!action.busy) onClose(); };
  return <Modal title={title} onClose={close}>
    <p className="settings-modal-copy">{description}</p>
    {action.notice?.error && <SettingsNotice notice={action.notice}/>}
    <div className="form-actions"><button data-focus type="button" className="button secondary" disabled={action.busy} onClick={close}>取消</button>
      <button type="button" className="button secondary settings-danger" disabled={action.busy} onClick={async () => { if (await action.run(onConfirm)) onClose(); }}><Trash2 size={15}/>{action.busy ? '正在处理…' : '确认'}</button></div>
  </Modal>;
}
