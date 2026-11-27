import { useEffect, useState, type FormEvent } from 'react';
import { api } from '../../lib/api';
import type { McpServerInput, McpServerStatus } from '../../lib/types';
import { Modal } from '../Modal';
import { SettingsNotice, errorMessage, useSettingsAction } from './common';

const echoSample = '{"mcpServers":{"echo":{"command":"python3","args":["/home/baifeng/dsh/rust/rust-chat/crates/lumen-mcp/tests/fixtures/mcp_echo.py"],"approval":"inherit"}}}';
export const approvalLabels = { inherit: '跟随会话', auto: '自动', ask: '询问', read_only: '只读' } as const;
type Approval = keyof typeof approvalLabels;
type Transport = McpServerStatus['transport'];
type Pair = { id: number; key: string; value: string };
type FormErrors = Partial<Record<'name' | 'command' | 'url' | 'pairs', string>>;
let nextPairId = 0;
const pair = (key = '', value = ''): Pair => ({ id: nextPairId++, key, value });
const pairsFrom = (values: Record<string, string> = {}) => Object.entries(values).map(([key, value]) => pair(key, value));

export function McpServerEditor({ initial, existingNames, onClose, onSaved }: {
  initial?: McpServerInput; existingNames: string[]; onClose: () => void; onSaved: (status: McpServerStatus) => void;
}) {
  const [name, setName] = useState(initial?.name ?? '');
  const [transport, setTransport] = useState<Transport>(initial?.url !== undefined ? 'http' : 'stdio');
  const [command, setCommand] = useState(initial?.command ?? '');
  const [args, setArgs] = useState(initial?.args?.join('\n') ?? '');
  const [env, setEnv] = useState(() => pairsFrom(initial?.env));
  const [cwd, setCwd] = useState(initial?.cwd ?? '');
  const [url, setUrl] = useState(initial?.url ?? '');
  const [headers, setHeaders] = useState(() => pairsFrom(initial?.headers));
  const [enabled, setEnabled] = useState(initial?.enabled ?? true);
  const [approval, setApproval] = useState(initial?.approval ?? 'inherit');
  const [errors, setErrors] = useState<FormErrors>({});
  const action = useSettingsAction();
  const close = () => { if (!action.busy) onClose(); };
  function clear(field: keyof FormErrors) { setErrors(previous => ({ ...previous, [field]: undefined })); }
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (action.busy) return;
    action.clear();
    const errors: FormErrors = {};
    if (!/^[A-Za-z0-9_-]+$/.test(name)) errors.name = '名称只允许英文字母、数字、下划线和连字符。';
    else if (!initial && existingNames.includes(name)) errors.name = '已有同名服务，请在列表中编辑。';
    if (transport === 'stdio' && !command.trim()) errors.command = '请输入启动命令。';
    if (transport === 'http' && !url.trim()) errors.url = '请输入服务 URL。';
    const activePairs = (transport === 'stdio' ? env : headers).filter(row => row.key || row.value);
    const keys = activePairs.map(row => transport === 'http' ? row.key.trim().toLowerCase() : row.key.trim());
    if (keys.some(key => !key)) errors.pairs = '有值的条目须填写键名。';
    else if (new Set(keys).size !== keys.length) errors.pairs = '键名有重复，请修改后再保存。';
    setErrors(errors);
    if (Object.keys(errors).length) return;

    const values = Object.fromEntries(activePairs.map(row => [row.key.trim(), row.value]));
    const payload: McpServerInput = { name, enabled, approval, ...(transport === 'stdio'
      ? { command, args: initial?.args?.join('\n') === args ? initial.args : args ? args.split(/\r?\n/) : [], env: values, cwd: cwd || undefined }
      : { url: url.trim(), headers: values }) };
    let result: McpServerStatus | undefined;
    if (await action.run(async () => { result = await api.createMcpServer(payload); return '服务配置已保存'; }) && result) onSaved(result);
  }

  return <Modal title={initial ? '编辑 MCP 服务' : '新增 MCP 服务'} className="mcp-modal" onClose={close}>
    <form className="settings-form" onSubmit={event => void submit(event)} noValidate>
      <fieldset className="settings-fields" disabled={action.busy}>
        <div className="settings-columns">
          <label className="field">名称<input data-focus={!initial || undefined} value={name} readOnly={!!initial} aria-invalid={!!errors.name} onChange={event => { setName(event.target.value); clear('name'); }}/><FieldError text={errors.name}/></label>
          <label className="field">传输方式<select data-focus={!!initial || undefined} value={transport} onChange={event => { setTransport(event.target.value as Transport); clear('pairs'); }}><option value="stdio">stdio · 本地进程</option><option value="http">http · 远程服务</option></select></label>
        </div>
        {transport === 'stdio' ? <>
          <div className="settings-columns">
            <label className="field">启动命令<input value={command} placeholder="python3" aria-invalid={!!errors.command} onChange={event => { setCommand(event.target.value); clear('command'); }}/><FieldError text={errors.command}/></label>
            <label className="field">工作目录（可选）<input value={cwd} placeholder="/path/to/project" onChange={event => setCwd(event.target.value)}/></label>
          </div>
          <label className="field">启动参数（每行一个）<textarea className="mcp-monospace" rows={3} spellCheck={false} value={args} onChange={event => setArgs(event.target.value)}/></label>
          <KeyValues key="env" label="环境变量" rows={env} onChange={rows => { setEnv(rows); clear('pairs'); }} error={errors.pairs}/>
        </> : <>
          <label className="field">服务 URL<input type="url" value={url} placeholder="https://example.com/mcp" aria-invalid={!!errors.url} onChange={event => { setUrl(event.target.value); clear('url'); }}/><FieldError text={errors.url}/></label>
          <KeyValues key="headers" label="请求头" rows={headers} onChange={rows => { setHeaders(rows); clear('pairs'); }} error={errors.pairs}/>
        </>}
        <div className="settings-columns mcp-options">
          <label className="field">审批策略<select value={approval} onChange={event => setApproval(event.target.value as Approval)}>{Object.entries(approvalLabels).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></label>
          <label className="toggle-field"><input type="checkbox" checked={enabled} onChange={event => setEnabled(event.target.checked)}/>启用服务</label>
        </div>
      </fieldset>
      <SettingsNotice notice={action.notice}/>
      <div className="form-actions"><button type="button" className="button secondary" disabled={action.busy} onClick={close}>取消</button><button type="submit" className="button primary" disabled={action.busy}>{action.busy ? '正在保存…' : '保存服务'}</button></div>
    </form>
  </Modal>;
}

function FieldError({ text }: { text?: string }) {
  return text && <small className="error-label" role="alert">{text}</small>;
}

function KeyValues({ label, rows, onChange, error }: { label: string; rows: Pair[]; onChange: (next: Pair[]) => void; error?: string }) {
  function update(id: number, field: 'key' | 'value', value: string) {
    onChange(rows.map(row => row.id === id ? { ...row, [field]: value } : row));
  }
  return <fieldset className="mcp-key-values">
    <legend>{label}（可选）</legend>
    {rows.map((row, index) => <div className="mcp-key-row" key={row.id}>
      <label className="field"><input aria-label={`${label} ${index + 1} 键`} placeholder="键" value={row.key} onChange={event => update(row.id, 'key', event.target.value)}/></label>
      <label className="field"><input aria-label={`${label} ${index + 1} 值`} placeholder="值" type="password" autoComplete="off" value={row.value} onChange={event => update(row.id, 'value', event.target.value)}/></label>
      <button type="button" className="button secondary settings-danger" aria-label={`移除${label}第 ${index + 1} 行`} onClick={() => onChange(rows.filter(item => item.id !== row.id))}>移除</button>
    </div>)}
    <FieldError text={error}/>
    <button type="button" className="button secondary" onClick={() => onChange([...rows, pair()])}>添加{label}</button>
  </fieldset>;
}

export function McpConfigEditor({ sample, onClose, onSaved }: {
  sample?: boolean; onClose: () => void; onSaved: (statuses: McpServerStatus[]) => void;
}) {
  const [text, setText] = useState(sample ? echoSample : '');
  const [loaded, setLoaded] = useState(!!sample);
  const [loadError, setLoadError] = useState('');
  const [retry, setRetry] = useState(0);
  const [invalid, setInvalid] = useState('');
  const action = useSettingsAction();
  useEffect(() => {
    if (sample) return;
    let active = true;
    void api.mcpConfig().then(text => { if (active) { setText(text); setLoaded(true); } }, error => { if (active) setLoadError(errorMessage(error)); });
    return () => { active = false; };
  }, [sample, retry]);
  const close = () => { if (!action.busy) onClose(); };
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!loaded || action.busy) return;
    action.clear(); setInvalid('');
    try { JSON.parse(text); }
    catch { setInvalid('JSON 格式有误，请检查括号、引号和逗号。'); return; }
    let result: McpServerStatus[] | undefined;
    if (await action.run(async () => { result = await api.replaceMcpConfig(text); return 'MCP 配置已保存'; }) && result) onSaved(result);
  }
  return <Modal className="mcp-modal" title="编辑 mcp.json" onClose={close}>
    <form className="settings-form" onSubmit={event => void submit(event)}>
      <p className="settings-help">保存将替换整份 MCP 配置。保留脱敏占位符即可沿用对应的原值。</p>
      {loadError ? <div className="error-label settings-feedback" role="alert">{loadError}<button type="button" className="button secondary" onClick={() => { setLoadError(''); setRetry(previous => previous + 1); }}>重试</button></div> : !loaded && <p className="settings-help" role="status">正在读取配置…</p>}
      <label className="field">配置 JSON
        <textarea data-focus className="mcp-config-text mcp-monospace" rows={15} spellCheck={false} wrap="off" readOnly={!loaded || action.busy} aria-invalid={!!invalid} value={text} onChange={event => { setText(event.target.value); setInvalid(''); }}/>
        <FieldError text={invalid}/>
      </label>
      <SettingsNotice notice={action.notice}/>
      <div className="form-actions"><button type="button" className="button secondary" disabled={action.busy} onClick={close}>取消</button><button type="submit" className="button primary" disabled={!loaded || action.busy}>{action.busy ? '正在保存…' : '保存配置'}</button></div>
    </form>
  </Modal>;
}
