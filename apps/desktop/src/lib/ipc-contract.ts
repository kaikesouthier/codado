/**
 * Electron main ⇄ preload ⇄ renderer contract. Types only, no runtime imports, so both the
 * renderer (tsconfig.json) and electron/ (electron/tsconfig.json) compile it.
 *
 * SHARED CONTRACT (foundation). The shell lane implements it in electron/preload.ts + main.ts; the
 * data lane consumes it in src/lib/bridge-electron.ts. Change only with both lanes' agreement.
 *
 * Daemon traffic (see DESKTOP.md "Shell decision update"):
 *   renderer --window.codado.requestDaemonPort()--> preload --ipc--> main
 *   main creates a MessageChannelMain, keeps port1, sends port2 to the preload, the preload forwards
 *   it to the main world with `window.postMessage(DAEMON_PORT_MESSAGE, '*', [port])`.
 *   Over the port: main → renderer `PortDownMessage`, renderer → main `PortUpMessage`.
 *   Main owns discovery/spawn, the WebSocket, the token, `hello`, and reconnect; it forwards raw text
 *   frames both ways (no re-encoding). The renderer never sees the daemon token.
 */
import type { AttachmentId, AttachmentMeta, BuildInfo, DaemonPublicInfo, SessionId, ThemePreference } from './protocol/types';

/** `MessageEvent.data` of the window message that carries the daemon port in `event.ports[0]`. */
export const DAEMON_PORT_MESSAGE = 'codado:daemon-port';

/** IPC channel names (ipcMain.handle / ipcRenderer.invoke unless noted). */
export const IPC = {
  requestDaemonPort: 'codado:request-daemon-port',
  /** main → preload: `webContents.postMessage(IPC.daemonPort, null, [port2])` */
  daemonPort: 'codado:daemon-port',
  uploadAttachment: 'codado:upload-attachment',
  uploadPath: 'codado:upload-path',
  /** renderer → main (ipcRenderer.send): abort the upload started with this `uploadId` */
  cancelUpload: 'codado:cancel-upload',
  downloadAttachment: 'codado:download-attachment',
  pickFolder: 'codado:pick-folder',
  pickFiles: 'codado:pick-files',
  readClipboardImage: 'codado:read-clipboard-image',
  readImage: 'codado:read-image',
  /** renderer → main (invoke): the canvas pane's live page (`CodadoPreloadApi.canvasShow`) */
  canvasShow: 'codado:canvas-show',
  canvasVersion: 'codado:canvas-version',
  /** renderer → main (ipcRenderer.send): a path obtained from a drop (`getPathForFile`) may be uploaded */
  allowPath: 'codado:allow-path',
  notify: 'codado:notify',
  /** main → renderer (webContents.send): a notification was clicked; payload SessionId | null */
  notificationClick: 'codado:notification-click',
  openExternal: 'codado:open-external',
  revealPath: 'codado:reveal-path',
  openPath: 'codado:open-path',
  windowMinimize: 'codado:window-minimize',
  windowMaximizeToggle: 'codado:window-maximize-toggle',
  windowClose: 'codado:window-close',
  windowIsMaximized: 'codado:window-is-maximized',
  /** main → renderer (webContents.send): payload WindowState */
  windowState: 'codado:window-state',
  windowSetTitleBarOverlay: 'codado:window-set-title-bar-overlay',
  windowSetZoom: 'codado:window-set-zoom',
  /** sendSync at preload time: returns PreloadBootInfo */
  bootInfo: 'codado:boot-info',
  getSettings: 'codado:get-settings',
  setSettings: 'codado:set-settings',
  /** main → renderer (webContents.send): payload AppSettings */
  settingsChanged: 'codado:settings-changed',
  setBadge: 'codado:set-badge',
  /** main → renderer (webContents.send): payload AppCommand */
  appCommand: 'codado:app-command',
} as const;

// ---------------------------------------------------------------------------------------------
// Connection status

export type ConnectionStatus = 'connecting' | 'connected' | 'reconnecting' | 'disconnected';

export interface ConnectionInfo {
  /** 1-based reconnect attempt while `reconnecting`, else 0. */
  attempt: number;
  /** When the connection was lost (epoch ms); null while connected. Banner: silent < 2 s, warn, danger ≥ 30 s. */
  since: number | null;
  /** Daemon identity once `connected` (never the token). */
  daemon: DaemonPublicInfo | null;
  /** Last transport error in plain words ("daemon not running", "ECONNREFUSED"), or null. */
  error: string | null;
  /** A live daemon upgrade / hand-off is in progress ("Updating the daemon…"). */
  upgrading: boolean;
}

export const INITIAL_CONNECTION_INFO: ConnectionInfo = {
  attempt: 0,
  since: null,
  daemon: null,
  error: null,
  upgrading: false,
};

/** Main → renderer over the daemon port. */
export type PortDownMessage =
  /** One raw daemon text frame (a ServerFrame as JSON text). */
  | { t: 'frame'; data: string }
  /**
   * Several raw daemon frames, in socket order (frames that arrived within one event-loop turn in
   * main). Only sent after the renderer posted `{ t: 'hello', batch: true }` on this port.
   */
  | { t: 'frames'; data: string[] }
  | { t: 'status'; status: ConnectionStatus; info: ConnectionInfo };

/** Renderer → main over the daemon port. */
export type PortUpMessage =
  /** One raw ClientFrame as JSON text. Never `hello` (main does the handshake on every socket). */
  | { t: 'send'; data: string }
  /**
   * Capabilities of this port's consumer, posted once right after the port arrives (not the daemon
   * `hello`). `batch: true` lets main coalesce frames into `{ t: 'frames' }`.
   */
  | { t: 'hello'; batch?: boolean }
  /** The renderer is done with this port (window unload / bridge close). */
  | { t: 'close' };

// ---------------------------------------------------------------------------------------------
// Platform, window, settings

export type Platform = 'win32' | 'linux' | 'darwin' | 'browser';

/**
 * How the caption area is drawn (DESIGN.md §6.1):
 * - `overlay`: Windows `titleBarOverlay` draws native caption buttons (with Snap Layouts) over the
 *   header's right edge; the header reserves `windowControlsWidth` px and draws nothing there.
 * - `custom`: frameless; the renderer draws its own caption buttons (Linux, browser/mock previews).
 * - `native`: OS title bar ("Use system title bar"); the header has no caption area.
 * - `none`: no caption buttons at all (tiling WMs).
 */
export type WindowChrome = 'overlay' | 'custom' | 'native' | 'none';

export interface WindowState {
  maximized: boolean;
  focused: boolean;
  fullscreen: boolean;
  /** Hidden (closed into the tray) or minimized: `document.visibilityState` stays visible then. */
  hidden?: boolean;
}

export interface TitleBarOverlayColors {
  /** Background behind the caption buttons (use --bg-canvas). */
  color: string;
  /** Glyph color (use --text-2). */
  symbolColor: string;
  /** Header height in px (56 comfortable, 48 compact). */
  height: number;
}

export type Density = 'comfortable' | 'compact';
export type ReadingFont = 'serif' | 'sans';
/**
 * Where the `browser` tool's pages show (Settings › Browser › "Show the browser"): `app` in a pane
 * of the app (the daemon parks the real window off screen; a button pops it out), `window` as the
 * browser's own window, placed on the monitor the app is on. Main tells the daemon
 * (`browser_client { dock }`).
 */
export type BrowserPanePreference = 'app' | 'window';

export interface NotificationPrefs {
  needsPermission: boolean;
  sessionFinished: boolean;
  errors: boolean;
  quietHours: { enabled: boolean; from: string; to: string };
}

/**
 * App-level preferences kept by the shell (Electron: JSON file in userData; browser/mock:
 * localStorage). Daemon-wide settings (default model, providers…) live in the daemon ConfigView.
 */
export interface AppSettings {
  theme: ThemePreference;
  density: Density;
  readingFont: ReadingFont;
  /** Interface size = webContents zoom factor, 0.9–1.25. */
  zoom: number;
  /** Reading size in px, 14–20 (`--prose-size`). */
  proseSize: number;
  /** Code size in px, 11–15 (`--code-size`). */
  codeSize: number;
  reduceMotion: boolean;
  sidebarCollapsed: boolean;
  inspectorOpen: boolean;
  /** Settings › General › "Use system title bar" (takes effect after restart). */
  useSystemTitleBar: boolean;
  notifications: NotificationPrefs;
  /** Session to reopen on launch. */
  lastSessionId: SessionId | null;
  /** Settings › Browser › "Show the browser" (default `app`). */
  browserPane: BrowserPanePreference;
  /** Settings › Keyboard: Enter while codado works joins the running turn (`steer`, default) or waits for its end (`queue`). */
  enterWhileRunning: 'steer' | 'queue';
  /** Settings › Daemon & about › Updates: look for a newer release at start-up and every 6 hours. */
  checkForUpdates: boolean;
  /** Settings › Notifications: closing the window leaves the app in the tray, so it can still notify. */
  keepInTray: boolean;
  /** Settings › Notifications: the computer does not go to sleep while a session runs (on mains power). */
  keepAwake: boolean;
  /** The user was told once that closing the window leaves the app in the tray. */
  trayHintShown: boolean;
}

export const DEFAULT_APP_SETTINGS: AppSettings = {
  theme: 'dark',
  density: 'comfortable',
  readingFont: 'serif',
  zoom: 1,
  proseSize: 16,
  codeSize: 12.5,
  reduceMotion: false,
  sidebarCollapsed: false,
  inspectorOpen: true,
  useSystemTitleBar: false,
  notifications: {
    needsPermission: true,
    sessionFinished: true,
    errors: true,
    quietHours: { enabled: false, from: '23:00', to: '07:00' },
  },
  lastSessionId: null,
  browserPane: 'app',
  enterWhileRunning: 'steer',
  checkForUpdates: true,
  keepInTray: true,
  keepAwake: true,
  trayHintShown: false,
};

/** Commands the shell sends to the renderer (tray menu, notification click, single-instance argv). */
export type AppCommand =
  | { type: 'new_session' }
  | { type: 'open_session'; session_id: SessionId }
  | { type: 'open_settings' }
  | { type: 'command_palette' }
  | { type: 'next_needs_you' };

export interface PickedFile {
  name: string;
  mime: string;
  size: number;
  /** Absolute path (Electron). Null in the browser. */
  path: string | null;
}

export interface PickFilesOptions {
  title?: string;
  multiple?: boolean;
  /** e.g. [{ name: 'Images', extensions: ['png', 'jpg'] }] */
  filters?: Array<{ name: string; extensions: string[] }>;
}

export interface ClipboardImage {
  name: string;
  mime: 'image/png';
  width: number;
  height: number;
  bytes: ArrayBuffer;
}

/**
 * `readImage`: a local image file main agreed to read (see `CodadoPreloadApi.readImage`). `mime`
 * comes from the file's magic bytes, not its extension; `path` is the real path that was read.
 */
export interface LocalImageFile {
  mime: string;
  bytes: ArrayBuffer;
  path?: string;
}

export interface NotifyRequest {
  title: string;
  body: string;
  sessionId: SessionId | null;
  silent?: boolean;
}

/** Returned synchronously to the preload at startup (`ipcRenderer.sendSync(IPC.bootInfo)`). */
export interface PreloadBootInfo {
  platform: Exclude<Platform, 'browser'>;
  appVersion: string;
  windowChrome: WindowChrome;
  windowControlsWidth: number;
  settings: AppSettings;
  /** OS account name (Home greeting, DESIGN.md §6.20), or null. */
  userName?: string | null;
}

/**
 * `window.codado`, exposed by electron/preload.ts through `contextBridge.exposeInMainWorld`.
 * Every method validates its arguments in main; paths for `uploadPath` must have come from
 * `pickFiles` or `getPathForFile` (main keeps an allowlist).
 */
/** Per-upload options of the preload API. */
export interface UploadOptions {
  /** A caller-chosen id (unique per window) that `cancelUpload` aborts. */
  uploadId?: string;
}

/** What `restartDaemon` resolves with. */
export interface RestartDaemonResult {
  /** The daemon was stopped (or none was running); the app is reconnecting either way. */
  ok: boolean;
  /** One line for a toast: what the CLI said, or why the daemon could not be stopped. */
  message: string;
}

/** `restartDaemon` of the browser and mock bridges, which cannot stop a daemon. */
export const RESTART_NOT_AVAILABLE: RestartDaemonResult = Object.freeze({ ok: false, message: 'not available' });

/** A codado build as Settings shows it: "0.3.0 (4fb28ed)". */
export interface CodadoBuildView {
  version: string;
  /** Null when that binary does not say (built before build stamps). */
  build: BuildInfo | null;
}

/** Where a restart's binary comes from: what the app would start a daemon with, or the daemon's own file. */
export type RestartBinarySource = 'CODADO_BIN' | 'resources' | 'PATH' | 'repository' | 'daemon';

/**
 * What Settings › Daemon's "Restart daemon" will do, worked out by main when asked (never cached:
 * an install may have replaced the binary since). Both restarts are the live hand-off of
 * `codado upgrade`: running turns pause and continue on the new daemon.
 * - `newer`: the codado the app would start a daemon with (the copy it ships in
 *   `resources/bin`, `CODADO_BIN`, PATH, or the repository build in development) is a later build
 *   than the running daemon: the restart comes back on it.
 * - `same`: the daemon restarts on its own build (`hello.exe`, or an installed binary of the same build).
 * - `unavailable`: there is nothing to restart with; `reason` says why in one sentence.
 */
export type DaemonRestartPlan =
  | {
      kind: 'newer' | 'same';
      running: CodadoBuildView & { pid: number };
      target: CodadoBuildView & { path: string; source: RestartBinarySource };
    }
  | { kind: 'unavailable'; running: (CodadoBuildView & { pid: number }) | null; reason: string };

/** `planDaemonRestart` of the browser bridge, which cannot run the codado CLI. */
export const RESTART_PLAN_NOT_AVAILABLE: Extract<DaemonRestartPlan, { kind: 'unavailable' }> = Object.freeze({
  kind: 'unavailable',
  running: null,
  reason: 'Not available in the browser preview. In a terminal, run `codado upgrade`.',
});

/** What `restartDaemonWithHandoff` resolves with. Never a rejection. */
export interface DaemonRestartResult {
  /** A new daemon took over (`codado upgrade` exited 0). */
  ok: boolean;
  /** One line: what the CLI reported ("daemon upgraded: pid … → pid …"), or why it did not run. */
  message: string;
  /** The plan that ran, or why none could (re-worked out at the click). */
  plan: DaemonRestartPlan;
}

// ---------------------------------------------------------------------------------------------
// Updates (docs/UPDATES_PLAN.md; main: electron/updater.ts)

/**
 * How this copy of the app installs a release: `nsis` (Windows, the installer runs silently),
 * `appimage` (replaced in place), `deb` (downloaded and verified; the user runs apt), `manual`
 * (development builds, macOS, unpacked copies, the browser: the release page).
 */
export type UpdateMethod = 'nsis' | 'appimage' | 'deb' | 'manual';

/** A release newer than this app. */
export interface UpdateRelease {
  version: string;
  name: string;
  /** Release notes (Markdown), capped. */
  notes: string;
  /** The release page (`openExternal`), or null. */
  page: string | null;
  /** Epoch ms, or null. */
  publishedAt: number | null;
  /** The file this install would download, or null (`manual`, or the release does not have it). */
  file: { name: string; size: number | null } | null;
}

/** What the updater knows and does; main pushes every change (`onUpdateState`). */
export interface UpdateState {
  /** This app's version. */
  current: string;
  method: UpdateMethod;
  phase: 'idle' | 'checking' | 'downloading' | 'verifying' | 'installing';
  /** While downloading: bytes so far and the total (null: unknown). */
  progress: { received: number; total: number | null } | null;
  /** The newest release when it is newer than this app; null when none is known. */
  available: UpdateRelease | null;
  /** When a check last got an answer (epoch ms). */
  checkedAt: number | null;
  /** Why the last check or install failed, in one sentence; cleared by the next success. */
  error: string | null;
  /** `deb`: the downloaded, verified package and the command that installs it. */
  downloaded: { path: string; command: string } | null;
  /** Once, after an update: the versions and what happened to the daemon (null: not known yet). */
  updated: { from: string; to: string; ok: boolean; daemon: string | null } | null;
  /** Checks run by themselves (a packaged app with Settings' switch on). */
  automatic: boolean;
}

/** What `installUpdate` resolves with. Never a rejection. */
export interface UpdateInstallResult {
  /** The install started (the app is about to restart), or (`deb`) the package is downloaded and verified. */
  ok: boolean;
  /** One line: what happens next, or why nothing did. */
  message: string;
}

/** The updater of bridges that have none (the browser preview). */
export const UPDATES_NOT_AVAILABLE: UpdateState = Object.freeze({
  current: '',
  method: 'manual',
  phase: 'idle',
  progress: null,
  available: null,
  checkedAt: null,
  error: null,
  downloaded: null,
  updated: null,
  automatic: false,
}) as UpdateState;

export interface CodadoPreloadApi {
  readonly apiVersion: 1;
  readonly platform: Exclude<Platform, 'browser'>;
  readonly appVersion: string;
  readonly windowChrome: WindowChrome;
  /** Px the caption buttons occupy at the header's right edge (`overlay`: ~138, `custom`: 138, else 0). */
  readonly windowControlsWidth: number;
  /** Settings at preload time, so the first paint uses the right theme. */
  readonly initialSettings: AppSettings;
  /** OS account name for the Home greeting, or null. */
  readonly userName?: string | null;

  /**
   * Ask main for a fresh daemon port. Resolves after main posted it; the port arrives as a window
   * `message` event with `data === DAEMON_PORT_MESSAGE` and `ports[0]`. Calling again replaces the
   * previous port (main closes the old one).
   */
  requestDaemonPort(): Promise<void>;

  uploadAttachment(file: { name: string; mime: string; bytes: ArrayBuffer }, sessionId?: SessionId | null, options?: UploadOptions): Promise<AttachmentMeta>;
  /** Upload a file by path (from pickFiles / a drop); sets AttachmentMeta.source_path. */
  uploadPath(path: string, sessionId?: SessionId | null, options?: UploadOptions): Promise<AttachmentMeta>;
  /**
   * Abort the upload started with `options.uploadId`: main destroys its HTTP request and the
   * upload rejects with "the upload was cancelled". Unknown or finished ids are ignored. (An
   * AbortSignal cannot cross the context bridge, so the Electron bridge maps one to an id.)
   */
  cancelUpload(uploadId: string): void;
  downloadAttachment(id: AttachmentId): Promise<ArrayBuffer>;

  pickFolder(options?: { title?: string; defaultPath?: string }): Promise<string | null>;
  pickFiles(options?: PickFilesOptions): Promise<PickedFile[]>;
  /** `webUtils.getPathForFile` (and adds the path to the upload allowlist). '' when the file has no path. */
  getPathForFile(file: File): string;
  readClipboardImage(): Promise<ClipboardImage | null>;
  /**
   * A local image named by model markdown. Main refuses (null) unless `cwd` is the cwd of a session
   * the daemon knows, and reads only a regular image file (magic bytes; ≤ 15 MB; at most a few
   * reads at a time) whose real path (each symlink checked before it is followed; never a
   * network, device or stream path) lies inside that cwd or the daemon's attachment store.
   */
  readImage(path: string, cwd?: string): Promise<LocalImageFile | null>;
  /**
   * The address of a design's live page for the canvas pane's sandboxed frame. Null unless `cwd` is
   * the cwd of a session the daemon knows and the file (a page, SVG or picture) lies inside it.
   */
  canvasShow(path: string, cwd: string): Promise<{ url: string; version: number } | null>;
  /** Grows when a file of that design changes; null when it is not open. */
  canvasVersion(url: string): Promise<number | null>;

  notify(request: NotifyRequest): Promise<void>;
  onNotificationClick(cb: (sessionId: SessionId | null) => void): () => void;
  /** http(s) opens directly; other schemes are refused unless main confirmed with the user. */
  openExternal(url: string): Promise<boolean>;
  revealPath(path: string): Promise<void>;
  openPath(path: string): Promise<void>;
  /**
   * The connection banner's Restart (a daemon unreachable for 30 s): main stops the daemon named
   * in daemon.json (`codado stop --now`, which checks that the pid is a codado process) and
   * reconnects, starting a fresh daemon. Concurrent calls share one restart. Never rejects.
   */
  restartDaemon(): Promise<RestartDaemonResult>;
  /** Settings' "Restart daemon": what it would do now (`DaemonRestartPlan`). Never rejects. */
  planDaemonRestart(): Promise<DaemonRestartPlan>;
  /**
   * Settings' "Restart daemon": a live hand-off (`<binary> upgrade`) onto the plan's binary, worked
   * out again at the call. Concurrent calls share one restart. Never rejects.
   */
  restartDaemonWithHandoff(): Promise<DaemonRestartResult>;

  /** Settings › Daemon & about › Updates: the updater's state now. Never rejects. */
  getUpdateState(): Promise<UpdateState>;
  /** "Check now" (works with automatic checks off). Resolves the state after the check. Never rejects. */
  checkForUpdates(): Promise<UpdateState>;
  /**
   * The user's click: download the release's file for this install, check it against the
   * release's SHA256SUMS.txt and install it (the app restarts), or (`deb`) leave it verified in
   * Downloads. Nothing is ever installed without this call. Never rejects.
   */
  installUpdate(): Promise<UpdateInstallResult>;
  /** The "updated" notice was shown: main forgets it. */
  dismissUpdateNotice(): void;
  /** Quit and start the app again (after installing a `.deb`). */
  relaunchApp(): void;
  onUpdateState(cb: (state: UpdateState) => void): () => void;

  window: {
    minimize(): void;
    maximizeToggle(): void;
    close(): void;
    isMaximized(): Promise<boolean>;
    onStateChange(cb: (state: WindowState) => void): () => void;
    setTitleBarOverlay(colors: TitleBarOverlayColors): void;
    setZoom(factor: number): void;
  };

  getSettings(): Promise<AppSettings>;
  setSettings(patch: Partial<AppSettings>): Promise<AppSettings>;
  onSettingsChange(cb: (settings: AppSettings) => void): () => void;
  /** Tray badge / taskbar overlay: needs-you count (amber) or running count. */
  setBadge(counts: { needsYou: number; running: number }): void;
  onAppCommand(cb: (cmd: AppCommand) => void): () => void;
}
