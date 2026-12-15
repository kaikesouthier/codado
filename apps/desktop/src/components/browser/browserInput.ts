/**
 * The browser pane's pure helpers: where the picture is drawn in the pane (letterboxed), pane
 * points to page coordinates, and DOM mouse / wheel / key events to `browser_input` events
 * (codado-core `BrowserInputEvent`; the daemon turns them into DevTools `Input.*` calls).
 */
import { BROWSER_MODIFIER, type BrowserInputEvent, type BrowserMouseButton, type BrowserViewTab } from '@/lib/protocol/types';

export interface Size {
  width: number;
  height: number;
}

export interface Rect extends Size {
  x: number;
  y: number;
}

/** Where a `frame`-sized picture is drawn inside `box`, scaled to fit with its aspect kept (centred; bars on two sides). */
export function letterbox(box: Size, frame: Size): Rect {
  if (!(box.width > 0) || !(box.height > 0) || !(frame.width > 0) || !(frame.height > 0)) return { x: 0, y: 0, width: 0, height: 0 };
  const scale = Math.min(box.width / frame.width, box.height / frame.height);
  const width = frame.width * scale;
  const height = frame.height * scale;
  return { x: (box.width - width) / 2, y: (box.height - height) / 2, width, height };
}

/**
 * A point in the pane (CSS pixels from the box's top-left) as page coordinates (the frame's CSS
 * pixels). Null outside the picture (the bars), unless `clamp` (a drag that left it).
 */
export function toPage(point: { x: number; y: number }, box: Size, frame: Size, clamp = false): { x: number; y: number } | null {
  const r = letterbox(box, frame);
  if (!r.width || !r.height) return null;
  let u = (point.x - r.x) / r.width;
  let v = (point.y - r.y) / r.height;
  if (clamp) {
    u = Math.min(1, Math.max(0, u));
    v = Math.min(1, Math.max(0, v));
  } else if (u < 0 || u > 1 || v < 0 || v > 1) {
    return null;
  }
  // Two decimals: CDP takes fractional CSS pixels; more digits only bloat the frame.
  return { x: round2(Math.min(u * frame.width, frame.width - 0.01)), y: round2(Math.min(v * frame.height, frame.height - 0.01)) };
}

function round2(n: number): number {
  return Math.round(Math.max(0, n) * 100) / 100;
}

export interface ModifierKeys {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

/** The `modifiers` bit field: Alt 1, Ctrl 2, Meta 4, Shift 8. */
export function modifiersOf(e: ModifierKeys): number {
  return (e.altKey ? BROWSER_MODIFIER.alt : 0) | (e.ctrlKey ? BROWSER_MODIFIER.ctrl : 0) | (e.metaKey ? BROWSER_MODIFIER.meta : 0) | (e.shiftKey ? BROWSER_MODIFIER.shift : 0);
}

const BUTTONS: readonly BrowserMouseButton[] = ['left', 'middle', 'right', 'back', 'forward'];

/** The DOM's `MouseEvent.button` (0 left, 1 middle, 2 right, 3 back, 4 forward) by name. */
export function buttonName(button: number): BrowserMouseButton {
  return BUTTONS[button] ?? 'none';
}

export interface MouseLike extends ModifierKeys {
  button: number;
  buttons: number;
  detail: number;
}

/** A mouse event at page point `at` (`detail` is the click count of a down / up). */
export function mouseInput(action: 'move' | 'down' | 'up', at: { x: number; y: number }, e: MouseLike): BrowserInputEvent {
  return {
    kind: 'mouse',
    action,
    x: at.x,
    y: at.y,
    button: action === 'move' ? buttonName(firstHeld(e.buttons)) : buttonName(e.button),
    buttons: e.buttons,
    click_count: action === 'move' ? 0 : Math.max(1, e.detail || 1),
    modifiers: modifiersOf(e),
  };
}

/** The `button` a move reports: the first one held (bit order left, right, middle, back, forward). */
function firstHeld(buttons: number): number {
  if (buttons & 1) return 0;
  if (buttons & 4) return 1;
  if (buttons & 2) return 2;
  if (buttons & 8) return 3;
  if (buttons & 16) return 4;
  return -1;
}

/** Pixels per wheel "line" (Chromium scrolls 40 px a notch) and the page a "page" scroll moves. */
export const WHEEL_LINE_PX = 40;

export interface WheelLike extends ModifierKeys {
  deltaX: number;
  deltaY: number;
  /** 0 pixels, 1 lines, 2 pages. */
  deltaMode: number;
}

/** The wheel's deltas in CSS pixels of the page (`page` = its viewport, for page scrolls). */
export function wheelDeltas(e: Pick<WheelLike, 'deltaX' | 'deltaY' | 'deltaMode'>, page: Size): { delta_x: number; delta_y: number } {
  const [fx, fy] = e.deltaMode === 1 ? [WHEEL_LINE_PX, WHEEL_LINE_PX] : e.deltaMode === 2 ? [page.width || 800, page.height || 600] : [1, 1];
  return { delta_x: round2s(e.deltaX * fx), delta_y: round2s(e.deltaY * fy) };
}

function round2s(n: number): number {
  return Number.isFinite(n) ? Math.round(n * 100) / 100 : 0;
}

export function wheelInput(at: { x: number; y: number }, e: WheelLike, page: Size): BrowserInputEvent {
  return { kind: 'wheel', x: at.x, y: at.y, ...wheelDeltas(e, page), modifiers: modifiersOf(e) };
}

export interface KeyLike extends ModifierKeys {
  key: string;
  code: string;
  keyCode: number;
  location: number;
  repeat: boolean;
  getModifierState?: (key: string) => boolean;
}

/** One printable character (a code point that is not a control character). */
export function isPrintable(key: string): boolean {
  const chars = [...key];
  if (chars.length !== 1) return false;
  const c = key.codePointAt(0)!;
  return c > 0x1f && (c < 0x7f || c > 0x9f);
}

/**
 * A key event as `browser_input`. `text` is what the key types (`key` when it is one printable
 * character), sent only when no command modifier is held: the daemon drops it then anyway. AltGr
 * (reported as Ctrl+Alt on Windows) and macOS Option type characters: their Ctrl / Alt bits are
 * left out so the character arrives.
 */
export function keyInput(action: 'down' | 'up', e: KeyLike, isMac = false): BrowserInputEvent {
  let modifiers = modifiersOf(e);
  const printable = isPrintable(e.key);
  const altGraph = !!e.getModifierState?.('AltGraph');
  if (printable && altGraph) modifiers &= ~(BROWSER_MODIFIER.alt | BROWSER_MODIFIER.ctrl);
  else if (printable && isMac && e.altKey && !e.ctrlKey && !e.metaKey) modifiers &= ~BROWSER_MODIFIER.alt;
  const commanding = (modifiers & (BROWSER_MODIFIER.alt | BROWSER_MODIFIER.ctrl | BROWSER_MODIFIER.meta)) !== 0;
  return {
    kind: 'key',
    action,
    key: e.key,
    code: e.code,
    key_code: e.keyCode,
    text: printable && !commanding ? e.key : null,
    modifiers,
    location: e.location,
    repeat: e.repeat,
  };
}

/**
 * Keys the pane leaves to the app while the page has the keyboard, so the user can always get out:
 * F6 / Shift+F6 (focus zones), Ctrl/Cmd+K (palette), Ctrl/Cmd+Shift+B (this pane), Ctrl/Cmd+,
 * (settings). Everything else goes to the page.
 */
export function isAppKey(e: Pick<KeyLike, 'key' | 'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey'>): boolean {
  if (e.key === 'F6' && !e.ctrlKey && !e.metaKey && !e.altKey) return true;
  const mod = e.ctrlKey || e.metaKey;
  if (!mod || e.altKey) return false;
  const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  return (k === 'k' && !e.shiftKey) || (k === 'b' && e.shiftKey) || k === ',';
}

/** Ctrl/Cmd+V: pasted as text (the `paste` event), not sent as a key. */
export function isPasteKey(e: Pick<KeyLike, 'key' | 'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey'>): boolean {
  return (e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'v';
}

/**
 * What the address field opens: http(s) addresses as typed; a bare host gets `https://` (`http://`
 * for localhost and loopback addresses). Null for anything else (the daemon opens only http(s)).
 */
export function addressToUrl(text: string): string | null {
  const t = text.trim();
  if (!t || /\s/.test(t)) return null;
  if (/^https?:\/\//i.test(t)) return URL.canParse(t) ? t : null;
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(t)) return null; // another scheme
  const local = /^(localhost|127(?:\.\d{1,3}){3}|\[::1\])(?::\d+)?(?:[/?#]|$)/i.test(t);
  if (!local && !/^[^/?#:]+\.[^/?#:]+(?::\d+)?(?:[/?#]|$)/.test(t)) return null;
  const url = `${local ? 'http' : 'https'}://${t}`;
  return URL.canParse(url) ? url : null;
}

/** A tab chip's text: the page's title, else its address, else the tab's name. */
export function tabLabel(tab: Pick<BrowserViewTab, 'name' | 'title' | 'url'>): string {
  return tab.title.trim() || tab.url.replace(/^https?:\/\//, '').replace(/\/$/, '') || tab.name;
}
