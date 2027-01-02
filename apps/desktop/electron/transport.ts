/**
 * The daemon connection, owned by the main process (the renderer never sees the token).
 *
 * - One WebSocket (`ws`, no Origin header) to `ws://127.0.0.1:<port>/v1/ws`, the token in the
 *   upgrade's `Authorization: Bearer` header (never in a URL), `hello` checked against daemon.json's
 *   pid — the same handshake as crates/codado-client.
 * - Request/response correlation: every request on the socket gets a wire id from main. The
 *   renderer's ids are mapped back on the way out; main's own requests (hello, re-subscribe,
 *   shutdown) are answered here and never reach the renderer.
 * - Reconnect with backoff (100 ms → 2 s; it restarts at 100 ms only after a connection that stayed up
 *   for `stableConnectionMs`, so a daemon that keeps dropping the socket is retried ever more slowly),
 *   re-reading daemon.json and re-proving the daemon's
 *   identity on every attempt; the subscriptions the renderer made are restored before the
 *   connection is announced, then `{ t: 'status', status: 'connected' }` is the Reconnected signal
 *   (src/lib/client.ts re-fetches snapshots on every transition to connected). Events that arrive
 *   during the handshake are held and delivered after that status, like codado-client's event gate.
 * - Crash recovery: when no daemon answers for a while after a disconnect, it is started again
 *   (rate-limited).
 * - The renderer side is a MessagePort (src/lib/ipc-contract.ts PortDownMessage/PortUpMessage);
 *   events pass through untouched (never parsed here) and are batched per event-loop turn once the
 *   renderer opts in (framing.ts).
 *
 * No Electron runtime imports: vitest drives it against a fake daemon. Lane "shell".
 */
import WebSocket from 'ws';
import { INITIAL_CONNECTION_INFO, type ConnectionInfo, type ConnectionStatus, type PortDownMessage } from '../src/lib/ipc-contract';
import { PROTOCOL_VERSION, type DaemonInfo, type DaemonPublicInfo, type ErrorInfo, type HelloResult, type ScreenPoint, type ShutdownMode } from '../src/lib/protocol/types';
import { asBuildInfo } from './build-info';
import { Backoff, sleep } from './backoff';
import { errorResponseFrame, FrameBatcher, isEventFrame, parseOutgoing, rewriteOutgoingId, rewriteResponseId, sniffResponse, type PortDown, type Scheduler } from './framing';

/** The subset of Electron's MessagePortMain the link uses (tests pass a fake). */
export interface LinkPort {
  postMessage(message: unknown): void;
  on(event: 'message', listener: (e: { data: unknown }) => void): unknown;
  on(event: 'close', listener: () => void): unknown;
  start(): void;
  close(): void;
}

export interface DaemonLinkOptions {
  /** A verified daemon, starting one when nothing answers. Calls `onSpawn` if it starts one. */
  ensure: (onSpawn: () => void) => Promise<DaemonInfo>;
  /** A verified daemon via discovery only (reconnect attempts). */
  discover: () => Promise<DaemonInfo>;
  clientName?: string;
  /** One connect + hello + re-subscribe attempt never takes longer (codado-client: 5 s). */
  attemptTimeoutMs?: number;
  /** After a disconnect, start the daemon again once nothing answered for this long (0: never). */
  respawnAfterMs?: number;
  /** At most one start per this interval. */
  respawnIntervalMs?: number;
  /**
   * A connection that stayed up this long counts as healthy: only then does the next drop restart
   * the reconnect backoff at 100 ms. A daemon that accepts the handshake and then drops the socket
   * (a crash loop, a flapping hand-off) is retried at a growing delay instead of ~8 times a second.
   */
  stableConnectionMs?: number;
  /** Largest daemon frame accepted (bytes). A bigger one closes the socket (1009) and reconnects. */
  maxPayloadBytes?: number;
  /** Ping interval; a missing pong for `heartbeatTimeoutMs` drops the socket. 0 disables. */
  heartbeatMs?: number;
  heartbeatTimeoutMs?: number;
  schedule?: Scheduler;
  log?: (message: string) => void;
  /** Called after every successful handshake with what the daemon reported (main's upgrade check). */
  onConnected?: (daemon: DaemonPublicInfo) => void;
  /**
   * This client's `browser_client` claim (does the app show browser pages in a pane, and a point
   * on its monitor), read at every handshake: the claim lasts for the connection, so it is sent
   * after every hello, before the connection is announced (a renderer's `browser_view` comes
   * after it). Null: send none. An older daemon's refusal is ignored.
   */
  browserClient?: () => BrowserClientClaim | null;
}

/** The `browser_client` command's fields. */
export interface BrowserClientClaim {
  dock: boolean;
  home?: ScreenPoint | null;
}

interface OwnResponse {
  ok: boolean;
  result: unknown;
  error: ErrorInfo | null;
}

type Route =
  | { kind: 'renderer'; gen: number; rid: number; type: string | null; sessionId: string | null }
  | { kind: 'own'; resolve: (r: OwnResponse) => void };

interface Socket {
  ws: WebSocket;
  info: DaemonInfo;
  /** False during the handshake: events are held until the connection is announced. */
  gateOpen: boolean;
  held: string[];
  /** The `browser_client` claim last sent on this socket (JSON), so an unchanged one is not sent again. */
  browserClaim: string | null;
  /** The renderer asked this connection for a `browser_view` (frames flow until it stops it). */
  rendererView?: boolean;
  /** The renderer attached terminals on this connection (their output flows until it detaches). */
  rendererTerminals?: boolean;
}

const MAX_ROUTES = 20_000;

/**
 * Default frame cap: well below V8's maximum string length (~512 MiB), so decoding an accepted
 * frame can never throw; ws itself closes the socket with 1009 for anything larger.
 */
const DEFAULT_MAX_PAYLOAD = 256 << 20;

/** After `terminate()`, how long to wait for the socket's `close` event before giving up on it. */
const TERMINATE_GRACE_MS = 2_000;

/** `sessionCwds()` answers from its cache this long (a transcript with 20 images asks once). */
const SESSION_CWDS_TTL_MS = 5_000;
/** `sessionCwds({ refresh: true })` (a cwd missing from the cached list) still answers from a list this fresh. */
export const SESSION_CWDS_REFRESH_MS = 1_000;

function describe(e: unknown): string {
  if (e instanceof Error) return e.message;
  return String(e);
}

/** One logical daemon connection for the app's lifetime; renderer ports come and go. */
export class DaemonLink {
  private status: ConnectionStatus = 'connecting';
  private info: ConnectionInfo = INITIAL_CONNECTION_INFO;
  private sock: Socket | null = null;
  private readonly routes = new Map<number, Route>();
  private nextWireId = 1;
  /** Sessions the renderer subscribed to on this connection, in order (restored after reconnects). */
  private readonly subscriptions = new Set<string>();
  private port: LinkPort | null = null;
  private portGen = 0;
  private batcher: FrameBatcher | null = null;
  private started = false;
  private stopped = false;
  private wake = new AbortController();
  private readonly backoff = new Backoff();
  private readonly waiters = new Set<{ resolve: (i: DaemonInfo) => void; reject: (e: Error) => void }>();
  private lastSpawn = 0;
  /** `retryNow` asked for an immediate attempt while one was running (not while sleeping). */
  private wakeRequested = false;
  /** `retryNow({ allowSpawn })` asked the next attempt to start the daemon if nothing answers. */
  private forceSpawn = false;
  /** `sessionCwds()` cache, per socket. */
  private cwdCache: { sock: Socket; at: number; cwds: readonly string[]; inflight: Promise<readonly string[] | null> | null } | null = null;
  private readonly o: Required<Omit<DaemonLinkOptions, 'ensure' | 'discover' | 'log' | 'onConnected' | 'browserClient'>> &
    Pick<DaemonLinkOptions, 'ensure' | 'discover' | 'log' | 'onConnected' | 'browserClient'>;

  constructor(options: DaemonLinkOptions) {
    this.o = {
      clientName: 'codado-desktop',
      attemptTimeoutMs: 5_000,
      respawnAfterMs: 5_000,
      respawnIntervalMs: 30_000,
      stableConnectionMs: 10_000,
      maxPayloadBytes: DEFAULT_MAX_PAYLOAD,
      heartbeatMs: 20_000,
      heartbeatTimeoutMs: 15_000,
      schedule: (fn) => setImmediate(fn),
      ...options,
    };
  }

  // -------------------------------------------------------------------------------------------
  // Public surface

  /** The daemon (with its token, for HTTP from main) while connected. */
  get current(): DaemonInfo | null {
    return this.status === 'connected' && this.sock ? this.sock.info : null;
  }

  get connectionStatus(): ConnectionStatus {
    return this.status;
  }

  get connectionInfo(): ConnectionInfo {
    return this.info;
  }

  /** Sessions that will be re-subscribed after a reconnect (tests, diagnostics). */
  get trackedSubscriptions(): string[] {
    return [...this.subscriptions];
  }

  /**
   * The `browser_client` claim changed (the app moved to another monitor, the user changed where
   * the browser shows): send it now when connected and different from what this connection last
   * sent. Not connected: the next handshake sends the then-current claim anyway.
   */
  updateBrowserClient(): void {
    const sock = this.sock;
    if (!sock || !sock.gateOpen || sock.ws.readyState !== WebSocket.OPEN) return;
    const claim = this.readBrowserClaim();
    if (!claim) return;
    const text = JSON.stringify(claim);
    if (text === sock.browserClaim) return;
    sock.browserClaim = text;
    void this.ownRequest(sock, { type: 'browser_client', ...claim }, 5_000).then((r) => {
      if (r.ok) return;
      if (sock.browserClaim === text) sock.browserClaim = null; // try again next time
      if (r.error?.code !== 'disconnected') this.o.log?.(`browser_client: ${r.error?.message ?? 'refused'}`);
    });
  }

  private readBrowserClaim(): BrowserClientClaim | null {
    try {
      return this.o.browserClient?.() ?? null;
    } catch (e) {
      this.o.log?.(`browser_client: ${describe(e)}`);
      return null;
    }
  }

  /** Start connecting (idempotent). Called at app start so the socket is up before the window. */
  start(): void {
    if (this.started || this.stopped) return;
    this.started = true;
    void this.run();
  }

  /**
   * Attach (or replace) the renderer's port. A new port means a new renderer (reload, crash
   * recovery): the previous one's subscriptions are dropped and responses to its requests are
   * discarded; the new renderer gets the current status at once.
   */
  attach(port: LinkPort): void {
    const previous = this.port;
    this.portGen += 1;
    const gen = this.portGen;
    this.batcher?.dispose();
    if (previous) {
      try {
        previous.close();
      } catch {
        /* already closed */
      }
    }
    this.port = port;
    const batcher = new FrameBatcher((msg: PortDown) => {
      try {
        port.postMessage(msg);
      } catch {
        /* port closed */
      }
    }, this.o.schedule);
    this.batcher = batcher;
    port.on('message', (e) => {
      if (gen === this.portGen) this.onPortMessage(e.data);
    });
    port.on('close', () => {
      if (gen !== this.portGen) return;
      this.port = null;
      this.batcher?.dispose();
      this.batcher = null;
    });
    port.start();
    if (previous || this.subscriptions.size > 0) this.dropSubscriptions();
    if (previous) {
      this.dropBrowserView();
      this.dropTerminals();
    }
    batcher.control({ t: 'status', status: this.status, info: this.info });
    this.start();
  }

  /** Resolves with the daemon once connected (HTTP attachments wait through a reconnect). */
  whenConnected(timeoutMs = 10_000): Promise<DaemonInfo> {
    const cur = this.current;
    if (cur) return Promise.resolve(cur);
    if (this.stopped) return Promise.reject(new Error('the app is shutting down'));
    return new Promise((resolve, reject) => {
      const w = {
        resolve: (i: DaemonInfo) => {
          clearTimeout(timer);
          this.waiters.delete(w);
          resolve(i);
        },
        reject: (e: Error) => {
          clearTimeout(timer);
          this.waiters.delete(w);
          reject(e);
        },
      };
      const timer = setTimeout(() => w.reject(new Error('not connected to the daemon')), timeoutMs);
      this.waiters.add(w);
    });
  }

  /**
   * Retry at once (power resume, the user asked to restart). Cuts a backoff wait short; when an
   * attempt is running instead, the request is remembered so the loop skips the wait that would
   * follow its failure. `allowSpawn` also lets that attempt start the daemon right away, whatever
   * the respawn rate limit says.
   */
  retryNow(options: { allowSpawn?: boolean } = {}): void {
    if (this.stopped) return;
    if (options.allowSpawn) {
      this.lastSpawn = 0;
      this.forceSpawn = true;
    }
    this.backoff.reset();
    if (this.status !== 'connected') this.wakeRequested = true;
    this.wake.abort();
  }

  /**
   * The working directories of the daemon's sessions (main's own `list_sessions`, never seen by the
   * renderer), cached for a few seconds; null while not connected or when the daemon does not
   * answer. `readImage` uses it to check the cwd a page claims. `refresh`: the cached list lacks
   * the cwd being asked about (a session created since): ask the daemon again unless the list is
   * under `SESSION_CWDS_REFRESH_MS` old (a page naming unknown folders cannot make main poll).
   */
  async sessionCwds(timeoutMs = 3_000, options: { refresh?: boolean } = {}): Promise<readonly string[] | null> {
    const sock = this.sock;
    if (!sock || !sock.gateOpen || this.status !== 'connected') return null;
    const cached = this.cwdCache;
    if (cached?.sock === sock && cached.inflight) return cached.inflight;
    if (cached && cached.sock === sock && Date.now() - cached.at < (options.refresh ? SESSION_CWDS_REFRESH_MS : SESSION_CWDS_TTL_MS)) return cached.cwds;
    const inflight = this.ownRequest(sock, { type: 'list_sessions' }, timeoutMs).then((r) => {
      if (!r.ok || !Array.isArray(r.result)) {
        if (this.cwdCache?.inflight === inflight) this.cwdCache = null;
        return null;
      }
      const cwds = [...new Set((r.result as Array<{ cwd?: unknown }>).flatMap((s) => (typeof s?.cwd === 'string' && s.cwd ? [s.cwd] : [])))];
      this.cwdCache = { sock, at: Date.now(), cwds, inflight: null };
      return cwds;
    });
    this.cwdCache = { sock, at: 0, cwds: [], inflight };
    return inflight;
  }

  /** Ask the daemon to shut down (tray › Quit › "Stop the daemon too"). Resolves true if it accepted. */
  async shutdownDaemon(mode: ShutdownMode = 'graceful', timeoutMs = 3_000): Promise<boolean> {
    const sock = this.sock;
    if (!sock || !sock.gateOpen || this.status !== 'connected') return false;
    const r = await this.ownRequest(sock, { type: 'shutdown', mode }, timeoutMs);
    return r.ok || r.error?.code === 'disconnected';
  }

  /** Close everything for good (app quit). */
  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.wake.abort();
    const sock = this.sock;
    this.sock = null;
    if (sock) {
      try {
        sock.ws.close(1000, 'app quitting');
      } catch {
        /* closed */
      }
      setTimeout(() => sock.ws.terminate(), 500).unref?.();
    }
    this.failOwnRoutes('the app is shutting down');
    this.routes.clear();
    for (const w of [...this.waiters]) w.reject(new Error('the app is shutting down'));
    this.setStatus('disconnected', { since: Date.now() });
    this.batcher?.dispose();
    try {
      this.port?.close();
    } catch {
      /* closed */
    }
    this.port = null;
  }

  // -------------------------------------------------------------------------------------------
  // Connection loop

  private async run(): Promise<void> {
    let everConnected = false;
    let failingSince: number | null = null;
    while (!this.stopped) {
      try {
        const now = Date.now();
        // A user-requested restart (`retryNow({ allowSpawn })`) starts the daemon at once if
        // nothing answers; otherwise starting is rate limited and waits for a long failure.
        const force = this.forceSpawn;
        this.forceSpawn = false;
        const mayStart = force || now - this.lastSpawn >= this.o.respawnIntervalMs;
        const longFailure = force || (failingSince !== null && this.o.respawnAfterMs > 0 && now - failingSince >= this.o.respawnAfterMs);
        const info =
          mayStart && (!everConnected || longFailure)
            ? await this.o.ensure(() => {
                this.lastSpawn = Date.now();
                this.o.log?.('starting the daemon');
              })
            : await this.o.discover();
        if (this.stopped) break;
        // `closed` rides in an object: a bare promise would be adopted by the await, which would then
        // only return when the socket closes (and the uptime below would always read zero).
        const { closed } = await this.connect(info);
        const upSince = Date.now();
        // The first connection of the app's life starts the backoff afresh; later ones only after
        // they proved stable (below), so a daemon that drops every socket right after the
        // handshake is not retried at the fastest rate forever.
        if (!everConnected) this.backoff.reset();
        everConnected = true;
        failingSince = null;
        this.forceSpawn = false;
        const { code, reason } = await closed;
        if (this.stopped) break;
        if (Date.now() - upSince >= this.o.stableConnectionMs) this.backoff.reset();
        failingSince = Date.now();
        this.onLost(code, reason);
      } catch (e) {
        if (this.stopped) break;
        failingSince ??= Date.now();
        this.onAttemptFailed(describe(e), everConnected);
      }
      if (this.stopped) break;
      if (this.wakeRequested) {
        // `retryNow` arrived while the attempt ran: its abort hit the previous (spent) controller.
        this.wakeRequested = false;
        continue;
      }
      this.wake = new AbortController();
      await sleep(this.backoff.next(), this.wake.signal);
      this.wakeRequested = false;
    }
  }

  /**
   * Open a socket, say hello, restore subscriptions, announce. Resolves (after the announcement)
   * with an object holding a promise of the socket's close; rejects when the attempt fails.
   */
  private connect(info: DaemonInfo): Promise<{ closed: Promise<{ code: number; reason: string }> }> {
    const port = info.port;
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${port}/v1/ws`, {
        headers: { Authorization: `Bearer ${info.token}` },
        perMessageDeflate: false,
        maxPayload: this.o.maxPayloadBytes,
        handshakeTimeout: this.o.attemptTimeoutMs,
        followRedirects: false,
        skipUTF8Validation: true,
      });
      const sock: Socket = { ws, info, gateOpen: false, held: [], browserClaim: null };
      this.sock = sock;
      let settled = false;
      let resolveClosed!: (v: { code: number; reason: string }) => void;
      const closed = new Promise<{ code: number; reason: string }>((r) => (resolveClosed = r));
      let heartbeat: ReturnType<typeof setInterval> | undefined;
      let pongTimer: ReturnType<typeof setTimeout> | undefined;
      let closeGuard: ReturnType<typeof setTimeout> | undefined;

      /**
       * `terminate()`, and stop trusting the socket if ws never reports its `close` (a receiver
       * wedged by an exception): the connection is then declared lost so the status can never stay
       * "connected" on a dead socket.
       */
      const drop = () => {
        try {
          ws.terminate();
        } catch {
          /* closed */
        }
        if (closeGuard) return;
        closeGuard = setTimeout(() => {
          clearInterval(heartbeat);
          clearTimeout(pongTimer);
          if (this.sock === sock) this.sock = null;
          resolveClosed({ code: 1006, reason: 'connection lost' });
        }, TERMINATE_GRACE_MS);
        closeGuard.unref?.();
      };

      const fail = (message: string) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (this.sock === sock) this.sock = null;
        this.failOwnRoutes(message);
        drop();
        reject(new Error(message));
      };
      const timer = setTimeout(() => fail(`timed out connecting to the daemon at 127.0.0.1:${port}`), this.o.attemptTimeoutMs);

      ws.on('unexpected-response', (_req, res) => {
        fail(res.statusCode === 401 ? `the daemon at 127.0.0.1:${port} rejected the token (stale daemon.json?)` : `the daemon at 127.0.0.1:${port} refused the connection (HTTP ${res.statusCode})`);
      });
      ws.on('error', (e: NodeJS.ErrnoException) => {
        if (settled) {
          // After the handshake (or a failed attempt): ws closes the socket itself; make sure of it.
          this.o.log?.(`daemon at 127.0.0.1:${port}: ${e.code ?? e.message}`);
          drop();
          return;
        }
        fail(`daemon at 127.0.0.1:${port}: ${e.code ?? e.message}`);
      });
      const alive = () => {
        if (pongTimer === undefined) return;
        clearTimeout(pongTimer);
        pongTimer = undefined;
      };
      ws.on('message', (data: WebSocket.RawData, isBinary: boolean) => {
        // Nothing may escape this listener: an exception inside ws's receiver leaves it wedged and,
        // in the main process, raises an uncaught exception. A frame that cannot be processed costs
        // the connection (and a reconnect + resync), never the app.
        try {
          alive(); // any frame proves the daemon is there
          if (isBinary) return;
          const text = Buffer.isBuffer(data) ? data.toString('utf8') : Array.isArray(data) ? Buffer.concat(data).toString('utf8') : Buffer.from(data).toString('utf8');
          this.onFrame(sock, text);
        } catch (e) {
          this.o.log?.(`dropping the daemon connection: a frame could not be processed (${describe(e)})`);
          drop();
        }
      });
      ws.on('pong', alive);
      ws.on('close', (code: number, reasonBuf: Buffer) => {
        clearInterval(heartbeat);
        clearTimeout(pongTimer);
        clearTimeout(closeGuard);
        const reason = reasonBuf.toString('utf8') || (code === 1006 ? 'connection lost' : `socket closed (${code})`);
        if (!settled) {
          fail(`daemon at 127.0.0.1:${port} closed the connection during the handshake (${reason})`);
          return;
        }
        if (this.sock === sock) this.sock = null;
        resolveClosed({ code, reason });
      });
      ws.on('open', () => {
        void (async () => {
          const deadline = Date.now() + this.o.attemptTimeoutMs;
          const left = () => Math.max(100, deadline - Date.now());
          const hello = await this.ownRequest(sock, { type: 'hello', protocol_version: PROTOCOL_VERSION, client: this.o.clientName }, left());
          if (!hello.ok) throw new Error(hello.error?.code === 'disconnected' ? `daemon at 127.0.0.1:${port} closed the connection during the handshake (stale token?)` : `the daemon refused hello: ${hello.error?.message ?? 'unknown error'}`);
          const h = (hello.result ?? {}) as Partial<HelloResult>;
          if (info.pid && typeof h.pid === 'number' && h.pid !== info.pid) {
            throw new Error(`the daemon at 127.0.0.1:${port} reports pid ${h.pid}, but daemon.json names pid ${info.pid} (stale daemon.json?)`);
          }
          if (typeof h.protocol_version === 'number' && h.protocol_version !== PROTOCOL_VERSION) {
            this.o.log?.(`daemon speaks protocol ${h.protocol_version}, the app ${PROTOCOL_VERSION}; some features may not work`);
          }
          // Pipelined (the daemon answers in order); one round trip however many there are. The
          // browser claim goes first: it lasts for the connection, and the renderer's `browser_view`
          // (sent once the connection is announced) must find it.
          const claim = this.readBrowserClaim();
          const claimed = claim ? this.ownRequest(sock, { type: 'browser_client', ...claim }, left()) : null;
          const sids = [...this.subscriptions];
          const results = await Promise.all(sids.map((sid) => this.ownRequest(sock, { type: 'subscribe', session_id: sid }, left())));
          if (claim && claimed) {
            const r = await claimed;
            if (r.ok) sock.browserClaim = JSON.stringify(claim);
            else if (r.error?.code === 'disconnected' || r.error?.code === 'timeout') throw new Error(r.error.message);
            else this.o.log?.(`browser_client: ${r.error?.message ?? 'refused'}`); // an older daemon
          }
          results.forEach((r, i) => {
            if (r.ok) return;
            if (r.error?.code === 'disconnected' || r.error?.code === 'timeout') throw new Error(r.error.message);
            this.subscriptions.delete(sids[i]!); // the daemon refused it (session deleted meanwhile)
          });
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          this.publish(sock, h);
          if (this.o.heartbeatMs > 0) {
            heartbeat = setInterval(() => {
              if (ws.readyState !== WebSocket.OPEN) return;
              // Arm once per outstanding ping: a later ping must not push the deadline back.
              pongTimer ??= setTimeout(drop, this.o.heartbeatTimeoutMs);
              ws.ping();
            }, this.o.heartbeatMs);
          }
          resolve({ closed });
        })().catch((e: unknown) => fail(describe(e)));
      });
    });
  }

  private publish(sock: Socket, hello: Partial<HelloResult>): void {
    sock.gateOpen = true;
    const { token: _token, ...pub } = sock.info;
    const daemon: DaemonPublicInfo = {
      ...pub,
      version: hello.daemon_version || pub.version,
      protocol_version: typeof hello.protocol_version === 'number' ? hello.protocol_version : pub.protocol_version,
      pid: typeof hello.pid === 'number' ? hello.pid : pub.pid,
      features: Array.isArray(hello.features) ? hello.features.filter((f): f is string => typeof f === 'string') : [],
      build: asBuildInfo(hello.build),
      exe: typeof hello.exe === 'string' && hello.exe ? hello.exe : null,
      app_container: typeof hello.app_container === 'string' && hello.app_container ? hello.app_container : null,
    };
    this.setStatus('connected', { attempt: 0, since: null, error: null, upgrading: false, daemon });
    this.o.onConnected?.(daemon);
    this.o.log?.(`connected to the daemon (pid ${daemon.pid}, port ${daemon.port}, v${daemon.version})`);
    const held = sock.held;
    sock.held = [];
    for (const f of held) this.forward(f);
    for (const w of [...this.waiters]) w.resolve(sock.info);
  }

  private onLost(code: number, reason: string): void {
    this.failOwnRoutes('the daemon connection dropped');
    this.routes.clear();
    this.o.log?.(`lost the daemon connection: ${reason}`);
    // 1001 "daemon stopping": a live upgrade hands off to a new daemon (or someone stopped it).
    this.setStatus('reconnecting', { attempt: 1, since: Date.now(), error: reason, upgrading: code === 1001 });
  }

  private onAttemptFailed(error: string, everConnected: boolean): void {
    const since = this.info.since ?? Date.now();
    const upgrading = this.info.upgrading && Date.now() - since < 15_000;
    if (!everConnected && this.status === 'connecting' && this.info.attempt === 0) {
      // First failure of the very first connection: show it like a reconnect (banner + error).
      this.setStatus('reconnecting', { attempt: 1, since, error, upgrading: false });
      return;
    }
    this.setStatus('reconnecting', { attempt: this.info.attempt + 1, since, error, upgrading });
  }

  private setStatus(status: ConnectionStatus, patch: Partial<ConnectionInfo>): void {
    this.status = status;
    this.info = { ...this.info, ...patch };
    this.batcher?.control({ t: 'status', status, info: this.info } satisfies PortDownMessage);
  }

  // -------------------------------------------------------------------------------------------
  // Frames

  private onFrame(sock: Socket, text: string): void {
    if (sock !== this.sock) return;
    if (isEventFrame(text)) {
      if (sock.gateOpen) this.forward(text);
      else sock.held.push(text);
      return;
    }
    const head = sniffResponse(text);
    if (!head) {
      // Not a response and not a recognizable event: let the renderer's validator decide.
      if (sock.gateOpen) this.forward(text);
      else sock.held.push(text);
      return;
    }
    const route = this.routes.get(head.id);
    if (!route) return;
    this.routes.delete(head.id);
    if (route.kind === 'own') {
      route.resolve(parseOwnResponse(text));
      return;
    }
    if (route.type === 'subscribe' && route.sessionId && !head.ok) this.subscriptions.delete(route.sessionId);
    if (route.gen !== this.portGen) return; // a previous renderer's request
    this.forward(rewriteResponseId(text, head, route.rid));
  }

  private forward(text: string): void {
    this.batcher?.push(text);
  }

  private onPortMessage(msg: unknown): void {
    if (!msg || typeof msg !== 'object') return;
    const m = msg as { t?: unknown; data?: unknown; batch?: unknown };
    if (m.t === 'send' && typeof m.data === 'string') this.sendFromRenderer(m.data);
    else if (m.t === 'hello') {
      if (this.batcher) this.batcher.batching = m.batch === true;
    } else if (m.t === 'close') {
      this.batcher?.dispose();
      this.batcher = null;
      try {
        this.port?.close();
      } catch {
        /* closed */
      }
      this.port = null;
    }
  }

  private sendFromRenderer(text: string): void {
    const sock = this.sock;
    // Not connected: drop. The renderer already has (or is about to get) the status that rejects
    // its pending requests.
    if (!sock || !sock.gateOpen || sock.ws.readyState !== WebSocket.OPEN) return;
    const head = parseOutgoing(text);
    if (!head) return;
    if (head.type === 'hello') {
      this.forward(errorResponseFrame(head.id, 'bad_request', 'the app performs the daemon handshake itself'));
      return;
    }
    const wire = this.nextWireId++;
    if (this.routes.size >= MAX_ROUTES) {
      // Requests the daemon never answered (it always answers; this only bounds memory).
      for (const id of this.routes.keys()) {
        this.routes.delete(id);
        if (this.routes.size < MAX_ROUTES / 2) break;
      }
    }
    this.routes.set(wire, { kind: 'renderer', gen: this.portGen, rid: head.id, type: head.type, sessionId: head.sessionId });
    if (head.type === 'browser_view') sock.rendererView = true;
    if (head.type === 'terminal_attach') sock.rendererTerminals = true;
    if (head.sessionId) {
      if (head.type === 'subscribe') this.subscriptions.add(head.sessionId);
      else this.subscriptions.delete(head.sessionId);
    }
    sock.ws.send(rewriteOutgoingId(text, head, wire));
  }

  private ownRequest(sock: Socket, cmd: Record<string, unknown>, timeoutMs: number): Promise<OwnResponse> {
    return new Promise((resolve) => {
      if (sock.ws.readyState !== WebSocket.OPEN) {
        resolve({ ok: false, result: null, error: { code: 'disconnected', message: 'not connected' } });
        return;
      }
      const id = this.nextWireId++;
      const timer = setTimeout(() => {
        if (this.routes.delete(id)) resolve({ ok: false, result: null, error: { code: 'timeout', message: `${String(cmd.type)} timed out` } });
      }, timeoutMs);
      this.routes.set(id, {
        kind: 'own',
        resolve: (r) => {
          clearTimeout(timer);
          resolve(r);
        },
      });
      sock.ws.send(JSON.stringify({ id, cmd }), (err) => {
        if (err && this.routes.delete(id)) {
          clearTimeout(timer);
          resolve({ ok: false, result: null, error: { code: 'disconnected', message: err.message } });
        }
      });
    });
  }

  private failOwnRoutes(message: string): void {
    for (const [id, r] of this.routes) {
      if (r.kind !== 'own') continue;
      this.routes.delete(id);
      r.resolve({ ok: false, result: null, error: { code: 'disconnected', message } });
    }
  }

  /** The renderer that attached a new port starts from scratch: forget the old subscriptions. */
  private dropSubscriptions(): void {
    const sock = this.sock;
    const sids = [...this.subscriptions];
    this.subscriptions.clear();
    if (!sock || !sock.gateOpen) return;
    for (const sid of sids) void this.ownRequest(sock, { type: 'unsubscribe', session_id: sid }, 5_000);
  }

  /** The same for the terminals it showed. */
  private dropTerminals(): void {
    const sock = this.sock;
    if (!sock?.rendererTerminals) return;
    sock.rendererTerminals = false;
    if (sock.gateOpen) void this.ownRequest(sock, { type: 'terminal_detach', terminal_id: null }, 5_000);
  }

  /** A reloaded renderer never stopped the browser view its predecessor started: stop it. */
  private dropBrowserView(): void {
    const sock = this.sock;
    if (!sock?.rendererView) return;
    sock.rendererView = false;
    if (sock.gateOpen) void this.ownRequest(sock, { type: 'browser_view', session_id: null }, 5_000);
  }
}

function parseOwnResponse(text: string): OwnResponse {
  try {
    const v = JSON.parse(text) as { ok?: unknown; result?: unknown; error?: unknown };
    const e = v.error as { code?: unknown; message?: unknown } | null | undefined;
    return {
      ok: v.ok === true,
      result: v.result ?? null,
      error: e && typeof e === 'object' ? { code: String(e.code ?? 'internal'), message: String(e.message ?? '') } : null,
    };
  } catch {
    return { ok: false, result: null, error: { code: 'bad_result', message: 'malformed response from the daemon' } };
  }
}
