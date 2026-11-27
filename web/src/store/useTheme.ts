import { useCallback, useEffect, useState } from 'react';
import type { Theme } from '../lib/types';

export type ThemeMode = Theme | 'system';
export const themeModes = ['system', 'light', 'dark'] as const;
export const themeLabels: Record<ThemeMode, string> = { system: '跟随系统', light: '浅色', dark: '深色' };
const themeKey = 'lumen_theme';

function readThemeMode(): ThemeMode {
  try {
    const value = localStorage.getItem(themeKey);
    if (value === 'light' || value === 'dark') return value;
  } catch { /* The theme still works without persistent storage. */ }
  return 'system';
}

export function applyThemeMode(mode: ThemeMode) {
  if (mode === 'system') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = mode;
}

/** 服务端设置里的主题：仅当本机还没有明确选择时采用，避免覆盖用户在本机的选择。 */
export function adoptServerTheme(value: string | undefined) {
  if (value !== 'light' && value !== 'dark') return;
  try { if (localStorage.getItem(themeKey)) return; } catch { /* ignore */ }
  applyThemeMode(value);
}

// Run before React's first render. CSS watches the OS color scheme directly.
export function initializeTheme() { applyThemeMode(readThemeMode()); }

export function useTheme() {
  const [mode, setMode] = useState(readThemeMode);
  const change = useCallback((next: ThemeMode) => {
    applyThemeMode(next);
    setMode(next);
    try { localStorage.setItem(themeKey, next); } catch { /* In-memory preference remains active. */ }
  }, []);

  useEffect(() => {
    const sync = (event: StorageEvent) => {
      if (event.key !== themeKey && event.key !== null) return;
      const next = readThemeMode();
      applyThemeMode(next);
      setMode(next);
    };
    addEventListener('storage', sync);
    return () => removeEventListener('storage', sync);
  }, []);

  return [mode, change] as const;
}
