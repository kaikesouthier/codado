/**
 * Electron main process.
 *
 * - Single instance (a second launch focuses this window and forwards its command line as an
 *   AppCommand: `--new-session`, `--open-session=<id>`, …), window size/position persistence.
 * - Frameless window per DESIGN.md §6.1: Windows `titleBarOverlay` (native caption buttons with
 *   Snap Layouts), Linux frameless with renderer-drawn buttons (none on tiling WMs), or the system
 *   title bar when the user asked for it.
 * - The daemon connection lives here (transport.ts, daemon.ts) and reaches the renderer over a
 *   MessagePort; the renderer never sees the token.
 * - Security: contextIsolation + sandbox, no Node in the page, a strict CSP header on every app://
 *   response, no navigation, no new windows, no network from the renderer in production, every
 *   permission denied except clipboard read/write for the app's own page.
 * - Native: tray with needs-you / running badge, notifications, dialogs, clipboard, context menu
 *   for text, settings persisted in userData.
 * - Updates (updater.ts, docs/UPDATES_PLAN.md): checks for a newer release, installs one only on
 *   the user's click; the new app hands the daemon over (`upgradeOlderDaemon`).
 *
 * Env: VITE_DEV_SERVER_URL (dev: load the Vite server) and CODADO_MOCK=1 (renderer mock daemon) are
 * development switches, inert in a packaged build; CODADO_HOME (daemon data dir), CODADO_BIN (codado
 * CLI), CODADO_DESKTOP_USER_DATA (app profile dir; tests), CODADO_UPDATE_URL (the release list the
 * updater reads) and CODADO_DEVTOOLS=1 (DevTools in a packaged build) are local-launch hooks:
 * whoever can set the environment of the process can already run anything as the user, so they are
 * not a boundary, but none of them opens the renderer to a foreign origin.
 * Lane "shell".
 */
import {
  app,
  BrowserWindow,
  clipboard,
  dialog,
  ipcMain,
  Menu,
  MessageChannelMain,
  nativeTheme,
  net,
  Notification,
  powerMonitor,
  powerSaveBlocker,
  protocol,
  screen,
  session,
  type IpcMainEvent,
  type IpcMainInvokeEvent,
} from 'electron';
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { IPC, INITIAL_CONNECTION_INFO, type AppCommand, type AppSettings, type DaemonRestartPlan, type PortDownMessage, type PreloadBootInfo } from '../src/lib/ipc-contract';
import { browserClientClaim, displayWatcher } from './browser-client';
import { SHELL_IPC } from './channels';
import { CANVAS_SCHEME, CanvasFiles, canvasMayLoad } from './canvas-files';
import { createCrashBudget } from './crash-budget';
import { openWindowLog, type WindowLog } from './window-log';
import type { DaemonPublicInfo } from '../src/lib/protocol/types';
import { parseCliBuildInfo, planDaemonRestart as planRestart, shouldUpgradeDaemon } from './build-info';
import { dataDir, discover, ensureDaemon, inspectInstalledCli, resolveCodadoBinary, restartWithHandoff, runCodado, stopDaemonNow } from './daemon';
import { openExternalLimited } from './external';
import { KeepAwake } from './keep-awake';
import { registerNativeHandlers, windowState } from './native';
import { decideWindowChrome, isTrustedSender, overlayColors, parseArgvCommand, resolveDevSwitches, safeExternalUrl, windowBackground, type ChromeDecision } from './platform';
import { SettingsStore } from './settings';
import { DaemonLink } from './transport';
import { appIcon, AppTray, type BadgeCounts } from './tray';
import { fetchWithoutRedirects } from './net-fetch';
import { Updater } from './updater';
import { DEFAULT_FEED_URL, feedUrl, FEED_URL_ENV, installTarget } from './updates';
import { fitBounds, readWindowState, settleBounds, trackWindowState } from './window-state';

// Development switches mean nothing in a packaged build, and the dev URL must be a loopback http
// origin: an environment variable must never make some other origin the privileged window.
const DEV = resolveDevSwitches(process.env, app.isPackaged);
const DEV_URL = DEV.devUrl;
const DEV_ORIGIN = DEV_URL;
const MOCK = DEV.mock;
/**
 * codado's own tests drive this app (they say so; a debugging port alone is not enough, as users
 * have one too). Its windows open on the second screen and can never take the keyboard from whoever
 * is working. An app that this one restarts as inherits it.
 */
const TEST_DRIVEN = process.env.CODADO_TEST_DRIVEN === '1';
/**
 * A test's window stays where no screen is: a window that only does not take the keyboard still
 * covers what someone is looking at. CODADO_WINDOW_DISPLAY puts it on a screen, to watch a test.
 */
const OFF_SCREEN = TEST_DRIVEN && !process.env.CODADO_WINDOW_DISPLAY;
if (OFF_SCREEN) {
  // Windows tells Chromium that nobody sees the window; it has to draw all the same.
  app.commandLine.appendSwitch('disable-features', 'CalculateNativeWinOcclusion');
  app.commandLine.appendSwitch('disable-backgrounding-occluded-windows');
}
const APP_ORIGIN = 'app://codado';
const DIST = path.resolve(__dirname, '..', 'dist');
const DEVTOOLS = !app.isPackaged || process.env.CODADO_DEVTOOLS === '1';
/** How long a window may stay unresponsive before the user is asked about it (tests shorten it). */
const HANG_DIALOG_MS = Math.max(200, Number(process.env.CODADO_E2E_HANG_MS) || 10_000);

/**
 * Response CSP for the packaged renderer (the built index.html also carries a meta CSP; both
 * apply). The page never talks to the network: daemon traffic goes through main.
 */
const CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "media-src 'self' blob:",
  "connect-src 'self' blob: data:",
  "worker-src 'self' blob:",
  "object-src 'none'",
  "base-uri 'none'",
  // Only the canvas pane's sandboxed page (canvas-files.ts).
  'frame-src codado-canvas:',
  "frame-ancestors 'none'",
  "form-action 'none'",
].join('; ');

/** Set by the instance that owns the profile (`start`); a second one that only hands over logs nothing. */
let windowLog: WindowLog | null = null;
const log = (msg: string) => {
  console.log(`[codado] ${msg}`);
  windowLog?.write(msg);
};
/** What the computer and this app have in memory: most sudden deaths of a window are a lack of it. */
const memoryNow = () => {
  const mb = (n: number) => Math.round(n / 1_048_576);
  let own = 0;
  try {
    own = app.getAppMetrics().reduce((n, m) => n + m.memory.workingSetSize, 0) / 1_024;
  } catch {
    // Not before the app is ready.
  }
  return `memory free ${mb(os.freemem())} of ${mb(os.totalmem())} MB, this app ${Math.round(own)} MB`;
};
for (const line of DEV.ignored) log(line);

// ---------------------------------------------------------------------------------------------
// Process-level guards

/**
 * An exception nobody caught in the main process (a socket callback, a timer) would otherwise end in
 * Electron's blocking error dialog with the app frozen behind it. Log it and carry on; if they keep
 * coming (more than 5 in a minute) something is badly wrong: show one error box and exit.
 */
const processErrors = createCrashBudget({ max: 5, windowMs: 60_000 });
let fatalShown = false;
function onProcessError(kind: string, err: unknown): void {
  const text = err instanceof Error ? (err.stack ?? err.message) : String(err);
  console.error(`[codado] ${kind}: ${text}`);
  windowLog?.write(`${kind}: ${text}`);
  if (!processErrors.record().exhausted || fatalShown) return;
  fatalShown = true;
  try {
    const why = (err instanceof Error ? err.message : String(err)).slice(0, 500);
    dialog.showErrorBox('codado stopped unexpectedly', `${kind}, repeatedly:\n\n${why}\n\nYour sessions keep running in the daemon.`);
  } finally {
    app.exit(1);
  }
}
process.on('uncaughtException', (err) => onProcessError('uncaught exception', err));
process.on('unhandledRejection', (reason) => onProcessError('unhandled rejection', reason));

/** The OS account name for the Home greeting (DESIGN.md §6.20); null when unavailable. */
function osUserName(): string | null {
  try {
    const name = os.userInfo().username.trim();
    return name && name.length <= 64 ? name : null;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------------------------
// Before ready: profile directory, privileged scheme, single instance

// The CLI keeps config.toml and .env in %APPDATA%\codado (~/.config/codado): the app's Chromium
// profile must not land in there.
app.setPath('userData', process.env.CODADO_DESKTOP_USER_DATA ? path.resolve(process.env.CODADO_DESKTOP_USER_DATA) : path.join(app.getPath('appData'), 'codado-desktop'));

protocol.registerSchemesAsPrivileged([
  { scheme: 'app', privileges: { standard: true, secure: true, supportFetchAPI: true, stream: true, codeCache: true } },
  { scheme: CANVAS_SCHEME, privileges: { standard: true, secure: true, supportFetchAPI: true, stream: true, corsEnabled: true } },
]);

/** The designs the canvas pane shows. */
const canvas = new CanvasFiles();

const gotLock = app.requestSingleInstanceLock({ argv: process.argv.slice(1) });
if (!gotLock) {
  app.quit();
} else {
  start();
}

function start(): void {
  windowLog = openWindowLog(path.join(app.getPath('userData'), 'logs'), `codado ${app.getVersion()} starts on ${process.platform} ${os.release()}, ${memoryNow()}`);
  // The graphics and helper processes; the page's own end is told by its window.
  app.on('child-process-gone', (_e, d) => {
    if (d.reason !== 'clean-exit') log(`${d.name || d.type} process gone (${d.reason}, exit code ${d.exitCode}); ${memoryNow()}`);
  });
  let low = false;
  setInterval(() => {
    const scarce = os.freemem() < os.totalmem() * 0.06;
    if (scarce && !low) log(`the computer is short of memory: ${memoryNow()}`);
    low = scarce;
  }, 15_000).unref();
  if (process.platform === 'win32') app.setAppUserModelId(app.isPackaged ? 'dev.codado.desktop' : process.execPath);
  Menu.setApplicationMenu(null);

  const settings = new SettingsStore(path.join(app.getPath('userData'), 'settings.json'));
  const windowStateFile = path.join(app.getPath('userData'), 'window-state.json');
  const chrome: ChromeDecision = decideWindowChrome(process.platform, process.env, settings.get().useSystemTitleBar);
  applyTheme(settings.get());

  // Updates: automatic checks only in a packaged app (or one pointed at a release list), never an
  // install without the user's click (updater.ts).
  let releaseList = DEFAULT_FEED_URL;
  try {
    releaseList = feedUrl();
  } catch (e) {
    // A refused CODADO_UPDATE_URL is kept, so every check fails with the reason instead of quietly asking GitHub.
    releaseList = process.env[FEED_URL_ENV] ?? DEFAULT_FEED_URL;
    log(`updates: ${(e as Error).message}`);
  }
  const updater = new Updater({
    currentVersion: app.getVersion(),
    feedUrl: releaseList,
    fetch: fetchWithoutRedirects((options) => net.request(options)),
    target: installTarget({ platform: process.platform, arch: process.arch, isPackaged: app.isPackaged, execPath: process.execPath, env: process.env }),
    arch: process.arch,
    workDir: path.join(app.getPath('temp'), 'codado-update'),
    downloadsDir: app.getPath('downloads'),
    pendingFile: path.join(app.getPath('userData'), 'update-pending.json'),
    automatic: () => (app.isPackaged || !!process.env[FEED_URL_ENV]) && settings.get().checkForUpdates,
    onState: (state) => {
      for (const w of BrowserWindow.getAllWindows()) if (!w.isDestroyed()) w.webContents.send(SHELL_IPC.updateState, state);
    },
    log: (m) => log(`updates: ${m}`),
    // Detached: the installer outlives this app, which quits right after.
    launchInstaller: (file, args) =>
      new Promise<void>((resolve, reject) => {
        const child = spawn(file, args, { detached: true, stdio: 'ignore', windowsHide: false });
        child.once('error', reject);
        child.once('spawn', () => {
          child.unref();
          resolve();
        });
      }),
    quit: () => {
      quitting = true;
      app.quit();
    },
    relaunch: (execPath) => {
      app.relaunch({ execPath, args: [] });
      quitting = true;
      app.quit();
    },
  });

  const link = new DaemonLink({
    ensure: (onSpawn) =>
      ensureDaemon({
        resourcesPath: app.isPackaged ? process.resourcesPath : null,
        isPackaged: app.isPackaged,
        appPath: app.getAppPath(),
        onSpawn: (bin) => {
          log(`starting the daemon: ${bin.path} daemon --detach (${bin.source})`);
          onSpawn();
        },
      }),
    discover: () => discover(dataDir()),
    log,
    onConnected: (daemon) => void upgradeOlderDaemon(daemon).catch((e: unknown) => log(`daemon upgrade check failed: ${(e as Error).message}`)),
    // Read at every handshake; `link.updateBrowserClient()` when the display or the preference changes.
    browserClient: () => browserClaim(),
  });

  /**
   * `browser_client`: does the app show the browser in its pane (Settings › Browser › "Show the
   * browser"), and the centre of the app's window, so the daemon opens the browser's own window on
   * the monitor the app is on (electron/browser-client.ts).
   */
  function browserClaim() {
    const win = getWindow() ?? BrowserWindow.getFocusedWindow();
    const bounds = win && !win.isDestroyed() && app.isReady() ? win.getBounds() : null;
    return browserClientClaim(settings.get().browserPane, bounds, process.platform, (p) => screen.dipToScreenPoint(p));
  }

  /**
   * Once per app run: a daemon older than the CLI this (packaged) app ships is replaced by it, with
   * the live hand-off of `codado upgrade` (sessions keep running). The link reconnects by itself.
   */
  let upgradeChecked = false;
  async function upgradeOlderDaemon(daemon: DaemonPublicInfo): Promise<void> {
    if (upgradeChecked || !app.isPackaged) return;
    upgradeChecked = true;
    // After an in-app update the Updates card and a toast say what happened here (updater.noteDaemon).
    updater.noteDaemon(await handOffOlderDaemon(daemon));
  }

  async function handOffOlderDaemon(daemon: DaemonPublicInfo): Promise<string> {
    const bin = await resolveCodadoBinary({ resourcesPath: process.resourcesPath, isPackaged: true, appPath: app.getAppPath() });
    if (!bin || bin.source !== 'resources') return 'The daemon was left as it was: this app ships no codado to hand it to.';
    const bundled = parseCliBuildInfo((await runCodado(bin.path, ['version', '--json'], { timeoutMs: 15_000 })).output);
    if (!shouldUpgradeDaemon(daemon.build, bundled)) return 'The daemon already runs this build or a newer one, so it kept running as it was.';
    log(`the running daemon (pid ${daemon.pid}, build ${daemon.build?.commit ?? 'unstamped'}) is older than the bundled CLI (${bundled?.commit}): upgrading`);
    const r = await runCodado(bin.path, ['upgrade'], { cwd: dataDir(), timeoutMs: 60_000 });
    log(r.code === 0 ? `daemon upgraded: ${r.output}` : `daemon upgrade failed (exit ${r.code ?? 'timeout'}): ${r.output}`);
    return r.code === 0
      ? 'The daemon was handed over to the new version; sessions kept running.'
      : `The daemon wasn't handed over (${r.code === null ? 'timed out' : `exit ${r.code}`}); Settings › Daemon & about › Restart daemon tries again.`;
  }

  /** What Settings' "Restart daemon" would do now (the installed CLI is asked anew every time). */
  async function planDaemonRestart(): Promise<DaemonRestartPlan> {
    const installed = await inspectInstalledCli({ resourcesPath: app.isPackaged ? process.resourcesPath : null, isPackaged: app.isPackaged, appPath: app.getAppPath() });
    const running = link.connectionStatus === 'connected' ? link.connectionInfo.daemon : null;
    return planRestart(running, installed, (p) => existsSync(p));
  }

  let mainWindow: BrowserWindow | null = null;
  let quitting = false;
  let rendererReady = false;
  const pendingCommands: AppCommand[] = [];
  const firstCommand = parseArgvCommand(process.argv.slice(1));
  if (firstCommand) pendingCommands.push(firstCommand);

  const getWindow = () => (mainWindow && !mainWindow.isDestroyed() ? mainWindow : null);

  const isAppUrl = (url: string): boolean => {
    if (DEV_ORIGIN) return url.startsWith(`${DEV_ORIGIN}/`);
    return url.startsWith(`${APP_ORIGIN}/`);
  };

  const trusted = (e: IpcMainEvent | IpcMainInvokeEvent): boolean => isTrustedSender(getWindow()?.webContents, e, APP_ORIGIN, DEV_ORIGIN);

  /** A recovery dialog (renderer crash loop or hang) is open. */
  let recoveryOpen = false;

  function showWindow(): void {
    const win = getWindow();
    if (!win) {
      if (app.isReady()) mainWindow = createWindow();
      return;
    }
    if (TEST_DRIVEN) win.showInactive();
    else {
      if (win.isMinimized()) win.restore();
      win.show();
      win.focus();
    }
    // A second launch or the tray's "Show" revives a window whose renderer died (unless the user
    // is being asked about it right now).
    if (!recoveryOpen && win.webContents.isCrashed()) win.webContents.reload();
  }

  function deliver(cmd: AppCommand): void {
    const win = getWindow();
    if (!win || !rendererReady) {
      pendingCommands.push(cmd);
      return;
    }
    win.webContents.send(IPC.appCommand, cmd);
  }

  // -- badge / tray ---------------------------------------------------------------------------
  let lastNeedsYou = 0;
  const tray = new AppTray(
    {
      show: showWindow,
      command: (cmd) => {
        showWindow();
        deliver(cmd);
      },
      quit: () => void quitWithChoice(),
    },
    getWindow,
  );

  const awake = new KeepAwake({
    start: () => powerSaveBlocker.start('prevent-app-suspension'),
    stop: (id) => void powerSaveBlocker.stop(id),
  });
  function updateAwake(): void {
    awake.update({ enabled: settings.get().keepAwake, running: tray.current.running, onBattery: powerMonitor.isOnBatteryPower() });
  }

  /** The window was closed into the tray for the first time: say where the app went. */
  function tellAboutTray(): void {
    if (settings.get().trayHintShown || !Notification.isSupported()) return;
    settings.update({ trayHintShown: true });
    const n = new Notification({
      title: 'codado is still here',
      body: 'It stays in the tray to notify you about your sessions. Settings › Notifications turns that off.',
      icon: process.platform === 'win32' ? undefined : appIcon(128),
    });
    n.on('click', showWindow);
    n.show();
  }

  function onBadge(counts: BadgeCounts): void {
    tray.update(counts);
    updateAwake();
    if (process.platform === 'linux') app.setBadgeCount(counts.needsYou);
    const win = getWindow();
    if (win && counts.needsYou > lastNeedsYou && !win.isFocused() && !TEST_DRIVEN) win.flashFrame(true);
    lastNeedsYou = counts.needsYou;
  }

  async function quitWithChoice(): Promise<void> {
    const win = getWindow();
    const connected = link.connectionStatus === 'connected';
    const opts: Electron.MessageBoxOptions = {
      type: 'question',
      title: 'Quit codado',
      message: 'Quit codado?',
      detail: connected
        ? 'Sessions keep running in the daemon. "Stop the daemon too" lets running turns finish, then stops it.'
        : 'Sessions keep running in the daemon.',
      buttons: connected ? ['Quit the app only', 'Stop the daemon too', 'Cancel'] : ['Quit', 'Cancel'],
      defaultId: 0,
      cancelId: connected ? 2 : 1,
      noLink: true,
    };
    // A dialog of a hidden window would be hidden too.
    const r = await (win?.isVisible() ? dialog.showMessageBox(win, opts) : dialog.showMessageBox(opts));
    if (r.response === opts.cancelId) return;
    if (connected && r.response === 1) {
      const ok = await link.shutdownDaemon('graceful');
      log(ok ? 'asked the daemon to stop' : 'the daemon did not accept the stop request');
    }
    quitting = true;
    app.quit();
  }

  /**
   * The window keeps crashing or has stopped answering: ask what to do instead of leaving a dead
   * window. One dialog at a time; if the window is gone by the time the user answers, nothing is
   * reloaded (Quit still quits).
   */
  const logHint = () => (windowLog ? `\n\nWhat happened is in ${windowLog.file}` : '');

  async function offerRecovery(win: BrowserWindow, kind: 'crash' | 'hang', reason: string, resetBudget: () => void): Promise<void> {
    if (recoveryOpen || quitting || win.isDestroyed()) return;
    recoveryOpen = true;
    if (!win.isVisible()) win[TEST_DRIVEN ? 'showInactive' : 'show'](); // closed into the tray: a dialog needs its window
    const crash = kind === 'crash';
    const buttons = crash ? ['Reload', 'Reload without reopening the last session', 'Quit'] : ['Wait', 'Reload', 'Quit'];
    const quitIndex = buttons.length - 1;
    try {
      let response = quitIndex;
      try {
        const r = await dialog.showMessageBox(win, {
          type: 'warning',
          title: 'codado',
          message: crash ? 'codado keeps crashing' : 'codado is not responding',
          detail: crash
            ? `The window stopped working several times within a minute (${reason}). Your sessions keep running in the daemon.${logHint()}`
            : `The window has not answered for a while. Your sessions keep running in the daemon.${logHint()}`,
          buttons,
          defaultId: 0,
          cancelId: quitIndex,
          noLink: true,
        });
        response = r.response;
      } catch (e) {
        log(`recovery dialog failed: ${e instanceof Error ? e.message : String(e)}`);
        return;
      }
      if (response === quitIndex) {
        quitting = true;
        app.quit();
        return;
      }
      if (win.isDestroyed()) return;
      if (kind === 'hang' && response === 0) return; // Wait
      if (crash && response === 1) {
        // The last session may be what crashes the page: start from the home screen. Flush now: a
        // quit right after would otherwise lose the debounced write.
        settings.update({ lastSessionId: null });
        settings.flush();
      }
      resetBudget();
      win.reload();
    } finally {
      recoveryOpen = false;
    }
  }

  // -- settings -------------------------------------------------------------------------------
  function applyTheme(s: AppSettings): void {
    nativeTheme.themeSource = s.theme;
  }

  function onSettingsChanged(next: AppSettings, previous: AppSettings): void {
    if (next.checkForUpdates !== previous.checkForUpdates) updater.settingsChanged();
    if (next.theme !== previous.theme) {
      applyTheme(next);
      const win = getWindow();
      win?.setBackgroundColor(windowBackground(nativeTheme.shouldUseDarkColors));
    }
    if (next.browserPane !== previous.browserPane) link.updateBrowserClient();
    if (next.keepAwake !== previous.keepAwake) updateAwake();
    for (const w of BrowserWindow.getAllWindows()) if (!w.isDestroyed()) w.webContents.send(IPC.settingsChanged, next);
  }

  // -- window ---------------------------------------------------------------------------------
  function rendererUrl(): string {
    const q = MOCK ? '?mock=1' : '';
    return DEV_URL ? `${DEV_URL}/${q}` : `${APP_ORIGIN}/index.html${q}`;
  }

  /**
   * Display for a fresh window when CODADO_WINDOW_DISPLAY asks for one ("secondary", "primary" or a
   * display index), or "secondary" by default for test-driven launches (Playwright attaches with
   * --remote-debugging-port), so test windows stay off the user's main screen. Null = default
   * placement; also null when no such display is connected or the window would not fit on it at
   * its size (it is never shrunk to make room).
   */
  function placementDisplay(size: { width: number; height: number }): Electron.Display | null {
    const want = process.env.CODADO_WINDOW_DISPLAY ?? (TEST_DRIVEN || app.commandLine.hasSwitch('remote-debugging-port') ? 'secondary' : '');
    if (!want || want === 'primary') return null;
    const all = screen.getAllDisplays();
    const primary = screen.getPrimaryDisplay();
    const index = Number(want);
    const d = want === 'secondary' ? all.find((x) => x.id !== primary.id) : Number.isInteger(index) ? all[index] : undefined;
    return d && d.workArea.width >= size.width && d.workArea.height >= size.height ? d : null;
  }

  function centerIn(b: { width: number; height: number }, area: Electron.Rectangle): Electron.Rectangle {
    const width = Math.min(b.width, area.width);
    const height = Math.min(b.height, area.height);
    return { x: area.x + Math.round((area.width - width) / 2), y: area.y + Math.round((area.height - height) / 2), width, height };
  }

  function createWindow(): BrowserWindow {
    rendererReady = false;
    const s = settings.get();
    const dark = nativeTheme.shouldUseDarkColors;
    const saved = readWindowState(windowStateFile);
    const fitted = fitBounds(
      saved.bounds,
      [screen.getPrimaryDisplay().workArea, ...screen.getAllDisplays().map((d) => d.workArea)],
      { defaultWidth: 1440, defaultHeight: 900, minWidth: 900, minHeight: 600 },
    );
    const target = saved.bounds ? null : placementDisplay(fitted);
    const bounds = target ? centerIn(fitted, target.workArea) : fitted;
    const headerHeight = (s.density === 'compact' ? 48 : 56) * s.zoom;
    const win = new BrowserWindow({
      ...bounds,
      minWidth: 900,
      minHeight: 600,
      show: false,
      // Not even a click gives a test's window the keyboard: someone may be typing elsewhere.
      focusable: !TEST_DRIVEN,
      title: 'codado',
      icon: appIcon(256),
      backgroundColor: windowBackground(dark),
      autoHideMenuBar: true,
      ...(chrome.kind === 'overlay'
        ? { titleBarStyle: 'hidden' as const, titleBarOverlay: { ...overlayColors(dark), height: Math.round(headerHeight) } }
        : chrome.kind === 'custom' || chrome.kind === 'none'
          ? { frame: false }
          : {}),
      webPreferences: {
        preload: path.join(__dirname, 'preload.cjs'),
        contextIsolation: true,
        sandbox: true,
        nodeIntegration: false,
        nodeIntegrationInWorker: false,
        // Node stays off everywhere (sandbox). This runs the preload in the canvas's frames too, where
        // all it does is take WebRTC away.
        nodeIntegrationInSubFrames: true,
        webSecurity: true,
        allowRunningInsecureContent: false,
        webviewTag: false,
        navigateOnDragDrop: false,
        spellcheck: true,
        // The store drains on a timer while minimized (no rAF); keep timers at full rate so a
        // background session's "needs you" notification is not delayed by throttling.
        backgroundThrottling: false,
        zoomFactor: s.zoom,
        devTools: DEVTOOLS,
        safeDialogs: true,
      },
    });
    // On a scaled display the window reports a size a few DIPs bigger than the one it was created
    // with, which made it grow on every launch. Hidden and not yet maximized: converge on the
    // saved rect (window-state.ts), so save -> restore -> save is a fixed point.
    settleBounds(win, bounds);
    // Maximizing shows and activates the window.
    if (saved.maximized && !TEST_DRIVEN) win.maximize();

    let shown = false;
    const show = () => {
      if (shown || win.isDestroyed()) return;
      shown = true;
      // A test-driven (or explicitly placed) window must not take focus from what the user is doing.
      if (OFF_SCREEN) win.setPosition(20_000, 20_000);
      if (target || TEST_DRIVEN || app.commandLine.hasSwitch('remote-debugging-port')) win.showInactive();
      else win.show();
    };
    win.once('ready-to-show', show);
    setTimeout(show, 4_000); // never leave the user without a window

    trackWindowState(win, windowStateFile, saved);
    const sendState = () => {
      if (!win.isDestroyed()) win.webContents.send(IPC.windowState, windowState(win));
    };
    for (const ev of ['maximize', 'unmaximize', 'focus', 'blur', 'enter-full-screen', 'leave-full-screen', 'restore', 'minimize', 'show', 'hide'] as const) win.on(ev as 'maximize', sendState);
    win.on('show', () => tray.refresh()); // Windows makes a new taskbar button, without the badge
    win.on('focus', () => win.flashFrame(false));
    // The browser's own window opens on the app's monitor: tell the daemon when the app settles on
    // another one (and once the window exists: a handshake before it had no point to send).
    const display = displayWatcher(
      () => (win.isDestroyed() ? null : screen.getDisplayMatching(win.getBounds()).id),
      () => {
        if (getWindow() === win) link.updateBrowserClient();
      },
    );
    for (const ev of ['move', 'resize', 'show', 'maximize', 'unmaximize', 'restore'] as const) win.on(ev as 'move', display.check);
    win.once('ready-to-show', display.check);

    const wc = win.webContents;
    // The page has no business using WebRTC: ICE (STUN/TURN) traffic bypasses both the CSP and the
    // request filter below. Everything but proxied UDP is off here; the preload also removes the
    // constructors from the page (a CSP `webrtc` directive is ignored by this Chromium).
    wc.setWebRTCIPHandlingPolicy('disable_non_proxied_udp');
    // A renderer that stops answering for a while gets the same way out as a crash loop.
    let hangTimer: ReturnType<typeof setTimeout> | undefined;
    const cancelHang = () => {
      clearTimeout(hangTimer);
      hangTimer = undefined;
    };
    // AppCommands wait until the (re)loaded page registers its listener (SHELL_IPC.appCommandListening).
    wc.on('did-start-loading', () => {
      rendererReady = false;
      cancelHang();
    });
    wc.on('before-input-event', (e, input) => {
      if (input.type !== 'keyDown') return;
      const k = input.key.toLowerCase();
      const ctrl = input.control || input.meta;
      if (DEVTOOLS && (k === 'f12' || (ctrl && input.shift && k === 'i'))) {
        wc.toggleDevTools();
        e.preventDefault();
        return;
      }
      if (!app.isPackaged && ctrl && k === 'r') {
        wc.reload();
        e.preventDefault();
        return;
      }
      // DESIGN.md §7: browser keys must never reload or print in production.
      if (k === 'f5' || (ctrl && (k === 'r' || k === 'p'))) e.preventDefault();
    });
    wc.on('context-menu', (_e, params) => showContextMenu(win, params));
    // The first three crashes inside a minute reload the page by themselves. After that the shell
    // stops looping and asks (a window that keeps dying must not stay dead with no way out).
    const crashBudget = createCrashBudget({ max: 3, windowMs: 60_000 });
    wc.on('render-process-gone', (_e, details) => {
      if (details.reason === 'clean-exit' || quitting) return;
      cancelHang();
      if (crashBudget.record().exhausted) {
        log(`renderer gone (${details.reason}, exit code ${details.exitCode}); crash budget spent; ${memoryNow()}`);
        void offerRecovery(win, 'crash', details.reason, crashBudget.reset);
        return;
      }
      log(`renderer gone (${details.reason}, exit code ${details.exitCode}); reloading; ${memoryNow()}`);
      setTimeout(() => !win.isDestroyed() && win.reload(), 500);
    });
    wc.on('unresponsive', () => {
      cancelHang();
      hangTimer = setTimeout(() => {
        hangTimer = undefined;
        log(`renderer unresponsive for ${HANG_DIALOG_MS} ms; ${memoryNow()}`);
        void offerRecovery(win, 'hang', 'unresponsive', crashBudget.reset);
      }, HANG_DIALOG_MS);
    });
    wc.on('responsive', cancelHang);
    wc.on('destroyed', cancelHang);
    // The page raises the notifications, so closing the window only hides it (Settings ›
    // Notifications). Quit in the tray menu, an update and the end of the OS session do quit.
    win.on('close', (e) => {
      if (quitting || recoveryOpen || !settings.get().keepInTray || !tray.available || wc.isCrashed()) return;
      e.preventDefault();
      win.hide();
      tellAboutTray();
    });
    win.on('session-end', () => {
      quitting = true;
      settings.flush();
    });
    win.on('closed', () => {
      cancelHang();
      display.dispose();
      if (mainWindow === win) mainWindow = null;
    });

    void win.loadURL(rendererUrl());
    return win;
  }

  function showContextMenu(win: BrowserWindow, p: Electron.ContextMenuParams): void {
    const wc = win.webContents;
    const items: Electron.MenuItemConstructorOptions[] = [];
    const sep = () => {
      if (items.length && items[items.length - 1]!.type !== 'separator') items.push({ type: 'separator' });
    };
    if (p.misspelledWord) {
      for (const s of p.dictionarySuggestions.slice(0, 5)) items.push({ label: s, click: () => wc.replaceMisspelling(s) });
      if (p.dictionarySuggestions.length === 0) items.push({ label: 'No suggestions', enabled: false });
      items.push({ label: 'Add to dictionary', click: () => wc.session.addWordToSpellCheckerDictionary(p.misspelledWord) });
      sep();
    }
    if (p.isEditable) {
      items.push(
        { role: 'undo', enabled: p.editFlags.canUndo },
        { role: 'redo', enabled: p.editFlags.canRedo },
        { type: 'separator' },
        { role: 'cut', enabled: p.editFlags.canCut },
        { role: 'copy', enabled: p.editFlags.canCopy },
        { role: 'paste', enabled: p.editFlags.canPaste },
        { type: 'separator' },
        { role: 'selectAll', enabled: p.editFlags.canSelectAll },
      );
    } else if (p.selectionText.trim()) {
      items.push({ role: 'copy', enabled: p.editFlags.canCopy });
    }
    const link = safeExternalUrl(p.linkURL);
    if (link) {
      sep();
      items.push({ label: 'Open link in browser', click: () => void openExternalLimited(link, 'user') }, { label: 'Copy link address', click: () => void clipboard.writeText(link) });
    }
    if (!app.isPackaged) {
      sep();
      items.push({ label: 'Inspect element', click: () => wc.inspectElement(p.x, p.y) });
    }
    if (items.length && items[items.length - 1]!.type === 'separator') items.pop();
    if (items.length) Menu.buildFromTemplate(items).popup({ window: win });
  }

  // -- app-wide guards --------------------------------------------------------------------------
  app.on('web-contents-created', (_e, contents) => {
    contents.setWindowOpenHandler(({ url }) => {
      const target = safeExternalUrl(url);
      if (target) void openExternalLimited(target, 'page');
      return { action: 'deny' };
    });
    const guard = (e: Electron.Event, url: string) => {
      if (isAppUrl(url)) return;
      e.preventDefault();
      const target = safeExternalUrl(url);
      if (target && (target.startsWith('http:') || target.startsWith('https:'))) void openExternalLimited(target, 'page');
    };
    contents.on('will-navigate', guard);
    contents.on('will-redirect', (e, url) => {
      if (!isAppUrl(url)) e.preventDefault();
    });
    // The canvas's page stays among its own files.
    contents.on('will-frame-navigate', (e) => {
      if (!e.isMainFrame && !/^(?:codado-canvas|about|blob|data):/.test(e.url)) e.preventDefault();
    });
    contents.on('will-attach-webview', (e) => e.preventDefault());
  });

  app.on('second-instance', (_e, argv, _cwd, additionalData) => {
    showWindow();
    const data = additionalData as { argv?: unknown } | undefined;
    const args = Array.isArray(data?.argv) ? (data.argv as string[]) : argv;
    const cmd = parseArgvCommand(args);
    if (cmd) deliver(cmd);
  });

  void app.whenReady().then(() => {
    const ses = session.defaultSession;
    protocol.handle(CANVAS_SCHEME, (req) => canvas.serve(req));
    if (!DEV_URL) {
      protocol.handle('app', serveApp);
      // The page has no business on the network: daemon traffic goes through main. This filter
      // cancels http(s) and ws(s) requests of any renderer (WebRTC ICE is not a request: it is closed
      // by the IP handling policy and the preload). Requests the browser process makes for itself
      // (Linux spellcheck dictionaries) carry no webContents.
      ses.webRequest.onBeforeRequest({ urls: ['http://*/*', 'https://*/*', 'ws://*/*', 'wss://*/*'] }, (details, cb) => {
        cb({ cancel: details.webContentsId !== undefined && !(inCanvas(details.frame) && canvasMayLoad(details.url, details.method)) });
      });
    }
    const clipboardPermission = (p: string) => p === 'clipboard-read' || p === 'clipboard-sanitized-write';
    ses.setPermissionRequestHandler((wc, permission, cb, details) => {
      const win = getWindow();
      cb(clipboardPermission(permission) && !!win && wc === win.webContents && isAppUrl(details.requestingUrl));
    });
    ses.setPermissionCheckHandler((wc, permission, origin) => {
      const win = getWindow();
      const appOrigin = DEV_ORIGIN ?? APP_ORIGIN;
      return clipboardPermission(permission) && !!win && wc === win.webContents && origin === appOrigin;
    });
    ses.setDevicePermissionHandler(() => false);
    // Downloads only for blobs/data the page created itself (lightbox "Save").
    ses.on('will-download', (e, item) => {
      const url = item.getURL();
      if (!url.startsWith('blob:') && !url.startsWith('data:')) e.preventDefault();
    });

    ipcMain.on(IPC.bootInfo, (e) => {
      // A sync channel must always be answered. A frame that is not the app's own page (a foreign
      // origin, the error page after a failed load) gets null: the preload then exposes nothing.
      if (!trusted(e)) {
        e.returnValue = null;
        return;
      }
      const s = settings.get();
      const info: PreloadBootInfo = {
        platform: process.platform === 'win32' ? 'win32' : process.platform === 'darwin' ? 'darwin' : 'linux',
        appVersion: app.getVersion(),
        windowChrome: chrome.kind,
        windowControlsWidth: chrome.width,
        settings: s,
        userName: osUserName(),
      };
      e.returnValue = info;
    });
    ipcMain.on(SHELL_IPC.appCommandListening, (e) => {
      if (!trusted(e)) return;
      rendererReady = true;
      for (const cmd of pendingCommands.splice(0)) e.sender.send(IPC.appCommand, cmd);
    });
    ipcMain.handle(IPC.requestDaemonPort, (e) => {
      if (!trusted(e)) throw new Error('refused: IPC from an untrusted frame');
      const { port1, port2 } = new MessageChannelMain();
      if (MOCK) {
        // The renderer uses its in-memory mock daemon; this port only reports that.
        const msg: PortDownMessage = { t: 'status', status: 'disconnected', info: { ...INITIAL_CONNECTION_INFO, error: 'mock mode' } };
        port1.postMessage(msg);
        port1.start();
      } else {
        link.attach(port1);
      }
      e.sender.postMessage(IPC.daemonPort, null, [port2]);
    });
    registerNativeHandlers({
      link,
      settings,
      trusted,
      onSettingsChanged,
      onBadge,
      notificationIcon: () => (process.platform === 'win32' ? undefined : appIcon(128)),
      focusWindow: () => {
        showWindow();
        return getWindow();
      },
      // The connection banner's "Restart": the CLI (not this process) checks that the pid in
      // daemon.json is a codado process before it ends it; then reconnect and start a fresh daemon.
      restartDaemon: async () => {
        const r = await stopDaemonNow({ resourcesPath: app.isPackaged ? process.resourcesPath : null, isPackaged: app.isPackaged, appPath: app.getAppPath() });
        log(`restart requested: ${r.ok ? 'the daemon was stopped' : 'the daemon was not stopped'} (${r.message})`);
        link.retryNow({ allowSpawn: true });
        return r;
      },
      // Settings' "Restart daemon": onto a newer installed codado, else the daemon's own build.
      planDaemonRestart,
      restartDaemonWithHandoff: async () => {
        const plan = await planDaemonRestart();
        log(`restart with hand-off requested: ${plan.kind === 'unavailable' ? plan.reason : `${plan.kind} build, ${plan.target.path} upgrade`}`);
        const r = await restartWithHandoff(plan);
        log(r.ok ? `daemon restarted: ${r.message}` : `daemon restart failed: ${r.message}`);
        return r;
      },
      sessionCwds: (options) => link.sessionCwds(undefined, options),
      attachmentStore: path.join(dataDir(), 'blobs'),
      canvas,
      updates: {
        getState: () => updater.getState(),
        check: () => updater.check(),
        install: () => updater.install(),
        dismissNotice: () => updater.dismissNotice(),
        relaunch: () => {
          app.relaunch();
          quitting = true;
          app.quit();
        },
      },
    });
    void updater.start();

    if (!MOCK) link.start();
    mainWindow = createWindow();
    tray.create();
    if (process.platform === 'win32' && app.isPackaged) {
      app.setUserTasks([
        { program: process.execPath, arguments: '--new-session', iconPath: process.execPath, iconIndex: 0, title: 'New session', description: 'Start a new codado session' },
      ]);
    }
    powerMonitor.on('resume', () => link.retryNow());
    powerMonitor.on('on-battery', updateAwake);
    powerMonitor.on('on-ac', updateAwake);
    app.on('activate', () => {
      if (!getWindow()) mainWindow = createWindow();
    });
  });

  app.on('before-quit', () => {
    quitting = true;
    updater.stop();
    settings.flush();
  });
  app.on('window-all-closed', () => {
    // Sessions keep running in the daemon; the app itself quits (a window closed into the tray is
    // only hidden and does not get here).
    app.quit();
  });
  app.on('will-quit', () => {
    windowLog?.closed();
    awake.stop();
    link.stop();
    tray.destroy();
  });
}

/** A request of the canvas pane's page (or a frame inside it), not of the app's own. */
function inCanvas(frame: Electron.WebFrameMain | null | undefined): boolean {
  for (let f = frame ?? null; f; f = f.parent) if (f.parent && f.url.startsWith(`${CANVAS_SCHEME}:`)) return true;
  return false;
}

/** app://codado/<path> → dist/<path>, never outside dist, with the security headers. */
async function serveApp(req: Request): Promise<Response> {
  let url: URL;
  try {
    url = new URL(req.url);
  } catch {
    return new Response('bad request', { status: 400 });
  }
  if (url.host !== 'codado' || req.method !== 'GET') return new Response('not found', { status: 404 });
  let rel: string;
  try {
    rel = decodeURIComponent(url.pathname);
  } catch {
    return new Response('bad request', { status: 400 });
  }
  if (rel === '/' || rel === '') rel = '/index.html';
  const file = path.resolve(DIST, `.${rel}`);
  const inside = path.relative(DIST, file);
  if (!inside || inside.startsWith('..') || path.isAbsolute(inside)) return new Response('forbidden', { status: 403 });
  let res: Response;
  try {
    res = await net.fetch(pathToFileURL(file).toString());
  } catch {
    return new Response('not found', { status: 404 });
  }
  if (!res.ok) return new Response('not found', { status: 404 });
  const headers = new Headers(res.headers);
  headers.set('Content-Security-Policy', CSP);
  headers.set('X-Content-Type-Options', 'nosniff');
  headers.set('Cross-Origin-Opener-Policy', 'same-origin');
  headers.set('Referrer-Policy', 'no-referrer');
  headers.set('Cache-Control', 'no-cache');
  return new Response(res.body, { status: 200, headers });
}
