import { Plus } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import type { McpServerInput, McpServerStatus } from '../../lib/types';
import { DeleteConfirmation, SettingsError, SettingsLoading, SettingsNotice, errorMessage, useSettingsAction, useSettingsResource } from './common';
import { approvalLabels, McpConfigEditor, McpServerEditor } from './McpEditors';
import './mcp.css';
const statuses = { connecting: '连接中', connected: '已连接', failed: '连接失败', disabled: '已停用' } as const;
const loadServers = () => api.mcpServers();
const loadConfig = async () => {
  const config = JSON.parse(await api.mcpConfig()) as { mcpServers: Record<string, Omit<McpServerInput, 'name'>> };
  return config.mcpServers;
};

type Dialog = { kind: 'server'; initial?: McpServerInput } | { kind: 'config'; sample?: boolean } | { kind: 'delete'; name: string };

export function McpSettings({ onChange }: { onChange?: () => void }) {
  const { data, setData, error, retry } = useSettingsResource(loadServers);
  const config = useSettingsResource(loadConfig);
  const action = useSettingsAction();
  const [dialog, setDialog] = useState<Dialog>();
  const [revision, setRevision] = useState(0);
  const ready = !!data && !error;
  const connecting = data?.some(server => server.status === 'connecting');

  useEffect(() => {
    if (!ready || action.busy || dialog) return;
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const delay = connecting ? 600 : 5000;
    const poll = async () => {
      try {
        const next = await api.mcpServers(abort.signal);
        if (!abort.signal.aborted) setData(next);
      } catch { /* Keep the last known status until the next poll. */ }
      if (!abort.signal.aborted) timer = setTimeout(poll, delay);
    };
    timer = setTimeout(poll, delay);
    return () => { clearTimeout(timer); abort.abort(); };
  }, [ready, connecting, action.busy, dialog, setData]);

  function changed(configChanged = true) {
    if (configChanged) config.retry();
    setRevision(value => value + 1);
    onChange?.();
  }
  function upsert(server: McpServerStatus) {
    setData(rows => rows?.some(row => row.name === server.name) ? rows.map(row => row.name === server.name ? server : row) : [...(rows ?? []), server]);
  }
  async function editable(name: string): Promise<McpServerInput> {
    const entries = await loadConfig();
    if (!Object.hasOwn(entries, name)) throw new Error(`配置中找不到「${name}」，请刷新列表后再试。`);
    return { ...entries[name], name };
  }
  function open(next: Dialog) { action.clear(); setDialog(next); }

  return <div className="settings-stack">
    <section className="page-card settings-form" aria-labelledby="mcp-settings-heading">
      <header className="settings-panel-header settings-panel-wrap">
        <h2 id="mcp-settings-heading">MCP 服务</h2>
        <div className="settings-toolbar">
          <button type="button" className="button secondary" disabled={action.busy} onClick={() => open({ kind: 'config' })}>高级：编辑 mcp.json</button>
          <button type="button" className="button primary" disabled={action.busy || !ready} onClick={() => open({ kind: 'server' })}><Plus size={15}/>新增服务</button>
        </div>
      </header>
      <p className="settings-help">连接本地 stdio 或远程 HTTP 服务，在对话和工具检查器中使用其提供的工具。</p>
      {ready && data.map(server => <McpServerCard key={server.name} server={server} revision={revision} busy={action.busy}
        approval={config.data && Object.hasOwn(config.data, server.name) ? config.data[server.name].approval ?? 'inherit' : undefined}
        onEdit={() => void action.run(async () => { open({ kind: 'server', initial: await editable(server.name) }); return ''; })}
        onToggle={() => void action.run(async () => {
          upsert(await api.createMcpServer({ ...await editable(server.name), enabled: !server.enabled }));
          changed(); return server.enabled ? '服务已停用' : '服务已启用';
        })}
        onReload={() => void action.run(async () => { upsert(await api.reloadMcpServer(server.name)); changed(false); return '已请求重连'; })}
        onDelete={() => open({ kind: 'delete', name: server.name })}/>) }
      {ready && data.length === 0 && <div className="mcp-empty"><p>还没有 MCP 服务，可新增服务或填入本地回显示例。</p><button type="button" className="button secondary" disabled={action.busy} onClick={() => open({ kind: 'config', sample: true })}>填入示例</button></div>}
      {ready && data.length > 0 && config.error && <div className="settings-feedback settings-help">审批配置读取失败：{config.error}<button type="button" className="button secondary" onClick={config.retry}>重试读取</button></div>}
      {!dialog && action.notice?.text && <SettingsNotice notice={action.notice}/>}
    </section>
    {error ? <SettingsError error={error} retry={retry}/> : !data && <SettingsLoading label="正在读取 MCP 服务"/>}
    {dialog?.kind === 'server' && <McpServerEditor initial={dialog.initial} existingNames={data?.map(server => server.name) ?? []} onClose={() => setDialog(undefined)} onSaved={server => { upsert(server); changed(); setDialog(undefined); }}/>}
    {dialog?.kind === 'config' && <McpConfigEditor sample={dialog.sample} onClose={() => setDialog(undefined)} onSaved={async rows => {
      setData(rows); changed(); setDialog(undefined);
      if (error) retry();
    }}/>}
    {dialog?.kind === 'delete' && <DeleteConfirmation title="删除 MCP 服务" description={`确认删除「${dialog.name}」？该服务提供的工具将从工作台移除。`} action={action}
      onClose={() => setDialog(undefined)} onConfirm={async () => {
        await api.deleteMcpServer(dialog.name); setData(rows => rows?.filter(row => row.name !== dialog.name)); changed(); return '服务已删除';
      }}/>}
  </div>;
}

function McpServerCard({ server, approval, revision, busy, onEdit, onToggle, onReload, onDelete }: {
  server: McpServerStatus; approval?: NonNullable<McpServerInput['approval']>; revision: number; busy: boolean;
  onEdit: () => void; onToggle: () => void; onReload: () => void; onDelete: () => void;
}) {
  const [showTools, setShowTools] = useState(false);
  return <article className="mcp-server-card">
    <header className="settings-panel-header settings-panel-wrap">
      <div className="mcp-server-meta"><strong>{server.name}</strong><code className="settings-tag">{server.transport}</code>
        <span className="mcp-status"><span aria-hidden="true" className={`mcp-status-dot ${server.status}`}/>{statuses[server.status]}</span>
        <span>{server.toolCount} 个工具</span><span className="settings-tag">审批：{approval ? approvalLabels[approval] : '—'}</span>
      </div>
      <div className="settings-toolbar mcp-card-actions">
        <button type="button" className="button secondary" disabled={busy} onClick={onEdit}>编辑</button>
        <button type="button" className="button secondary" disabled={busy} onClick={onToggle}>{server.enabled ? '停用' : '启用'}</button>
        <button type="button" className="button secondary" disabled={busy || !server.enabled} onClick={onReload}>重连</button>
        <button type="button" className="button secondary" aria-expanded={showTools} onClick={() => setShowTools(show => !show)}>{showTools ? '收起工具' : '查看工具'}</button>
        <button type="button" className="button secondary settings-danger" disabled={busy} onClick={onDelete}>删除</button>
      </div>
    </header>
    {(server.lastError || !!server.stderrTail?.length) && <details className="settings-disclosure">
      <summary>{server.lastError ? '最后错误' : '最近的标准错误输出'}</summary>
      <div className="settings-subfields">
        {server.lastError && <p className="error-label settings-feedback">{server.lastError}</p>}
        {!!server.stderrTail?.length && <><h3>stderr（末尾）</h3><pre className="settings-json" tabIndex={0}>{server.stderrTail.join('\n')}</pre></>}
      </div>
    </details>}
    {showTools && <McpToolList key={`${revision}:${server.status}:${server.toolCount}`} name={server.name}/>}
  </article>;
}

function McpToolList({ name }: { name: string }) {
  const [request, setRequest] = useState(0);
  const [state, setState] = useState<{ tools?: Awaited<ReturnType<typeof api.mcpServerTools>>; error?: string }>({});
  useEffect(() => {
    let active = true;
    void api.mcpServerTools(name).then(tools => { if (active) setState({ tools }); }, error => { if (active) setState({ error: errorMessage(error) }); });
    return () => { active = false; };
  }, [name, request]);
  if (state.error) return <SettingsError error={state.error} retry={() => { setState({}); setRequest(value => value + 1); }}/>;
  if (!state.tools) return <p className="settings-help" role="status">正在读取工具…</p>;
  if (!state.tools.length) return <p className="settings-help">该服务暂无可用工具。</p>;
  return <ul className="settings-plugin-tools">{state.tools.map(tool => <li key={tool.name}>
    <div className="mcp-server-meta"><code>{tool.source.tool}</code><span className="settings-tag">{tool.readOnly ? '只读' : '可写'}</span>{tool.dangerous && <span className="settings-tag settings-danger">危险操作</span>}</div>
    {tool.description && <p>{tool.description}</p>}
  </li>)}</ul>;
}
