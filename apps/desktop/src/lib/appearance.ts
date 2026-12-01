/**
 * Apply app settings to the document (DESIGN.md §4): `data-theme` (always explicit; "system" is
 * resolved here via matchMedia), `data-density`, `data-reading`, `data-motion`, the user sizes,
 * window zoom and the Windows caption-button colors. Owner: data lane; called by the UI lane's
 * ThemeController on every settings change.
 */
import type { Bridge } from './bridge';
import type { AppSettings } from './ipc-contract';

export type ResolvedTheme = 'dark' | 'light';

export function systemTheme(): ResolvedTheme {
  return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
}

export function resolveTheme(pref: AppSettings['theme']): ResolvedTheme {
  return pref === 'system' ? systemTheme() : pref;
}

export function applyAppearance(settings: AppSettings, bridge?: Bridge | null, root: HTMLElement = document.documentElement): ResolvedTheme {
  const theme = resolveTheme(settings.theme);
  root.dataset.theme = theme;
  root.dataset.density = settings.density;
  root.dataset.reading = settings.readingFont;
  if (settings.reduceMotion) root.dataset.motion = 'reduce';
  else delete root.dataset.motion;
  // Sans reading is one step smaller than serif at the same setting (tokens.css: 15 vs 16).
  root.style.setProperty('--prose-size', `${settings.readingFont === 'sans' ? settings.proseSize - 1 : settings.proseSize}px`);
  root.style.setProperty('--code-size', `${settings.codeSize}px`);
  if (bridge) {
    bridge.window.setZoom(settings.zoom);
    const cs = getComputedStyle(root);
    bridge.window.setTitleBarOverlay({
      color: cs.getPropertyValue('--bg-canvas').trim() || (theme === 'dark' ? '#201F1C' : '#FAF8F4'),
      symbolColor: cs.getPropertyValue('--text-2').trim() || (theme === 'dark' ? '#BDB7AD' : '#57524A'),
      height: settings.density === 'compact' ? 48 : 56,
    });
  }
  return theme;
}

/** Re-apply when the OS theme flips while the preference is "system". Returns an unsubscribe. */
export function watchSystemTheme(onChange: () => void): () => void {
  if (typeof matchMedia !== 'function') return () => {};
  const mq = matchMedia('(prefers-color-scheme: light)');
  mq.addEventListener('change', onChange);
  return () => mq.removeEventListener('change', onChange);
}
