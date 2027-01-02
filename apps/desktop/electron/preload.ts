/**
 * Preload (sandboxed, context-isolated): exposes `window.codado` (CodadoPreloadApi) and hands the
 * daemon MessagePort to the page. No Node API and no daemon credential ever reaches the page.
 * Errors from main arrive without Electron's "Error invoking remote method …" prefix.
 * Lane "shell".
 */
import { contextBridge, ipcRenderer, webUtils } from 'electron';
import { DAEMON_PORT_MESSAGE, IPC, type AppCommand, type AppSettings, type CodadoPreloadApi, type DaemonRestartPlan, type DaemonRestartResult, type PreloadBootInfo, type RestartDaemonResult, type UpdateInstallResult, type UpdateState, type WindowState } from '../src/lib/ipc-contract';
import { SHELL_IPC } from './channels';
import { toUploadPayload } from './upload-bytes';

// The page uses no WebRTC; ICE traffic is the one kind of network I/O neither the CSP nor the
// request filter covers (main also sets the WebRTC IP handling policy). Removing the constructors
// from the main world before any page script runs closes the rest, including TURN over TCP.
contextBridge.executeInMainWorld({
  func: () => {
    const w = window as unknown as Record<string, unknown>;
    for (const k of ['RTCPeerConnection', 'webkitRTCPeerConnection', 'RTCDataChannel', 'RTCSessionDescription', 'RTCIceCandidate']) {
      try {
        delete w[k];
      } catch {
        /* not configurable */
      }
    }
  },
});

// Frames of this window (the canvas's designs, and frames of theirs) get that fence and nothing else.
const inFrame = process.isMainFrame === false;

// Main answers null to a frame it does not trust (a foreign origin, the error page that replaces
// the app after a failed load): such a page gets no `window.codado` at all.
const boot = inFrame ? null : (ipcRenderer.sendSync(IPC.bootInfo) as PreloadBootInfo | null);

// main → preload: the daemon port; hand it to the page (Electron's documented pattern).
ipcRenderer.on(IPC.daemonPort, (e) => {
  if (inFrame) return;
  window.postMessage(DAEMON_PORT_MESSAGE, window.location.origin === 'null' ? '*' : window.location.origin, e.ports);
});

function on<T>(channel: string, cb: (payload: T) => void): () => void {
  const listener = (_e: Electron.IpcRendererEvent, payload: T) => cb(payload);
  ipcRenderer.on(channel, listener);
  return () => {
    ipcRenderer.removeListener(channel, listener);
  };
}

const IPC_PREFIX = /^Error invoking remote method '[^']+': (?:Error: )?/;

async function invoke<T>(channel: string, ...args: unknown[]): Promise<T> {
  try {
    return (await ipcRenderer.invoke(channel, ...args)) as T;
  } catch (e) {
    throw new Error(e instanceof Error ? e.message.replace(IPC_PREFIX, '') : String(e));
  }
}

type ShellApi = CodadoPreloadApi;

/** The upload id main tracks for `cancelUpload` (null: not cancellable). */
function uploadIdOf(options: { uploadId?: unknown } | undefined): string | null {
  const id = options?.uploadId;
  return typeof id === 'string' && id.length > 0 && id.length <= 128 ? id : null;
}

/** An ArrayBuffer holding exactly the view's bytes (no copy when the view spans its buffer). */
function toArrayBuffer(u: Uint8Array): ArrayBuffer {
  if (u.byteOffset === 0 && u.byteLength === u.buffer.byteLength && u.buffer instanceof ArrayBuffer) return u.buffer;
  return u.buffer.slice(u.byteOffset, u.byteOffset + u.byteLength) as ArrayBuffer;
}

function buildApi(boot: PreloadBootInfo): ShellApi {
  return {
    apiVersion: 1,
    platform: boot.platform,
    appVersion: boot.appVersion,
    windowChrome: boot.windowChrome,
    windowControlsWidth: boot.windowControlsWidth,
    initialSettings: boot.settings,
    userName: boot.userName ?? null,

    requestDaemonPort: () => invoke<void>(IPC.requestDaemonPort),

    // Validated here, not coerced: a wrong value must fail loudly instead of uploading an empty file.
    uploadAttachment: async (file, sessionId, options) => invoke(IPC.uploadAttachment, toUploadPayload(file), sessionId ?? null, uploadIdOf(options)),
    uploadPath: (path, sessionId, options) => invoke(IPC.uploadPath, path, sessionId ?? null, uploadIdOf(options)),
    cancelUpload: (uploadId) => {
      if (typeof uploadId === 'string' && uploadId) ipcRenderer.send(IPC.cancelUpload, uploadId);
    },
    downloadAttachment: async (id) => toArrayBuffer(await invoke<Uint8Array>(IPC.downloadAttachment, id)),

    pickFolder: (options) => invoke(IPC.pickFolder, options),
    pickFiles: (options) => invoke(IPC.pickFiles, options),
    getPathForFile: (file) => {
      let p = '';
      try {
        p = webUtils.getPathForFile(file);
      } catch {
        p = '';
      }
      // Grant this path to uploadPath (a real file the user dropped or picked).
      if (p) ipcRenderer.send(IPC.allowPath, p);
      return p;
    },
    readClipboardImage: () => invoke(IPC.readClipboardImage),
    canvasShow: (path, cwd) => invoke(IPC.canvasShow, path, cwd),
    canvasVersion: (url) => invoke(IPC.canvasVersion, url),
    readImage: async (path, cwd) => {
      const res = await invoke<{ mime: string; bytes: Uint8Array; path?: string } | null>(IPC.readImage, path, cwd);
      if (!res) return null;
      return { mime: res.mime, bytes: toArrayBuffer(res.bytes), ...(typeof res.path === 'string' ? { path: res.path } : {}) };
    },

    notify: (request) => invoke(IPC.notify, request),
    onNotificationClick: (cb) => on<string | null>(IPC.notificationClick, cb),
    openExternal: (url) => invoke(IPC.openExternal, url),
    revealPath: (path) => invoke(IPC.revealPath, path),
    openPath: (path) => invoke(IPC.openPath, path),

    restartDaemon: () => invoke<RestartDaemonResult>(SHELL_IPC.restartDaemon),
    planDaemonRestart: () => invoke<DaemonRestartPlan>(SHELL_IPC.planDaemonRestart),
    restartDaemonWithHandoff: () => invoke<DaemonRestartResult>(SHELL_IPC.restartDaemonWithHandoff),

    getUpdateState: () => invoke<UpdateState>(SHELL_IPC.updateGetState),
    checkForUpdates: () => invoke<UpdateState>(SHELL_IPC.updateCheck),
    installUpdate: () => invoke<UpdateInstallResult>(SHELL_IPC.updateInstall),
    dismissUpdateNotice: () => ipcRenderer.send(SHELL_IPC.updateDismissNotice),
    relaunchApp: () => ipcRenderer.send(SHELL_IPC.relaunchApp),
    onUpdateState: (cb) => on<UpdateState>(SHELL_IPC.updateState, cb),

    window: {
      minimize: () => ipcRenderer.send(IPC.windowMinimize),
      maximizeToggle: () => ipcRenderer.send(IPC.windowMaximizeToggle),
      close: () => ipcRenderer.send(IPC.windowClose),
      isMaximized: () => invoke(IPC.windowIsMaximized),
      onStateChange: (cb) => on<WindowState>(IPC.windowState, cb),
      setTitleBarOverlay: (colors) => ipcRenderer.send(IPC.windowSetTitleBarOverlay, colors),
      setZoom: (factor) => ipcRenderer.send(IPC.windowSetZoom, factor),
    },

    getSettings: () => invoke(IPC.getSettings),
    setSettings: (patch) => invoke(IPC.setSettings, patch),
    onSettingsChange: (cb) => on<AppSettings>(IPC.settingsChanged, cb),
    setBadge: (counts) => ipcRenderer.send(IPC.setBadge, counts),
    onAppCommand: (cb) => {
      const off = on<AppCommand>(IPC.appCommand, cb);
      // Main holds tray / jump-list / second-instance commands until someone listens.
      ipcRenderer.send(SHELL_IPC.appCommandListening);
      return off;
    },
  };
}

if (boot && typeof boot === 'object') contextBridge.exposeInMainWorld('codado', buildApi(boot));
