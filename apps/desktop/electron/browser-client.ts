/**
 * The app's `browser_client` claim (docs/BROWSER_PLAN.md, the browser pane): whether this client
 * shows the `browser` tool's pages in a pane of its own (`dock`, Settings › Browser › "Show the
 * browser": In the app) and a point on the monitor the app is on (`home`), where the daemon puts
 * the browser's own window when it shows one (popped out, a hand-off, or "In its own window").
 *
 * `home` is the centre of the main window, in the desktop's coordinates: physical pixels on Windows
 * (`screen.dipToScreenPoint`; the daemon places windows with Win32 calls), DIPs elsewhere.
 * Lane "shell".
 */
import type { BrowserPanePreference } from '../src/lib/ipc-contract';
import type { BrowserClientClaim } from './transport';

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** The claim for a window at `bounds` (null: no window; the daemon keeps its own default place). */
export function browserClientClaim(
  pane: BrowserPanePreference,
  bounds: Rect | null,
  platform: NodeJS.Platform,
  dipToScreenPoint: (p: { x: number; y: number }) => { x: number; y: number },
): BrowserClientClaim {
  const dock = pane !== 'window';
  if (!bounds || !(bounds.width > 0) || !(bounds.height > 0)) return { dock };
  const centre = { x: Math.round(bounds.x + bounds.width / 2), y: Math.round(bounds.y + bounds.height / 2) };
  if (platform !== 'win32') return { dock, home: centre };
  try {
    const p = dipToScreenPoint(centre);
    return Number.isFinite(p.x) && Number.isFinite(p.y) ? { dock, home: { x: Math.round(p.x), y: Math.round(p.y) } } : { dock };
  } catch {
    return { dock };
  }
}

/**
 * Calls `onChange` when the window settles on another display: `check` is called on every move or
 * resize and waits `delayMs` of quiet (a drag fires dozens) before comparing the display id.
 */
export function displayWatcher(displayOf: () => number | null, onChange: () => void, delayMs = 400): { check: () => void; dispose: () => void } {
  let last: number | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  return {
    check() {
      clearTimeout(timer);
      timer = setTimeout(() => {
        timer = undefined;
        const id = displayOf();
        if (id === null || id === last) return;
        last = id;
        onChange();
      }, delayMs);
    },
    dispose() {
      clearTimeout(timer);
      timer = undefined;
    },
  };
}
