/** Read complete POST-SSE frames across arbitrary UTF-8 and CR/LF boundaries. Returning true ends the stream. */
export async function readSse(response: Response, onData: (data: string) => boolean | void): Promise<void> {
  const reader = response.body?.getReader();
  if (!reader) throw new Error('流式响应为空');
  const decoder = new TextDecoder();
  let buffer = '';
  let fields: string[] = [];
  const dispatch = () => {
    const data = fields.join('\n');
    fields = [];
    return data && data !== '[DONE]' ? onData(data) === true : false;
  };
  const line = (value: string) => {
    if (value === '') return dispatch();
    if (value === 'data') fields.push('');
    else if (value.startsWith('data:')) fields.push(value.slice(5).replace(/^ /, ''));
  };
  try {
    while (true) {
      const { value, done } = await reader.read();
      buffer += done ? decoder.decode() : decoder.decode(value, { stream: true });
      let match: RegExpExecArray | null;
      while ((match = /\r\n|\r|\n/.exec(buffer))) {
        if (!done && match[0] === '\r' && match.index === buffer.length - 1) break;
        if (line(buffer.slice(0, match.index))) {
          await reader.cancel().catch(() => undefined);
          return;
        }
        buffer = buffer.slice(match.index + match[0].length);
      }
      if (done) {
        if (buffer) line(buffer);
        dispatch();
        break;
      }
    }
  } catch (error) {
    await reader.cancel().catch(() => undefined);
    throw error;
  } finally { reader.releaseLock(); }
}
