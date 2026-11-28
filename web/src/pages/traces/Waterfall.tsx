import { useMemo, useState } from 'react';
import type { TraceSpan } from '../../lib/types.cost';

const labels: Record<string, string> = {
  route: '选路', admit: '准入', backoff: '退避', dispatch: '请求', first_token: '首 token',
  stream: '流式', settle: '结算', tool: '工具', compact: '折叠', memory: '记忆',
};
const tones: Record<string, string> = {
  route: 'violet', admit: 'cyan', backoff: 'amber', dispatch: 'indigo', first_token: 'green',
  stream: 'accent', settle: 'slate', tool: 'tool', compact: 'amber', memory: 'cyan',
};
const statusLabels: Record<string, string> = {
  ok: '正常', complete: '完成', running: '进行中', failed: '失败', error: '错误', skipped: '跳过', canceled: '取消',
};

const name = (span: TraceSpan) => labels[span.name] ?? span.name;
const tone = (span: TraceSpan) => tones[span.name] ?? 'accent';
const duration = (ms: number) => ms >= 1000 ? `${(ms / 1000).toFixed(2)} s` : `${Math.round(ms)} ms`;
const attr = (span: TraceSpan | undefined, key: string) => {
  const value = span?.attrs?.[key];
  return typeof value === 'string' || typeof value === 'number' ? String(value) : undefined;
};
const describe = (span: TraceSpan) => {
  const model = attr(span, 'model');
  const tool = attr(span, 'tool');
  const reason = attr(span, 'reason');
  const attempt = attr(span, 'attempt');
  if (tool) return tool;
  if (model) return model;
  if (reason) return reason;
  if (attempt) return `尝试 ${attempt.slice(0, 8)}`;
  return '';
};

type Props = { spans: TraceSpan[]; durationMs: number | null; selectedId?: string; onSelect: (span: TraceSpan) => void };

export function Waterfall({ spans, durationMs, selectedId, onSelect }: Props) {
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());
  const rows = useMemo(() => {
    const ids = new Set(spans.map(span => span.id));
    const children = new Map<string | undefined, TraceSpan[]>();
    for (const span of [...spans].sort((a, b) => a.startOffsetMs - b.startOffsetMs || a.id.localeCompare(b.id))) {
      const parent = span.parentId && ids.has(span.parentId) && span.parentId !== span.id ? span.parentId : undefined;
      const list = children.get(parent) ?? [];
      list.push(span);
      children.set(parent, list);
    }
    const out: { span: TraceSpan; depth: number; hasChildren: boolean }[] = [];
    const seen = new Set<string>();
    const walk = (span: TraceSpan, depth: number, shown: boolean) => {
      if (seen.has(span.id)) return;
      seen.add(span.id);
      const kids = children.get(span.id) ?? [];
      if (shown) out.push({ span, depth, hasChildren: kids.length > 0 });
      for (const child of kids) walk(child, depth + 1, shown && !collapsed.has(span.id));
    };
    for (const root of children.get(undefined) ?? []) walk(root, 0, true);
    for (const span of spans) walk(span, 0, true);
    return out;
  }, [spans, collapsed]);

  const extent = Math.max(1, durationMs ?? 0, ...spans.map(span => span.startOffsetMs + span.durationMs));
  const ticks = [0, 0.25, 0.5, 0.75, 1];
  if (!spans.length) return <p className="trace-empty">这条回合没有记录阶段。</p>;

  return <div className="waterfall">
    <div className="waterfall-axis" aria-hidden="true">
      <span className="waterfall-axis-label">阶段</span>
      <div className="waterfall-axis-track">{ticks.map(tick => <i key={tick} style={{ left: `${tick * 100}%` }}>{duration(extent * tick)}</i>)}</div>
      <span className="waterfall-axis-end"/>
    </div>
    <ul className="waterfall-rows" aria-label="阶段耗时">
      {rows.map(({ span, depth, hasChildren }) => {
        const left = Math.min(100, (span.startOffsetMs / extent) * 100);
        const width = Math.max(0.6, Math.min(100 - left, (span.durationMs / extent) * 100));
        const expanded = !collapsed.has(span.id);
        return <li key={span.id} className="waterfall-row" data-tone={tone(span)} data-selected={span.id === selectedId}>
          <div className="waterfall-label" style={{ paddingInlineStart: 6 + Math.min(depth, 5) * 14 }}>
            {hasChildren
              ? <button type="button" className="waterfall-twisty" aria-label={expanded ? `折叠 ${name(span)}` : `展开 ${name(span)}`} aria-expanded={expanded} onClick={() => setCollapsed(current => {
                const next = new Set(current);
                if (next.has(span.id)) next.delete(span.id); else next.add(span.id);
                return next;
              })}>{expanded ? '▾' : '▸'}</button>
              : <span className="waterfall-twisty"/>}
            <button type="button" className="waterfall-pick" onClick={() => onSelect(span)} aria-pressed={span.id === selectedId}>
              <strong>{name(span)}</strong>
              <small>{describe(span) || statusLabels[span.status] || span.status}</small>
            </button>
          </div>
          <div className="waterfall-track" onClick={() => onSelect(span)} role="presentation">
            <span className="waterfall-bar" style={{ left: `${left}%`, width: `${width}%` }} title={`${name(span)} · 开始 +${duration(span.startOffsetMs)} · 耗时 ${duration(span.durationMs)}`}/>
          </div>
          <span className="waterfall-time">{duration(span.durationMs)}</span>
        </li>;
      })}
    </ul>
    <div className="waterfall-legend">{Object.entries(labels).filter(([key]) => spans.some(span => span.name === key)).map(([key, label]) => <span key={key} data-tone={tones[key] ?? 'accent'}><i/>{label}</span>)}</div>
  </div>;
}
