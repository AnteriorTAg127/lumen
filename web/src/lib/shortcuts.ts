import { useEffect, useRef } from 'react';

/** macOS 判定：用于把 `Mod` 映射到 ⌘ 或 Ctrl。 */
export const isMac =
  typeof navigator !== 'undefined' &&
  /mac|iphone|ipad|ipod/i.test(navigator.platform || navigator.userAgent || '');

/** 提供给界面显示的修饰键名称。 */
export const modLabel = isMac ? '⌘' : 'Ctrl';

export type ShortcutBinding = {
  /** 形如 `Mod+K`、`Alt+ArrowUp`、`?`、`Escape`。 */
  combo: string;
  run: (event: KeyboardEvent) => void;
  /** 默认 false：输入框聚焦时不触发。 */
  allowInInput?: boolean;
  when?: () => boolean;
  /** 默认 true；需要保留浏览器默认行为时传 false。 */
  preventDefault?: boolean;
};

type ParsedCombo = {
  key: string;
  mod: boolean;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  /** 单字符键（如 `?`、`,`）的 Shift 由键盘布局决定，不参与校验。 */
  literal: boolean;
};

const NAMED = /^(escape|esc|enter|tab|arrowup|arrowdown|arrowleft|arrowright|backspace|delete|space|home|end|pageup|pagedown)$/i;

function parseCombo(combo: string): ParsedCombo {
  const parts = combo.split('+');
  const key = (parts.pop() ?? '').trim();
  let mod = false;
  let ctrl = false;
  let alt = false;
  let shift = false;
  for (const part of parts) {
    switch (part.trim().toLowerCase()) {
      case 'mod':
      case 'cmd':
      case 'meta':
        mod = true;
        break;
      case 'ctrl':
      case 'control':
        ctrl = true;
        break;
      case 'alt':
      case 'option':
        alt = true;
        break;
      case 'shift':
        shift = true;
      break;
      default:
        break;
    }
  }
  const literal = key.length === 1 && !NAMED.test(key);
  return { key, mod, ctrl, alt, shift, literal };
}

function matches(parsed: ParsedCombo, event: KeyboardEvent): boolean {
  const pressed = event.key === 'Spacebar' ? ' ' : event.key;
  const wanted = parsed.key === 'Space' ? ' ' : parsed.key;
  if (parsed.literal) {
    if (pressed.toLowerCase() !== wanted.toLowerCase()) return false;
  } else if (pressed.toLowerCase() !== wanted.toLowerCase()) {
    return false;
  }
  const wantsMeta = parsed.mod ? isMac : false;
  const wantsCtrl = parsed.mod ? !isMac : parsed.ctrl;
  if (event.metaKey !== wantsMeta) return false;
  if (event.ctrlKey !== wantsCtrl) return false;
  if (event.altKey !== parsed.alt) return false;
  if (!parsed.literal && event.shiftKey !== parsed.shift) return false;
  return true;
}

/** 判断事件目标是否是可输入的控件（输入框内不劫持普通按键）。 */
export function isEditableTarget(target: unknown): boolean {
  if (!target || typeof target !== 'object') return false;
  const element = target as HTMLElement;
  const tag = element.tagName?.toLowerCase();
  if (tag === 'input' || tag === 'textarea' || tag === 'select') return true;
  if (element.isContentEditable) return true;
  return false;
}

/** 统一注册一组快捷键，处理平台修饰键、输入框豁免与默认行为。 */
export function useShortcuts(bindings: ShortcutBinding[]): void {
  const latest = useRef(bindings);
  latest.current = bindings;

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
      const editable = isEditableTarget(event.target);
      for (const binding of latest.current) {
        const parsed = parseCombo(binding.combo);
        if (!matches(parsed, event)) continue;
        if (editable && !binding.allowInInput) continue;
        if (binding.when && !binding.when()) continue;
        if (event.repeat) return;
        if (binding.preventDefault !== false) event.preventDefault();
        binding.run(event);
        return;
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);
}

export type ShortcutRow = { keys: string; label: string };
export type ShortcutSection = { title: string; rows: ShortcutRow[] };

/** 快捷键说明表：文案与实现同源，避免文档和代码漂移。 */
export function shortcutSections(): ShortcutSection[] {
  const mod = modLabel;
  return [
    {
      title: '全局',
      rows: [
        { keys: `${mod} K`, label: '打开命令面板' },
        { keys: `${mod} B`, label: '折叠 / 展开左侧会话栏' },
        { keys: `${mod} J`, label: '折叠 / 展开右侧检查器' },
        { keys: `${mod} ,`, label: '打开设置' },
        { keys: 'Alt Up / Alt Down', label: '上一个 / 下一个会话' },
        { keys: '?', label: '打开这份快捷键说明' },
        { keys: 'Esc', label: '依次关闭：命令面板 → 弹窗 → 侧栏抽屉' },
      ],
    },
    {
      title: '输入框',
      rows: [
        { keys: `${mod} Enter`, label: '发送当前输入' },
        { keys: 'Enter', label: '发送（Shift+Enter 换行）' },
        { keys: 'Shift Enter', label: '换行' },
        { keys: 'Alt Up / Alt Down', label: '输入框内保留给文本编辑' },
      ],
    },
    {
      title: '命令面板',
      rows: [
        { keys: 'Up / Down', label: '移动选中项' },
        { keys: 'Enter', label: '执行选中项' },
        { keys: 'Tab / Shift Tab', label: '切换分组：动作 / 会话 / 搜索 / 记忆' },
        { keys: '> / / / @', label: '前缀直达动作 / 全库搜索 / 记忆' },
      ],
    },
  ];
}
