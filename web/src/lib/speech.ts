/**
 * 浏览器原生语音能力：
 * - 语音输入用 `webkitSpeechRecognition`（Chrome/Edge/Safari），连续识别 + interim 结果；
 * - 朗读用 `speechSynthesis`，按段落切分，语速 1.0，音色取系统默认。
 * 两者都是本地能力，不发网络请求。这里用最小接口声明代替 `any`。
 */
import { useEffect, useState } from 'react';

type RecognitionResult = { isFinal: boolean; length: number; [index: number]: { transcript: string; confidence: number } };
type RecognitionResultList = { length: number; [index: number]: RecognitionResult };
type RecognitionEvent = { resultIndex: number; results: RecognitionResultList };
type RecognitionErrorEvent = { error: string; message?: string };

interface RecognitionInstance {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  maxAlternatives: number;
  start: () => void;
  stop: () => void;
  abort: () => void;
  onresult: ((event: RecognitionEvent) => void) | null;
  onerror: ((event: RecognitionErrorEvent) => void) | null;
  onend: (() => void) | null;
  onstart: (() => void) | null;
}

type RecognitionConstructor = new () => RecognitionInstance;

type SpeechWindow = {
  webkitSpeechRecognition?: RecognitionConstructor;
  SpeechRecognition?: RecognitionConstructor;
};

function recognitionConstructor(): RecognitionConstructor | null {
  if (typeof window === 'undefined') return null;
  const scope = window as unknown as SpeechWindow;
  return scope.SpeechRecognition ?? scope.webkitSpeechRecognition ?? null;
}

/** 当前浏览器是否支持语音输入。 */
export function canRecognize(): boolean {
  return recognitionConstructor() !== null;
}

export type RecognizeOptions = {
  lang?: string;
  /** 每次识别片段：final=false 为 interim（界面上覆盖），final=true 为定稿（追加）。 */
  onText: (text: string, final: boolean) => void;
  onEnd?: (reason: 'stop' | 'end' | 'error') => void;
  onError?: (message: string) => void;
};

export type SpeechHandle = { stop: () => void };

const RECOGNITION_ERRORS: Record<string, string> = {
  'not-allowed': '麦克风权限被拒绝',
  'service-not-allowed': '当前环境不允许语音识别',
  'audio-capture': '没有可用的麦克风',
  network: '语音识别需要网络连接',
  'no-speech': '没有听到声音',
  aborted: '语音输入已取消',
};

/** 开始语音输入；不支持时返回 null。 */
export function recognize(options: RecognizeOptions): SpeechHandle | null {
  const Constructor = recognitionConstructor();
  if (!Constructor) return null;
  const recognition = new Constructor();
  recognition.lang = options.lang ?? 'zh-CN';
  recognition.continuous = true;
  recognition.interimResults = true;
  recognition.maxAlternatives = 1;

  let stopped = false;
  recognition.onresult = event => {
    let segment = '';
    let final = true;
    for (let index = event.resultIndex; index < event.results.length; index += 1) {
      const result = event.results[index];
      segment += result[0]?.transcript ?? '';
      if (!result.isFinal) final = false;
    }
    if (segment) options.onText(segment, final);
  };
  recognition.onerror = event => {
    stopped = true;
    if (event.error !== 'aborted') options.onError?.(RECOGNITION_ERRORS[event.error] ?? `语音输入出错：${event.error}`);
    options.onEnd?.('error');
  };
  recognition.onend = () => {
    options.onEnd?.(stopped ? 'stop' : 'end');
  };

  try {
    recognition.start();
  } catch {
    options.onError?.('语音输入启动失败');
    return null;
  }

  return {
    stop: () => {
      stopped = true;
      try {
        recognition.stop();
      } catch {
        recognition.abort();
      }
    },
  };
}

/** 当前浏览器是否支持朗读。 */
export function canSpeak(): boolean {
  return typeof window !== 'undefined' && 'speechSynthesis' in window && typeof SpeechSynthesisUtterance !== 'undefined';
}

/** 去掉 markdown 记号并按段落/句子切分，避免一条长句被引擎吞掉。 */
export function splitSpeech(text: string): string[] {
  const cleaned = text
    .replace(/```[\s\S]*?```/g, '（代码块略）')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[*_~#>]+/g, ' ')
    .replace(/\r/g, '');
  const paragraphs = cleaned
    .split(/\n{2,}/)
    .map(part => part.replace(/\s+/g, ' ').trim())
    .filter(Boolean);
  const chunks: string[] = [];
  for (const paragraph of paragraphs) {
    if (paragraph.length <= 240) {
      chunks.push(paragraph);
      continue;
    }
    let rest = paragraph;
    while (rest.length > 240) {
      const cut = Math.max(rest.lastIndexOf('。', 220), rest.lastIndexOf('，', 220), rest.lastIndexOf('. ', 220));
      const end = cut > 80 ? cut + 1 : 220;
      chunks.push(rest.slice(0, end).trim());
      rest = rest.slice(end).trim();
    }
    if (rest) chunks.push(rest);
  }
  return chunks;
}

const listeners = new Set<() => void>();
let activeId: string | null = null;
let generation = 0;

function publish(next: string | null): void {
  activeId = next;
  for (const listener of listeners) listener();
}

/** 停止朗读并清空队列。 */
export function stopSpeaking(): void {
  generation += 1;
  if (canSpeak()) window.speechSynthesis.cancel();
  if (activeId !== null) publish(null);
}

/** 朗读一段文本；`id` 用于让按钮显示「停止」。 */
export function speak(text: string, id = 'default'): void {
  if (!canSpeak()) return;
  stopSpeaking();
  const chunks = splitSpeech(text);
  if (!chunks.length) return;
  const token = generation;
  publish(id);
  let index = 0;
  const next = () => {
    if (token !== generation) return;
    if (index >= chunks.length) {
      publish(null);
      return;
    }
    const utterance = new SpeechSynthesisUtterance(chunks[index]);
    index += 1;
    utterance.rate = 1;
    utterance.onend = () => {
      if (token !== generation) return;
      next();
    };
    utterance.onerror = () => {
      if (token === generation) publish(null);
    };
    window.speechSynthesis.speak(utterance);
  };
  next();
}

/** 朗读状态：哪条消息正在读，以及控制函数。 */
export function useSpeech(): { speakingId: string | null; speak: (text: string, id?: string) => void; stop: () => void } {
  const [id, setId] = useState<string | null>(activeId);
  useEffect(() => {
    const listener = () => setId(activeId);
    listeners.add(listener);
    listener();
    return () => {
      listeners.delete(listener);
    };
  }, []);
  return { speakingId: id, speak, stop: stopSpeaking };
}
