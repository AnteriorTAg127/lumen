/**
 * 输入框草稿总线：命令面板（记忆插入）与消息操作条（引用）都通过它把文本送进
 * ChatPage 的 textarea，避免为一次插入把整个输入状态提升到 App。
 */

export type DraftMode = 'prepend' | 'append' | 'insert';

export type DraftInsert = { text: string; mode: DraftMode };

type Listener = (insert: DraftInsert) => void;

const listeners = new Set<Listener>();
/** 输入框还没挂载时的暂存队列（例如从设置页的命令面板插入记忆）。 */
let pending: DraftInsert[] = [];

/** 把文本送进输入框；prepend 用于引用（放在最前面），append/insert 追加到末尾。 */
export function insertDraft(text: string, mode: DraftMode = 'insert'): void {
  const insert = { text, mode };
  if (listeners.size === 0) { pending.push(insert); return; }
  for (const listener of listeners) listener(insert);
}

/** 订阅插入请求，返回取消订阅函数；挂载时先消费暂存的插入。 */
export function onDraft(listener: Listener): () => void {
  listeners.add(listener);
  if (pending.length) {
    const queued = pending;
    pending = [];
    for (const insert of queued) listener(insert);
  }
  return () => {
    listeners.delete(listener);
  };
}

/** 引用一段消息：`> 引用自 m00012：前 200 字` + 空行。 */
export function quoteBlock(seq: number, content: string): string {
  const anchor = `m${String(seq).padStart(5, '0')}`;
  const body = content.replace(/\s+/g, ' ').trim().slice(0, 200);
  return body ? `> 引用自 ${anchor}：${body}\n\n` : `> 引用自 ${anchor}：\n\n`;
}
