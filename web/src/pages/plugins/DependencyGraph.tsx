/** 「依赖关系」卡片：把 `GET /api/plugins/graph` 的 nodes / edges / cycles / missing 摊成一张 SVG。 */
import { AlertTriangle, Download, GitBranch, Loader2 } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { api } from '../../lib/api';
import { errorMessage } from '../../components/settings/common';
import type { PluginGraph } from '../../lib/types';

const NODE_W = 150;
const NODE_H = 38;
const GAP_X = 74;
const GAP_Y = 20;
const PAD = 14;
const LABEL_MAX = 16;

type Placed = { id: string; x: number; y: number; layer: number; cyclic: boolean };
type Edge = { from: string; to: string; path: string; cyclic: boolean };
type Layout = { nodes: Placed[]; edges: Edge[]; width: number; height: number };

const clip = (id: string) => (id.length <= LABEL_MAX ? id : `${id.slice(0, LABEL_MAX - 1)}…`);
const midX = (node: Placed) => node.x + NODE_W / 2;
const midY = (node: Placed) => node.y + NODE_H / 2;

/** 环上的边：同一段闭环路径里前后相邻的那一对。 */
function cycleEdges(graph: PluginGraph): Set<string> {
  const set = new Set<string>();
  for (const cycle of graph.cycles) {
    for (let index = 1; index < cycle.length; index += 1) set.add(`${cycle[index - 1]}\u0000${cycle[index]}`);
    if (cycle.length === 2) set.add(`${cycle[1]}\u0000${cycle[0]}`);
  }
  return set;
}

/**
 * 分层布局：按依赖深度排（被依赖的在左边），环上的插件单独聚到最右一列。
 *
 * 环内节点没有合法深度——硬算会来回松弛到无穷；所以先只对无环子图做松弛，
 * 再把所有环成员放到 `maxDepth + 1`。这样环不会把图撑宽，也一眼能看出「这一坨装不上」。
 */
function layout(graph: PluginGraph): Layout {
  const cyclic = new Set(graph.cycles.flat());
  const deps = new Map<string, string[]>();
  for (const [from, to] of graph.edges) {
    if (from === to) continue;
    deps.set(from, [...(deps.get(from) ?? []), to]);
  }
  const depth = new Map<string, number>();
  for (const id of graph.nodes) if (!cyclic.has(id)) depth.set(id, 0);
  for (let round = 0; round < graph.nodes.length; round += 1) {
    for (const id of graph.nodes) {
      if (cyclic.has(id)) continue;
      const targets = (deps.get(id) ?? []).filter(target => !cyclic.has(target));
      const level = targets.length === 0 ? 0 : Math.max(...targets.map(target => depth.get(target) ?? 0)) + 1;
      depth.set(id, Math.min(level, graph.nodes.length));
    }
  }
  const freeDepth = Math.max(...[...depth.values()], 0);
  const cyclicLayer = cyclic.size > 0 ? (depth.size > 0 ? freeDepth + 1 : 0) : 0;
  const layerOf = (id: string) => (cyclic.has(id) ? cyclicLayer : depth.get(id) ?? 0);

  // 层内顺序：先按后端给的拓扑序（同层字典序），环内的按 id 兜底。
  const rank = new Map(graph.order.map((id, index) => [id, index]));
  const buckets = new Map<number, string[]>();
  for (const id of graph.nodes) {
    const layer = layerOf(id);
    buckets.set(layer, [...(buckets.get(layer) ?? []), id]);
  }
  const nodes: Placed[] = [];
  for (const [layer, ids] of [...buckets].sort((left, right) => left[0] - right[0])) {
    const sorted = [...ids].sort((left, right) => (rank.get(left) ?? Number.MAX_SAFE_INTEGER) - (rank.get(right) ?? Number.MAX_SAFE_INTEGER) || left.localeCompare(right));
    sorted.forEach((id, row) => nodes.push({
      id,
      layer,
      x: PAD + layer * (NODE_W + GAP_X),
      y: PAD + row * (NODE_H + GAP_Y),
      cyclic: cyclic.has(id),
    }));
  }
  const byId = new Map(nodes.map(node => [node.id, node]));
  const cyclicPair = cycleEdges(graph);
  const edges: Edge[] = [];
  /** 同层（环那一列）的边只能绕开节点走弧；往右绕要给画布留地方，往左绕用现成的列间距。 */
  let bulgeRoom = 0;
  for (const [from, to] of graph.edges) {
    const source = byId.get(from);
    const target = byId.get(to);
    if (!source || !target) continue;
    const danger = cyclicPair.has(`${from}\u0000${to}`) || (from === to && source.cyclic);
    if (from === to) {
      // 自依赖：从节点顶部出去再回来，画成一个小环。
      const path = `M ${midX(source) - 13} ${source.y} C ${midX(source) - 20} ${source.y - 34}, ${midX(source) + 20} ${source.y - 34}, ${midX(source) + 13} ${source.y}`;
      edges.push({ from, to, path, cyclic: danger });
      continue;
    }
    if (source.layer === target.layer) {
      // 同层（只可能是环那一列）：从节点侧边走一条弧，别压在方块上。
      // 左边有列间距可借（默认往左绕）；实在贴边了才往右鼓，并给画布补宽。
      const bulge = 40;
      const leftward = Math.min(source.x, target.x) - bulge >= PAD;
      const bend = leftward ? Math.min(source.x, target.x) - bulge : Math.max(source.x, target.x) + NODE_W + bulge;
      if (!leftward) bulgeRoom = Math.max(bulgeRoom, bulge + 10);
      const anchor = (node: Placed) => (leftward ? node.x : node.x + NODE_W);
      const path = `M ${anchor(source)} ${midY(source)} C ${bend} ${midY(source)}, ${bend} ${midY(target)}, ${anchor(target)} ${midY(target)}`;
      edges.push({ from, to, path, cyclic: danger });
      continue;
    }
    const forward = source.layer < target.layer;
    const startX = forward ? source.x + NODE_W : source.x;
    const endX = forward ? target.x : target.x + NODE_W;
    const bend = Math.max(28, Math.abs(endX - startX) * 0.42);
    const path = `M ${startX} ${midY(source)} C ${startX + (forward ? bend : -bend)} ${midY(source)}, ${endX + (forward ? -bend : bend)} ${midY(target)}, ${endX} ${midY(target)}`;
    edges.push({ from, to, path, cyclic: danger });
  }
  const columns = nodes.reduce((max, node) => Math.max(max, node.layer + 1), 1);
  const rows = nodes.reduce((max, node) => Math.max(max, Math.floor((node.y - PAD) / (NODE_H + GAP_Y)) + 1), 1);
  return {
    nodes,
    edges,
    width: PAD * 2 + columns * NODE_W + (columns - 1) * GAP_X + bulgeRoom,
    height: PAD * 2 + rows * NODE_H + (rows - 1) * GAP_Y,
  };
}

/** 一张图摊平：节点方块 + 箭头；环上的节点和边用危险色。 */
function GraphCanvas({ graph, selectedId, onSelect, svgRef }: {
  graph: PluginGraph;
  selectedId: string;
  onSelect: (id: string) => void;
  svgRef: React.RefObject<SVGSVGElement>;
}) {
  const shape = useMemo(() => layout(graph), [graph]);
  return (
    <div className="plugins-graph-canvas">
      <svg ref={svgRef} role="img" aria-label="插件依赖图" viewBox={`0 0 ${shape.width} ${shape.height}`} width={shape.width} height={shape.height}>
        <defs>
          <marker id="plugins-graph-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path className="plugins-graph-head" d="M 0 0 L 10 5 L 0 10 z" />
          </marker>
          <marker id="plugins-graph-arrow-danger" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path className="plugins-graph-head is-danger" d="M 0 0 L 10 5 L 0 10 z" />
          </marker>
        </defs>
        {shape.edges.map(edge => (
          <path
            key={`${edge.from}->${edge.to}`}
            className={`plugins-graph-edge${edge.cyclic ? ' is-cycle' : ''}`}
            d={edge.path}
            markerEnd={`url(#plugins-graph-arrow${edge.cyclic ? '-danger' : ''})`}
          />
        ))}
        {shape.nodes.map(node => (
          <g
            key={node.id}
            className={`plugins-graph-node${node.cyclic ? ' is-cycle' : ''}${node.id === selectedId ? ' is-active' : ''}`}
            data-node={node.id}
            role="button"
            tabIndex={0}
            aria-label={`选中插件 ${node.id}`}
            onClick={() => onSelect(node.id)}
            onKeyDown={event => {
              if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); onSelect(node.id); }
            }}
          >
            <title>{node.id}</title>
            <rect x={node.x} y={node.y} width={NODE_W} height={NODE_H} rx={9} />
            <text x={node.x + 12} y={midY(node) + 4}>{clip(node.id)}</text>
            {node.cyclic ? <circle className="plugins-graph-node-mark" cx={node.x + NODE_W - 11} cy={node.y + 11} r={3.4} /> : null}
          </g>
        ))}
      </svg>
    </div>
  );
}

/**
 * 导出这张图的独立 SVG：把页面样式收成一份内联 `<style>`，去掉交互属性。
 *
 * 为什么要重写而不是直接 `outerHTML`：页面里的颜色来自 CSS 变量与类选择器，
 * 离开文档就全丢；`role/tabIndex/onClick` 这些交互属性在静态图里也没意义。
 * 颜色写死成与界面一致的一组（深色底），保证拿到的文件在浏览器、GitHub、Inkscape 里都像样。
 */
const SVG_STYLE = [
  '.bg{fill:#0d1117}',
  '.plugins-graph-edge{fill:none;stroke:#4b5563;stroke-width:1.4}',
  '.plugins-graph-edge.is-cycle{stroke:#ef4444;stroke-dasharray:5 4}',
  '.plugins-graph-head{fill:#4b5563}',
  '.plugins-graph-head.is-danger{fill:#ef4444}',
  '.plugins-graph-node rect{fill:#151a21;stroke:#2b3440;stroke-width:1.2}',
  '.plugins-graph-node text{fill:#e6edf3;font:12px ui-monospace,SFMono-Regular,Menlo,monospace}',
  '.plugins-graph-node.is-cycle rect{stroke:#ef4444}',
  '.plugins-graph-node.is-active rect{stroke:#4f9cf9;stroke-width:2}',
  '.plugins-graph-node-mark{fill:#ef4444}',
].join('');

function standaloneSvg(source: SVGSVGElement): string {
  const clone = source.cloneNode(true) as SVGSVGElement;
  const viewBox = clone.getAttribute('viewBox') ?? '';
  const [, , width = '0', height = '0'] = viewBox.split(/\s+/);
  clone.setAttribute('xmlns', 'http://www.w3.org/2000/svg');
  clone.setAttribute('width', width);
  clone.setAttribute('height', height);
  clone.removeAttribute('role');
  clone.removeAttribute('aria-label');
  for (const node of [...clone.querySelectorAll('[role=button]')]) {
    node.removeAttribute('role');
    node.removeAttribute('tabindex');
    node.removeAttribute('aria-label');
  }
  const style = document.createElementNS('http://www.w3.org/2000/svg', 'style');
  style.textContent = SVG_STYLE;
  const background = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
  background.setAttribute('class', 'bg');
  background.setAttribute('x', '0');
  background.setAttribute('y', '0');
  background.setAttribute('width', width);
  background.setAttribute('height', height);
  clone.insertBefore(background, clone.firstChild);
  clone.insertBefore(style, clone.firstChild);
  return `<?xml version="1.0" encoding="UTF-8"?>\n${new XMLSerializer().serializeToString(clone)}`;
}

export function DependencyGraph({ selectedId, onSelect, refreshToken }: {
  selectedId: string;
  onSelect: (id: string) => void;
  /** 扫描/启停之后由页面递增，卡片据此重新拉图。 */
  refreshToken: number;
}) {
  const [graph, setGraph] = useState<PluginGraph>();
  const svgRef = useRef<SVGSVGElement>(null);
  const [exported, setExported] = useState('');
  const [error, setError] = useState('');

  useEffect(() => {
    let alive = true;
    setError('');
    api.pluginGraph()
      .then(value => { if (alive) setGraph(value); })
      .catch(cause => { if (alive) setError(errorMessage(cause)); });
    return () => { alive = false; };
  }, [refreshToken]);

  const cycles = graph?.cycles ?? [];
  const missing = graph?.missing ?? [];
  // 「不依赖别人」要排除已经有缺依赖记录的那些：它们的边因为目标不存在而没进 edges，
  // 否则同一个节点会同时出现在「缺依赖」和「不依赖别人」两句话里。
  const missingFrom = new Set(missing.map(([from]) => from));
  const dangling = graph ? graph.nodes.filter(id => !missingFrom.has(id) && !graph.edges.some(([from]) => from === id)) : [];

  return (
    <section className="plugins-card plugins-graph">
      <header className="plugins-card-head">
        <div>
          <h2><GitBranch size={14} /> 依赖关系</h2>
          <p>一眼看清谁等谁。箭头指向「被依赖的插件」，按安装顺序从左往右排；环上的插件装不上，用红色标出来。</p>
        </div>
        <div className="plugins-graph-actions">
          {exported && <span className="plugins-graph-exported" role="status">{exported}</span>}
          <button type="button" className="plugins-button is-tiny" disabled={!graph || graph.nodes.length === 0}
            title="导出为独立 SVG：带背景与配色，可直接放进文档或 issue"
            onClick={() => {
              const node = svgRef.current;
              if (!node) return;
              const svg = standaloneSvg(node);
              const blob = new Blob([svg], { type: 'image/svg+xml;charset=utf-8' });
              const url = URL.createObjectURL(blob);
              const link = document.createElement('a');
              link.href = url;
              link.download = `lumen-plugin-deps-${new Date().toISOString().slice(0, 10)}.svg`;
              link.click();
              setTimeout(() => URL.revokeObjectURL(url), 4000);
              setExported('已导出 SVG');
              setTimeout(() => setExported(''), 3000);
            }}>
            <Download size={12} /> 导出 SVG
          </button>
        </div>
      </header>
      {error ? <p className="plugins-banner is-error"><AlertTriangle size={13} /><span>{error}</span></p> : null}
      {!graph ? (
        error ? null : <p className="plugins-graph-loading"><Loader2 size={13} className="plugins-graph-spin" /> 正在算依赖图…</p>
      ) : graph.nodes.length === 0 ? (
        <p className="plugins-empty-line">还没有插件，依赖图是空的。</p>
      ) : graph.edges.length === 0 ? (
        <p className="plugins-empty-line">没有声明依赖。</p>
      ) : (
        <div className="plugins-graph-body">
          <GraphCanvas graph={graph} selectedId={selectedId} onSelect={onSelect} svgRef={svgRef} />
          <aside className="plugins-graph-notes">
            <p className="plugins-graph-summary">
              {graph.nodes.length} 个节点 · {graph.edges.length} 条边 · 可排 {graph.order.length} 个
            </p>
            {graph.order.length ? <p className="plugins-graph-order" title={graph.order.join(' → ')}>{graph.order.join(' → ')}</p> : null}
            {cycles.length ? (
              <ul className="plugins-graph-cycles">
                {cycles.map(cycle => <li key={cycle.join('-')}>检测到依赖环：{cycle.join(' → ')}</li>)}
              </ul>
            ) : null}
            {dangling.length ? (
              <p className="plugins-graph-muted">{dangling.join('、')} 不依赖别人。</p>
            ) : null}
          </aside>
        </div>
      )}
      {missing.length ? (
        <div className="plugins-graph-missing">
          <p className="plugins-graph-eyebrow"><AlertTriangle size={12} /> 缺依赖</p>
          <ul>
            {missing.map(([from, label]) => <li key={`${from}-${label}`}><code>{from}</code> → <span>{label}</span></li>)}
          </ul>
        </div>
      ) : null}
    </section>
  );
}
