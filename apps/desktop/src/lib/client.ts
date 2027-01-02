/**
 * Connection manager: wires the bridge's daemon Connection to the store.
 *
 * - Sync on every transition to `connected` (first connect and every reconnect): `list_sessions`
 *   and `list_models`, then re-subscribe and re-snapshot the sessions on screen plus a small recent
 *   set. Results carry frame ordinals, so events queued before a result are applied first and stale
 *   ones dropped (see store.applySnapshot); a resync abandoned by another drop is ignored.
 * - Subscriptions only for visible sessions + `RECENT_KEEP` recent ones (frontend-perf §4); others
 *   get session-level events anyway. Unsubscribed sessions release their messages. Electron main
 *   restores this window's subscriptions on a reconnect: those are tracked (`restored`) until they
 *   are reopened or released, so none leaks.
 * - Optional commands (PROTOCOL_ADDITIONS): `unknown_command` marks the command unsupported and
 *   the dependent UI hides (`useFeature`); support is re-probed when a different daemon answers.
 * - Sends: optimistic queued entries while a turn runs, and an offline outbox ("sends queue locally
 *   and flush on reconnect", DESIGN.md §6.23). Every send carries a `client_msg_id` that its
 *   re-sends repeat. A send that was written but never answered (connection lost, timeout) may
 *   have reached the daemon: it is checked against the daemon's state before anything is sent
 *   again. A daemon with the `client_msg_id` feature also adds a re-sent id only once, so a
 *   prompt never runs twice; with an older daemon the check matches text and attachments.
 * - Unread: persisted per window (localStorage), cleared when an on-screen session becomes visible.
 * Owner: data lane.
 */
import type { Bridge, Connection, OrderedResult, RequestOptions } from './bridge';
import { emitTerminalOutput } from './terminals';
import { emitBrowserViewEvent, isBrowserViewEvent } from './browserView';
import type { ConnectionStatus } from './ipc-contract';
import { ProtocolError } from './protocol/schemas';
import {
  isUnsupportedCommandError,
  OPTIONAL_COMMANDS,
  type AttachmentId,
  type Command,
  type CommandResults,
  type Delivery,
  type Message,
  type MessageId,
  type ModelInfo,
  type OptionalCommand,
  type QueuedMessage,
  type SendResult,
  type SessionId,
} from './protocol/types';
import { isActiveStatus } from './store/activity';
import { isCopyOf, messagesOf, newClientMsgId, sendOf, store, type AppStore, type LocalQueued } from './store/store';
import { getUiValue, MAIN_VIEW_KEY, subscribeUiValue } from './uiState';

const OPTIONAL = new Set<string>(OPTIONAL_COMMANDS);
/** Sessions kept subscribed besides the visible ones (fast switching back). */
export const RECENT_KEEP = 3;
/** Accepted optimistic entries disappear at the latest after this (the daemon state then shows them). */
const SENT_LINGER_MS = 8_000;
const USAGE_REFRESH_MS = 15_000;
const RESYNC_RETRY_MS = 2_000;
/** A failed re-snapshot of a loaded session is retried this many times (2, 4, 8, 16, 30 s) before it is dropped. */
const RESNAPSHOT_RETRIES = 5;
const RETRY_MAX_MS = 30_000;
/** A failed check of unconfirmed sends is retried this many times (every 10 s) while connected. */
const CHECK_RETRIES = 5;
const CHECK_RETRY_MS = 10_000;
const UNREAD_KEY = 'codado.unread.v1';
const TIMEOUT_NOT_FOUND = 'The daemon did not answer in time. It may still have received this message.';

/** Thrown by `Client.call` when the daemon does not support an optional command. */
export class UnsupportedCommandError extends ProtocolError {
  constructor(readonly command: string) {
    super({ code: 'unknown_command', message: `the daemon does not support ${command}` });
    this.name = 'UnsupportedCommandError';
  }
}

export function startOfToday(now = Date.now()): number {
  const d = new Date(now);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/**
 * A transient connection failure: never written (`disconnected`), connection dropped with the
 * request in flight (`connection_lost`) or no answer in time (`timeout`). Right for reads and
 * probes; a command with side effects must tell "never sent" from "outcome unknown"
 * (`isOutcomeUnknown`).
 */
export function isDisconnectedError(e: unknown): boolean {
  return e instanceof ProtocolError && (e.code === 'disconnected' || e.code === 'connection_lost' || e.code === 'timeout');
}

/** The request was written but no answer came (connection lost, timeout): the daemon may have run it. */
export function isOutcomeUnknown(e: unknown): boolean {
  return e instanceof ProtocolError && (e.code === 'connection_lost' || e.code === 'timeout');
}

/** The request never left this window (no connection). */
function isNeverSent(e: unknown): boolean {
  return e instanceof ProtocolError && e.code === 'disconnected';
}

function isTimeout(e: unknown): boolean {
  return e instanceof ProtocolError && e.code === 'timeout';
}

function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/**
 * Client timeout for `compact_session`: the daemon gives the summarization request 90 s
 * (`compact.rs` SUMMARY_TIMEOUT) plus the time to build and store the checkpoint. The session's
 * actor answers nothing else meanwhile, so its other commands get it too (`Client.sessionLane`).
 */
export const COMPACT_TIMEOUT_MS = 120_000;

export class Client {
  private conn: Connection | null = null;
  private bridge: Bridge | null = null;
  private readonly subscribed = new Set<SessionId>();
  /**
   * Sessions the daemon may still have subscribed for this window without `subscribed` knowing:
   * Electron main restores every subscription on a reconnect, and a subscribe in flight counts
   * there once it is sent. Released by `trimSubscriptions` (or adopted by a reopen).
   */
  private readonly restored = new Set<SessionId>();
  private readonly loading = new Map<SessionId, { gen: number; promise: Promise<void> }>();
  private recent: SessionId[] = [];
  private readonly held = new Set<SessionId>();
  private offs: Array<() => void> = [];
  private lastStatus: ConnectionStatus = 'connecting';
  /** The `browser_client` `dock` last sent on this connection (null: none yet). */
  private claimedDock: boolean | null = null;
  /** Incremented on every transition to connected; async work from an older connection is dropped. */
  private connGen = 0;
  private daemonKey: string | null = null;
  private usageTimer: ReturnType<typeof setTimeout> | undefined;
  private resyncTimer: ReturnType<typeof setTimeout> | undefined;
  private flushing = false;
  /** A flush was asked for while one ran: run again when it ends. */
  private flushAgain = false;
  /**
   * Local entries whose send timed out on a live connection. If the daemon does not show them they
   * fail (Retry); with a daemon that deduplicates `client_msg_id` they are first sent again once.
   */
  private readonly timedOut = new Set<string>();
  /** Entries already re-sent once after a timeout (the next timeout fails them with Retry). */
  private readonly timeoutResent = new Set<string>();
  private readonly checkTimers = new Map<SessionId, ReturnType<typeof setTimeout>>();
  private readonly checkAttempts = new Map<SessionId, number>();

  constructor(private readonly s: AppStore = store) {}

  get connection(): Connection | null {
    return this.conn;
  }

  get bridgeOrNull(): Bridge | null {
    return this.bridge;
  }

  get connected(): boolean {
    return this.conn?.status === 'connected';
  }

  /** Sessions currently subscribed (diagnostics, tests). */
  get subscriptions(): ReadonlySet<SessionId> {
    return this.subscribed;
  }

  /** Sessions the daemon may still have subscribed (main restored them) that are not reopened yet (diagnostics, tests). */
  get restoredSubscriptions(): ReadonlySet<SessionId> {
    return this.restored;
  }

  start(bridge: Bridge): void {
    this.stop();
    this.bridge = bridge;
    this.s.setSettings(bridge.initialSettings);
    this.loadUnread();
    this.offs.push(bridge.onSettingsChange((st) => this.s.setSettings(st)));
    this.offs.push(this.s.subscribe('ui', () => this.saveUnread()));
    // Home and Settings replace the session panes: a turn ending then is not "seen".
    const viewShown = () => getUiValue<string>(MAIN_VIEW_KEY, 'session') === 'session';
    this.s.setSessionViewShown(viewShown());
    this.offs.push(
      subscribeUiValue(MAIN_VIEW_KEY, () => {
        const shown = viewShown();
        this.s.setSessionViewShown(shown);
        // Back on the session view: what it shows is read now. Deferred, because opening another
        // session switches the view first and the active session right after (in the same task):
        // the session left behind must keep its unread mark.
        if (shown) queueMicrotask(() => viewShown() && this.s.markOnScreenRead());
      }),
    );
    if (typeof document !== 'undefined') {
      const onVisible = () => {
        if (document.visibilityState !== 'hidden') this.s.markOnScreenRead();
      };
      document.addEventListener('visibilitychange', onVisible);
      this.offs.push(() => document.removeEventListener('visibilitychange', onVisible));
    }
    if (bridge.window) this.offs.push(bridge.window.onStateChange((w) => this.s.setWindowHidden(w.hidden === true)));
    const conn = bridge.connect();
    this.conn = conn;
    this.offs.push(
      conn.onEvent((ev, ord) => {
        // The browser pane's live view (./browserView.ts): not session history, so never held or
        // dropped by the store while a snapshot loads.
        if (isBrowserViewEvent(ev)) return emitBrowserViewEvent(ev);
        if (ev.type === 'terminal_output') return emitTerminalOutput(ev);
        this.s.push(ev, ord);
        switch (ev.type) {
          case 'models_updated':
            void this.refreshModelsQuietly();
            break;
          case 'session_deleted':
            this.subscribed.delete(ev.session_id);
            this.restored.delete(ev.session_id);
            this.recent = this.recent.filter((id) => id !== ev.session_id);
            break;
          case 'usage_updated':
            this.scheduleUsageRefresh();
            break;
        }
      }),
      conn.onStatus((status, info) => {
        this.s.setConnection(status, info);
        const was = this.lastStatus;
        this.lastStatus = status;
        if (status !== 'connected') {
          // Main re-subscribes these before it reports 'connected' again.
          for (const sid of this.subscribed) this.restored.add(sid);
          this.subscribed.clear();
          clearTimeout(this.resyncTimer);
        } else if (was !== 'connected') {
          this.claimBrowser(true);
          void this.resync();
        }
      }),
      this.s.subscribe('settings', () => this.claimBrowser(false)),
    );
  }

  /**
   * `browser_client` for a page that talks to the daemon itself (the dev/test page, the mock):
   * does it show the browser in its pane (Settings › Browser › "Show the browser"). In Electron,
   * main sends it after every handshake, with the app's monitor (electron/browser-client.ts).
   */
  private claimBrowser(force: boolean): void {
    if (!this.bridge || this.bridge.kind === 'electron' || this.lastStatus !== 'connected') return;
    const dock = this.s.settings.browserPane !== 'window';
    if (!force && dock === this.claimedDock) return;
    this.claimedDock = dock;
    this.callOptional({ type: 'browser_client', dock }).catch(() => {
      if (this.claimedDock === dock) this.claimedDock = null;
    });
  }

  stop(): void {
    this.offs.forEach((off) => off());
    this.offs = [];
    this.conn = null;
    this.subscribed.clear();
    // A new connection (port) makes main drop this window's subscriptions itself.
    this.restored.clear();
    this.loading.clear();
    this.recent = [];
    this.lastStatus = 'connecting';
    this.claimedDock = null;
    clearTimeout(this.usageTimer);
    clearTimeout(this.resyncTimer);
    for (const t of this.checkTimers.values()) clearTimeout(t);
    this.checkTimers.clear();
    this.checkAttempts.clear();
  }

  // ------------------------------------------------------------------ commands

  /**
   * Send a command. Optional commands (PROTOCOL_ADDITIONS) update `store.features`; when the
   * daemon does not know one, this throws `UnsupportedCommandError` (UI should hide, not error).
   */
  async call<C extends Command>(cmd: C, options?: RequestOptions): Promise<CommandResults[C['type']]> {
    return (await this.callOrdered(cmd, options)).result;
  }

  /**
   * `call` plus the response's frame ordinal (Infinity when the connection has no ordinals).
   * `options.timeoutMs` overrides the connection's default (30 s) for slow commands
   * (`compact_session`).
   */
  async callOrdered<C extends Command>(cmd: C, options?: RequestOptions): Promise<OrderedResult<CommandResults[C['type']]>> {
    const conn = this.conn;
    if (!conn) throw new ProtocolError({ code: 'disconnected', message: 'not connected to the daemon' });
    const optional = OPTIONAL.has(cmd.type);
    if (optional && this.s.features[cmd.type as OptionalCommand] === false) throw new UnsupportedCommandError(cmd.type);
    try {
      const r = conn.requestOrdered ? await conn.requestOrdered(cmd, options) : { result: await conn.request(cmd, options), ord: Infinity };
      if (optional) this.s.setFeature(cmd.type as OptionalCommand, true);
      return r;
    } catch (e) {
      if (optional && e instanceof ProtocolError && isUnsupportedCommandError(e.info)) {
        this.s.setFeature(cmd.type as OptionalCommand, false);
        throw new UnsupportedCommandError(cmd.type);
      }
      throw e;
    }
  }

  /**
   * Probe an optional command with harmless arguments: any answer except `unknown_command`
   * (e.g. `session_not_found` for a made-up id) proves the daemon has it. Resolves the support
   * flag (also stored in `store.features`); a dropped connection leaves it unknown (undefined).
   */
  async probe(cmd: Command & { type: OptionalCommand }): Promise<boolean | undefined> {
    const known = this.s.features[cmd.type];
    if (known !== undefined) return known;
    try {
      await this.call(cmd);
      return true;
    } catch (e) {
      if (e instanceof UnsupportedCommandError) return false;
      if (isDisconnectedError(e)) return undefined;
      if (e instanceof ProtocolError && e.code !== 'bad_result') this.s.setFeature(cmd.type, true);
      return this.s.features[cmd.type];
    }
  }

  /**
   * Request options for a command the session's actor answers (`get_session`, allow rules, the
   * session actions): while this window knows the session compacts, the actor answers only after
   * the summary, so such a command waits `COMPACT_TIMEOUT_MS` instead of the default 30 s.
   */
  sessionLane(sid: SessionId): RequestOptions | undefined {
    return this.s.compacting.has(sid) ? { timeoutMs: COMPACT_TIMEOUT_MS } : undefined;
  }

  /** Like `call`, but resolves null for unsupported optional commands. */
  async callOptional<C extends Command>(cmd: C, options?: RequestOptions): Promise<CommandResults[C['type']] | null> {
    try {
      return await this.call(cmd, options);
    } catch (e) {
      if (e instanceof UnsupportedCommandError) return null;
      throw e;
    }
  }

  // ------------------------------------------------------------------ sessions

  /** Make sure a session is subscribed and its history loaded (opening it, split view, peeks). */
  openSession(sid: SessionId): Promise<void> {
    this.recent = [sid, ...this.recent.filter((id) => id !== sid)].slice(0, 16);
    void this.trimSubscriptions();
    return this.ensureLoaded(sid);
  }

  /**
   * Keep a session subscribed and loaded though it is not on screen (a prompt helper's panel), until
   * `releaseSession`.
   */
  holdSession(sid: SessionId): Promise<void> {
    this.held.add(sid);
    return this.ensureLoaded(sid);
  }

  releaseSession(sid: SessionId): void {
    this.held.delete(sid);
    void this.trimSubscriptions();
  }

  /** Subscribe + load `sid` unless it is loaded or loading (shared by concurrent callers). */
  private ensureLoaded(sid: SessionId): Promise<void> {
    const entry = this.s.sessions.get(sid);
    if (!entry) return Promise.resolve();
    if (this.subscribed.has(sid) && entry.history === 'full') return Promise.resolve();
    const inflight = this.loading.get(sid);
    // A load started on an older connection is abandoned (its results are dropped): start over.
    if (inflight && inflight.gen === this.connGen) return inflight.promise;
    const gen = this.connGen;
    const promise: Promise<void> = this.loadSession(sid).finally(() => {
      if (this.loading.get(sid)?.promise === promise) this.loading.delete(sid);
    });
    this.loading.set(sid, { gen, promise });
    return promise;
  }

  private async loadSession(sid: SessionId): Promise<void> {
    if (!this.connected) return;
    const gen = this.connGen;
    this.s.beginHistoryLoad(sid);
    let delay = RESYNC_RETRY_MS;
    for (let attempt = 0; ; attempt++) {
      try {
        // Subscribe first, then snapshot: events sent before the snapshot response are reflected in
        // it (their ordinals are lower), every later one is applied on top.
        if (!this.subscribed.has(sid)) {
          // Main counts the subscription once it is sent: track it until the answer.
          this.restored.add(sid);
          await this.call({ type: 'subscribe', session_id: sid });
          if (gen !== this.connGen) return;
          this.restored.delete(sid);
          this.subscribed.add(sid);
        }
        const { result: snap, ord } = await this.callOrdered({ type: 'get_session', session_id: sid }, this.sessionLane(sid));
        if (gen !== this.connGen) return;
        this.s.applySnapshot(snap, ord);
        return;
      } catch (e) {
        if (gen !== this.connGen || !this.connected) {
          // Abandoned by a drop: the next resync reloads it; keep whatever is on screen. When that
          // resync has started already, it owns the session's holding: leave it alone.
          this.abandonLoad(sid, gen);
          return;
        }
        const loaded = this.s.sessions.get(sid)?.history === 'full';
        const code = e instanceof ProtocolError ? e.code : '';
        const transient = code === 'timeout' || code === 'internal' || code === 'shutting_down' || code === 'connection_lost' || code === 'disconnected';
        if (loaded && transient && attempt < RESNAPSHOT_RETRIES) {
          // A re-snapshot of a loaded session: keep holding its events and try again (they are
          // replayed on top of the snapshot that eventually lands).
          await sleep(delay);
          delay = Math.min(delay * 2, RETRY_MAX_MS);
          if (gen !== this.connGen || !this.connected) {
            this.abandonLoad(sid, gen);
            return;
          }
          continue;
        }
        if (loaded) {
          // Give up: the loaded messages miss what the dropped held events carried. Drop them and
          // the subscription, so the next open loads the session from scratch.
          this.s.failHistoryLoad(sid, 'error', { discardLoaded: true });
          if (this.subscribed.delete(sid)) void this.call({ type: 'unsubscribe', session_id: sid }).catch(() => {});
        } else this.s.failHistoryLoad(sid, 'error');
        if (code === 'session_not_found') this.recent = this.recent.filter((id) => id !== sid);
        throw e;
      }
    }
  }

  /** A load of connection `gen` was abandoned by a drop. */
  private abandonLoad(sid: SessionId, gen: number): void {
    if (gen !== this.connGen && this.connected) return;
    this.s.failHistoryLoad(sid, 'none');
  }

  /** The sessions kept subscribed: what is on screen plus the most recent others. */
  private keepSet(): Set<SessionId> {
    return new Set<SessionId>([...this.visible(), ...this.held, ...this.recent.slice(0, RECENT_KEEP + 1)]);
  }

  private async trimSubscriptions(): Promise<void> {
    const keep = this.keepSet();
    // Restored subscriptions can only be released while connected (main drops an unsubscribe sent
    // while it is reconnecting, and would restore the session again).
    const candidates = [...this.subscribed, ...(this.connected ? this.restored : [])];
    for (const sid of candidates) {
      if (keep.has(sid) || this.loading.has(sid)) continue;
      if (!this.subscribed.delete(sid) && !this.restored.has(sid)) continue;
      this.restored.delete(sid);
      this.s.clearHistory(sid);
      try {
        await this.call({ type: 'unsubscribe', session_id: sid });
      } catch {
        /* the subscription dies with the socket anyway */
      }
    }
  }

  private visible(): SessionId[] {
    return [this.s.ui.activeSessionId, this.s.ui.splitSessionId].filter((x): x is SessionId => !!x);
  }

  /** Full sync after (re)connecting. */
  async resync(): Promise<void> {
    const gen = ++this.connGen;
    clearTimeout(this.resyncTimer);
    // Main restored this window's subscriptions before reporting 'connected', so message events of
    // loaded sessions flow already, on top of transcripts that miss what streamed while away. Hold
    // them until each session's re-snapshot (applySnapshot replays the newer ones; sessions that
    // are not reopened are cleared, which stops holding).
    for (const [sid, e] of this.s.sessions) if (e.history === 'full') this.s.beginHistoryLoad(sid);
    const d = this.conn?.info.daemon;
    const key = d ? `${d.pid}:${d.started_at}:${d.version}` : null;
    if (key && this.daemonKey && key !== this.daemonKey) {
      this.s.resetFeatures();
      // Another daemon's catalog is not this one's: the picker says it is loading until it answers.
      this.s.resetModels();
    }
    if (key) this.daemonKey = key;
    try {
      // Each result is applied as soon as it arrives (in the microtask right after its frame), so
      // no frame can apply events newer than the list before the list itself.
      const sessions = this.callOrdered({ type: 'list_sessions' }).then(({ result, ord }) => {
        if (gen === this.connGen) this.s.setSessions(result, ord);
      });
      const models = this.call({ type: 'list_models' }).then((list) => {
        if (gen === this.connGen) this.s.setModels(list);
      });
      await Promise.all([sessions, models]);
      if (gen !== this.connGen) return;
    } catch (e) {
      if (gen !== this.connGen) return;
      console.warn('[codado] sync failed', e);
      if (this.connected) this.resyncTimer = setTimeout(() => void this.resync(), RESYNC_RETRY_MS);
      return;
    }
    // Re-open what is on screen (and the recent set) with fresh snapshots; release the rest.
    const keep = this.keepSet();
    const reopen = [...keep].filter((id) => this.s.sessions.has(id));
    for (const [sid, e] of this.s.sessions) if (e.history !== 'none' && !keep.has(sid)) this.s.clearHistory(sid);
    const opened = Promise.allSettled(reopen.map((sid) => this.ensureLoaded(sid)));
    // Sessions waiting for approval: fetch their pending requests (no list command exists;
    // get_session carries them) so the approval tray and line 2 can show the command. The answer
    // also carries the current meta, which the daemon will not send again as an event.
    const waiting = [...this.s.sessions.values()].filter((e) => e.meta.status === 'awaiting_permission' && !keep.has(e.meta.id)).map((e) => e.meta.id);
    const perms = Promise.allSettled(
      waiting.map(async (sid) => {
        const { result, ord } = await this.callOrdered({ type: 'get_session', session_id: sid }, this.sessionLane(sid));
        if (gen === this.connGen) this.s.applySummary(result, ord);
      }),
    );
    void this.probeOptional(gen);
    await Promise.all([opened, perms]);
    if (gen !== this.connGen) return;
    // Release what main restored and nobody reopened.
    void this.trimSubscriptions();
    // Sends whose outcome the drop left unknown: settle them against the daemon's state first, so
    // the outbox never re-sends one the daemon already has.
    await this.checkAllUnconfirmed(gen);
    if (gen === this.connGen) void this.flushOutbox();
  }

  private async probeOptional(gen: number): Promise<void> {
    const tasks: Array<Promise<unknown>> = [
      this.callOptional({ type: 'get_config' }).then((r) => {
        if (gen !== this.connGen) return;
        if (r) this.s.setConfig(r.config);
        else {
          // The config commands shipped together: without get_config the settings editors hide.
          // (update_config and set_api_key are never probed: any real call has side effects.)
          this.s.setFeature('update_config', false);
          this.s.setFeature('set_api_key', false);
          this.s.setFeature('test_provider', false);
        }
      }),
      this.callOptional({ type: 'list_providers' }).then((r) => r && gen === this.connGen && this.s.setProviders(r.providers)),
      this.callOptional({ type: 'usage_summary', since: startOfToday() }).then((r) => r && gen === this.connGen && this.s.setUsageSummary(r)),
      this.callOptional({ type: 'list_jobs', session_id: null }).then((r) => r && gen === this.connGen && this.s.setJobs(r.jobs)),
    ];
    // Probe the commands behind the `@` button and palette search once, so an older daemon hides
    // them up front instead of failing on first use (cheap: limit 1, results cached daemon-side).
    if (this.s.features.search_sessions === undefined) tasks.push(this.callOptional({ type: 'search_sessions', query: 'a', limit: 1 }));
    let recent: SessionId | null = null;
    let newest = -Infinity;
    for (const e of this.s.sessions.values()) if (e.meta.updated_at > newest) (newest = e.meta.updated_at), (recent = e.meta.id);
    if (recent && this.s.features.list_files === undefined) tasks.push(this.callOptional({ type: 'list_files', session_id: recent, query: '', limit: 1 }));
    // Retry, job Stop, queue editing and allow-rule removal: made-up ids answer
    // `session_not_found` / `not_found` on a daemon that has them (and change nothing).
    tasks.push(
      this.probe({ type: 'retry_turn', session_id: 'ses_probe' }),
      this.probe({ type: 'kill_job', job_id: 'job_probe' }),
      this.probe({ type: 'update_queued', session_id: 'ses_probe', message_id: 'msg_probe', text: 'probe' }),
      this.probe({ type: 'remove_queued', session_id: 'ses_probe', message_id: 'msg_probe' }),
      this.probe({ type: 'promote_queued', session_id: 'ses_probe', message_id: 'msg_probe' }),
      this.probe({ type: 'remove_allow_rule', session_id: 'ses_probe', rule_id: 'rule_probe' }),
      // The watchguard's commands shipped together: get_watch answers for all three.
      this.probe({ type: 'get_watch', session_id: 'ses_probe' }).then((ok) => {
        if (ok === undefined || gen !== this.connGen) return;
        this.s.setFeature('set_watch', ok);
        this.s.setFeature('clear_watch', ok);
      }),
      this.probe({ type: 'compact_session', session_id: 'ses_probe' }),
      // Forks and removing shipped together: the probe answers for all of them.
      this.probe({ type: 'discard_messages', session_id: 'ses_probe', message_id: 'msg_probe', scope: 'turn' }).then((ok) => {
        if (ok === undefined || gen !== this.connGen) return;
        this.s.setFeature('fork_session', ok);
        this.s.setFeature('restore_messages', ok);
        this.s.setFeature('erase_messages', ok);
      }),
      // Rewinding files: the preview changes nothing and answers for `rewind_files` too.
      this.probe({ type: 'preview_file_rewind', session_id: 'ses_probe', message_id: 'msg_probe' }).then((ok) => {
        if (ok === undefined || gen !== this.connGen) return;
        this.s.setFeature('rewind_files', ok);
      }),
      // An empty draft is refused before anything starts.
      this.probe({ type: 'start_prompt_helper', draft: '' }).then((ok) => {
        if (ok === undefined || gen !== this.connGen) return;
        this.s.setFeature('close_prompt_helper', ok);
      }),
    );
    await Promise.allSettled(tasks);
  }

  private async refreshModelsQuietly(): Promise<void> {
    const gen = this.connGen;
    try {
      const models = await this.call({ type: 'list_models' });
      // A list from the daemon before a reconnect is not this daemon's catalog.
      if (gen === this.connGen) this.s.setModels(models);
    } catch {
      /* next resync */
    }
  }

  /** Re-fetch live model lists; a list that answers after a reconnect is dropped. */
  async refreshModels(): Promise<ModelInfo[]> {
    const gen = this.connGen;
    const models = await this.call({ type: 'refresh_models' });
    if (gen === this.connGen) this.s.setModels(models);
    return models;
  }

  private scheduleUsageRefresh(): void {
    if (this.usageTimer !== undefined || this.s.features.usage_summary === false) return;
    this.usageTimer = setTimeout(() => {
      this.usageTimer = undefined;
      if (!this.connected) return;
      void this.callOptional({ type: 'usage_summary', since: startOfToday() })
        .then((r) => r && this.s.setUsageSummary(r))
        .catch(() => {});
    }, USAGE_REFRESH_MS);
  }

  // ------------------------------------------------------------------ sending (optimistic + outbox)

  /**
   * Send a message. While a turn runs, `queue`/`steer` sends show immediately as local queued
   * entries (`useQueued`) until the daemon's state has them. Without a connection the message goes
   * to the outbox (state `offline`) and is sent on reconnect; the result then has the local id and
   * `queued: true`. A send that was written but not answered (connection lost, timeout) becomes
   * `unconfirmed` (same result): it is checked against the daemon's state, never blindly re-sent.
   * Other failures reject (the composer keeps its draft). A send and each re-send of it carry the
   * same `client_msg_id`.
   */
  async send(sid: SessionId, text: string, attachments: readonly AttachmentId[] = [], delivery: Delivery = 'queue', keepTools = false): Promise<SendResult> {
    const atts = [...attachments];
    const clientMsgId = newClientMsgId();
    if (!this.connected) {
      const local = this.s.addLocalQueued({ sessionId: sid, messageId: null, text, attachments: atts, delivery, keepTools, state: 'offline', error: null, clientMsgId });
      return { message_id: local.localId, queued: true };
    }
    const e = this.s.sessions.get(sid);
    const optimistic = !!e && isActiveStatus(e.meta.status) && delivery !== 'interrupt';
    const local = optimistic ? this.s.addLocalQueued({ sessionId: sid, messageId: null, text, attachments: atts, delivery, keepTools, state: 'sending', error: null, clientMsgId }) : null;
    try {
      const r = await this.call({ type: 'send_message', session_id: sid, text, attachments: atts, delivery, client_msg_id: clientMsgId, ...(keepTools ? { keep_tools: true } : {}) });
      if (local) this.confirmed(local.localId, sid, r);
      return r;
    } catch (err) {
      if (isNeverSent(err)) {
        // Never written: the outbox sends it on reconnect.
        if (local) {
          this.toOutbox(local.localId);
          return { message_id: local.localId, queued: true };
        }
        const entry = this.s.addLocalQueued({ sessionId: sid, messageId: null, text, attachments: atts, delivery, keepTools, state: 'offline', error: null, clientMsgId });
        return { message_id: entry.localId, queued: true };
      }
      if (isOutcomeUnknown(err)) {
        const id = local ? local.localId : this.s.addLocalQueued({ sessionId: sid, messageId: null, text, attachments: atts, delivery, keepTools, state: 'sending', error: null, clientMsgId }).localId;
        this.unconfirmed(id, sid, isTimeout(err));
        return { message_id: id, queued: true };
      }
      if (local) this.s.removeLocalQueued(local.localId);
      throw err;
    }
  }

  /**
   * The daemon has the message (`r`): the local entry gives way to the daemon's copy. A removal or
   * edit made while the send was in flight is applied to that copy now.
   */
  private confirmed(localId: string, sid: SessionId, r: SendResult): void {
    this.timedOut.delete(localId);
    this.timeoutResent.delete(localId);
    const x = this.s.findLocal(localId);
    const started = !r.queued || !!this.s.sessions.get(sid)?.msgs.has(r.message_id);
    if (x?.pendingRemove) {
      this.s.removeLocalQueued(localId);
      if (!started) void this.call({ type: 'remove_queued', session_id: sid, message_id: r.message_id }).catch(() => {});
      return;
    }
    const edited = x?.pendingText ?? null;
    if (edited !== null && !started) void this.call({ type: 'update_queued', session_id: sid, message_id: r.message_id, text: edited }).catch(() => {});
    if (!x || started) {
      this.s.removeLocalQueued(localId);
      return;
    }
    this.s.updateLocalQueued(localId, { state: 'sent', messageId: r.message_id, error: null, maybeSent: false, pendingText: null, ...(edited !== null ? { text: edited } : {}) });
    setTimeout(() => {
      const y = this.s.findLocal(localId);
      if (y && y.state === 'sent') this.s.removeLocalQueued(localId);
    }, SENT_LINGER_MS);
  }

  /** Back to the outbox (never reached the daemon). A removal or edit made meanwhile applies here. Null when removed. */
  private toOutbox(localId: string): LocalQueued | null {
    const x = this.s.findLocal(localId);
    if (!x) return null;
    if (x.pendingRemove) {
      this.s.removeLocalQueued(localId);
      return null;
    }
    return this.s.updateLocalQueued(localId, { state: 'offline', maybeSent: false, ...(x.pendingText != null ? { text: x.pendingText, pendingText: null } : {}) });
  }

  /**
   * A send of `localId` was written but never answered. While connected (a timeout) its fate is
   * checked at once; after a drop the resync checks it before the outbox flushes.
   */
  private unconfirmed(localId: string, sid: SessionId, timedOut: boolean): void {
    if (timedOut) this.timedOut.add(localId);
    this.s.updateLocalQueued(localId, { state: 'unconfirmed', maybeSent: true, error: null });
    // The check travels the same ordered socket as the send, behind it.
    if (timedOut && this.connected) void this.checkUnconfirmed(sid, this.connGen);
  }

  private async checkAllUnconfirmed(gen: number): Promise<void> {
    const sids = [...this.s.localQueued].filter(([, list]) => list.some((x) => x.state === 'unconfirmed')).map(([sid]) => sid);
    await Promise.allSettled(sids.map((sid) => this.checkUnconfirmed(sid, gen)));
  }

  /**
   * Settle the `unconfirmed` entries of `sid` against the daemon's state. Found (queued, or a user
   * message in the transcript: the same `client_msg_id`, or with an older daemon the same text and
   * attachments, not older than the entry) → it went through. Not found → it never arrived: after
   * a dropped connection it goes back to the outbox (sent by flushOutbox). After a timeout on a
   * live connection the daemon may still be working through it: a daemon that deduplicates
   * `client_msg_id` gets it again (a late original and the re-send add one message); with an older
   * daemon it fails with Retry.
   */
  private async checkUnconfirmed(sid: SessionId, gen: number): Promise<void> {
    clearTimeout(this.checkTimers.get(sid));
    this.checkTimers.delete(sid);
    if (!this.s.getLocalQueued(sid).some((x) => x.state === 'unconfirmed')) return;
    const e = this.s.sessions.get(sid);
    if (!e) {
      for (const x of this.s.getLocalQueued(sid)) if (x.state === 'unconfirmed') this.s.updateLocalQueued(x.localId, { state: 'failed', error: 'The session no longer exists.' });
      return;
    }
    let queued: readonly QueuedMessage[];
    let users: Message[];
    if (e.history === 'full' && !this.s.isHolding(sid) && this.subscribed.has(sid)) {
      this.s.flush();
      queued = e.meta.queued;
      users = messagesOf(e).filter((m) => m.role === 'user');
    } else {
      try {
        const { result, ord } = await this.callOrdered({ type: 'get_session', session_id: sid }, this.sessionLane(sid));
        if (gen !== this.connGen) return;
        // Fresh meta for the store too (it may list the message in `queued`).
        this.s.applySummary(result, ord);
        queued = result.session.queued;
        users = result.messages.filter((m) => m.role === 'user');
      } catch (err) {
        if (err instanceof ProtocolError && err.code === 'session_not_found') {
          for (const x of this.s.getLocalQueued(sid)) if (x.state === 'unconfirmed') this.s.updateLocalQueued(x.localId, { state: 'failed', error: 'The session no longer exists.' });
          return;
        }
        // Still unknown: try again a little later while connected (events may settle it meanwhile).
        const n = (this.checkAttempts.get(sid) ?? 0) + 1;
        this.checkAttempts.set(sid, n);
        if (gen === this.connGen && this.connected && n <= CHECK_RETRIES) {
          this.checkTimers.set(
            sid,
            setTimeout(() => void this.checkUnconfirmed(sid, gen), CHECK_RETRY_MS),
          );
        }
        return;
      }
    }
    this.checkAttempts.delete(sid);
    const exact = this.s.exactClientIds();
    const claimed = new Set(this.s.getLocalQueued(sid).map((x) => x.messageId).filter((x): x is MessageId => !!x));
    let resend = false;
    for (const item of this.s.getLocalQueued(sid)) {
      const x = this.s.findLocal(item.localId);
      if (!x || x.state !== 'unconfirmed') continue;
      const q = queued.find((m) => !claimed.has(m.id) && isCopyOf(m, x, exact));
      if (q) {
        claimed.add(q.id);
        this.confirmed(x.localId, sid, { message_id: q.id, queued: true });
        continue;
      }
      const u = users.find((m) => !claimed.has(m.id) && isCopyOf({ ...sendOf(m), created_at: m.created_at, client_msg_id: m.client_msg_id }, x, exact));
      if (u) {
        claimed.add(u.id);
        this.confirmed(x.localId, sid, { message_id: u.id, queued: false });
        continue;
      }
      if (this.timedOut.has(x.localId) && exact && x.clientMsgId && !this.timeoutResent.has(x.localId)) {
        // The daemon adds this id once, however late the original arrives: send it again (once;
        // a daemon that keeps timing out gets Retry, not a loop).
        this.timedOut.delete(x.localId);
        this.timeoutResent.add(x.localId);
        if (this.toOutbox(x.localId)) resend = true;
      } else if (this.timedOut.has(x.localId)) {
        this.timeoutResent.delete(x.localId);
        if (x.pendingRemove) this.s.removeLocalQueued(x.localId);
        // Keeps `maybeSent`: if the daemon shows it later after all, the entry goes away by itself.
        else this.s.updateLocalQueued(x.localId, { state: 'failed', error: TIMEOUT_NOT_FOUND, ...(x.pendingText != null ? { text: x.pendingText, pendingText: null } : {}) });
      } else this.toOutbox(x.localId);
    }
    if (resend && gen === this.connGen) void this.flushOutbox();
  }

  /** Send every `offline` outbox entry, oldest first. Stops at the first connection failure. */
  async flushOutbox(): Promise<void> {
    if (!this.connected) return;
    if (this.flushing) {
      this.flushAgain = true;
      return;
    }
    this.flushing = true;
    this.flushAgain = false;
    try {
      const pending = [...this.s.localQueued.values()].flat().filter((x) => x.state === 'offline').sort((a, b) => a.createdAt - b.createdAt);
      for (const item of pending) {
        if (!this.connected) break;
        if (!this.s.sessions.has(item.sessionId)) {
          this.s.updateLocalQueued(item.localId, { state: 'failed', error: 'The session no longer exists.' });
          continue;
        }
        const cur = this.s.findLocal(item.localId);
        if (!cur || cur.state !== 'offline' || !this.s.updateLocalQueued(item.localId, { state: 'sending' })) continue;
        try {
          const r = await this.call({
            type: 'send_message',
            session_id: cur.sessionId,
            text: cur.text,
            attachments: cur.attachments,
            delivery: cur.delivery,
            ...(cur.clientMsgId ? { client_msg_id: cur.clientMsgId } : {}),
            ...(cur.keepTools ? { keep_tools: true } : {}),
          });
          this.confirmed(cur.localId, cur.sessionId, r);
        } catch (err) {
          if (isNeverSent(err)) {
            this.toOutbox(cur.localId);
            break;
          }
          if (isOutcomeUnknown(err)) {
            this.unconfirmed(cur.localId, cur.sessionId, isTimeout(err));
            break;
          }
          this.s.updateLocalQueued(cur.localId, { state: 'failed', error: errorMessage(err) });
        }
      }
    } finally {
      this.flushing = false;
      if (this.flushAgain) {
        this.flushAgain = false;
        void this.flushOutbox();
      }
    }
  }

  /**
   * Retry a failed local entry. One whose earlier send may have reached the daemon (a timeout) is
   * checked against the daemon's state first; it is sent again only if the daemon does not have it.
   */
  retryLocal(localId: string): void {
    const x = this.s.findLocal(localId);
    if (!x || x.state !== 'failed') return;
    if (x.maybeSent && this.connected) {
      this.timedOut.delete(localId);
      this.s.updateLocalQueued(localId, { state: 'unconfirmed', error: null });
      const gen = this.connGen;
      void this.checkUnconfirmed(x.sessionId, gen).then(() => {
        if (gen === this.connGen) void this.flushOutbox();
      });
      return;
    }
    this.s.updateLocalQueued(localId, { state: 'offline', error: null, maybeSent: false });
    void this.flushOutbox();
  }

  /** True for ids of local (not yet accepted) queued entries. */
  static isLocalId(id: MessageId): boolean {
    return id.startsWith('local_');
  }

  // ------------------------------------------------------------------ unread persistence

  private lastSavedUnread = '';

  private loadUnread(): void {
    try {
      const raw = typeof localStorage !== 'undefined' ? localStorage.getItem(UNREAD_KEY) : null;
      if (!raw) return;
      const ids = JSON.parse(raw) as unknown;
      if (!Array.isArray(ids)) return;
      const unread = new Set(ids.filter((x): x is string => typeof x === 'string'));
      this.lastSavedUnread = raw;
      if (unread.size) this.s.setUi({ unread });
    } catch {
      /* private mode or corrupt value: start clean */
    }
  }

  private saveUnread(): void {
    try {
      const raw = JSON.stringify([...this.s.ui.unread]);
      if (raw === this.lastSavedUnread) return;
      this.lastSavedUnread = raw;
      localStorage.setItem(UNREAD_KEY, raw);
    } catch {
      /* ignore */
    }
  }
}

/** The process-wide client. */
export const client = new Client();
