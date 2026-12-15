/**
 * MockBridge (`?mock=1`): the full Bridge over an in-memory MockDaemon, so UI lanes can develop,
 * test and screenshot without a daemon. Frames are JSON-serialized and parsed through the same
 * FrameConnection + zod validation path as the real transports.
 * Options (URL): scenario=main|empty|long|idle|permission|states|fresh, stream=0, speed=2,
 * theme=dark|light|system, density=compact, platform=win32|linux, restart=…, update=… (mock/updates.ts).
 * Owner: data lane.
 */
import type { Bridge, BridgePickedFile, Connection, MockUpdateMode } from '../bridge';
import { browserWindowControls, pickWithInput } from '../bridge-browser';
import { abortError, createElectronBridge } from '../bridge-electron';
import { FrameConnection, type FrameTransport, type FrameTransportHandlers } from '../connection';
import { DEFAULT_APP_SETTINGS, RESTART_NOT_AVAILABLE, type AppSettings, type ConnectionInfo, type DaemonRestartPlan, type DaemonRestartResult, type CodadoPreloadApi, type Platform } from '../ipc-contract';
import { LocalSettingsStore } from '../local-settings';
import { ProtocolError } from '../protocol/schemas';
import type { AttachmentMeta, ClientFrame } from '../protocol/types';
import { MockDaemon, type MockDaemonOptions } from './daemon';
import { mockId } from './fixtures';
import { createMockUpdates } from './updates';

export interface MockBridgeOptions extends MockDaemonOptions {
  scenario?: string;
  stream?: boolean;
  speed?: number;
  theme?: AppSettings['theme'];
  density?: AppSettings['density'];
  platform?: Platform;
  /**
   * Settings' "Restart daemon" (`?restart=`): `same` (default) restarts on the running build,
   * `newer` has a newer codado "installed" (0.4.3-mock) that the restart switches to, `unavailable`
   * finds no codado to restart with, `fail` says why the new daemon did not take over.
   */
  restart?: 'same' | 'newer' | 'unavailable' | 'fail';
  /** The updater (`?update=`, src/lib/mock/updates.ts); default `none`. */
  update?: MockUpdateMode;
  /** Persist app settings in localStorage (default false: every load starts clean). */
  persistSettings?: boolean;
  /**
   * Inside Electron (`npm run dev` mock mode): native features (window controls, dialogs,
   * notifications, settings) come from the real preload; only the daemon is mocked.
   */
  native?: CodadoPreloadApi;
}

class MockTransport implements FrameTransport {
  private handlers: FrameTransportHandlers | null = null;
  private off: (() => void) | null = null;
  private closed = false;

  constructor(private readonly daemon: MockDaemon) {}

  start(handlers: FrameTransportHandlers): void {
    this.handlers = handlers;
    this.off = this.daemon.onEvent((event) => this.deliver(JSON.stringify({ type: 'event', event })));
    setTimeout(() => {
      if (this.closed) return;
      handlers.status('connected', this.connected());
      setTimeout(() => this.daemon.emitInitialActivity(), 50);
    }, 0);
  }

  private connected(): ConnectionInfo {
    const d = this.daemon;
    return {
      attempt: 0,
      since: null,
      error: null,
      upgrading: false,
      daemon: {
        pid: d.pid,
        port: 0,
        version: d.version,
        protocol_version: 1,
        started_at: d.startedAt,
        features: d.features,
        build: d.build,
        app_container: d.appContainer,
      },
    };
  }

  /** A live hand-off as the app sees it: the connection drops ("daemon stopping") and comes back. */
  bounce(): Promise<void> {
    const h = this.handlers;
    if (!h || this.closed) return Promise.resolve();
    h.status('reconnecting', { attempt: 1, since: Date.now(), error: 'daemon stopping', upgrading: true, daemon: null });
    return new Promise((resolve) =>
      setTimeout(() => {
        if (!this.closed) h.status('connected', this.connected());
        resolve();
      }, 900),
    );
  }

  send(text: string): void {
    const frame = JSON.parse(text) as ClientFrame;
    this.daemon
      .handle(frame.cmd)
      .then((result) => this.deliver(JSON.stringify({ type: 'response', id: frame.id, ok: true, result })))
      .catch((e: unknown) => {
        const error = e instanceof ProtocolError ? e.info : { code: 'internal', message: String(e) };
        this.deliver(JSON.stringify({ type: 'response', id: frame.id, ok: false, result: null, error }));
      });
  }

  close(): void {
    this.closed = true;
    this.off?.();
  }

  private deliver(text: string): void {
    if (!this.closed) this.handlers?.frame(text);
  }
}

export interface MockBridge extends Bridge {
  readonly daemon: MockDaemon;
  /** Stop timers (tests). */
  dispose(): void;
}

export function createMockBridge(opts: MockBridgeOptions = {}): MockBridge {
  const daemon = new MockDaemon(opts);
  const settings = new LocalSettingsStore(opts.persistSettings ?? false);
  settings.set({
    theme: opts.theme ?? DEFAULT_APP_SETTINGS.theme,
    density: opts.density ?? DEFAULT_APP_SETTINGS.density,
    lastSessionId: daemon.world.activeSessionId,
  });
  let connection: Connection | null = null;
  const platform: Platform = opts.platform ?? 'win32';

  const uploadBytes = async (name: string, mime: string, bytes: ArrayBuffer, sessionId?: string | null, signal?: AbortSignal): Promise<AttachmentMeta> => {
    if (signal?.aborted) throw abortError();
    const id = mockId('att');
    const isImage = mime.startsWith('image/');
    const dims = isImage ? await imageSize(bytes, mime) : null;
    // Like the daemon: a cancelled transfer leaves nothing behind.
    if (signal?.aborted) throw abortError();
    const meta: AttachmentMeta = {
      id,
      name,
      mime,
      size: bytes.byteLength,
      sha256: id.padEnd(64, '0').slice(0, 64),
      kind: dims ? { type: 'image', ...dims } : mime.startsWith('text/') || mime === 'application/json' ? { type: 'text' } : { type: 'binary' },
      source_path: null,
    };
    void sessionId;
    const copy = new Uint8Array(bytes.slice(0));
    daemon.world.attachments.set(id, { meta, bytes: () => copy });
    return meta;
  };

  let transport: MockTransport | null = null;
  const connect = () => (connection ??= new FrameConnection((transport = new MockTransport(daemon))));

  // Settings' "Restart daemon", played out against the mock daemon (`?restart=`).
  const restartMode = opts.restart ?? 'same';
  let newerInstalled = restartMode === 'newer';
  const NEWER = { version: '0.4.3-mock', build: { commit: '9c41d7e0aa11', commit_time: 1_796_169_600, dirty: false } };
  const running = () => ({ version: daemon.version, build: daemon.build, pid: daemon.pid });
  const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const planDaemonRestart = async (): Promise<DaemonRestartPlan> => {
    await pause(200);
    if (restartMode === 'unavailable') return { kind: 'unavailable', running: running(), reason: 'The codado program was not found (reinstall the app, or set CODADO_BIN).' };
    if (newerInstalled) return { kind: 'newer', running: running(), target: { ...NEWER, path: String.raw`C:\Users\alice\AppData\Local\Programs\codado-desktop\resources\bin\codado.exe`, source: 'resources' } };
    return { kind: 'same', running: running(), target: { version: daemon.version, build: daemon.build, path: String.raw`C:\Users\alice\AppData\Local\codado\bin\codado-1d4c00-187a2b3c4d5e6f70.exe`, source: 'daemon' } };
  };
  const restartDaemonWithHandoff = async (): Promise<DaemonRestartResult> => {
    const plan = await planDaemonRestart();
    if (plan.kind === 'unavailable') return { ok: false, message: plan.reason, plan };
    await pause(600);
    if (restartMode === 'fail') return { ok: false, message: `the daemon (pid ${daemon.pid + 1}) was not ready after 90s; see the logs in ${String.raw`C:\Users\alice\AppData\Local\codado\logs`}`, plan };
    const from = `pid ${daemon.pid} (v${daemon.version})`;
    daemon.pid += 1;
    daemon.startedAt = Date.now();
    if (plan.kind === 'newer') {
      daemon.version = plan.target.version;
      daemon.build = NEWER.build;
      newerInstalled = false;
    }
    await transport?.bounce();
    return { ok: true, message: `daemon upgraded: ${from} → pid ${daemon.pid} (v${daemon.version}), port 0`, plan };
  };
  const dispose = () => {
    daemon.stop();
    connection?.close();
  };

  // Tests run the mock without latency: its updater then plays out at once too.
  const updateStep = opts.latencyMs === 0 ? 0 : undefined;

  if (opts.native) {
    const host = createElectronBridge(opts.native);
    return {
      ...host,
      // The page talks to the mock: never install a real update behind the host.
      updates: createMockUpdates({ mode: opts.update, current: host.appVersion, step: updateStep }),
      kind: 'mock',
      daemon,
      initialSettings: { ...host.initialSettings, lastSessionId: daemon.world.activeSessionId },
      connect,
      // The page talks to the mock: never stop the real daemon behind the host.
      restartDaemon: async () => RESTART_NOT_AVAILABLE,
      planDaemonRestart,
      restartDaemonWithHandoff,
      uploadAttachment: (file, sessionId, o) => uploadBytes(file.name, file.mime, file.bytes, sessionId, o?.signal),
      uploadPath: async (path, _sid, o) => uploadBytes(path.split(/[\\/]/).pop() ?? 'file', 'application/octet-stream', new ArrayBuffer(0), null, o?.signal),
      downloadAttachment: async (id) => {
        const a = daemon.world.attachments.get(id);
        if (!a) throw new Error(`attachment not found: ${id}`);
        const b = a.bytes();
        return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;
      },
      dispose,
    };
  }

  return {
    kind: 'mock',
    daemon,
    platform,
    appVersion: '0.1.0-mock',
    windowChrome: 'custom',
    windowControlsWidth: 138,
    initialSettings: settings.get(),
    connect,
    uploadAttachment: (file, sessionId, o) => uploadBytes(file.name, file.mime, file.bytes, sessionId, o?.signal),
    uploadPath: async (path, _sid, o) => uploadBytes(path.split(/[\\/]/).pop() ?? 'file', 'application/octet-stream', new ArrayBuffer(0), null, o?.signal),
    async downloadAttachment(id) {
      const a = daemon.world.attachments.get(id);
      if (!a) throw new Error(`attachment not found: ${id}`);
      const b = a.bytes();
      return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;
    },
    pickFolder: async () => 'C:\\Users\\alice\\Documents\\codado',
    pickFiles: (o): Promise<BridgePickedFile[]> => pickWithInput(o?.multiple ?? true),
    pathsForDroppedFiles: (files) => Array.from(files, () => ''),
    readClipboardImage: async () => null,
    readImage: async () => null,
    notify: async (title, body) => console.info(`[mock notify] ${title}: ${body}`),
    onNotificationClick: () => () => {},
    openExternal: async (url) => {
      console.info(`[mock openExternal] ${url}`);
      return /^https?:/i.test(url);
    },
    revealPath: async (p) => console.info(`[mock revealPath] ${p}`),
    openPath: async (p) => console.info(`[mock openPath] ${p}`),
    restartDaemon: async () => RESTART_NOT_AVAILABLE,
    planDaemonRestart,
    restartDaemonWithHandoff,
    updates: createMockUpdates({ mode: opts.update, current: '0.1.0-mock', step: updateStep }),
    window: browserWindowControls(),
    getSettings: async () => settings.get(),
    setSettings: async (patch) => settings.set(patch),
    onSettingsChange: (cb) => settings.subscribe(cb),
    setBadge: () => {},
    onAppCommand: () => () => {},
    dispose,
  };
}

async function imageSize(bytes: ArrayBuffer, mime: string): Promise<{ width: number; height: number } | null> {
  try {
    if (typeof createImageBitmap !== 'function') return { width: 0, height: 0 };
    const bmp = await createImageBitmap(new Blob([bytes], { type: mime }));
    const size = { width: bmp.width, height: bmp.height };
    bmp.close();
    return size;
  } catch {
    return { width: 0, height: 0 };
  }
}
