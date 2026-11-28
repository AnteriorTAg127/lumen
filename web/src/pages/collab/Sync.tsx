import { Check, Download, FolderOpen, PackageOpen, Send, Upload } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api } from '../../lib/api';
import { collabApi, saveBlob } from '../../lib/collabApi';
import type { Device, SyncBundle, SyncExportResult, SyncImportResult } from '../../lib/types.collab';
import { Badge, Empty, ErrorLine, Field, Loading, relativeTime, requestError, sizeText, useNow, useResource } from './shared';

const readBase64 = (file: File) => new Promise<string>((resolve, reject) => {
  const reader = new FileReader();
  reader.onload = () => {
    const text = typeof reader.result === 'string' ? reader.result : '';
    resolve(text.includes(',') ? text.slice(text.indexOf(',') + 1) : text);
  };
  reader.onerror = () => reject(new Error('读取文件失败'));
  reader.readAsDataURL(file);
});

const bundleTone = (status: SyncBundle['status']) => status === 'applied' ? 'success' : status === 'failed' ? 'danger' : 'neutral';
const bundleStatus: Record<SyncBundle['status'], string> = { ready: '就绪', applied: '已应用', failed: '失败' };

export function SyncPanel({ devices, onNotice }: { devices: Device[]; onNotice: (text: string) => void }) {
  const sessions = useResource('collab:sessions', () => api.sessions(true));
  const [sessionId, setSessionId] = useState('');
  const [deviceId, setDeviceId] = useState('');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [result, setResult] = useState<SyncExportResult>();
  const [pushed, setPushed] = useState('');
  const now = useNow(10_000);
  const bundles = useResource(`collab:bundles:${sessionId}`, signal => collabApi.bundles(sessionId || undefined, 10, signal));
  const [file, setFile] = useState<File | null>(null);
  const [mergeInto, setMergeInto] = useState('');
  const [importResult, setImportResult] = useState<SyncImportResult>();
  const input = useRef<HTMLInputElement>(null);
  const peers = devices.filter(device => device.role === 'peer' && !device.revokedAt);
  const deviceName = peers.find(device => device.id === deviceId)?.name ?? '';

  useEffect(() => {
    if (!sessions.data?.length || sessionId) return;
    setSessionId(sessions.data[0]!.id);
  }, [sessions.data, sessionId]);
  useEffect(() => { setResult(undefined); setPushed(''); }, [sessionId]);

  const run = async (label: string, action: () => Promise<void>) => {
    if (busy) return;
    setBusy(label); setError('');
    try { await action(); }
    catch (cause) { setError(requestError(cause)); }
    finally { setBusy(''); }
  };

  const exportBundle = () => void run('export', async () => {
    const bundle = await collabApi.exportBundle(sessionId, deviceId || undefined);
    setResult(bundle);
    setPushed('');
    bundles.reload();
    onNotice('已生成同步包，可下载或直接推送');
  });

  const download = (id: string) => void run(`download:${id}`, async () => {
    const blob = await collabApi.downloadBundle(id);
    saveBlob(blob, `${id}.lumen`);
  });

  const push = () => void run('push', async () => {
    if (!result || !deviceId) return;
    await collabApi.push(result.bundleId, deviceId);
    setPushed(`已推送到 ${deviceName}`);
    bundles.reload();
    onNotice(`同步包已推送到 ${deviceName}`);
  });

  const runImport = () => void run('import', async () => {
    if (!file) { setError('先选择一个 .lumen 同步包'); return; }
    if (file.size > 32 * 1024 * 1024) { setError('同步包不能超过 32 MB'); return; }
    const bundleBase64 = await readBase64(file);
    const imported = await collabApi.importBundle({ bundleBase64, mergeInto: mergeInto || undefined });
    setImportResult(imported);
    setFile(null);
    if (input.current) input.current.value = '';
    bundles.reload();
    onNotice(imported.created ? '已从一个同步包新建会话' : '已把同步包合并进会话');
  });

  const pick = (next: File | null) => {
    setImportResult(undefined);
    setError('');
    if (next && !/\.lumen$/i.test(next.name)) { setError('请选择 .lumen 结尾的同步包'); return; }
    setFile(next);
  };

  return <div className="collab-sync">
    <section className="collab-card">
      <header className="collab-card-head"><div><h2>导出会话</h2><p className="muted">导出成一个可搬运的同步包；带共享密钥的设备可以直接推送。</p></div></header>
      {sessions.loading && <Loading label="正在读取会话…"/>}
      <ErrorLine message={sessions.error} onRetry={sessions.reload}/>
      {sessions.data && sessions.data.length === 0 && <Empty title="还没有会话" hint="先在「工作台」里创建或导入一个会话，再回来导出。"/>}
      {!!sessions.data?.length && <div className="collab-form-grid">
        <Field label="会话">
          <select value={sessionId} onChange={event => setSessionId(event.target.value)}>
            {sessions.data.map(session => <option key={session.id} value={session.id}>{session.title || '未命名会话'} · {session.messageCount} 条</option>)}
          </select>
        </Field>
        <Field label="目标设备" hint="留空则只做本地备份">
          <select value={deviceId} onChange={event => setDeviceId(event.target.value)}>
            <option value="">不指定（本地备份）</option>
            {peers.map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
          </select>
        </Field>
        <div className="collab-form-action">
          <button type="button" className="button primary" disabled={!sessionId || busy === 'export'} onClick={exportBundle}>
            <PackageOpen size={14}/>{busy === 'export' ? '导出中…' : '导出'}
          </button>
        </div>
      </div>}
      {peers.length === 0 && sessions.data?.length ? <p className="collab-note">还没有可用对端：先在「配对」里配对一台设备，才能推送。</p> : null}

      {result && <div className="collab-result">
        <div className="collab-between"><strong>同步包已生成</strong><Badge tone="success">ready</Badge></div>
        <dl className="collab-meta">
          <div><dt>Bundle</dt><dd><code>{result.bundleId}</code></dd></div>
          <div><dt>大小</dt><dd>{sizeText(result.bytes)}</dd></div>
          <div><dt>sha256</dt><dd><code>{result.sha256.slice(0, 12)}</code></dd></div>
          <div><dt>创建</dt><dd>{relativeTime(result.createdAt, now)}</dd></div>
        </dl>
        <div className="collab-actions">
          <button type="button" className="button secondary" disabled={busy === `download:${result.bundleId}`} onClick={() => download(result.bundleId)}>
            <Download size={14}/>{busy === `download:${result.bundleId}` ? '下载中…' : '下载 .lumen'}
          </button>
          <button type="button" className="button secondary" disabled={!deviceId || busy === 'push'} onClick={push}>
            <Send size={14}/>{busy === 'push' ? '推送中…' : deviceId ? `推送到 ${deviceName}` : '选择设备后可推送'}
          </button>
        </div>
        {pushed && <p className="collab-ok" role="status"><Check size={14}/>{pushed}</p>}
      </div>}
      <ErrorLine message={error}/>
    </section>

    <section className="collab-card">
      <header className="collab-card-head"><div><h2>导入同步包</h2><p className="muted">选择对方给的 .lumen 文件；可以新建会话，也可以合并进已有会话。</p></div></header>
      <div className="collab-form-grid">
        <Field label="同步包">
          <div className="collab-file">
            <button type="button" className="button secondary" onClick={() => input.current?.click()}>
              <PackageOpen size={14}/>{file ? '重新选择' : '选择文件…'}
            </button>
            <span className="muted" title={file?.name}>{file ? file.name : '未选择 .lumen 文件'}</span>
            <input ref={input} type="file" accept=".lumen,application/octet-stream" onChange={event => pick(event.target.files?.[0] ?? null)} hidden/>
          </div>
        </Field>
        <Field label="合并进会话" hint="留空则新建">
          <select value={mergeInto} onChange={event => setMergeInto(event.target.value)}>
            <option value="">新建会话</option>
            {(sessions.data ?? []).map(session => <option key={session.id} value={session.id}>{session.title || '未命名会话'}</option>)}
          </select>
        </Field>
        <div className="collab-form-action">
          <button type="button" className="button primary" disabled={!file || busy === 'import'} onClick={runImport}>
            <Upload size={14}/>{busy === 'import' ? '导入中…' : '导入'}
          </button>
        </div>
      </div>
      {file && <p className="collab-note">已选择 <code>{file.name}</code> · {sizeText(file.size)}</p>}
      {importResult && <div className="collab-result">
        <div className="collab-between"><strong>{importResult.created ? '新建了会话' : '合并进了已有会话'}</strong><Badge tone="success">已导入</Badge></div>
        <dl className="collab-meta">
          <div><dt>消息</dt><dd>{importResult.messages} 条</dd></div>
          <div><dt>跳过</dt><dd>{importResult.skipped} 条</dd></div>
          <div><dt>冲突</dt><dd>{importResult.conflicts} 条</dd></div>
          <div><dt>上下文块</dt><dd>{importResult.blocks}</dd></div>
          <div><dt>记忆</dt><dd>{importResult.memories}</dd></div>
          <div><dt>来源</dt><dd>{importResult.source.name} · {importResult.source.platform}</dd></div>
        </dl>
        <div className="collab-actions">
          <a className="button secondary" href={`/?session=${encodeURIComponent(importResult.sessionId)}`}><FolderOpen size={14}/>打开会话</a>
          {importResult.conflicts > 0 && <span className="collab-note">有 {importResult.conflicts} 条冲突，去「冲突」页处理。</span>}
        </div>
      </div>}
    </section>

    <section className="collab-card">
      <header className="collab-card-head"><div><h2>最近同步包</h2><p className="muted">最近 10 条记录（导出与导入都会留痕）</p></div>
        <button type="button" className="collab-link" onClick={bundles.reload}>刷新</button></header>
      {bundles.loading && <Loading label="正在读取同步包…"/>}
      <ErrorLine message={bundles.error} onRetry={bundles.reload}/>
      {bundles.data?.length === 0 && <Empty title="还没有同步包" hint="导出一个会话后，这里会显示方向、大小与状态。"/>}
      {!!bundles.data?.length && <ul className="collab-bundles">
        {bundles.data.map(bundle => <li key={bundle.id}>
          <Badge tone={bundle.direction === 'export' ? 'accent' : 'neutral'}>{bundle.direction === 'export' ? '导出' : '导入'}</Badge>
          <div className="collab-bundle-main">
            <code>{bundle.id}</code>
            <small className="muted">{bundle.message || '—'}</small>
          </div>
          <Badge tone={bundleTone(bundle.status)}>{bundleStatus[bundle.status] ?? bundle.status}</Badge>
          <span className="collab-bundle-size">{sizeText(bundle.bytes)}</span>
          <time className="muted" title={bundle.createdAt}>{relativeTime(bundle.createdAt, now)}</time>
          {bundle.direction === 'export' && <button type="button" className="icon-button" title="下载 .lumen" onClick={() => download(bundle.id)} disabled={busy === `download:${bundle.id}`}>
            <Download size={15}/>
          </button>}
        </li>)}
      </ul>}
    </section>
  </div>;
}

function directionHint() {
  return '（导出与导入都会留痕）';
}