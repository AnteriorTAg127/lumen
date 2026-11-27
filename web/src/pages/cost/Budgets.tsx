import { Coins } from 'lucide-react';
import { useCallback, useState, type FormEvent } from 'react';
import { costApi } from '../../lib/costApi';
import { formatTokens, formatUsdFromMicrousd, percent } from '../../lib/format';
import type { BudgetAction, BudgetScope, BudgetView } from '../../lib/types.cost';
import { errorMessage, Feedback, scopeLabels, scopes, useResource } from './common';

const actions: Record<BudgetAction, string> = {
  warn: '提醒：达到阈值时发出提示，允许继续。',
  downgrade: '降级：超限时优先尝试符合预算的候选。',
  block: '阻止：超限时停止发起新的模型尝试。',
};

export function BudgetWatermark({ value }: { value: BudgetView }) {
  const ratios = [value.percentMicrousd, value.percentTokens].filter((ratio): ratio is number => ratio != null);
  const ratio = ratios.length ? Math.max(...ratios) : undefined;
  const severity = !value.enabled ? 'off' : value.exceeded ? 'exceeded' : value.warn || (ratio ?? 0) >= value.warnPercent ? 'warn' : 'normal';
  return <div className={`cost-watermark ${severity}`}>
    <div className="cost-between"><strong>{scopeLabels[value.scope]}</strong><small>{!value.enabled ? '已停用' : value.exceeded ? '已超额' : ratio == null ? '未设上限' : severity === 'warn' ? `预警 · ${percent(ratio / 100)}` : percent(ratio / 100)}</small></div>
    {ratio != null && <progress aria-label={`${scopeLabels[value.scope]}已用比例`} aria-valuetext={percent(ratio / 100)} value={Math.min(100, ratio)} max={100}/>}
    <div className="cost-budget-amounts"><span>{formatUsdFromMicrousd(value.spentMicrousd)} / {formatUsdFromMicrousd(value.limitMicrousd)}</span><span>{formatTokens(value.spentTokens)} / {formatTokens(value.limitTokens)} Token</span></div>
    {(value.reservedMicrousd != null || value.reservedTokens != null) && <small className="muted">预留 {formatUsdFromMicrousd(value.reservedMicrousd)} · {formatTokens(value.reservedTokens)} Token</small>}
  </div>;
}
function BudgetForm({ value, scope, sessionId, onSaved }: { value?: BudgetView; scope: BudgetScope; sessionId?: string; onSaved: () => void }) {
  const [enabled, setEnabled] = useState(value?.enabled ?? true);
  const [usd, setUsd] = useState(value?.limitMicrousd == null ? '' : String(value.limitMicrousd / 1_000_000));
  const [tokens, setTokens] = useState(value?.limitTokens == null ? '' : String(value.limitTokens));
  const [warn, setWarn] = useState(String(value?.warnPercent ?? 80));
  const [action, setAction] = useState<BudgetAction>(value?.action ?? 'warn');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const [success, setSuccess] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (pending || scope === 'session' && !sessionId) return;
    setError(''); setSuccess(false);
    if (usd && (!/^\d+(\.\d{0,6})?$/.test(usd) || !Number.isSafeInteger(Math.round(Number(usd) * 1_000_000)))) { setError('金额须为非负数字，最多 6 位小数，并在可表示范围内。'); return; }
    if (tokens && (!/^\d+$/.test(tokens) || !Number.isSafeInteger(Number(tokens)))) { setError('Token 上限须为支持范围内的非负整数。'); return; }
    setPending(true);
    try {
      await costApi.saveBudget(scope, { sessionId: scope === 'session' ? sessionId : undefined, enabled, limitUsd: usd ? Number(usd) : null, limitTokens: tokens ? Number(tokens) : null, warnPercent: Number(warn), action });
      setSuccess(true); onSaved();
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setPending(false); }
  };
  return <form className="page-card cost-card cost-form" onSubmit={event => void submit(event)}>
    <div className="cost-between"><h2>{scopeLabels[scope]}</h2><label className="cost-check"><input type="checkbox" checked={enabled} onChange={event => setEnabled(event.target.checked)}/>启用</label></div>
    {scope === 'session' && !sessionId ? <p className="muted">请先选择一个会话。</p> : <>
      <label className="field">金额上限（USD）<input inputMode="decimal" placeholder="不限定 · 最多 6 位小数" value={usd} onChange={event => setUsd(event.target.value)}/></label>
      <label className="field">Token 上限<input inputMode="numeric" placeholder="不限定" value={tokens} onChange={event => setTokens(event.target.value)}/></label>
      <label className="field">预警阈值（%）<input type="number" min={1} max={100} step={1} required value={warn} onChange={event => setWarn(event.target.value)}/></label>
      <label className="field">超限操作<select value={action} onChange={event => setAction(event.target.value as BudgetAction)}>{Object.entries(actions).map(([key, label]) => <option key={key} value={key}>{label.split('：')[0]}（{key}）</option>)}</select><small className="muted">{actions[action]}</small></label>
      <Feedback error={error}/>{success && <span role="status">已保存</span>}
      <button type="submit" className="button primary" aria-label={`保存${scopeLabels[scope]}`} disabled={pending}>{pending ? '保存中…' : '保存'}</button>
    </>}
  </form>;
}
export function Budgets({ sessionId }: { sessionId?: string }) {
  const load = useCallback(() => costApi.budgets(sessionId), [sessionId]);
  const { data, error, retry } = useResource(load);
  return <div className="cost-stack">
    <Feedback error={error} retry={retry}/>
    {!data ? !error && <p role="status">正在读取预算…</p> : <>
      <section className="page-card cost-card"><h2><Coins size={17}/>预算水位</h2><div className="cost-grid">{data.items.map(value => <BudgetWatermark key={value.scope} value={value}/>)}</div></section>
      <div className="cost-grid">{scopes.map(scope => <BudgetForm key={`${scope}/${scope === 'session' ? sessionId : ''}`} value={data.items.find(v => v.scope === scope)} scope={scope} sessionId={sessionId} onSaved={retry}/>)}</div>
    </>}
  </div>;
}
