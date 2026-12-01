import { useEffect, useState } from 'react';
import { getBridge } from '@/lib/bridge';
import { cx } from '../common';

/**
 * Caption buttons at the header's right edge (DESIGN.md §6.1).
 * - `overlay` (Windows titleBarOverlay): native buttons with Snap Layouts are drawn by the OS; we
 *   only reserve their width.
 * - `custom`: Windows-style 46 px buttons with 10 px 1 px-stroke glyphs (close hover #C42B1C), or
 *   GNOME-style 24 px round buttons on Linux.
 * - `native` / `none` (system title bar, tiling WMs): nothing.
 */
export function WindowControls() {
  const bridge = getBridge();
  const [max, setMax] = useState(false);
  useEffect(() => {
    if (bridge.windowChrome !== 'custom') return;
    let alive = true;
    void bridge.window.isMaximized().then((m) => alive && setMax(m));
    const off = bridge.window.onMaximizedChange(setMax);
    return () => {
      alive = false;
      off();
    };
  }, [bridge]);
  if (bridge.windowChrome === 'overlay') return <div aria-hidden data-winctl className="h-full shrink-0" style={{ width: bridge.windowControlsWidth }} />;
  if (bridge.windowChrome !== 'custom') return null;

  if (bridge.platform === 'linux') {
    const round = 'flex size-6 items-center justify-center rounded-full bg-hover text-fg-2 transition-colors duration-(--dur-fast) hover:bg-active hover:text-fg';
    return (
      <div data-winctl className="no-drag relative z-(--z-winctl) ml-1 flex h-full shrink-0 items-center gap-2 pr-3 pl-1" role="group" aria-label="Window controls">
        <button type="button" aria-label="Minimize" className={round} onClick={() => bridge.window.minimize()}>
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden>
            <path d="M2 5.5h6" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
          </svg>
        </button>
        <button type="button" aria-label={max ? 'Restore' : 'Maximize'} className={round} onClick={() => bridge.window.maximizeToggle()}>
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden fill="none" stroke="currentColor" strokeWidth="1.25">
            {max ? <rect x="2.5" y="2.5" width="5" height="5" rx="0.5" /> : <rect x="1.75" y="1.75" width="6.5" height="6.5" rx="0.75" />}
          </svg>
        </button>
        <button type="button" aria-label="Close" className={round} onClick={() => bridge.window.close()}>
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden>
            <path d="M2.5 2.5l5 5M7.5 2.5l-5 5" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
          </svg>
        </button>
      </div>
    );
  }

  const btn = 'flex h-full w-(--winctl-w) items-center justify-center text-fg-2 transition-colors duration-(--dur-fast)';
  return (
    <div data-winctl className="no-drag relative z-(--z-winctl) ml-1 flex h-full shrink-0 self-stretch" role="group" aria-label="Window controls">
      <button type="button" aria-label="Minimize" className={cx(btn, 'hover:bg-hover hover:text-fg')} onClick={() => bridge.window.minimize()}>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden>
          <path d="M0 5.5h10" stroke="currentColor" strokeWidth="1" />
        </svg>
      </button>
      <button type="button" aria-label={max ? 'Restore' : 'Maximize'} className={cx(btn, 'hover:bg-hover hover:text-fg')} onClick={() => bridge.window.maximizeToggle()}>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden fill="none" stroke="currentColor" strokeWidth="1">
          {max ? (
            <>
              <rect x="0.5" y="2.5" width="7" height="7" />
              <path d="M2.5 2.5v-2h7v7h-2" />
            </>
          ) : (
            <rect x="0.5" y="0.5" width="9" height="9" />
          )}
        </svg>
      </button>
      <button type="button" aria-label="Close" className={cx(btn, 'ui-winctl-close')} onClick={() => bridge.window.close()}>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden>
          <path d="M0 0l10 10M10 0 0 10" stroke="currentColor" strokeWidth="1" />
        </svg>
      </button>
    </div>
  );
}
