/**
 * Platform decisions that are pure functions of argv/env (vitest covers them):
 * window chrome per DESIGN.md §6.1 and the command-line → AppCommand mapping used by the
 * single-instance handoff, the Windows jump list and the tray. Lane "shell".
 */
import type { AppCommand, WindowChrome } from '../src/lib/ipc-contract';
import { SESSION_ID } from './settings';

/** Three 46 px caption buttons (Windows titleBarOverlay, and the renderer's custom buttons). */
export const CAPTION_BUTTONS_WIDTH = 138;

/** Tiling window managers: no caption buttons at all (DESIGN.md §6.1). */
const TILING_WM = /\b(sway|i3|hyprland|bspwm|dwm|awesome|xmonad|qtile|river|niri|herbstluftwm|leftwm|spectrwm|ratpoison|cosmic-comp-tiling)\b/i;

export function isTilingWm(env: NodeJS.ProcessEnv): boolean {
  const names = [env.XDG_CURRENT_DESKTOP, env.XDG_SESSION_DESKTOP, env.DESKTOP_SESSION, env.SWAYSOCK ? 'sway' : '', env.HYPRLAND_INSTANCE_SIGNATURE ? 'hyprland' : '', env.I3SOCK ? 'i3' : '']
    .filter(Boolean)
    .join(' ')
    .replace(/:/g, ' ');
  return TILING_WM.test(names);
}

export interface ChromeDecision {
  kind: WindowChrome;
  /** Px reserved at the header's right edge. */
  width: number;
}

/**
 * - "Use system title bar" → `native` (OS frame, no caption area).
 * - Windows → `overlay`: frameless with `titleBarOverlay`, native caption buttons + Snap Layouts.
 * - Linux on a tiling WM → `none`; otherwise `custom` (frameless; the renderer draws the buttons).
 */
export function decideWindowChrome(platform: NodeJS.Platform, env: NodeJS.ProcessEnv, useSystemTitleBar: boolean): ChromeDecision {
  if (useSystemTitleBar) return { kind: 'native', width: 0 };
  if (platform === 'win32') return { kind: 'overlay', width: CAPTION_BUTTONS_WIDTH };
  if (platform === 'darwin') return { kind: 'native', width: 0 };
  if (isTilingWm(env)) return { kind: 'none', width: 0 };
  return { kind: 'custom', width: CAPTION_BUTTONS_WIDTH };
}

/**
 * The AppCommand a command line asks for (first match wins), e.g. from a jump-list task or a
 * second launch: `--new-session`, `--open-session=<id>` / `--open-session <id>`, `--settings`,
 * `--command-palette`, `--next-needs-you`. Unknown flags (Chromium's own) are ignored.
 */
export function parseArgvCommand(argv: readonly string[]): AppCommand | null {
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (a === '--new-session') return { type: 'new_session' };
    if (a === '--settings') return { type: 'open_settings' };
    if (a === '--command-palette') return { type: 'command_palette' };
    if (a === '--next-needs-you') return { type: 'next_needs_you' };
    if (a === '--open-session' || a.startsWith('--open-session=')) {
      const id = a.includes('=') ? a.slice(a.indexOf('=') + 1) : argv[i + 1];
      if (id && SESSION_ID.test(id)) return { type: 'open_session', session_id: id };
    }
  }
  return null;
}

/** Background color painted before the renderer's first frame (tokens.css `--bg-app`). */
export function windowBackground(dark: boolean): string {
  return dark ? '#191816' : '#F3F0EA';
}

/** Caption colors before the renderer sends its own (`--bg-canvas` / `--text-2`). */
export function overlayColors(dark: boolean): { color: string; symbolColor: string } {
  return dark ? { color: '#201F1C', symbolColor: '#BDB7AD' } : { color: '#FAF8F4', symbolColor: '#57524A' };
}

/** http(s) and mailto only; anything else (file:, javascript:, custom protocol handlers) is refused. */
export function safeExternalUrl(url: unknown): string | null {
  if (typeof url !== 'string' || url.length > 8192 || url.includes('\0')) return null;
  let u: URL;
  try {
    u = new URL(url);
  } catch {
    return null;
  }
  if (u.protocol !== 'http:' && u.protocol !== 'https:' && u.protocol !== 'mailto:') return null;
  if ((u.protocol === 'http:' || u.protocol === 'https:') && !u.hostname) return null;
  return u.toString();
}

// ---------------------------------------------------------------------------------------------
// Dev switches

/** What the dev-only environment switches mean for this build. */
export interface DevSwitches {
  /** Origin (`http://127.0.0.1:5199`) of the Vite dev server the window loads, or null. */
  devUrl: string | null;
  /** `CODADO_MOCK=1`: the renderer uses its in-memory mock daemon. */
  mock: boolean;
  /** A switch was set but ignored (packaged build) or rejected (bad value): one line for the log. */
  ignored: string[];
}

/**
 * `VITE_DEV_SERVER_URL` and `CODADO_MOCK` are development tools. In a packaged build they are
 * inert (an environment variable must never make some other origin the privileged window). In
 * development the URL must be plain http on a loopback host; only its origin is kept, so a path
 * or credentials cannot slip in, and a malformed value yields null instead of throwing.
 */
export function resolveDevSwitches(env: NodeJS.ProcessEnv, isPackaged: boolean): DevSwitches {
  const ignored: string[] = [];
  const raw = env.VITE_DEV_SERVER_URL?.trim().replace(/\/$/, '');
  const wantsMock = env.CODADO_MOCK === '1';
  if (isPackaged) {
    if (raw) ignored.push('VITE_DEV_SERVER_URL is ignored in a packaged build');
    if (wantsMock) ignored.push('CODADO_MOCK is ignored in a packaged build');
    return { devUrl: null, mock: false, ignored };
  }
  let devUrl: string | null = null;
  if (raw) {
    try {
      const u = new URL(raw);
      const loopback = u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '[::1]';
      if (u.protocol === 'http:' && loopback) devUrl = u.origin;
      else ignored.push('VITE_DEV_SERVER_URL must be http on a loopback host; ignored');
    } catch {
      ignored.push('VITE_DEV_SERVER_URL is not a URL; ignored');
    }
  }
  return { devUrl, mock: wantsMock, ignored };
}

// ---------------------------------------------------------------------------------------------
// IPC trust

/** The parts of an IPC event and its window that the trust decision reads. */
export interface SenderLike {
  sender: unknown;
  senderFrame?: { url: string; origin?: string; parent?: unknown } | null;
}

/**
 * True when an IPC message comes from the app window's own top-level page: the window's
 * webContents, no subframe, a URL under the app origin (or the dev server's, in development) and,
 * where Electron reports it, the same origin. The origin check matters for the error page that
 * replaces the app after a failed load: its frame URL can still read `app://codado/...` while its
 * origin is `null`, and it must not be trusted.
 */
export function isTrustedSender(windowContents: unknown, e: SenderLike, appOrigin: string, devOrigin: string | null): boolean {
  if (!windowContents || e.sender !== windowContents) return false;
  const frame = e.senderFrame;
  if (!frame || frame.parent) return false;
  const origin = devOrigin ?? appOrigin;
  if (typeof frame.url !== 'string' || !frame.url.startsWith(`${origin}/`)) return false;
  if (typeof frame.origin === 'string' && frame.origin !== origin) return false;
  return true;
}

// ---------------------------------------------------------------------------------------------
// Rate limiting

export interface OpenLimiterOptions {
  /** Sustained rate. */
  perSecond: number;
  /** Largest burst (also the initial allowance). */
  burst: number;
  /** Test hook. */
  now?: () => number;
}

/** A token bucket: `take()` is true while the caller is within its allowance. */
export interface OpenLimiter {
  take(): boolean;
}

export function createOpenLimiter(opts: OpenLimiterOptions): OpenLimiter {
  const now = opts.now ?? Date.now;
  let tokens = opts.burst;
  let last = now();
  return {
    take() {
      const t = now();
      tokens = Math.min(opts.burst, tokens + ((t - last) / 1000) * opts.perSecond);
      last = t;
      if (tokens < 1) return false;
      tokens -= 1;
      return true;
    },
  };
}
