/**
 * The Bridge: everything the renderer needs from outside the DOM — the daemon connection,
 * attachments, native dialogs, notifications, window controls and app-level settings.
 *
 * SHARED CONTRACT (foundation). Implementations:
 *   - ElectronBridge (./bridge-electron.ts) over `window.codado` (electron/preload.ts) + a MessagePort.
 *   - BrowserBridge  (./bridge-browser.ts)  direct WebSocket from `?daemon=<port>&token=<token>` —
 *     dev/tests only (the token in a URL is acceptable only there).
 *   - MockBridge     (./mock/bridge.ts)     in-memory daemon with fixtures + scripted streams (`?mock=1`).
 * UI code never imports an implementation: it uses ./api.ts, which uses `getBridge()`.
 */
import type {
  AppCommand,
  AppSettings,
  ClipboardImage,
  CodadoPreloadApi,
  LocalImageFile,
  ConnectionInfo,
  ConnectionStatus,
  DaemonRestartPlan,
  DaemonRestartResult,
  PickedFile,
  PickFilesOptions,
  Platform,
  RestartDaemonResult,
  TitleBarOverlayColors,
  UpdateInstallResult,
  UpdateState,
  WindowChrome,
  WindowState,
} from './ipc-contract';
import type { AttachmentId, AttachmentMeta, Command, CommandResults, Event, SessionId } from './protocol/types';

export type {
  AppCommand,
  AppSettings,
  ClipboardImage,
  LocalImageFile,
  ConnectionInfo,
  ConnectionStatus,
  NotificationPrefs,
  PickedFile,
  PickFilesOptions,
  Platform,
  CodadoBuildView,
  DaemonRestartPlan,
  DaemonRestartResult,
  RestartBinarySource,
  RestartDaemonResult,
  TitleBarOverlayColors,
  UpdateInstallResult,
  UpdateMethod,
  UpdateRelease,
  UpdateState,
  WindowChrome,
  WindowState,
} from './ipc-contract';
export { DEFAULT_APP_SETTINGS, INITIAL_CONNECTION_INFO } from './ipc-contract';

export type Unsubscribe = () => void;

/**
 * The in-app updater (docs/UPDATES_PLAN.md): Electron's (electron/updater.ts), or the mock's
 * (`?update=`). Installing happens only through `install`, on the user's click.
 */
export interface BridgeUpdates {
  getState(): Promise<UpdateState>;
  /** "Check now". Resolves the state after the check. */
  check(): Promise<UpdateState>;
  install(): Promise<UpdateInstallResult>;
  /** The "updated" notice was shown. */
  dismissNotice(): void;
  /** Quit and start the app again. */
  relaunch(): void;
  onState(cb: (state: UpdateState) => void): Unsubscribe;
}

/** A picked file: a path (Electron) or a browser File (browser/mock bridges). */
export interface BridgePickedFile extends PickedFile {
  file?: File;
}

export interface RequestOptions {
  /** Reject with ProtocolError `timeout` after this many ms (default 30 000; 0 = never). */
  timeoutMs?: number;
}

/**
 * A result plus the ordinal of the frame that carried it. Frame ordinals increase by one per
 * incoming frame (events and responses alike) for the life of the Connection, reconnects
 * included, so "event ordinal < snapshot ordinal" means the snapshot already reflects the event.
 */
export interface OrderedResult<T> {
  result: T;
  ord: number;
}

/**
 * One logical daemon connection. It survives reconnects: `request` rejects with ProtocolError
 * `disconnected` while not connected, pending requests reject when the socket drops, and the
 * owner (src/lib/client.ts) re-syncs (list_sessions, re-subscribe, re-fetch snapshots) on every
 * transition to `connected`.
 */
export interface Connection {
  readonly status: ConnectionStatus;
  readonly info: ConnectionInfo;
  /**
   * Send one command and resolve with its validated result. Rejects with `ProtocolError`
   * (`.code` = daemon error code, e.g. `unknown_command`, `session_not_found`, or client-side
   * `disconnected` / `timeout` / `bad_result`).
   */
  request<C extends Command>(cmd: C, options?: RequestOptions): Promise<CommandResults[C['type']]>;
  /**
   * Like `request`, plus the frame ordinal of the response (see `OrderedResult`). Optional so other
   * implementations stay valid; the client falls back to "everything queued so far is older".
   */
  requestOrdered?<C extends Command>(cmd: C, options?: RequestOptions): Promise<OrderedResult<CommandResults[C['type']]>>;
  /**
   * Every validated server event, in order. Unknown events arrive as `{ type: 'unknown' }`.
   * `ord` is the frame ordinal (absent on implementations without ordinals).
   */
  onEvent(cb: (event: Event, ord?: number) => void): Unsubscribe;
  /** Status transitions (also called once immediately with the current status). */
  onStatus(cb: (status: ConnectionStatus, info: ConnectionInfo) => void): Unsubscribe;
  close(): void;
}

export interface WindowControls {
  minimize(): void;
  maximizeToggle(): void;
  close(): void;
  isMaximized(): Promise<boolean>;
  /** Maximized / focus / fullscreen changes (custom caption buttons swap the maximize glyph). */
  onMaximizedChange(cb: (maximized: boolean) => void): Unsubscribe;
  onStateChange(cb: (state: WindowState) => void): Unsubscribe;
  /** Windows `overlay` chrome: recolor the native caption buttons on theme/density change. */
  setTitleBarOverlay(colors: TitleBarOverlayColors): void;
  /** Interface size (90–125 %). */
  setZoom(factor: number): void;
}

export interface Bridge {
  readonly kind: 'electron' | 'browser' | 'mock';
  readonly platform: Platform;
  readonly appVersion: string;
  readonly windowChrome: WindowChrome;
  /** Px reserved at the header's right edge for caption buttons. */
  readonly windowControlsWidth: number;
  /** App settings available synchronously at startup (first paint). */
  readonly initialSettings: AppSettings;
  /** OS account name (Electron only) for the Home greeting; absent or null elsewhere. */
  readonly userName?: string | null;

  /** Open (or return the already open) daemon connection. Never throws; watch `onStatus`. */
  connect(): Connection;

  /**
   * Upload bytes → AttachmentMeta (Electron: renderer → main → daemon HTTP; browser: fetch).
   * `signal` aborts the transfer itself (main destroys its request; the browser aborts its fetch);
   * the promise then rejects with an `AbortError`.
   */
  uploadAttachment(file: { name: string; mime: string; bytes: ArrayBuffer }, sessionId?: SessionId | null, options?: { signal?: AbortSignal }): Promise<AttachmentMeta>;
  /** Upload a file by absolute path (Electron only; rejects elsewhere). `signal` as for `uploadAttachment`. */
  uploadPath(path: string, sessionId?: SessionId | null, options?: { signal?: AbortSignal }): Promise<AttachmentMeta>;
  /** Raw bytes of an attachment; the UI builds a blob URL from them (never a daemon URL). */
  downloadAttachment(id: AttachmentId): Promise<ArrayBuffer>;

  /** Native folder picker (new session in a folder). Null when cancelled. */
  pickFolder(options?: { title?: string; defaultPath?: string }): Promise<string | null>;
  /**
   * Native file picker. Electron returns paths (upload with `uploadPath`); the browser/mock
   * bridges return `path: null` plus the `file` to read bytes from. `api.uploadFiles` handles both.
   */
  pickFiles(options?: PickFilesOptions): Promise<BridgePickedFile[]>;
  /** Real paths of dropped/pasted files ('' when unknown — browser, or clipboard data). */
  pathsForDroppedFiles(files: FileList | readonly File[]): string[];
  /** Clipboard image as PNG bytes, or null. (Paste events with image Files work too.) */
  readClipboardImage(): Promise<ClipboardImage | null>;
  /**
   * A local image named by model markdown (`![](shots/a.png)`), for display (Electron only).
   * `cwd` is the session's working directory; main refuses it unless it is a known session's cwd,
   * and reads only a regular image file (magic bytes, ≤ 15 MB) whose real path (symlinks
   * resolved, never through a network or device path) lies inside that cwd or the daemon's
   * attachment store. Null when refused or missing; `path` is the real path read.
   */
  readImage?(path: string, cwd?: string): Promise<LocalImageFile | null>;
  /** The canvas pane's live page (Electron only; see `CodadoPreloadApi.canvasShow`). */
  canvasShow?(path: string, cwd: string): Promise<{ url: string; version: number } | null>;
  canvasVersion?(url: string): Promise<number | null>;

  /** OS notification; clicking it focuses the window and fires `onNotificationClick(sessionId)`. */
  notify(title: string, body: string, sessionId?: SessionId | null): Promise<void>;
  onNotificationClick(cb: (sessionId: SessionId | null) => void): Unsubscribe;
  /** Open a link in the OS browser (never inside the app). Resolves false if refused. */
  openExternal(url: string): Promise<boolean>;
  /** Show a file/folder in the OS file manager. */
  revealPath(path: string): Promise<void>;
  /** Open a file with its default app (e.g. "Open config file"). */
  openPath(path: string): Promise<void>;
  /**
   * Stop the daemon and reconnect to a fresh one (the connection banner's Restart). Electron
   * only; the browser and mock bridges resolve `RESTART_NOT_AVAILABLE`. Never rejects.
   */
  restartDaemon(): Promise<RestartDaemonResult>;
  /**
   * Settings' "Restart daemon": what a restart would do now (onto a newer installed codado, or on
   * the daemon's own build). Electron works it out; the browser bridge says it is not available
   * and the mock bridge plays one out. Never rejects.
   */
  planDaemonRestart(): Promise<DaemonRestartPlan>;
  /** Settings' "Restart daemon": the live hand-off restart (`codado upgrade`). Never rejects. */
  restartDaemonWithHandoff(): Promise<DaemonRestartResult>;
  /** Settings › Daemon & about › Updates. Absent in the browser preview, which cannot update. */
  readonly updates?: BridgeUpdates;

  readonly window: WindowControls;

  getSettings(): Promise<AppSettings>;
  setSettings(patch: Partial<AppSettings>): Promise<AppSettings>;
  onSettingsChange(cb: (settings: AppSettings) => void): Unsubscribe;

  /** Tray / taskbar badge counts. */
  setBadge(counts: { needsYou: number; running: number }): void;
  /** Tray menu, notification clicks, second-instance argv. */
  onAppCommand(cb: (cmd: AppCommand) => void): Unsubscribe;
}

declare global {
  interface Window {
    /** Present only inside the Electron app (electron/preload.ts). */
    codado?: CodadoPreloadApi;
  }
}

// ---------------------------------------------------------------------------------------------
// Selection and the process-wide instance

/** `?update=` of the mock bridge (src/lib/mock/updates.ts). */
export const MOCK_UPDATE_MODES = ['none', 'available', 'appimage', 'deb', 'manual', 'error', 'fail', 'updated'] as const;
export type MockUpdateMode = (typeof MOCK_UPDATE_MODES)[number];

export interface BridgeSelection {
  /**
   * `?mock=1` → MockBridge. Options: `scenario` (main | empty | long | idle | permission | states |
   * fresh), `stream=0` (no live stream: stable screenshots), `speed`, `theme`, `density`, `platform`, `restart` (Settings' "Restart daemon": same | newer | unavailable | fail), `update` (the updater: see MOCK_UPDATE_MODES).
   */
  mock: {
    scenario: string;
    stream: boolean;
    speed: number;
    theme?: AppSettings['theme'];
    density?: AppSettings['density'];
    platform?: Platform;
    /** Settings' "Restart daemon" in the mock: same | newer | unavailable | fail. */
    restart?: 'same' | 'newer' | 'unavailable' | 'fail';
    /** The updater in the mock (`?update=`): none | available | appimage | deb | manual | error | fail | updated. */
    update?: MockUpdateMode;
  } | null;
  /** `?daemon=<port>&token=<token>` (dev/tests only). */
  daemon: { port: number; token: string | null } | null;
}

export function readBridgeSelection(search: string): BridgeSelection {
  const q = new URLSearchParams(search);
  const pick = <T extends string>(v: string | null, allowed: readonly T[]): T | undefined => (allowed as readonly string[]).includes(v ?? '') ? (v as T) : undefined;
  const mock =
    q.get('mock') === '1'
      ? {
          scenario: q.get('scenario') ?? 'main',
          stream: q.get('stream') !== '0',
          speed: Number(q.get('speed') ?? '1') || 1,
          theme: pick(q.get('theme'), ['dark', 'light', 'system'] as const),
          density: pick(q.get('density'), ['comfortable', 'compact'] as const),
          platform: pick(q.get('platform'), ['win32', 'linux', 'darwin'] as const),
          restart: pick(q.get('restart'), ['same', 'newer', 'unavailable', 'fail'] as const),
          update: pick(q.get('update'), MOCK_UPDATE_MODES),
        }
      : null;
  const port = Number(q.get('daemon'));
  const daemon = Number.isInteger(port) && port > 0 ? { port, token: q.get('token') } : null;
  return { mock, daemon };
}

/**
 * Pick the bridge for this page: `?mock=1` → MockBridge; inside Electron → ElectronBridge;
 * `?daemon=port&token=…` → BrowserBridge; otherwise (plain `vite` in a browser) → MockBridge.
 * Implementations are imported lazily so the mock never ships in the Electron code path's chunk.
 */
export async function selectBridge(loc: { search: string } = window.location): Promise<Bridge> {
  const sel = readBridgeSelection(loc.search);
  if (sel.mock) {
    const { createMockBridge } = await import('./mock/bridge');
    return createMockBridge({ ...sel.mock, native: typeof window !== 'undefined' ? window.codado : undefined });
  }
  if (typeof window !== 'undefined' && window.codado) {
    const { createElectronBridge } = await import('./bridge-electron');
    return createElectronBridge(window.codado);
  }
  if (sel.daemon) {
    const { createBrowserBridge } = await import('./bridge-browser');
    return createBrowserBridge(sel.daemon);
  }
  console.warn('[codado] no Electron preload and no ?daemon= param: using the mock bridge');
  const { createMockBridge } = await import('./mock/bridge');
  return createMockBridge({ scenario: 'main', stream: true, speed: 1 });
}

let current: Bridge | null = null;

/** Install the process-wide bridge (src/main.tsx at startup; tests with a MockBridge). */
export function initBridge(bridge: Bridge): Bridge {
  current = bridge;
  return bridge;
}

/** The installed bridge. Throws if `initBridge` was not called. */
export function getBridge(): Bridge {
  if (!current) throw new Error('codado: bridge not initialized (call initBridge first)');
  return current;
}

export function hasBridge(): boolean {
  return current !== null;
}
