import { Modal } from './Modal';
import { shortcutSections } from '../lib/shortcuts';

/** 快捷键说明弹窗：表格化，浅色/深色共用一套令牌。 */
export function ShortcutHelp({ onClose }: { onClose: () => void }) {
  const sections = shortcutSections();
  return (
    <Modal title="快捷键" onClose={onClose} className="shortcut-help-modal">
      <div className="shortcut-help">
        {sections.map(section => (
          <section key={section.title}>
            <h3>{section.title}</h3>
            <table>
              <tbody>
                {section.rows.map(row => (
                  <tr key={`${section.title}-${row.keys}-${row.label}`}>
                    <th scope="row"><kbd>{row.keys}</kbd></th>
                    <td>{row.label}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
        ))}
      </div>
      <p className="muted shortcut-help-foot">
        输入框聚焦时不劫持 <kbd>?</kbd> 与 <kbd>Alt Up</kbd> / <kbd>Alt Down</kbd>；<kbd>Cmd/Ctrl</kbd> 按平台自动映射。
      </p>
    </Modal>
  );
}

export default ShortcutHelp;