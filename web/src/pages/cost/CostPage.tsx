import { Gauge } from 'lucide-react';
import { useState } from 'react';
import { TraceDetail } from '../../components/cost/TraceDetail';
import { api } from '../../lib/api';
import type { TurnTrace } from '../../lib/types.cost';
import { Budgets } from './Budgets';
import { Overview } from './Overview';
import { CostDrawer, Rules } from './Rules';
import { Feedback, Tabs, useResource } from './common';
import './cost.css';

const tabs = [{ id: 'overview', label: '概览' }, { id: 'budgets', label: '预算' }, { id: 'rules', label: '路由规则' }] as const;
const loadOptions = async () => {
  const [providers, models, sessions, personas] = await Promise.all([api.providers(), api.models(), api.sessions(), api.personas()]);
  return { providers, models, sessions, personas };
};
export function CostPage() {
  const [tab, setTab] = useState<(typeof tabs)[number]['id']>('overview');
  const [selected, setSelected] = useState<string>();
  const [trace, setTrace] = useState<TurnTrace>();
  const { data, error, retry } = useResource(loadOptions);
  const sessionId = selected ?? data?.sessions.find(s => s.status === 'active')?.id ?? data?.sessions[0]?.id;
  return <section className="section-page cost-page"><div className="page-inner cost-stack">
    <header className="cost-hero"><div><span className="cost-kicker"><Gauge size={16}/> 运行治理</span><h1>成本与可靠性</h1><p>查看模型用量、预算水位和路由状态，定位慢回合。</p></div>
      {tab !== 'rules' && <label className="field cost-session">会话维度<select aria-label="选择预算会话" value={sessionId ?? ''} onChange={e => setSelected(e.target.value)}><option value="">全部会话</option>{data?.sessions.map(session => <option key={session.id} value={session.id}>{session.title}</option>)}</select></label>}</header>
    <Feedback error={error} retry={retry}/><Tabs items={tabs} active={tab} label="成本与可靠性" onChange={setTab}>
      {tab === 'overview' ? <Overview sessionId={sessionId || undefined} providers={data?.providers} onTrace={setTrace}/> : tab === 'budgets' ? <Budgets sessionId={sessionId || undefined}/> : data ? <Rules sources={data}/> : !error && <p role="status">正在读取规则编辑选项…</p>}
    </Tabs>
    {trace && <CostDrawer title="追踪详情" close={() => setTrace(undefined)}><TraceDetail traceId={trace.id} initialTrace={trace}/></CostDrawer>}
  </div></section>;
}
