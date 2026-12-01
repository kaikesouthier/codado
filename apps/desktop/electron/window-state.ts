/**
 * Window size/position persistence (userData/window-state.json). `fitBounds` is pure: it keeps a
 * saved window only where a display can show it (monitor unplugged, resolution changed) and
 * clamps its size to that display. Lane "shell".
 */
import { readFileSync } from 'node:fs';
import { writeFileAtomic } from './settings';

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface SavedWindowState {
  /** Normal (restored) bounds, absent on first launch. */
  bounds: Rect | null;
  maximized: boolean;
  fullscreen: boolean;
}

export interface FitOptions {
  defaultWidth: number;
  defaultHeight: number;
  minWidth: number;
  minHeight: number;
}

/** Of the window's top strip (where the drag region is), this much must be on a display. */
const MIN_VISIBLE_W = 120;
const MIN_VISIBLE_H = 40;

const finite = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

export function parseWindowState(raw: unknown): SavedWindowState {
  const d = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  const b = (typeof d.bounds === 'object' && d.bounds !== null ? d.bounds : null) as Record<string, unknown> | null;
  const bounds =
    b && finite(b.x) && finite(b.y) && finite(b.width) && finite(b.height) && b.width > 0 && b.height > 0
      ? { x: Math.round(b.x), y: Math.round(b.y), width: Math.round(b.width), height: Math.round(b.height) }
      : null;
  return { bounds, maximized: d.maximized === true, fullscreen: d.fullscreen === true };
}

function overlap(a: Rect, b: Rect): { w: number; h: number } {
  const w = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x);
  const h = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
  return { w: Math.max(0, w), h: Math.max(0, h) };
}

/**
 * Bounds to open the window with. `workAreas[0]` is the primary display's work area. Returns
 * `{ width, height }` only (centered by the OS) when there is nothing usable to restore.
 */
export function fitBounds(saved: Rect | null, workAreas: Rect[], opts: FitOptions): Partial<Rect> & { width: number; height: number } {
  const primary = workAreas[0];
  const clampSize = (w: number, h: number, area: Rect | undefined) => ({
    width: Math.max(opts.minWidth, Math.min(w, area ? area.width : w)),
    height: Math.max(opts.minHeight, Math.min(h, area ? area.height : h)),
  });
  if (!saved) return clampSize(opts.defaultWidth, opts.defaultHeight, primary);
  // The display showing most of the window's top strip.
  const strip: Rect = { x: saved.x, y: saved.y, width: saved.width, height: Math.min(saved.height, 48) };
  let best: Rect | undefined;
  let bestArea = 0;
  for (const area of workAreas) {
    const o = overlap(strip, area);
    if (o.w >= Math.min(MIN_VISIBLE_W, saved.width) && o.h >= Math.min(MIN_VISIBLE_H, strip.height) && o.w * o.h > bestArea) {
      best = area;
      bestArea = o.w * o.h;
    }
  }
  if (!best) return clampSize(saved.width, saved.height, primary);
  const size = clampSize(saved.width, saved.height, best);
  // Pull the window fully inside the display it is on when it overhangs.
  const x = Math.min(Math.max(saved.x, best.x), best.x + best.width - size.width);
  const y = Math.min(Math.max(saved.y, best.y), best.y + best.height - size.height);
  return { x, y, ...size };
}

export function readWindowState(file: string): SavedWindowState {
  try {
    return parseWindowState(JSON.parse(readFileSync(file, 'utf8')));
  } catch {
    return { bounds: null, maximized: false, fullscreen: false };
  }
}

export function writeWindowState(file: string, state: SavedWindowState): void {
  try {
    writeFileAtomic(file, `${JSON.stringify(state)}\n`);
  } catch (e) {
    console.error('[codado] cannot save the window state:', (e as Error).message);
  }
}

/** The subset of BrowserWindow the keeper needs (tests pass a fake). */
export interface TrackableWindow {
  isMaximized(): boolean;
  isMinimized(): boolean;
  isFullScreen(): boolean;
  getNormalBounds(): Rect;
  on(event: 'resize' | 'move' | 'maximize' | 'unmaximize' | 'enter-full-screen' | 'leave-full-screen' | 'close', cb: () => void): unknown;
}

/** Saves the window state (debounced while moving/resizing, immediately on close). */
export function trackWindowState(win: TrackableWindow, file: string, initial: SavedWindowState, delayMs = 400): { flush(): void } {
  let state = initial;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const capture = () => {
    if (win.isMinimized()) return;
    const maximized = win.isMaximized();
    const fullscreen = win.isFullScreen();
    state = { bounds: win.getNormalBounds(), maximized, fullscreen };
  };
  const schedule = () => {
    capture();
    clearTimeout(timer);
    timer = setTimeout(flush, delayMs);
  };
  const flush = () => {
    clearTimeout(timer);
    timer = undefined;
    writeWindowState(file, state);
  };
  for (const ev of ['resize', 'move', 'maximize', 'unmaximize', 'enter-full-screen', 'leave-full-screen'] as const) win.on(ev, schedule);
  win.on('close', () => {
    capture();
    flush();
  });
  return { flush };
}

/** The subset of BrowserWindow `settleBounds` needs (tests pass a fake). */
export interface SettleWindow {
  getNormalBounds(): Rect;
  setBounds(bounds: Rect): void;
}

const sameRect = (a: Rect, b: Rect): boolean => a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height;

/**
 * Makes a window's restored bounds equal the saved ones. On a scaled display Electron's frameless
 * window (`titleBarStyle: 'hidden'` + `titleBarOverlay`) reports a size a few DIPs larger than the
 * one it was created or resized with (the invisible resize border is rounded per scale factor), so
 * "save getNormalBounds, restore it as the constructor size" grew the window on every launch.
 * Each pass requests the saved size corrected by the error just observed, which converges within
 * two or three passes at 1.75; at fractional scales some sizes are not representable and the loop
 * would oscillate between two neighbours, so it is capped. After it, the saved value is the
 * reachable one and save → restore → save is a fixed point. Call it while the window is hidden and
 * not yet maximized. Returns the bounds the window ended up with.
 */
export function settleBounds(win: SettleWindow, want: Partial<Rect> & { width: number; height: number }, maxIter = 4): Rect {
  const first = win.getNormalBounds();
  const target: Rect = { x: want.x ?? first.x, y: want.y ?? first.y, width: want.width, height: want.height };
  let request: Rect = { ...target };
  for (let i = 0; i < maxIter; i++) {
    const got = i === 0 ? first : win.getNormalBounds();
    if (sameRect(got, target)) return got;
    request = { x: target.x, y: target.y, width: request.width + (target.width - got.width), height: request.height + (target.height - got.height) };
    win.setBounds(request);
  }
  return win.getNormalBounds();
}
