import { useLayoutEffect, useState } from 'react';

export type ThemePreference = 'system' | 'light' | 'dark';
// Persisted preference key retained so upgrades preserve the selected theme.
const STORAGE_KEY = 'agentlink.theme';
const QUERY = '(prefers-color-scheme: dark)';

export function readThemePreference(): ThemePreference {
  try {
    const value = localStorage.getItem(STORAGE_KEY);
    return value === 'light' || value === 'dark' ? value : 'system';
  } catch { return 'system'; }
}

export function applyTheme(preference: ThemePreference, systemDark = typeof matchMedia === 'function' && matchMedia(QUERY).matches) {
  const dark = preference === 'dark' || (preference === 'system' && systemDark);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  document.documentElement.classList.toggle('dark', dark);
}

export function useTheme() {
  const [preference, setPreference] = useState(readThemePreference);
  useLayoutEffect(() => {
    const media = typeof matchMedia === 'function' ? matchMedia(QUERY) : null;
    const refresh = () => applyTheme(preference, media?.matches ?? false);
    refresh();
    try { localStorage.setItem(STORAGE_KEY, preference); } catch { /* theme still applies locally */ }
    if (preference === 'system') {
      media?.addEventListener('change', refresh);
      return () => media?.removeEventListener('change', refresh);
    }
  }, [preference]);
  return { preference, setPreference };
}
