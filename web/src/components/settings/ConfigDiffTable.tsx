import type { PluginConfigDiff, PluginConfigDiffRow } from '../../lib/types';

/** 一行差异的语义：缺一侧就是新增 / 删除，两侧都有就是改值。 */
function rowClass(row: PluginConfigDiffRow): string {
  if (row.before === null || row.before === undefined) return 'settings-diff-add';
  if (row.after === null || row.after === undefined) return 'settings-diff-remove';
  return 'settings-diff-change';
}

/** 新增 / 删除在表里也标一下，光靠颜色分不清方向。 */
function rowTag(row: PluginConfigDiffRow): string {
  if (row.before === null || row.before === undefined) return '（新增）';
  if (row.after === null || row.after === undefined) return '（删除）';
  return '';
}

/** 值按原样显示：字符串不加引号，对象 / 数组走 JSON，空的一侧用 —。 */
export function diffCell(value: unknown): string {
  if (value === null || value === undefined) return '—';
  if (typeof value === 'string') return value;
  return JSON.stringify(value);
}

/**
 * 一版配置与对照方的逐键差异表（键 / 旧 / 新）。
 *
 * 方向恒按时间：`before` 取较早的一侧、`after` 取较晚的一侧，所以「用旧版对比当前」与
 * 「用当前对比旧版」看到的是同一张表，不会一会正一会反。密钥两侧都已是 ••••。
 */
export function ConfigDiffTable({ diff, onClose }: { diff: PluginConfigDiff; onClose: () => void }) {
  const otherLabel = diff.other === 'current' ? '当前配置' : diff.other;
  return <div className="plugin-history-diff">
    <div className="plugin-history-diff-head">
      <span>
        对比 <code>{diff.file}</code> ↔ <code>{otherLabel}</code>
        <span className="settings-help">（{diff.changes.length} 个键变化，{diff.unchanged.length} 个未变）</span>
      </span>
      <button type="button" className="button secondary" onClick={onClose}>收起</button>
    </div>
    {diff.changes.length === 0
      ? <p className="settings-help">这一版与{otherLabel}没有差别。</p>
      : <table className="settings-diff-table">
          <thead><tr><th>键</th><th>旧</th><th>新</th></tr></thead>
          <tbody>
            {diff.changes.map(row => <tr key={row.key} className={rowClass(row)}>
              <td className="settings-diff-key">
                {row.key}
                {row.secret && <span className="settings-help">（密钥）</span>}
                {rowTag(row) && <span className="settings-diff-tag">{rowTag(row)}</span>}
              </td>
              <td>{diffCell(row.before)}</td>
              <td>{diffCell(row.after)}</td>
            </tr>)}
          </tbody>
        </table>}
    {diff.unchanged.length > 0 && <p className="settings-help">未变：{diff.unchanged.join('、')}</p>}
  </div>;
}