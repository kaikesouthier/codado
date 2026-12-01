/**
 * BrowserBridge: direct WebSocket + HTTP to a daemon from `?daemon=<port>&token=<token>`.
 * DEV AND TESTS ONLY (Playwright against a real daemon, the future phone view). The Electron app
 * never uses this: there the token stays in the main process.
 * Owner: data lane.
 */
import type { Bridge, BridgePickedFile, Connection } from './bridge';
import { FrameConnection, type FrameTransport, type FrameTransportHandlers } from './connection';
import { INITIAL_CONNECTION_INFO, RESTART_NOT_AVAILABLE, RESTART_PLAN_NOT_AVAILABLE, type ConnectionInfo } from './ipc-contract';
import { LocalSettingsStore } from './local-settings';
import { AttachmentMetaSchema } from './protocol/schemas';
import { PROTOCOL_VERSION, type AttachmentMeta, type HelloResult } from './protocol/types';

export interface BrowserBridgeOptions {
  port: number;
  token: string | null;
  host?: string;
}

const HELLO_ID = 0;
const BACKOFF_MS = [250, 500, 1000, 2000, 4000, 8000];

class WebSocketTransport implements FrameTransport {
  private ws: WebSocket | null = null;
  private handlers: FrameTransportHandlers | null = null;
  private info: ConnectionInfo = INITIAL_CONNECTION_INFO;
  private attempt = 0;
  private closed = false;
  private retry: ReturnType<typeof setTimeout> | undefined;

  constructor(private readonly opts: BrowserBridgeOptions) {}

  start(handlers: FrameTransportHandlers): void {
    this.handlers = handlers;
    this.open();
  }

  send(text: string): void {
    this.ws?.send(text);
  }

  close(): void {
    this.closed = true;
    clearTimeout(this.retry);
    this.ws?.close();
    this.ws = null;
  }

  private open(): void {
    const host = this.opts.host ?? '127.0.0.1';
    const url = `ws://${host}:${this.opts.port}/v1/ws${this.opts.token ? `?token=${encodeURIComponent(this.opts.token)}` : ''}`;
    let ws: WebSocket;
    try {
      ws = new WebSocket(url);
    } catch (e) {
      this.scheduleReconnect(String(e));
      return;
    }
    this.ws = ws;
    let helloDone = false;
    ws.onopen = () => {
      const hello = { type: 'hello', protocol_version: PROTOCOL_VERSION, client: 'codado-desktop-browser', ...(this.opts.token ? { token: this.opts.token } : {}) };
      ws.send(JSON.stringify({ id: HELLO_ID, cmd: hello }));
    };
    ws.onmessage = (e: MessageEvent<string>) => {
      if (!helloDone) {
        try {
          const f = JSON.parse(e.data) as { type?: string; id?: number; ok?: boolean; result?: HelloResult };
          if (f.type === 'response' && f.id === HELLO_ID && f.ok && f.result) {
            helloDone = true;
            this.attempt = 0;
            this.info = {
              attempt: 0,
              since: null,
              error: null,
              upgrading: false,
              daemon: {
                pid: f.result.pid,
                port: this.opts.port,
                version: f.result.daemon_version,
                protocol_version: f.result.protocol_version,
                started_at: 0,
                features: Array.isArray(f.result.features) ? f.result.features : [],
              },
            };
            this.handlers?.status('connected', this.info);
            return;
          }
        } catch {
          /* fall through */
        }
        return;
      }
      this.handlers?.frame(e.data);
    };
    ws.onclose = (e) => {
      if (this.ws !== ws) return;
      this.ws = null;
      if (this.closed) return;
      this.scheduleReconnect(e.reason || `socket closed (${e.code})`);
    };
    ws.onerror = () => {
      /* onclose follows */
    };
  }

  private scheduleReconnect(error: string): void {
    this.attempt += 1;
    this.info = { ...this.info, attempt: this.attempt, since: this.info.since ?? Date.now(), error };
    this.handlers?.status('reconnecting', this.info);
    const delay = BACKOFF_MS[Math.min(this.attempt - 1, BACKOFF_MS.length - 1)]!;
    this.retry = setTimeout(() => this.open(), delay);
  }
}

export function createBrowserBridge(opts: BrowserBridgeOptions): Bridge {
  const settings = new LocalSettingsStore();
  let connection: Connection | null = null;
  const base = `http://${opts.host ?? '127.0.0.1'}:${opts.port}`;
  const authHeaders = (): Record<string, string> => (opts.token ? { Authorization: `Bearer ${opts.token}` } : {});

  return {
    kind: 'browser',
    platform: 'browser',
    appVersion: 'dev',
    windowChrome: 'none',
    windowControlsWidth: 0,
    initialSettings: settings.get(),
    connect() {
      connection ??= new FrameConnection(new WebSocketTransport(opts));
      return connection;
    },
    async uploadAttachment(file, sessionId, options) {
      const q = new URLSearchParams({ name: file.name });
      if (sessionId) q.set('session_id', sessionId);
      const res = await fetch(`${base}/v1/attachments?${q}`, {
        method: 'POST',
        headers: { 'Content-Type': file.mime || 'application/octet-stream', ...authHeaders() },
        body: file.bytes,
        signal: options?.signal,
      });
      if (!res.ok) throw new Error(`upload failed: ${res.status} ${await res.text()}`);
      return AttachmentMetaSchema.parse(await res.json()) as AttachmentMeta;
    },
    uploadPath: () => Promise.reject(new Error('uploadPath is only available in the desktop app')),
    async downloadAttachment(id) {
      const res = await fetch(`${base}/v1/attachments/${encodeURIComponent(id)}`, { headers: authHeaders() });
      if (!res.ok) throw new Error(`download failed: ${res.status}`);
      return res.arrayBuffer();
    },
    pickFolder: async () => window.prompt('Folder path for the new session') || null,
    pickFiles: (options) => pickWithInput(options?.multiple ?? true),
    pathsForDroppedFiles: (files) => Array.from(files, () => ''),
    readClipboardImage: async () => null,
    readImage: async () => null,
    async notify(title, body) {
      if (typeof Notification === 'undefined') return;
      if (Notification.permission === 'default') await Notification.requestPermission();
      if (Notification.permission === 'granted') new Notification(title, { body });
    },
    onNotificationClick: () => () => {},
    async openExternal(url) {
      if (!/^https?:\/\//i.test(url)) return false;
      window.open(url, '_blank', 'noopener,noreferrer');
      return true;
    },
    revealPath: async () => {},
    openPath: async () => {},
    restartDaemon: async () => RESTART_NOT_AVAILABLE,
    planDaemonRestart: async () => RESTART_PLAN_NOT_AVAILABLE,
    restartDaemonWithHandoff: async () => ({ ok: false, message: RESTART_PLAN_NOT_AVAILABLE.reason, plan: RESTART_PLAN_NOT_AVAILABLE }),
    window: browserWindowControls(),
    getSettings: async () => settings.get(),
    setSettings: async (patch) => settings.set(patch),
    onSettingsChange: (cb) => settings.subscribe(cb),
    setBadge: () => {},
    onAppCommand: () => () => {},
  };
}

export function browserWindowControls(): Bridge['window'] {
  return {
    minimize: () => {},
    maximizeToggle: () => {},
    close: () => {},
    isMaximized: async () => false,
    onMaximizedChange: () => () => {},
    onStateChange: () => () => {},
    setTitleBarOverlay: () => {},
    setZoom: (factor) => {
      document.documentElement.style.zoom = String(factor);
    },
  };
}

/** `<input type=file>` picker for non-Electron bridges. */
export function pickWithInput(multiple: boolean): Promise<BridgePickedFile[]> {
  return new Promise((resolve) => {
    const input = document.createElement('input');
    input.type = 'file';
    input.multiple = multiple;
    input.onchange = () => {
      const files = Array.from(input.files ?? []);
      resolve(files.map((f) => ({ name: f.name, mime: f.type || 'application/octet-stream', size: f.size, path: null, file: f })));
    };
    input.oncancel = () => resolve([]);
    input.click();
  });
}
