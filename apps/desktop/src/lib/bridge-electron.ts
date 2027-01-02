/**
 * ElectronBridge: `window.codado` (electron/preload.ts) + the daemon MessagePort.
 * Owner: data lane (contract: ./ipc-contract.ts, ./bridge.ts).
 */
import type { Bridge, BridgePickedFile, Connection } from './bridge';
import { FrameConnection, type FrameTransport, type FrameTransportHandlers } from './connection';
import {
  DAEMON_PORT_MESSAGE,
  type CodadoPreloadApi,
  type PortDownMessage,
  type PortUpMessage,
  type WindowState,
} from './ipc-contract';

class PortTransport implements FrameTransport {
  private port: MessagePort | null = null;
  private handlers: FrameTransportHandlers | null = null;

  constructor(private readonly api: CodadoPreloadApi) {}

  start(handlers: FrameTransportHandlers): void {
    this.handlers = handlers;
    window.addEventListener('message', this.onWindowMessage);
    void this.api.requestDaemonPort();
  }

  send(text: string): void {
    this.port?.postMessage({ t: 'send', data: text } satisfies PortUpMessage);
  }

  close(): void {
    window.removeEventListener('message', this.onWindowMessage);
    if (this.port) {
      this.port.postMessage({ t: 'close' } satisfies PortUpMessage);
      this.port.close();
      this.port = null;
    }
  }

  private readonly onWindowMessage = (e: MessageEvent) => {
    if (e.source !== window || e.data !== DAEMON_PORT_MESSAGE || !e.ports[0]) return;
    this.port?.close();
    const port = e.ports[0];
    this.port = port;
    port.onmessage = (m: MessageEvent<PortDownMessage>) => {
      const msg = m.data;
      if (msg.t === 'frame') this.handlers?.frame(msg.data);
      else if (msg.t === 'frames') {
        for (const text of msg.data) this.handlers?.frame(text);
      } else if (msg.t === 'status') this.handlers?.status(msg.status, msg.info);
    };
    port.start();
    // Opt in to batched delivery (main coalesces the frames of one event-loop turn).
    port.postMessage({ t: 'hello', batch: true } satisfies PortUpMessage);
  };
}

let uploadSeq = 0;

/** An AbortError, like the one `fetch` rejects with. */
export function abortError(): Error {
  return typeof DOMException === 'function' ? new DOMException('The upload was cancelled.', 'AbortError') : Object.assign(new Error('The upload was cancelled.'), { name: 'AbortError' });
}

/**
 * Runs an upload that `signal` can abort. An AbortSignal cannot cross the context bridge, so the
 * upload gets an id and an abort becomes `api.cancelUpload(id)`; main then destroys the request.
 * The promise rejects with an AbortError at once (main's own rejection follows and is dropped).
 */
function cancellable<T>(api: CodadoPreloadApi, signal: AbortSignal | undefined, run: (options: { uploadId?: string }) => Promise<T>): Promise<T> {
  if (!signal) return run({});
  if (signal.aborted) return Promise.reject(abortError());
  const uploadId = `up_${Date.now().toString(36)}_${++uploadSeq}`;
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => {
      api.cancelUpload(uploadId);
      reject(abortError());
    };
    signal.addEventListener('abort', onAbort, { once: true });
    run({ uploadId }).then(
      (v) => {
        signal.removeEventListener('abort', onAbort);
        resolve(v);
      },
      (e: unknown) => {
        signal.removeEventListener('abort', onAbort);
        reject(signal.aborted ? abortError() : e);
      },
    );
  });
}

export function createElectronBridge(api: CodadoPreloadApi): Bridge {
  let connection: Connection | null = null;
  return {
    kind: 'electron',
    platform: api.platform,
    appVersion: api.appVersion,
    windowChrome: api.windowChrome,
    windowControlsWidth: api.windowControlsWidth,
    initialSettings: api.initialSettings,
    userName: api.userName ?? null,
    connect() {
      connection ??= new FrameConnection(new PortTransport(api));
      return connection;
    },
    uploadAttachment: (file, sessionId, options) => cancellable(api, options?.signal, (o) => api.uploadAttachment(file, sessionId ?? null, o)),
    uploadPath: (path, sessionId, options) => cancellable(api, options?.signal, (o) => api.uploadPath(path, sessionId ?? null, o)),
    downloadAttachment: (id) => api.downloadAttachment(id),
    pickFolder: (options) => api.pickFolder(options),
    pickFiles: async (options) => (await api.pickFiles(options)) as BridgePickedFile[],
    pathsForDroppedFiles: (files) => Array.from(files, (f) => api.getPathForFile(f)),
    readClipboardImage: () => api.readClipboardImage(),
    readImage: (path, cwd) => api.readImage(path, cwd),
    canvasShow: (path, cwd) => api.canvasShow(path, cwd),
    canvasVersion: (url) => api.canvasVersion(url),
    notify: (title, body, sessionId) => api.notify({ title, body, sessionId: sessionId ?? null }),
    onNotificationClick: (cb) => api.onNotificationClick(cb),
    openExternal: (url) => api.openExternal(url),
    revealPath: (path) => api.revealPath(path),
    openPath: (path) => api.openPath(path),
    restartDaemon: () => api.restartDaemon(),
    planDaemonRestart: () => api.planDaemonRestart(),
    restartDaemonWithHandoff: () => api.restartDaemonWithHandoff(),
    updates:
      typeof api.getUpdateState === 'function'
        ? {
            getState: () => api.getUpdateState(),
            check: () => api.checkForUpdates(),
            install: () => api.installUpdate(),
            dismissNotice: () => api.dismissUpdateNotice(),
            relaunch: () => api.relaunchApp(),
            onState: (cb) => api.onUpdateState(cb),
          }
        : undefined,
    window: {
      minimize: () => api.window.minimize(),
      maximizeToggle: () => api.window.maximizeToggle(),
      close: () => api.window.close(),
      isMaximized: () => api.window.isMaximized(),
      onMaximizedChange: (cb) => {
        let last: boolean | null = null;
        return api.window.onStateChange((s: WindowState) => {
          if (s.maximized !== last) cb((last = s.maximized));
        });
      },
      onStateChange: (cb) => api.window.onStateChange(cb),
      setTitleBarOverlay: (colors) => api.window.setTitleBarOverlay(colors),
      setZoom: (factor) => api.window.setZoom(factor),
    },
    getSettings: () => api.getSettings(),
    setSettings: (patch) => api.setSettings(patch),
    onSettingsChange: (cb) => api.onSettingsChange(cb),
    setBadge: (counts) => api.setBadge(counts),
    onAppCommand: (cb) => api.onAppCommand(cb),
  };
}
