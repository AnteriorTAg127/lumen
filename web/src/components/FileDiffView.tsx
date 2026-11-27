import { useMemo, useState } from 'react';
import type { CommittedFileDiff, FileDiff, Json } from '../lib/types';

const lineLimit = 400;
type DiffSummary = Pick<FileDiff, 'path' | 'added' | 'removed'>;

export function getCommittedDiff(display?: Json): CommittedFileDiff | undefined {
  if (!display || typeof display !== 'object' || Array.isArray(display)) return;
  const { kind, stageId, path, added, removed, diff, baseHash } = display;
  if (kind === 'committed' && typeof stageId === 'string' && typeof path === 'string' && typeof added === 'number' && typeof removed === 'number' && typeof diff === 'string' && typeof baseHash === 'string') {
    return { kind, stageId, path, added, removed, diff, baseHash };
  }
}

export function DiffTitle({ path, added, removed, expiry }: DiffSummary & { expiry?: string }) {
  return <span className="file-diff-title">
    <code className="file-diff-path" title={path}>{path}</code>
    <span className="file-diff-counts">{!expiry && <span aria-hidden="true">· </span>}<span className="file-diff-add">+{added}</span> <span className="file-diff-del"><span className="file-diff-minus">−</span>{removed}</span></span>
    {expiry && <span className="file-diff-expiry">{expiry}</span>}
  </span>;
}

export function FileDiffView({ diff }: { diff: string }) {
  const [expanded, setExpanded] = useState(false);
  const lines = useMemo(() => {
    let inHunk = false;
    return (diff ? diff.replace(/\r?\n$/, '').split(/\r?\n/) : []).map(text => {
      if (text.startsWith('@@')) { inHunk = true; return { text, kind: 'meta' }; }
      if (!inHunk || text.startsWith('\\')) return { text, kind: 'meta' };
      return { text, kind: text.startsWith('+') ? 'add' : text.startsWith('-') ? 'del' : 'context' };
    });
  }, [diff]);
  if (!lines.length) return <p className="file-diff-empty">没有文本差异</p>;
  const visible = expanded ? lines : lines.slice(0, lineLimit);
  return <div className="file-diff">
    <div className="file-diff-scroll" role="region" aria-label="文件差异" tabIndex={0}>
      <pre className="file-diff-code">{visible.map(({ text, kind }, index) => <span className={`file-diff-line ${kind}`} key={index}>{text}{'\n'}</span>)}</pre>
    </div>
    {lines.length > lineLimit && <div className="file-diff-footer">
      <span>显示 {visible.length} / {lines.length} 行</span>
      <button type="button" className="button secondary" aria-expanded={expanded} onClick={() => setExpanded(value => !value)}>{expanded ? '收起' : '展开全部'}</button>
    </div>}
  </div>;
}
