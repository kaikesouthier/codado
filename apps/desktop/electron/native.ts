/**
 * Native integrations behind the preload API (src/lib/ipc-contract.ts): app settings, attachments
 * through the daemon's HTTP API (the token stays in main), dialogs, notifications, clipboard
 * images, links/paths, window controls and the badge. Every handler checks that the IPC comes
 * from the app's own page and validates its arguments. Lane "shell".
 */
import { BrowserWindow, clipboard, dialog, ipcMain, Notification, shell, type IpcMainEvent, type IpcMainInvokeEvent, type NativeImage } from 'electron';
import { promises as fsp } from 'node:fs';
import path from 'node:path';
import type { CanvasFiles } from './canvas-files';
import {
  IPC,
  type AppSettings,
  type ClipboardImage,
  type NotifyRequest,
  type PickedFile,
  type PickFilesOptions,
  type TitleBarOverlayColors,
  type UpdateInstallResult,
  type UpdateState,
  type WindowState,
} from '../src/lib/ipc-contract';
import type { AttachmentMeta } from '../src/lib/protocol/types';
import { AttachmentError, cancelled, downloadAttachment, mimeFor, pngSize, uploadAttachment } from './attachments';
import { SHELL_IPC, type DaemonRestartPlan, type DaemonRestartResult, type RestartDaemonResult } from './channels';
import { openExternalLimited } from './external';
import { createLimiter, knowsCwd, MAX_CONCURRENT_READS, readLocalImage } from './local-image';
import { isNetworkPath, isOpenableExtension, localFsPath } from './paths';
import { SESSION_ID, type SettingsStore } from './settings';
import type { DaemonLink } from './transport';

export interface NativeContext {
  link: DaemonLink;
  settings: SettingsStore;
  /** True when the IPC comes from the app window's own page (not a navigated or foreign frame). */
  trusted(e: IpcMainEvent | IpcMainInvokeEvent): boolean;
  onSettingsChanged(next: AppSettings, previous: AppSettings): void;
  onBadge(counts: { needsYou: number; running: number }): void;
  notificationIcon(): NativeImage | undefined;
  /** Bring the app window forward (notification click). */
  focusWindow(): BrowserWindow | null;
  /**
   * Stop the daemon (`codado stop --now`) and reconnect, starting a fresh one. Never rejects the
   * way a refusal would: the outcome is in the result.
   */
  restartDaemon(): Promise<RestartDaemonResult>;
  /** Settings' "Restart daemon": what it would do now. */
  planDaemonRestart(): Promise<DaemonRestartPlan>;
  /** Settings' "Restart daemon": the live hand-off onto the plan's binary (worked out again). */
  restartDaemonWithHandoff(): Promise<DaemonRestartResult>;
  /** Settings › Daemon & about › Updates (electron/updater.ts). */
  updates?: {
    getState(): UpdateState;
    check(): Promise<UpdateState>;
    install(): Promise<UpdateInstallResult>;
    dismissNotice(): void;
    /** Quit and start the app again. */
    relaunch(): void;
  };
  /**
   * `readImage`: the cwds of the daemon's sessions (main asks the daemon; the page's claim is
   * checked against it), null when unknown. Without it only the attachment store is readable.
   * `refresh`: the cached list lacks the cwd asked about; ask the daemon again (rate-limited).
   */
  sessionCwds?(options?: { refresh?: boolean }): Promise<readonly string[] | null>;
  /** `readImage`: the daemon's attachment store (`<data>/blobs`), or null. */
  attachmentStore?: string | null;
  /** The canvas pane's designs (canvas-files.ts). */
  canvas?: CanvasFiles;
}

export function windowState(win: BrowserWindow): WindowState {
  return { maximized: win.isMaximized(), focused: win.isFocused(), fullscreen: win.isFullScreen(), hidden: !win.isVisible() || win.isMinimized() };
}

// ---------------------------------------------------------------------------------------------
// Validation helpers

const ATTACHMENT_ID = /^[A-Za-z0-9_-]{1,128}$/;
const MAX_UPLOAD_BYTES = 1024 * 1024 * 1024;

function str(v: unknown, max: number): string | null {
  return typeof v === 'string' && v.length <= max && !v.includes('\0') ? v : null;
}

function sessionIdOrNull(v: unknown): string | null {
  return typeof v === 'string' && SESSION_ID.test(v) ? v : null;
}

/** Strings that are safe as CSS-ish colors for titleBarOverlay (hex / rgb() / rgba()). */
function color(v: unknown): string | null {
  const s = str(v, 64)?.trim();
  return s && /^(#[0-9a-fA-F]{3,8}|rgba?\([\d\s.,%]+\))$/.test(s) ? s : null;
}

/**
 * Whether `shell.openPath` may be handed this (already validated, local) path: a directory (it
 * opens a file manager) or a regular file of an inert type (paths.ts allowlist). The extension is
 * checked on the path and again on its symlink target, so `notes.txt` cannot point at a program.
 */
async function openableFile(p: string): Promise<boolean> {
  let st: import('node:fs').Stats;
  try {
    st = await fsp.stat(p);
  } catch {
    return false;
  }
  if (st.isDirectory()) return true;
  if (!st.isFile()) return false;
  if (!isOpenableExtension(p)) return false;
  let real: string;
  try {
    real = await fsp.realpath(p);
  } catch {
    return false;
  }
  if (localFsPath(real) === null || !isOpenableExtension(real)) return false;
  // Unix: anything executable could be run by the opener.
  if (process.platform !== 'win32' && (st.mode & 0o111) !== 0) return false;
  return true;
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

// ---------------------------------------------------------------------------------------------
// Registration

export function registerNativeHandlers(ctx: NativeContext): void {
  const handle = <A extends unknown[], R>(channel: string, fn: (e: IpcMainInvokeEvent, ...args: A) => R | Promise<R>) => {
    ipcMain.handle(channel, async (e, ...args) => {
      if (!ctx.trusted(e)) throw new Error('refused: IPC from an untrusted frame');
      return fn(e, ...(args as A));
    });
  };
  const on = <A extends unknown[]>(channel: string, fn: (e: IpcMainEvent, ...args: A) => void) => {
    ipcMain.on(channel, (e, ...args) => {
      if (!ctx.trusted(e)) return;
      try {
        fn(e, ...(args as A));
      } catch (err) {
        console.error(`[codado] ${channel}:`, message(err));
      }
    });
  };
  const winOf = (e: IpcMainEvent | IpcMainInvokeEvent) => BrowserWindow.fromWebContents(e.sender);

  // -- settings -------------------------------------------------------------------------------
  handle(IPC.getSettings, () => ctx.settings.get());
  handle(IPC.setSettings, (_e, patch: unknown) => {
    const previous = ctx.settings.get();
    const { settings, changed } = ctx.settings.update(patch);
    if (changed) ctx.onSettingsChanged(settings, previous);
    return settings;
  });

  // -- attachments ----------------------------------------------------------------------------
  /** Paths the user granted through a dialog or a drop; `uploadPath` accepts only these. */
  const granted = new Set<string>();
  const daemon = () => ctx.link.whenConnected(15_000);
  /** One restart at a time: a second click while one runs shares its outcome. */
  let restarting: Promise<RestartDaemonResult> | null = null;
  /** One hand-off restart at a time, likewise. */
  let handingOff: Promise<DaemonRestartResult> | null = null;
  const asBytes = (v: unknown): Uint8Array | null => (v instanceof Uint8Array ? v : v instanceof ArrayBuffer ? new Uint8Array(v) : null);
  const rethrow = (e: unknown): never => {
    if (e instanceof AttachmentError) throw new Error(`${e.message}`);
    throw e instanceof Error ? e : new Error(String(e));
  };

  /** Uploads in flight that `cancelUpload` can abort, by sender and the page's upload id. */
  const uploads = new Map<string, AbortController>();
  const uploadKey = (e: IpcMainEvent | IpcMainInvokeEvent, id: string) => `${e.sender.id}:${id}`;
  /** Runs `fn` with a signal that `cancelUpload(uploadId)` aborts (none without an id). */
  const tracked = async <T>(e: IpcMainInvokeEvent, uploadId: unknown, fn: (signal: AbortSignal | undefined) => Promise<T>): Promise<T> => {
    const id = typeof uploadId === 'string' && uploadId.length > 0 && uploadId.length <= 128 ? uploadId : null;
    if (!id) return fn(undefined);
    const key = uploadKey(e, id);
    const ctl = new AbortController();
    uploads.get(key)?.abort();
    uploads.set(key, ctl);
    try {
      return await fn(ctl.signal);
    } finally {
      if (uploads.get(key) === ctl) uploads.delete(key);
    }
  };
  /** The daemon (waiting for it if needed), unless the upload was cancelled meanwhile. */
  const daemonFor = async (signal: AbortSignal | undefined) => {
    const d = await daemon();
    if (signal?.aborted) throw cancelled();
    return d;
  };

  handle(IPC.uploadAttachment, async (e, file: unknown, sessionId: unknown, uploadId: unknown): Promise<AttachmentMeta> => {
    const f = (file ?? {}) as { name?: unknown; mime?: unknown; bytes?: unknown };
    const name = str(f.name, 1024);
    const bytes = asBytes(f.bytes);
    if (!name || !bytes) throw new Error('bad upload: expected { name, mime, bytes }');
    if (bytes.byteLength > MAX_UPLOAD_BYTES) throw new Error('the attachment is larger than 1 GiB');
    try {
      return await tracked(e, uploadId, async (signal) =>
        uploadAttachment(await daemonFor(signal), { name, mime: str(f.mime, 255) ?? '', bytes }, sessionIdOrNull(sessionId), undefined, signal),
      );
    } catch (err) {
      return rethrow(err);
    }
  });
  on(IPC.cancelUpload, (e, uploadId: unknown) => {
    if (typeof uploadId === 'string') uploads.get(uploadKey(e, uploadId))?.abort();
  });
  handle(IPC.uploadPath, async (e, filePath: unknown, sessionId: unknown, uploadId: unknown): Promise<AttachmentMeta> => {
    if (typeof filePath === 'string' && isNetworkPath(filePath)) {
      throw new Error('files on network shares are not uploaded from their path; copy the file to a local folder first');
    }
    const p = localFsPath(filePath);
    if (!p || !granted.has(p)) throw new Error('this path was not picked or dropped by the user');
    const st = await fsp.stat(p).catch(() => null);
    if (!st?.isFile()) throw new Error(`not a file: ${path.basename(p)}`);
    if (st.size > MAX_UPLOAD_BYTES) throw new Error(`${path.basename(p)} is larger than 1 GiB`);
    try {
      // Streamed from disk: a big file never sits in main's memory.
      const meta = await tracked(e, uploadId, async (signal) =>
        uploadAttachment(await daemonFor(signal), { name: path.basename(p), mime: mimeFor(p), bytes: { path: p, size: st.size } }, sessionIdOrNull(sessionId), undefined, signal),
      );
      return { ...meta, source_path: meta.source_path ?? p };
    } catch (err) {
      return rethrow(err);
    }
  });
  on(IPC.allowPath, (_e, p: unknown) => {
    // Only plain local paths are ever granted: a UNC or device path would let an upload read from
    // (and authenticate to) another machine.
    const abs = localFsPath(p);
    if (abs) granted.add(abs);
  });
  handle(IPC.downloadAttachment, async (_e, id: unknown): Promise<Uint8Array> => {
    if (typeof id !== 'string' || !ATTACHMENT_ID.test(id)) throw new Error('bad attachment id');
    try {
      return await downloadAttachment(await daemon(), id);
    } catch (e) {
      return rethrow(e);
    }
  });

  // -- dialogs --------------------------------------------------------------------------------
  handle(IPC.pickFolder, async (e, options?: unknown): Promise<string | null> => {
    const o = (options ?? {}) as { title?: unknown; defaultPath?: unknown };
    const opts: Electron.OpenDialogOptions = {
      title: str(o.title, 200) ?? 'Open folder',
      defaultPath: localFsPath(o.defaultPath) ?? undefined,
      properties: ['openDirectory', 'createDirectory', 'dontAddToRecent'],
    };
    const win = winOf(e);
    const r = await (win ? dialog.showOpenDialog(win, opts) : dialog.showOpenDialog(opts));
    return r.canceled ? null : (r.filePaths[0] ?? null);
  });
  handle(IPC.pickFiles, async (e, options?: unknown): Promise<PickedFile[]> => {
    const o = (options ?? {}) as PickFilesOptions;
    const filters = Array.isArray(o.filters)
      ? o.filters
          .filter((f) => f && typeof f.name === 'string' && Array.isArray(f.extensions))
          .slice(0, 20)
          .map((f) => ({ name: f.name.slice(0, 100), extensions: f.extensions.filter((x) => typeof x === 'string' && /^[\w*]{1,16}$/.test(x)) }))
      : undefined;
    const opts: Electron.OpenDialogOptions = {
      title: str(o.title, 200) ?? 'Attach files',
      properties: o.multiple === false ? ['openFile', 'dontAddToRecent'] : ['openFile', 'multiSelections', 'dontAddToRecent'],
      filters,
    };
    const win = winOf(e);
    const r = await (win ? dialog.showOpenDialog(win, opts) : dialog.showOpenDialog(opts));
    if (r.canceled) return [];
    return Promise.all(
      r.filePaths.map(async (p) => {
        const abs = path.resolve(p);
        granted.add(abs);
        const size = (await fsp.stat(abs).catch(() => null))?.size ?? 0;
        return { name: path.basename(abs), mime: mimeFor(abs), size, path: abs };
      }),
    );
  });

  // -- markdown images (local-image.ts has the rules) ----------------------------------------
  const imageReads = createLimiter(MAX_CONCURRENT_READS);
  handle(IPC.readImage, async (_e, p: unknown, cwd?: unknown): Promise<{ mime: string; bytes: Uint8Array; path: string } | null> => {
    if (typeof p !== 'string' || p.length > 32_767 || (cwd != null && typeof cwd !== 'string')) return null;
    if (isNetworkPath(p) || (typeof cwd === 'string' && isNetworkPath(cwd))) return null;
    return imageReads(async () => {
      let knownCwds = typeof cwd === 'string' && ctx.sessionCwds ? await ctx.sessionCwds().catch(() => null) : null;
      // A session created after the list was cached: an unknown cwd is a cache miss, refreshed once.
      if (typeof cwd === 'string' && ctx.sessionCwds && knownCwds && !knowsCwd(knownCwds, cwd)) knownCwds = (await ctx.sessionCwds({ refresh: true }).catch(() => null)) ?? knownCwds;
      return readLocalImage(p, cwd, { knownCwds, attachmentStore: ctx.attachmentStore ?? null });
    });
  });

  // -- the canvas pane's live page (canvas-files.ts has the rules) ---------------------------
  handle(IPC.canvasShow, async (_e, p: unknown, cwd: unknown): Promise<{ url: string; version: number } | null> => {
    if (!ctx.canvas || !ctx.sessionCwds || typeof cwd !== 'string' || isNetworkPath(cwd)) return null;
    let known = await ctx.sessionCwds().catch(() => null);
    if (known && !knowsCwd(known, cwd)) known = (await ctx.sessionCwds({ refresh: true }).catch(() => null)) ?? known;
    return ctx.canvas.show(p, cwd, known);
  });
  handle(IPC.canvasVersion, async (_e, url: unknown): Promise<number | null> => (await ctx.canvas?.version(url)) ?? null);

  // -- clipboard (Electron 44: async W3C-style clipboard.read() → ClipboardItem[]) -------------
  handle(IPC.readClipboardImage, async (): Promise<ClipboardImage | null> => {
    try {
      for (const item of await clipboard.read()) {
        if (!item.types.includes('image/png')) continue;
        const blob = (await item.getType('image/png')) as Blob;
        const bytes = await blob.arrayBuffer();
        const { width, height } = pngSize(new Uint8Array(bytes));
        return { name: 'clipboard.png', mime: 'image/png', width, height, bytes };
      }
    } catch {
      /* empty or unreadable clipboard */
    }
    return null;
  });

  // -- notifications --------------------------------------------------------------------------
  // Keep references until clicked (or evicted): a garbage-collected Notification loses its click
  // handler, and on Windows a dismissed toast can still be clicked later in the Action Center.
  const live = new Set<Notification>();
  handle(IPC.notify, (_e, req: unknown) => {
    const r = (req ?? {}) as Partial<NotifyRequest>;
    const title = str(r.title, 1000);
    if (!title || !Notification.isSupported()) return;
    const sessionId = sessionIdOrNull(r.sessionId);
    const n = new Notification({
      title: title.slice(0, 200),
      body: (str(r.body, 10_000) ?? '').slice(0, 1000),
      silent: r.silent === true,
      icon: ctx.notificationIcon(),
    });
    const drop = () => live.delete(n);
    n.on('click', () => {
      drop();
      const win = ctx.focusWindow();
      win?.webContents.send(IPC.notificationClick, sessionId);
    });
    n.on('failed', drop);
    live.add(n);
    if (live.size > 30) live.delete(live.values().next().value!);
    n.show();
  });

  // -- links and paths ------------------------------------------------------------------------
  handle(IPC.openExternal, (_e, url: unknown): Promise<boolean> => openExternalLimited(url, 'user'));
  handle(IPC.revealPath, async (_e, p: unknown) => {
    const abs = localFsPath(p);
    if (abs) shell.showItemInFolder(abs);
  });
  handle(IPC.openPath, async (_e, p: unknown) => {
    const abs = localFsPath(p);
    if (!abs || !(await openableFile(abs))) throw new Error('codado does not open this kind of file; use Reveal instead');
    const err = await shell.openPath(abs);
    if (err) throw new Error(err);
  });

  // -- daemon ---------------------------------------------------------------------------------
  handle(SHELL_IPC.restartDaemon, (): Promise<RestartDaemonResult> => {
    const run = async (): Promise<RestartDaemonResult> => {
      try {
        return await ctx.restartDaemon();
      } catch (e) {
        return { ok: false, message: message(e) };
      }
    };
    restarting ??= run().finally(() => {
      restarting = null;
    });
    return restarting;
  });
  handle(SHELL_IPC.planDaemonRestart, async (): Promise<DaemonRestartPlan> => {
    try {
      return await ctx.planDaemonRestart();
    } catch (e) {
      return { kind: 'unavailable', running: null, reason: message(e) };
    }
  });
  handle(SHELL_IPC.restartDaemonWithHandoff, (): Promise<DaemonRestartResult> => {
    const run = async (): Promise<DaemonRestartResult> => {
      try {
        return await ctx.restartDaemonWithHandoff();
      } catch (e) {
        return { ok: false, message: message(e), plan: { kind: 'unavailable', running: null, reason: message(e) } };
      }
    };
    handingOff ??= run().finally(() => {
      handingOff = null;
    });
    return handingOff;
  });

  // -- updates (docs/UPDATES_PLAN.md): installing happens only through updateInstall ----------
  const updates = ctx.updates;
  if (updates) {
    handle(SHELL_IPC.updateGetState, () => updates.getState());
    handle(SHELL_IPC.updateCheck, () => updates.check());
    handle(SHELL_IPC.updateInstall, async (): Promise<UpdateInstallResult> => {
      try {
        return await updates.install();
      } catch (e) {
        return { ok: false, message: message(e) };
      }
    });
    on(SHELL_IPC.updateDismissNotice, () => updates.dismissNotice());
    on(SHELL_IPC.relaunchApp, () => updates.relaunch());
  }

  // -- window ---------------------------------------------------------------------------------
  /** Last caption colors per window, re-applied when the zoom (and so the header's DIP height) changes. */
  const overlays = new WeakMap<BrowserWindow, TitleBarOverlayColors>();
  const applyOverlay = (w: BrowserWindow) => {
    const c = overlays.get(w);
    if (!c || process.platform !== 'win32') return;
    try {
      w.setTitleBarOverlay({ color: c.color, symbolColor: c.symbolColor, height: Math.round(c.height * w.webContents.getZoomFactor()) });
    } catch {
      /* not an overlay window (system title bar) */
    }
  };
  on(IPC.windowMinimize, (e) => winOf(e)?.minimize());
  on(IPC.windowMaximizeToggle, (e) => {
    const w = winOf(e);
    if (!w) return;
    if (w.isMaximized()) w.unmaximize();
    else w.maximize();
  });
  on(IPC.windowClose, (e) => winOf(e)?.close());
  handle(IPC.windowIsMaximized, (e) => winOf(e)?.isMaximized() ?? false);
  on(IPC.windowSetTitleBarOverlay, (e, colors: unknown) => {
    const w = winOf(e);
    const c = (colors ?? {}) as Partial<TitleBarOverlayColors>;
    const col = color(c.color);
    const sym = color(c.symbolColor);
    if (!w || !col || !sym || typeof c.height !== 'number' || !Number.isFinite(c.height)) return;
    overlays.set(w, { color: col, symbolColor: sym, height: Math.min(120, Math.max(24, c.height)) });
    applyOverlay(w);
  });
  on(IPC.windowSetZoom, (e, factor: unknown) => {
    if (typeof factor !== 'number' || !Number.isFinite(factor)) return;
    const z = Math.min(2, Math.max(0.5, factor));
    if (Math.abs(e.sender.getZoomFactor() - z) > 1e-3) e.sender.setZoomFactor(z);
    const w = winOf(e);
    if (w) applyOverlay(w);
  });
  on(IPC.setBadge, (_e, counts: unknown) => {
    const c = (counts ?? {}) as { needsYou?: unknown; running?: unknown };
    const n = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? Math.max(0, Math.min(9999, Math.floor(v))) : 0);
    ctx.onBadge({ needsYou: n(c.needsYou), running: n(c.running) });
  });
}
