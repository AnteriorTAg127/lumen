import { BarChart3, Database, Layers3, ListTodo, Sparkles, TimerReset } from 'lucide-react';
import { useCallback, useState } from 'react';
import { knowledgeApi } from '../../lib/knowledgeApi';
import { count, Empty, ErrorNotice, requestError, useRead } from './shared';

export type Notify = (message: string, error?: boolean) => void;

export function KnowledgeStats({ revision, notify }: { revision: number; notify: Notify }) {
  const [busy, setBusy] = useState<'embed' | 'cleanup'>();
  const load = useCallback((signal: AbortSignal) => {
    // The revision identifies reads after document mutations.
    return knowledgeApi.stats(signal);
  }, [revision]);
  const stats = useRead(load);
  const data = stats.value;
  async function run(task: 'embed' | 'cleanup') {
    setBusy(task);
    try {
      if (task === 'embed') {
        const result = await knowledgeApi.embedPending();
        notify(`已回填 ${count.format(result.embedded)} 个向量。`);
      } else {
        const job = await knowledgeApi.cleanup();
        notify(`清理任务已排队（${job.id}）。`);
      }
      stats.refresh();
    } catch (cause) { notify(requestError(cause), true); }
    finally { setBusy(undefined); }
  }
  const statsTiles = [
    { label: '文档数', value: data?.documentCount, icon: Database },
    { label: '分片数', value: data?.chunkCount, icon: Layers3 },
    { label: '向量数', value: data?.embeddingCount, icon: Sparkles },
    { label: '排队任务', value: data?.queueLength, icon: ListTodo },
  ];
  return <section className="kb-panel" aria-labelledby="kb-stats" data-revision={revision}>
    <header className="kb-section-head"><div><h2 id="kb-stats"><BarChart3 size={19}/> 索引概览</h2><p>查看向量覆盖与后台任务。</p></div></header>
    <ErrorNotice message={stats.error} retry={stats.refresh}/>
    {stats.loading && !data && <p className="kb-loading" role="status">正在获取统计…</p>}
    <dl className="kb-stat-grid">{statsTiles.map(({ label, value, icon: Icon }) => <div className="kb-metric" key={label}><dt><Icon size={15}/>{label}</dt><dd>{value === undefined ? '—' : count.format(value)}</dd></div>)}</dl>
    <div className="kb-stat-details">
      <section><h3>向量维度</h3>{data && (Object.keys(data.embeddingDimensions).length ? <dl className="kb-stat-lines">{Object.entries(data.embeddingDimensions).sort(([a], [b]) => Number(a) - Number(b)).map(([dimension, amount]) => <div key={dimension}><dt>{dimension} 维</dt><dd>{count.format(amount)}</dd></div>)}</dl> : <Empty title="尚无向量"/>)}</section>
      <section><h3>任务队列</h3><dl className="kb-stat-lines"><div><dt>待处理</dt><dd>{data ? count.format(data.jobStatuses.pending ?? data.jobStatuses.queued ?? 0) : '—'}</dd></div><div><dt>运行中</dt><dd>{data ? count.format(data.jobStatuses.running ?? 0) : '—'}</dd></div><div><dt>失败</dt><dd>{data ? count.format(data.jobStatuses.failed ?? 0) : '—'}</dd></div></dl></section>
    </div>
    <footer className="kb-actions kb-panel-actions"><button type="button" className="kb-button" disabled={!!busy} onClick={() => void run('embed')}><Sparkles size={15}/>{busy === 'embed' ? '正在回填…' : '回填向量'}</button><button type="button" className="kb-button" disabled={!!busy} onClick={() => void run('cleanup')}><TimerReset size={15}/>{busy === 'cleanup' ? '正在提交…' : '清理过期'}</button></footer>
  </section>;
}
