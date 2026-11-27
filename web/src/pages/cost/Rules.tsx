import { ArrowDown, ArrowUp, GitBranch, Plus, Search, Trash2 } from 'lucide-react';
import { useState, type FormEvent, type ReactNode } from 'react';
import { costApi } from '../../lib/costApi';
import type { ModelRow, Persona, Provider, Session } from '../../lib/types';
import type { ModelRef, RouteResolution, RoutingRule, RoutingRuleInput } from '../../lib/types.cost';
import { errorMessage, Feedback, useResource } from './common';

type Sources = { providers: Provider[]; models: ModelRow[]; sessions: Session[]; personas: Persona[] };
type Match = { sessionId: string; personaId: string; tags: string };
const blankMatch = { sessionId: '', personaId: '', tags: '' };
const tagsOf = (input: string) => [...new Set(input.split(/[,，\n]/).map(tag => tag.trim()).filter(Boolean))];
const targetName = (target: ModelRef) => `${target.providerId}/${target.modelId}`;
const int = (value: string): number | null => value === '' ? null : Number(value);
const matches = (input: Match) => ({ sessionId: input.sessionId || null, personaId: input.personaId || null, taskTags: tagsOf(input.tags) });
function selectOptions<T extends { id: string }>(items: T[], current: string, label: (item: T) => string) {
  return <>{current && !items.some(item => item.id === current) && <option value={current}>{current}（未列出）</option>}{items.map(item => <option key={item.id} value={item.id}>{label(item)}</option>)}</>;
}
function MatchFields({ value, sources, setValue }: { value: Match; sources: Sources; setValue: (v: Match) => void }) {
  return <><div className="cost-field-grid"><label className="field">会话<select value={value.sessionId} onChange={e => setValue({ ...value, sessionId: e.target.value })}><option value="">任意会话</option>{selectOptions(sources.sessions, value.sessionId, s => s.title)}</select></label>
    <label className="field">人设<select value={value.personaId} onChange={e => setValue({ ...value, personaId: e.target.value })}><option value="">任意人设</option>{selectOptions(sources.personas, value.personaId, p => p.name)}</select></label></div>
    <label className="field">任务标签<input placeholder="如 chat, summarize（逗号分隔）" value={value.tags} onChange={e => setValue({ ...value, tags: e.target.value })}/><span className="cost-tags">{tagsOf(value.tags).map(tag => <code key={tag}>{tag}</code>)}</span></label></>;
}
function TargetFields({ value, sources, label, onChange, children }: { value: ModelRef; sources: Sources; label: string; onChange: (target: ModelRef) => void; children?: ReactNode }) {
  const models = sources.models.filter(row => row.providerId === value.providerId).map(row => row.spec);
  return <fieldset className="cost-target"><legend>{label}</legend><div className="cost-field-grid"><label className="field">提供商<select required value={value.providerId} onChange={e => { const providerId = e.target.value; onChange({ providerId, modelId: sources.models.find(row => row.providerId === providerId)?.spec.id ?? '' }); }}><option value="">请选择</option>{selectOptions(sources.providers, value.providerId, provider => `${provider.name}${provider.enabled ? '' : '（已停用）'}`)}</select></label>
    <label className="field">模型<select required value={value.modelId} onChange={e => onChange({ ...value, modelId: e.target.value })}><option value="">请选择</option>{selectOptions(models, value.modelId, m => m.displayName)}</select></label></div>{children}</fieldset>;
}
export function CostDrawer({ title, close, children }: { title: string; close: () => void; children: ReactNode }) {
  return <dialog className="cost-drawer" aria-label={title} ref={dialog => { if (dialog && !dialog.open) dialog.showModal(); }} onCancel={e => { e.preventDefault(); close(); }} onClick={e => { if (e.target === e.currentTarget) { const rect = e.currentTarget.getBoundingClientRect(); if (e.clientX < rect.left || e.clientX > rect.right || e.clientY < rect.top || e.clientY > rect.bottom) close(); } }}><header className="cost-between"><h2>{title}</h2><button type="button" className="button secondary" aria-label={`关闭${title}`} onClick={close}>关闭</button></header>{children}</dialog>;
}
function RuleForm({ rule, sources, close, refresh }: { rule?: RoutingRule; sources: Sources; close: () => void; refresh: () => void }) {
  const emptyTarget = { providerId: '', modelId: '' };
  const [name, setName] = useState(rule?.name ?? '');
  const [enabled, setEnabled] = useState(rule?.enabled ?? true);
  const [priority, setPriority] = useState(String(rule?.priority ?? 0));
  const [match, setMatch] = useState<Match>(rule ? { sessionId: rule.sessionId ?? '', personaId: rule.personaId ?? '', tags: rule.taskTags.join(', ') } : blankMatch);
  const [limits, setLimits] = useState([rule?.minInputTokens, rule?.maxInputTokens, rule?.maxAttemptMicrousd].map(value => value == null ? '' : String(value)));
  const [primary, setPrimary] = useState(rule?.strategy.primary ?? emptyTarget);
  const [fallbacks, setFallbacks] = useState(rule?.strategy.fallbacks ?? []);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const swap = (from: number, to: number) => setFallbacks(items => items.map((item, i) => i === from ? items[to] : i === to ? items[from] : item));
  const submit = async (event: FormEvent) => {
    event.preventDefault(); if (pending) return; setError('');
    const [minInputTokens, maxInputTokens, maxAttemptMicrousd] = limits.map(int);
    if (!name.trim() || !Number.isSafeInteger(Number(priority)) || [minInputTokens, maxInputTokens, maxAttemptMicrousd].some(value => value != null && !Number.isSafeInteger(value))) { setError('请填写规则名称，并在整数支持范围内填写优先级和上限。'); return; }
    if (minInputTokens != null && maxInputTokens != null && minInputTokens > maxInputTokens) { setError('最少输入 Token 不应超过最多输入 Token。'); return; }
    const targets = [primary, ...fallbacks].map(targetName);
    if (targets.length !== new Set(targets).size) { setError('候选链中出现了重复模型。'); return; }
    const data: RoutingRuleInput = { name: name.trim(), enabled, priority: Number(priority), ...matches(match), minInputTokens, maxInputTokens, maxAttemptMicrousd, strategy: { ...rule?.strategy, primary, fallbacks } };
    setPending(true);
    try { await (rule ? costApi.updateRule(rule.id, data) : costApi.createRule(data)); refresh(); close(); }
    catch (cause) { setError(errorMessage(cause)); }
    finally { setPending(false); }
  };
  const remove = async () => { if (!rule || !window.confirm(`删除路由规则「${rule.name}」？`)) return; setPending(true); setError(''); try { await costApi.deleteRule(rule.id); refresh(); close(); } catch (cause) { setError(errorMessage(cause)); } finally { setPending(false); } };
  return <CostDrawer title={rule ? '编辑路由规则' : '新建路由规则'} close={close}><form className="cost-form" onSubmit={event => void submit(event)}>
    <label className="field">名称<input required value={name} onChange={e => setName(e.target.value)}/></label><div className="cost-field-grid"><label className="field">优先级<input required type="number" step={1} value={priority} onChange={e => setPriority(e.target.value)}/></label><label className="cost-check"><input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)}/>启用规则</label></div>
    <MatchFields value={match} sources={sources} setValue={setMatch}/><div className="cost-field-grid">{['最少输入 Token', '最多输入 Token', '单次尝试成本上限（micro-USD）'].map((label, index) => <label className="field" key={label}>{label}<input min={0} step={1} type="number" placeholder="不限" value={limits[index]} onChange={e => setLimits(previous => previous.map((item, i) => i === index ? e.target.value : item))}/></label>)}</div>
    <TargetFields label="主模型" value={primary} sources={sources} onChange={setPrimary}/>
    {fallbacks.map((value, index) => <TargetFields key={index} label={`备选 ${index + 1}`} value={value} sources={sources} onChange={target => setFallbacks(previous => previous.map((item, i) => i === index ? target : item))}><div className="cost-actions"><button type="button" className="icon-button" aria-label={`上移备选 ${index + 1}`} disabled={index === 0} onClick={() => swap(index, index - 1)}><ArrowUp size={16}/></button><button type="button" className="icon-button" aria-label={`下移备选 ${index + 1}`} disabled={index === fallbacks.length - 1} onClick={() => swap(index, index + 1)}><ArrowDown size={16}/></button><button type="button" className="icon-button" aria-label={`删除备选 ${index + 1}`} onClick={() => setFallbacks(previous => previous.filter((_, i) => i !== index))}><Trash2 size={16}/></button></div></TargetFields>)}
    <button type="button" className="button secondary" aria-label="添加备选模型" onClick={() => setFallbacks(previous => [...previous, emptyTarget])}><Plus size={16}/>添加备选模型</button>
    <Feedback error={error}/><div className="cost-actions"><button type="submit" className="button primary" aria-label="保存路由规则" disabled={pending}>{pending ? '处理中…' : '保存规则'}</button>{rule && <button className="button secondary" type="button" aria-label="删除路由规则" disabled={pending} onClick={() => void remove()}>删除规则</button>}</div>
  </form></CostDrawer>;
}
function ResolveForm({ sources, close }: { sources: Sources; close: () => void }) {
  const [match, setMatch] = useState(blankMatch); const [tokens, setTokens] = useState(''); const [error, setError] = useState(''); const [busy, setBusy] = useState(false); const [result, setResult] = useState<RouteResolution>();
  const resolve = async (event: FormEvent) => { event.preventDefault(); if (busy) return; setError(''); setResult(undefined); if (tokens && !Number.isSafeInteger(Number(tokens))) { setError('请输入支持范围内的整数。'); return; } const { taskTags } = matches(match); setBusy(true); try { setResult(await costApi.resolve({ sessionId: match.sessionId || undefined, personaId: match.personaId || undefined, inputTokens: int(tokens) ?? undefined, taskTags })); } catch (cause) { setError(errorMessage(cause)); } finally { setBusy(false); } };
  const chain = (name: string, targets: ModelRef[] | null) => targets?.length ? <section><h3>{name}</h3><ol>{targets.map((target, index) => <li key={`${targetName(target)}-${index}`}><code>{targetName(target)}</code></li>)}</ol></section> : null;
  return <CostDrawer title="路由试算" close={close}><form className="cost-form" onSubmit={e => void resolve(e)}><MatchFields value={match} sources={sources} setValue={setMatch}/><label className="field">输入 Token<input type="number" min={0} step={1} value={tokens} onChange={e => setTokens(e.target.value)}/></label><button className="button primary" type="submit" disabled={busy} aria-label="试算路由">{busy ? '试算中…' : '试算'}</button><Feedback error={error}/>{result && <div className="cost-resolve" role="status"><strong>{result.rule ? `命中：${result.rule.name}（优先级 ${result.rule.priority}）` : '未匹配任何自定义规则'}</strong>{chain('候选链', result.candidates)}{chain('工具循环', result.toolLoop)}{chain('最终回复', result.finalAnswer)}</div>}</form></CostDrawer>;
}
export function Rules({ sources }: { sources: Sources }) {
  const { data, error, retry } = useResource(costApi.rules);
  const [drawer, setDrawer] = useState<{ kind: 'edit'; rule?: RoutingRule } | { kind: 'resolve' }>();
  const rules = [...(data ?? [])].sort((a, b) => b.priority - a.priority);
  const close = () => setDrawer(undefined);
  return <div className="page-card cost-card cost-stack"><div className="cost-heading"><div><h2><GitBranch size={18}/> 路由规则</h2><small>优先级高的规则先匹配</small></div><div className="cost-actions"><button type="button" aria-label="路由试算" className="button secondary" onClick={() => setDrawer({ kind: 'resolve' })}><Search size={16}/>试算</button><button type="button" aria-label="新建路由规则" className="button primary" onClick={() => setDrawer({ kind: 'edit' })}><Plus size={16}/>新建规则</button></div></div>
    <Feedback error={error} retry={retry}/>{!data && !error ? <p role="status">正在读取路由规则…</p> : data && !rules.length && <p className="muted">暂无自定义规则。</p>}
    <div className="cost-list">{rules.map(rule => <button className="cost-list-row cost-trace-link" key={rule.id} type="button" aria-label={`编辑路由规则 ${rule.name}`} onClick={() => setDrawer({ kind: 'edit', rule })}><span><strong>{rule.name}</strong><small>{[rule.strategy.primary, ...rule.strategy.fallbacks].map(targetName).join(' → ')}</small></span><span><strong>{rule.priority}</strong><small>{rule.enabled ? '已启用' : '已停用'}</small></span></button>)}</div>
    {drawer?.kind === 'edit' && <RuleForm rule={drawer.rule} sources={sources} close={close} refresh={retry}/>} {drawer?.kind === 'resolve' && <ResolveForm sources={sources} close={close}/>}
  </div>;
}
