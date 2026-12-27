/**
 * The app store: one instance, outside React (docs/research/frontend-perf.md §7.1–7.3).
 *
 * - Events are queued with their frame ordinal and applied once per frame:
 *   `requestAnimationFrame` raced with a timer, so a hidden/minimized window (rAF paused) still
 *   drains the queue (100 ms visible, 250 ms hidden).
 * - Deltas of the same part within a frame are concatenated once; all parts of one message are
 *   applied with one message copy.
 * - Event application is exactly `codado_core::state::SessionView::apply` (./apply.ts has the
 *   literal port; tests replay Rust-generated fixtures and compare), per session, plus the
 *   PROTOCOL_ADDITIONS events (activity, providers, jobs, config, usage context).
 * - Snapshots carry the ordinal of their response frame: queued events up to it are applied
 *   first (that session's message events are dropped: the snapshot reflects them), events after it
 *   stay queued and land on top. Message events that arrive while a session's history is loading
 *   are held and replayed after its snapshot, so no event is lost or applied twice.
 * - Listeners are per key; a token wakes only the subscribers of `m:<that message>`.
 * - Changed messages/parts get new objects; untouched ones keep identity (also across re-snapshots
 *   when the content did not change).
 * Owner: data lane. Hooks over it live in ../api.ts.
 */
import type { AppSettings, ConnectionInfo, ConnectionStatus } from '../ipc-contract';
import { DEFAULT_APP_SETTINGS, INITIAL_CONNECTION_INFO } from '../ipc-contract';
import {
  eventSessionId,
  FEATURE_CLIENT_MSG_ID,
  isSessionLevelEvent,
  type AgentLink,
  type AttachmentId,
  type ConfigView,
  type ContextBreakdown,
  type Delivery,
  type Event,
  type Job,
  type JobId,
  type Message,
  type MessageId,
  type ModelInfo,
  type NoticeLevel,
  type OptionalCommand,
  type Part,
  type PermissionRequest,
  type ProviderStatus,
  type Session,
  type SessionActivity,
  type SessionId,
  type SessionSnapshot,
  type SessionStatus,
  type UsageSummary,
  type WatchStatus,
} from '../protocol/types';
import { withWatch } from '../protocol/schemas';
import { changedFiles, isDesktopTool, type ChangedFile } from '../tools';
import { ACTIVITY_THROTTLE_MS, deriveTurn, isActiveStatus, makeActivity, RateMeter } from './activity';
import { applyPendingDeltas, finishMessage, setPart, type DeltaKind, type PendingDelta } from './apply';

export type HistoryState = 'none' | 'loading' | 'full' | 'error';

export interface Notice {
  id: number;
  session_id: SessionId | null;
  level: NoticeLevel;
  message: string;
  at: number;
}

export interface SessionEntry {
  meta: Session;
  /** Message ids in transcript order. A new array only when a message is added/removed. */
  order: MessageId[];
  msgs: Map<MessageId, Message>;
  permissions: PermissionRequest[];
  history: HistoryState;
  context: ContextBreakdown | null;
  /** From `session_activity` (all sessions) or derived from deltas (subscribed sessions). */
  activity: SessionActivity | null;
  notices: Notice[];
  /** Epoch ms of the last streamed model token seen for this session (stall detection). */
  lastTokenAt: number | null;
  /** Start of the current turn as observed here (status → running) or derived from messages. */
  turnStartedAt: number | null;
  /** Assistant requests in the current turn (derived; the daemon's `session_activity.step` wins). */
  step: number;
}

/** A message sent from this window that the daemon has not reflected yet (optimistic / offline). */
export type LocalQueuedState = 'offline' | 'sending' | 'unconfirmed' | 'sent' | 'failed';

export interface LocalQueued {
  /** `local_<n>`; stable for the life of the entry (React key). */
  localId: string;
  sessionId: SessionId;
  /** The daemon's message id once accepted. */
  messageId: MessageId | null;
  text: string;
  attachments: AttachmentId[];
  delivery: Delivery;
  /** `send_message.keep_tools`. */
  keepTools?: boolean;
  createdAt: number;
  /**
   * offline: waiting for the daemon connection (sent automatically on reconnect);
   * sending: request in flight; sent: accepted, waiting to appear in `Session.queued`;
   * unconfirmed: the request was written but its answer never came (connection lost, timeout): the
   * daemon may have it, so it is checked against the daemon's state before any re-send;
   * failed: the daemon rejected it, or it timed out and was not found (`error`; Retry).
   */
  state: LocalQueuedState;
  error: string | null;
  /**
   * A send of this entry reached the daemon's socket but its outcome is unknown. Such an entry is
   * never re-sent automatically while that holds, and it is dropped as soon as the daemon's state
   * (queue or transcript) shows the same message.
   */
  maybeSent?: boolean;
  /** Removed while its send was in flight: taken out of the daemon queue once accepted. */
  pendingRemove?: boolean;
  /** Edited while its send was in flight: applied with `update_queued` once accepted. */
  pendingText?: string | null;
  /**
   * `send_message.client_msg_id` of every send of this entry (re-sends included). A daemon with
   * the `client_msg_id` feature adds it once however often it is sent, and echoes it on its
   * queued and user messages, so matching is exact. Filled by `addLocalQueued`.
   */
  clientMsgId?: string;
}

let clientMsgSeq = 0;
/** A fresh `client_msg_id`: `cli_` + a random UUID (printable ASCII, well under 128 characters). */
export function newClientMsgId(): string {
  const c = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (c?.randomUUID) return `cli_${c.randomUUID()}`;
  return `cli_${Date.now().toString(36)}_${(++clientMsgSeq).toString(36)}_${Math.random().toString(36).slice(2, 12)}`;
}

/** A daemon-side copy of a send: a queued entry, or a user message (`sendOf`). */
export interface SendCopy {
  text: string;
  attachments: readonly string[];
  created_at: number;
  client_msg_id?: string | null;
}

/**
 * Whether the daemon-side `copy` is the local send `x`. When both carry a client id, the ids
 * decide. With `exact` (the daemon has the `client_msg_id` feature, so every copy of this
 * window's sends carries its id) a copy without one is someone else's message. Otherwise (older
 * daemon): same text and attachments, not older than the entry (minus `slackMs`).
 */
export function isCopyOf(copy: SendCopy, x: Pick<LocalQueued, 'text' | 'attachments' | 'createdAt' | 'clientMsgId'>, exact: boolean, slackMs = SEND_MATCH_SLACK_MS): boolean {
  if (x.clientMsgId && copy.client_msg_id) return copy.client_msg_id === x.clientMsgId;
  if (exact && x.clientMsgId) return false;
  return copy.created_at >= x.createdAt - slackMs && sameSend(copy, x);
}

/** Same text (ignoring outer whitespace) and same attachments in the same order. */
export function sameSend(a: { text: string; attachments: readonly string[] }, b: { text: string; attachments: readonly string[] }): boolean {
  if (a.text.trim() !== b.text.trim() || a.attachments.length !== b.attachments.length) return false;
  for (let i = 0; i < a.attachments.length; i++) if (a.attachments[i] !== b.attachments[i]) return false;
  return true;
}

/** Text and attachment ids of a user message, for matching it against a local send. */
export function sendOf(m: Message): { text: string; attachments: string[] } {
  const texts: string[] = [];
  const attachments: string[] = [];
  for (const p of m.parts) {
    if (p.type === 'text') texts.push(p.text);
    else if (p.type === 'attachment') attachments.push(p.attachment.id);
  }
  return { text: texts.join('\n\n'), attachments };
}

/** A daemon-side copy of a local send is at most this much older than the local entry (clock jitter). */
export const SEND_MATCH_SLACK_MS = 2_000;

/**
 * Store keys:
 * - `sessions`: the session list or any session's meta/activity/permissions changed
 * - `s:<sid>`: that session's meta, permissions, activity, notices, history state
 * - `o:<sid>`: that session's message order
 * - `m:<mid>`: one message
 * - `f:<sid>`: that session's changed files (edit/write tool calls) may have changed
 * - `q:<sid>`: that session's local (optimistic / offline) queued messages
 * - `perm`: any pending permission changed
 * - `models`, `conn`, `config`, `providers`, `jobs`, `usage`, `features`, `ui`, `settings`
 * - `links`: the links between members of agent groups (`agent_link`)
 */
export type StoreKey =
  | 'sessions'
  | 'perm'
  | 'models'
  | 'conn'
  | 'config'
  | 'providers'
  | 'jobs'
  | 'usage'
  | 'features'
  | 'ui'
  | 'settings'
  | 'links'
  | `s:${string}`
  | `o:${string}`
  | `m:${string}`
  | `f:${string}`
  | `q:${string}`;

/** A compaction this window started (`compact_session` in flight). */
export interface CompactingState {
  startedAt: number;
  focus: string | null;
}

export interface UiState {
  activeSessionId: SessionId | null;
  splitSessionId: SessionId | null;
  /** Sessions that finished (or changed) while not on screen. */
  unread: ReadonlySet<SessionId>;
}

const NOTICE_CAP = 20;
/** Links kept per agent group (the daemon keeps as many). */
const AGENT_LINKS_CAP = 200;
/** Held events per loading session before giving up (the snapshot is re-fetched anyway). */
const HELD_CAP = 50_000;

interface Internals {
  held: { ev: Event; ord: number }[];
  /** A re-snapshot of a loaded session is in flight: hold its message events (history stays 'full'). */
  holding: boolean;
  rate: RateMeter;
  /** When `activity` was last replaced by derivation (throttle). */
  activityAt: number;
  changed: { version: number; files: ChangedFile[] } | null;
}

interface Streamed {
  chars: number;
  kind: DeltaKind;
  tool: string | null;
  title: string | null;
}

const EMPTY_LOCAL: readonly LocalQueued[] = Object.freeze([]);

export class AppStore {
  readonly sessions = new Map<SessionId, SessionEntry>();
  models: ModelInfo[] = [];
  /** Whether the daemon has answered a model list yet: before it does, the list is unknown, not
   * empty (the picker says it is loading rather than "no models"). */
  modelsLoaded = false;
  connection: { status: ConnectionStatus; info: ConnectionInfo } = { status: 'connecting', info: INITIAL_CONNECTION_INFO };
  config: ConfigView | null = null;
  providers: ProviderStatus[] | null = null;
  readonly jobs = new Map<JobId, Job>();
  /** Links between the members of each agent group, by the group's root, oldest first (`agent_link`, `get_agent_group`). */
  readonly agentLinks = new Map<SessionId, readonly AgentLink[]>();
  usageSummary: UsageSummary | null = null;
  /** Optional command support: true / false (older daemon) / undefined (not probed yet). */
  features: Partial<Record<OptionalCommand, boolean>> = {};
  ui: UiState = { activeSessionId: null, splitSessionId: null, unread: new Set() };
  globalNotices: Notice[] = [];
  /** App-level preferences (theme, density, zoom…) mirrored from the bridge. */
  settings: AppSettings = DEFAULT_APP_SETTINGS;
  /** Messages sent from this window not yet reflected by the daemon, per session. */
  readonly localQueued = new Map<SessionId, readonly LocalQueued[]>();
  /** Sessions the user deleted whose `session_deleted` has not arrived yet: listed nowhere. */
  private readonly deleting = new Set<SessionId>();
  /** True once the daemon sent any `session_activity` (then derived activity stays off). */
  daemonReportsActivity = false;
  /**
   * Sessions this window is compacting (`compact_session` in flight), per session so every
   * composer, inspector and palette of that session agrees. Notifies `s:<sid>`.
   */
  readonly compacting = new Map<SessionId, CompactingState>();

  private readonly listeners = new Map<StoreKey, Set<() => void>>();
  /** Last notify sequence per key. One counter for all keys: a pruned key never reuses a number. */
  private readonly versions = new Map<StoreKey, number>();
  private versionSeq = 0;
  /** Keys of released messages/sessions, forgotten after the notify that announces their removal. */
  private pendingPrune: StoreKey[] = [];
  /** False while Home or Settings replaces the session panes (then they are not on screen). */
  private sessionViewShown = true;
  /** The app's window is hidden in the tray or minimized. */
  private windowHidden = false;
  private readonly eventTaps = new Set<(ev: Event) => void>();
  private readonly internals = new Map<SessionId, Internals>();
  private queue: Event[] = [];
  private ords: number[] = [];
  private lastOrd = 0;
  private readonly replayed = new WeakSet<Event>();
  private raf = 0;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private noticeSeq = 0;
  private localSeq = 0;

  // ------------------------------------------------------------------ subscriptions

  subscribe = (key: StoreKey, cb: () => void): (() => void) => {
    let set = this.listeners.get(key);
    if (!set) this.listeners.set(key, (set = new Set()));
    set.add(cb);
    return () => {
      set.delete(cb);
      if (!set.size && this.listeners.get(key) === set) this.listeners.delete(key);
    };
  };

  subscribeMany = (keys: readonly StoreKey[], cb: () => void): (() => void) => {
    if (keys.length === 1) return this.subscribe(keys[0]!, cb);
    const offs = keys.map((k) => this.subscribe(k, cb));
    return () => offs.forEach((off) => off());
  };

  /** Monotonic version of a key (bumped on every notify). */
  version(key: StoreKey): number {
    return this.versions.get(key) ?? 0;
  }

  /** Observe every server event once, after the store applied it (toasts, notifications, live region). */
  tap(cb: (ev: Event) => void): () => void {
    this.eventTaps.add(cb);
    return () => this.eventTaps.delete(cb);
  }

  /**
   * Whether a `desktop` tool call (it sends keys and clicks to the screen) may be running in any
   * session: the daemon's activity (every session, about once a second) or a running call in the
   * last messages (sessions this window follows). Permission keys are ignored meanwhile
   * (../../components/transcript/permissionKeys), so its keys never answer a prompt. A session
   * waiting for approval of its own desktop call does not count.
   */
  desktopControlRunning(): boolean {
    for (const e of this.sessions.values()) {
      if (e.meta.status !== 'running') continue;
      const a = e.activity;
      if (a && a.kind === 'tool' && isDesktopTool(a.tool)) return true;
      for (let i = e.order.length - 1; i >= 0 && i >= e.order.length - 3; i--) {
        const m = e.msgs.get(e.order[i]!);
        if (m?.parts.some((p) => p.type === 'tool_call' && p.state === 'running' && isDesktopTool(p.name))) return true;
      }
    }
    return false;
  }

  /** Whether the user deleted `sid` and the daemon has not confirmed it yet (see `markDeleting`). */
  isDeleting(sid: SessionId): boolean {
    return this.deleting.has(sid);
  }

  /**
   * Hides `ids` from every list at once while their delete runs (`on`), or shows them again when
   * it failed. They keep receiving events meanwhile, so a failed delete shows them as they are.
   */
  markDeleting(ids: Iterable<SessionId>, on: boolean): void {
    for (const id of ids) {
      if (on) this.deleting.add(id);
      else this.deleting.delete(id);
    }
    this.notify(['sessions', 'perm']);
  }

  notify(keys: Iterable<StoreKey>): void {
    let fired: Set<() => void> | null = null;
    for (const k of keys) {
      this.versions.set(k, ++this.versionSeq);
      const set = this.listeners.get(k);
      if (!set) continue;
      fired ??= new Set();
      for (const cb of set) fired.add(cb);
    }
    if (fired) for (const cb of fired) cb();
    if (this.pendingPrune.length) {
      const pruned = this.pendingPrune;
      this.pendingPrune = [];
      this.prune(pruned);
    }
  }

  /**
   * Forget the versions of keys nothing will read again (released or deleted messages and
   * sessions), so the map does not grow with every message ever loaded. Subscribed keys stay.
   */
  private prune(keys: Iterable<StoreKey>): void {
    for (const k of keys) if (!this.listeners.has(k)) this.versions.delete(k);
  }

  /** Version entries currently kept (tests, diagnostics). */
  get versionCount(): number {
    return this.versions.size;
  }

  /** Whether a version entry exists for `key` (tests, diagnostics). */
  hasVersion(key: StoreKey): boolean {
    return this.versions.has(key);
  }

  // ------------------------------------------------------------------ event queue

  /**
   * Queue one server event (in arrival order) with its frame ordinal; applied on the next frame.
   * Without an ordinal the event counts as arriving with the newest frame seen so far.
   */
  push(ev: Event, ord?: number): void {
    const o = ord ?? this.lastOrd;
    if (o > this.lastOrd) this.lastOrd = o;
    this.queue.push(ev);
    this.ords.push(o);
    this.schedule();
  }

  /** Events waiting for the next frame (diagnostics, tests). */
  get queued(): number {
    return this.queue.length;
  }

  /** Apply everything queued now (tests, and before synchronous reads that must be current). */
  flush = (): void => {
    this.drain(Infinity, null);
  };

  private schedule(): void {
    if (this.raf || this.timer !== undefined) return;
    const hidden = typeof document !== 'undefined' && document.hidden;
    if (!hidden && typeof requestAnimationFrame === 'function') this.raf = requestAnimationFrame(this.flush);
    this.timer = setTimeout(this.flush, hidden ? 250 : 100);
  }

  /**
   * Apply queued events with ordinal ≤ `limit`, in order. `snapshotOf`: message-level events of
   * that session are dropped (the snapshot about to be applied reflects them).
   */
  private drain(limit: number, snapshotOf: SessionId | null): void {
    if (this.raf && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this.raf);
    clearTimeout(this.timer);
    this.raf = 0;
    this.timer = undefined;
    const q = this.queue;
    const o = this.ords;
    let cut = q.length;
    if (limit !== Infinity) {
      // Ordinals are non-decreasing in queue order: binary search the first one after `limit`.
      let lo = 0;
      let hi = q.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (o[mid]! <= limit) lo = mid + 1;
        else hi = mid;
      }
      cut = lo;
    }
    if (cut === 0) {
      if (q.length) this.schedule();
      return;
    }
    const batch = cut === q.length ? q : q.slice(0, cut);
    const batchOrds = cut === q.length ? o : o.slice(0, cut);
    this.queue = cut === q.length ? [] : q.slice(cut);
    this.ords = cut === q.length ? [] : o.slice(cut);
    if (this.queue.length) this.schedule();

    const now = Date.now();
    const dirty = new Set<StoreKey>();
    const pending = new Map<MessageId, { sid: SessionId; list: PendingDelta[] }>();
    const streamed = new Map<SessionId, Streamed>();
    const materialize = (mid: MessageId) => {
      const p = pending.get(mid);
      if (!p) return;
      pending.delete(mid);
      this.applyDeltas(p.sid, mid, p.list, dirty, streamed);
    };

    for (let i = 0; i < batch.length; i++) {
      const ev = batch[i]!;
      if (!isSessionLevelEvent(ev)) {
        const sid = eventSessionId(ev);
        // Notices are not part of a snapshot: never drop or hold them.
        if (sid !== null && ev.type !== 'notice') {
          if (sid === snapshotOf) continue;
          const e = this.sessions.get(sid);
          if (e && (e.history === 'loading' || this.internals.get(sid)?.holding)) {
            this.hold(sid, ev, batchOrds[i]!);
            continue;
          }
        }
      }
      switch (ev.type) {
        case 'part_delta': {
          if (ev.delta.kind === 'unknown') continue;
          let p = pending.get(ev.message_id);
          if (!p) pending.set(ev.message_id, (p = { sid: ev.session_id, list: [] }));
          const list = p.list;
          let entry: PendingDelta | undefined;
          for (let j = list.length - 1; j >= 0; j--) {
            const c = list[j]!;
            if (c.index === ev.index && c.kind === ev.delta.kind) {
              entry = c;
              break;
            }
          }
          if (entry) entry.chunks.push(ev.delta.text);
          else list.push({ index: ev.index, kind: ev.delta.kind, chunks: [ev.delta.text] });
          continue;
        }
        case 'part_started':
        case 'part_updated':
        case 'message_finished':
          materialize(ev.message_id);
          break;
        case 'message_started':
          materialize(ev.message.id);
          break;
      }
      this.apply(ev, dirty, now);
    }
    for (const mid of [...pending.keys()]) materialize(mid);
    if (streamed.size) this.updateRates(streamed, now, dirty);
    if (dirty.size) this.notify(dirty);
    if (this.eventTaps.size) {
      for (const ev of batch) {
        if (this.replayed.has(ev)) continue;
        for (const cb of this.eventTaps) cb(ev);
      }
    }
  }

  private hold(sid: SessionId, ev: Event, ord: number): void {
    const held = this.inner(sid).held;
    if (held.length < HELD_CAP) held.push({ ev, ord });
  }

  // ------------------------------------------------------------------ bulk setters (client)

  /**
   * Replace the session list (`list_sessions`). Queued events up to `ord` are applied first;
   * later ones stay queued. Sessions missing from the list are removed.
   */
  setSessions(list: readonly Session[], ord: number = Infinity): void {
    this.drain(ord, null);
    const seen = new Set<SessionId>();
    const dirty = new Set<StoreKey>(['sessions', 'perm']);
    const now = Date.now();
    for (const s of list) {
      seen.add(s.id);
      const e = this.sessions.get(s.id);
      if (e) {
        const prev = e.meta.status;
        e.meta = s;
        this.onStatus(e, prev, s.status, now, dirty);
      } else this.sessions.set(s.id, newEntry(s));
      dirty.add(`s:${s.id}`);
      this.reconcileLocal(s.id, s, null, dirty);
    }
    for (const id of [...this.sessions.keys()]) if (!seen.has(id)) this.removeSession(id, dirty);
    if (this.ui.unread.size) {
      const unread = new Set([...this.ui.unread].filter((id) => seen.has(id)));
      if (unread.size !== this.ui.unread.size) {
        this.ui = { ...this.ui, unread };
        dirty.add('ui');
      }
    }
    // A remembered session (last session at startup) that no longer exists: back to Home.
    const { activeSessionId, splitSessionId } = this.ui;
    if ((activeSessionId && !seen.has(activeSessionId)) || (splitSessionId && !seen.has(splitSessionId))) {
      this.ui = {
        ...this.ui,
        activeSessionId: activeSessionId && seen.has(activeSessionId) ? activeSessionId : null,
        splitSessionId: splitSessionId && seen.has(splitSessionId) ? splitSessionId : null,
      };
      dirty.add('ui');
    }
    this.notify(dirty);
  }

  /**
   * Replace a session's history with a snapshot (`get_session`). `ord` = ordinal of the response
   * frame: queued events up to it are applied first, minus this session's message events (the
   * snapshot reflects them); events after it, and held ones after it, land on top next frame.
   * Unchanged messages keep their object identity (no re-render, no re-lex on a resync).
   */
  applySnapshot(snap: SessionSnapshot, ord: number = Infinity): void {
    const sid = snap.session.id;
    this.drain(ord, sid);
    const dirty = new Set<StoreKey>(['sessions', 'perm', `s:${sid}`, `f:${sid}`]);
    const prev = this.sessions.get(sid);
    const e = prev ?? newEntry(snap.session);
    const prevStatus = e.meta.status;
    e.meta = snap.session;
    const msgs = new Map<MessageId, Message>();
    const order: MessageId[] = [];
    for (const m of snap.messages) {
      const old = prev?.msgs.get(m.id);
      const keep = old && sameMessage(old, m) ? old : m;
      if (!msgs.has(m.id)) order.push(m.id);
      msgs.set(m.id, keep);
      if (keep !== old) dirty.add(`m:${m.id}`);
    }
    const dropped: StoreKey[] = [];
    if (prev)
      for (const id of prev.msgs.keys())
        if (!msgs.has(id)) {
          dirty.add(`m:${id}`);
          dropped.push(`m:${id}`);
        }
    if (!prev || !sameIds(prev.order, order)) {
      e.order = order;
      dirty.add(`o:${sid}`);
    }
    e.msgs = msgs;
    e.permissions = snap.pending_permissions;
    // The breakdown as of the snapshot; a later `usage_updated` replaces it. A daemon without one
    // (none yet, or an older daemon) leaves the last known breakdown in place.
    if (snap.context) e.context = snap.context;
    e.history = 'full';
    this.sessions.set(sid, e);
    const wasActive = isActiveStatus(prevStatus);
    this.onStatus(e, prevStatus, snap.session.status, Date.now(), dirty);
    if (isActiveStatus(snap.session.status)) {
      // Turn start/step from the transcript unless this client saw the turn begin.
      const t = deriveTurn(snap.messages);
      if (!prev || !wasActive || e.turnStartedAt === null) e.turnStartedAt = t.startedAt ?? e.turnStartedAt;
      e.step = prev && wasActive ? Math.max(e.step, t.step) : t.step;
      if (!this.daemonReportsActivity && e.activity) e.activity = { ...e.activity, step: e.step, turn_started_at: e.turnStartedAt };
    }
    this.reconcileLocal(sid, snap.session, null, dirty);
    const inner = this.inner(sid);
    const held = inner.held;
    inner.held = [];
    inner.holding = false;
    inner.changed = null;
    this.notify(dirty);
    this.prune(dropped);
    const replay = held.filter((h) => h.ord > ord);
    if (replay.length) {
      for (const h of replay) this.replayed.add(h.ev);
      this.queue = [...replay.map((h) => h.ev), ...this.queue];
      this.ords = [...replay.map((h) => h.ord), ...this.ords];
      this.schedule();
    }
  }

  /**
   * Pending permissions of a session whose history is not loaded (approval tray, sidebar line 2),
   * from a `get_session` response with ordinal `ord` (earlier queued events are applied first).
   * Prefer `applySummary`, which also takes the snapshot's meta.
   */
  setPermissions(sid: SessionId, permissions: PermissionRequest[], ord: number = Infinity): void {
    this.drain(ord, null);
    const e = this.sessions.get(sid);
    if (!e) return;
    e.permissions = permissions;
    this.notify(['perm', 'sessions', `s:${sid}`]);
  }

  /**
   * A `get_session` answer for a session whose history is not loaded (resync of sessions waiting
   * for approval): meta + status + pending permissions at ordinal `ord`; messages, order and
   * history stay as they are. The daemon skips, on this socket, every event the snapshot already
   * reflects (a status change while it was built), so the meta must come from here.
   */
  applySummary(snap: SessionSnapshot, ord: number = Infinity): void {
    this.drain(ord, null);
    const sid = snap.session.id;
    const e = this.sessions.get(sid);
    if (!e) return;
    const dirty = new Set<StoreKey>(['perm', 'sessions', `s:${sid}`]);
    const prev = e.meta.status;
    e.meta = snap.session;
    e.permissions = snap.pending_permissions;
    if (snap.context) e.context = snap.context;
    this.onStatus(e, prev, snap.session.status, Date.now(), dirty);
    this.reconcileLocal(sid, snap.session, null, dirty);
    this.notify(dirty);
  }

  setHistory(sid: SessionId, history: HistoryState): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    if (history !== 'loading') {
      const inner = this.inner(sid);
      inner.held = [];
      inner.holding = false;
    }
    if (e.history === history) return;
    e.history = history;
    this.notify([`s:${sid}`]);
  }

  /**
   * A snapshot request for `sid` is about to be sent: its message events are held until
   * `applySnapshot` (and replayed when newer). A loaded session keeps showing its messages
   * (history stays 'full'); others go to 'loading'.
   */
  beginHistoryLoad(sid: SessionId): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    if (e.history === 'full') this.inner(sid).holding = true;
    else this.setHistory(sid, 'loading');
  }

  /**
   * The snapshot request failed: stop holding. A loaded session keeps its (stale) messages; a
   * never-loaded one goes to `next` ('error', or 'none' when the connection dropped).
   * `discardLoaded`: a re-snapshot of a loaded session failed for good. Its messages miss whatever
   * the dropped held events carried, so they are dropped too and the history goes to `next` (the
   * next open loads it from scratch instead of showing a gapped transcript).
   */
  failHistoryLoad(sid: SessionId, next: 'error' | 'none' = 'error', opts: { discardLoaded?: boolean } = {}): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    const inner = this.inner(sid);
    inner.held = [];
    inner.holding = false;
    if (e.history === 'full' && opts.discardLoaded) {
      this.clearHistory(sid);
      this.setHistory(sid, next);
      return;
    }
    if (e.history !== 'full') this.setHistory(sid, next);
  }

  /** Whether message events of `sid` are being held for a snapshot (tests, diagnostics). */
  isHolding(sid: SessionId): boolean {
    const e = this.sessions.get(sid);
    return !!e && (e.history === 'loading' || !!this.internals.get(sid)?.holding);
  }

  /** Drop a session's loaded messages (unsubscribed: no more events will keep them current). */
  clearHistory(sid: SessionId): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    const had = e.order.length > 0 || e.history !== 'none';
    const dropped = [...e.msgs.keys()];
    e.msgs = new Map();
    e.order = [];
    e.history = 'none';
    const inner = this.inner(sid);
    inner.held = [];
    inner.holding = false;
    inner.changed = null;
    if (had) this.notify([`s:${sid}`, `o:${sid}`, `f:${sid}`, 'sessions']);
    this.prune(dropped.map((id) => `m:${id}` as const));
  }

  setModels(models: ModelInfo[]): void {
    this.models = models;
    this.modelsLoaded = true;
    this.notify(['models']);
  }

  /** A new daemon (or a reconnect): its model list is not known until it answers again, so it is
   * cleared too: the picker then says it is loading until the new list arrives. */
  resetModels(): void {
    if (!this.modelsLoaded && this.models.length === 0) return;
    this.models = [];
    this.modelsLoaded = false;
    this.notify(['models']);
  }

  /** The connected daemon lists `feature` in its hello `features` (behaviour a command cannot probe). */
  hasDaemonFeature(feature: string): boolean {
    return !!this.connection.info.daemon?.features?.includes(feature);
  }

  /** The connected daemon keeps `client_msg_id`s (hello `features`): local sends match their daemon copies exactly. */
  exactClientIds(): boolean {
    return !!this.connection.info.daemon?.features?.includes(FEATURE_CLIENT_MSG_ID);
  }

  setConnection(status: ConnectionStatus, info: ConnectionInfo): void {
    this.connection = { status, info };
    this.notify(['conn']);
  }

  setConfig(config: ConfigView | null): void {
    this.config = config;
    this.notify(['config']);
  }

  setProviders(providers: ProviderStatus[] | null): void {
    this.providers = providers;
    this.notify(['providers']);
  }

  setJobs(jobs: Job[]): void {
    this.jobs.clear();
    for (const j of jobs) this.jobs.set(j.job_id, j);
    this.notify(['jobs']);
  }

  /**
   * One job as a command result reported it (`kill_job`). An exited job is never turned back
   * into a running one by a late result (the `job_exited` event may come first or after).
   */
  upsertJob(job: Job): void {
    const cur = this.jobs.get(job.job_id);
    if (cur && cur.status === 'exited' && job.status !== 'exited') return;
    this.jobs.set(job.job_id, job);
    this.notify(['jobs']);
  }

  /** A command result carried the session's watch (`set_watch` / `clear_watch`; `watch_status` follows). */
  applyWatch(sid: SessionId, watch: WatchStatus | null): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    e.meta = { ...e.meta, meta: withWatch(e.meta.meta, watch) };
    this.notify(['sessions', `s:${sid}`]);
  }

  removeJob(jobId: JobId): void {
    if (this.jobs.delete(jobId)) this.notify(['jobs']);
  }

  setUsageSummary(summary: UsageSummary | null): void {
    this.usageSummary = summary;
    this.notify(['usage']);
  }

  setFeature(cmd: OptionalCommand, supported: boolean): void {
    if (this.features[cmd] === supported) return;
    this.features = { ...this.features, [cmd]: supported };
    this.notify(['features']);
  }

  /** Forget optional-command support (a different daemon answered after a reconnect). */
  resetFeatures(): void {
    if (!Object.keys(this.features).length) return;
    this.features = {};
    this.daemonReportsActivity = false;
    this.notify(['features']);
  }

  /** Mark a compaction of `sid` as started (false: one is already running). */
  startCompacting(sid: SessionId, focus: string | null, startedAt: number = Date.now()): boolean {
    if (this.compacting.has(sid)) return false;
    this.compacting.set(sid, { startedAt, focus });
    this.notify([`s:${sid}`]);
    return true;
  }

  endCompacting(sid: SessionId): void {
    if (this.compacting.delete(sid)) this.notify([`s:${sid}`]);
  }

  setUi(patch: Partial<UiState>): void {
    this.ui = { ...this.ui, ...patch };
    this.notify(['ui', 'sessions']);
  }

  setSettings(settings: AppSettings): void {
    this.settings = settings;
    this.notify(['settings']);
  }

  markRead(sid: SessionId): void {
    this.setUnread(sid, false);
  }

  /**
   * Whether the session panes are on screen (false while Home or Settings replaces them). A turn
   * that ends while they are not shown marks its session unread even if it is the active one.
   */
  setSessionViewShown(shown: boolean): void {
    this.sessionViewShown = shown;
  }

  setWindowHidden(hidden: boolean): void {
    if (this.windowHidden === hidden) return;
    this.windowHidden = hidden;
    if (!hidden) this.markOnScreenRead();
  }

  /** Mark the main and split sessions read, but only if they are actually on screen. */
  markOnScreenRead(): void {
    const { activeSessionId: a, splitSessionId: s } = this.ui;
    if (a && this.isOnScreen(a)) this.markRead(a);
    if (s && this.isOnScreen(s)) this.markRead(s);
  }

  setUnread(sid: SessionId, unread: boolean): void {
    if (this.ui.unread.has(sid) === unread) return;
    const next = new Set(this.ui.unread);
    if (unread) next.add(sid);
    else next.delete(sid);
    this.setUi({ unread: next });
  }

  /** Optimistically patch a session's meta (rename, model, mode) before the daemon confirms. */
  patchSession(sid: SessionId, patch: Partial<Session>): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    e.meta = { ...e.meta, ...patch };
    this.notify(['sessions', `s:${sid}`]);
  }

  // ------------------------------------------------------------------ local queued (optimistic / offline)

  getLocalQueued(sid: SessionId): readonly LocalQueued[] {
    return this.localQueued.get(sid) ?? EMPTY_LOCAL;
  }

  addLocalQueued(item: Omit<LocalQueued, 'localId' | 'createdAt'> & { createdAt?: number }): LocalQueued {
    const entry: LocalQueued = { ...item, localId: `local_${++this.localSeq}`, createdAt: item.createdAt ?? Date.now(), clientMsgId: item.clientMsgId ?? newClientMsgId() };
    this.localQueued.set(item.sessionId, [...this.getLocalQueued(item.sessionId), entry]);
    this.notify([`q:${item.sessionId}`]);
    return entry;
  }

  /** Patch a local entry; returns the updated entry (null when it no longer exists). */
  updateLocalQueued(localId: string, patch: Partial<Omit<LocalQueued, 'localId' | 'sessionId'>>): LocalQueued | null {
    for (const [sid, list] of this.localQueued) {
      const i = list.findIndex((x) => x.localId === localId);
      if (i < 0) continue;
      const next = { ...list[i]!, ...patch };
      const copy = list.slice();
      copy[i] = next;
      this.localQueued.set(sid, copy);
      const dirty = new Set<StoreKey>([`q:${sid}`]);
      // Accepted (or possibly sent) and already visible in the daemon's queue: nothing left to show locally.
      if (next.state === 'sent' || next.maybeSent) this.reconcileLocal(sid, this.sessions.get(sid)?.meta ?? null, null, dirty);
      this.notify(dirty);
      return this.findLocal(localId);
    }
    return null;
  }

  removeLocalQueued(localId: string): void {
    for (const [sid, list] of this.localQueued) {
      const next = list.filter((x) => x.localId !== localId);
      if (next.length === list.length) continue;
      if (next.length) this.localQueued.set(sid, next);
      else this.localQueued.delete(sid);
      this.notify([`q:${sid}`]);
      return;
    }
  }

  findLocal(localId: string): LocalQueued | null {
    for (const list of this.localQueued.values()) {
      const x = list.find((y) => y.localId === localId);
      if (x) return x;
    }
    return null;
  }

  /**
   * Drop accepted local entries once the daemon shows them (in `queued`, or as a started message),
   * and entries whose send outcome is unknown (`maybeSent`) once the daemon's state has the same
   * message (same text and attachments, not older than the entry). Entries with an edit or removal
   * pending are left to the client, which must apply it to the daemon's copy first.
   */
  private reconcileLocal(sid: SessionId, meta: Session | null, started: Message | null, dirty: Set<StoreKey>): void {
    const list = this.localQueued.get(sid);
    if (!list?.length) return;
    const ids = meta ? new Set(meta.queued.map((q) => q.id)) : null;
    const startedId = started?.id ?? null;
    const claimed = new Set(list.map((x) => x.messageId).filter((x): x is MessageId => !!x));
    const startedCopy = started && started.role === 'user' && !claimed.has(started.id) ? { ...sendOf(started), created_at: started.created_at, client_msg_id: started.client_msg_id } : null;
    const exact = this.exactClientIds();
    const next = list.filter((x) => {
      if (x.state === 'sent' && x.messageId !== null && (x.messageId === startedId || ids?.has(x.messageId))) return false;
      if (!x.maybeSent || (x.state !== 'unconfirmed' && x.state !== 'failed') || x.pendingRemove || x.pendingText != null) return true;
      if (meta) {
        const q = meta.queued.find((m) => !claimed.has(m.id) && isCopyOf(m, x, exact));
        if (q) {
          claimed.add(q.id);
          return false;
        }
      }
      if (started && startedCopy && !claimed.has(started.id) && isCopyOf(startedCopy, x, exact)) {
        claimed.add(started.id);
        return false;
      }
      return true;
    });
    if (next.length === list.length) return;
    if (next.length) this.localQueued.set(sid, next);
    else this.localQueued.delete(sid);
    dirty.add(`q:${sid}`);
  }

  // ------------------------------------------------------------------ derived, cached

  /** Files changed by completed edit/write calls in the loaded history (cached per `f:<sid>` version). */
  changedFiles(sid: SessionId): ChangedFile[] {
    const e = this.sessions.get(sid);
    if (!e) return [];
    const inner = this.inner(sid);
    const v = this.version(`f:${sid}`);
    if (inner.changed && inner.changed.version === v) return inner.changed.files;
    const files = e.order.length ? changedFiles(messagesOf(e), e.meta.cwd) : [];
    inner.changed = { version: v, files };
    return files;
  }

  // ------------------------------------------------------------------ apply (mirrors state.rs)

  private apply(ev: Event, dirty: Set<StoreKey>, now: number): void {
    switch (ev.type) {
      case 'session_upserted': {
        const sid = ev.session.id;
        const e = this.sessions.get(sid);
        if (e) {
          const prev = e.meta.status;
          e.meta = ev.session;
          this.onStatus(e, prev, ev.session.status, now, dirty);
        } else this.sessions.set(sid, newEntry(ev.session));
        this.reconcileLocal(sid, ev.session, null, dirty);
        dirty.add('sessions').add(`s:${sid}`);
        return;
      }
      case 'session_deleted':
        this.removeSession(ev.session_id, dirty);
        return;
      case 'session_status': {
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        const prev = e.meta.status;
        e.meta = { ...e.meta, status: ev.status };
        this.onStatus(e, prev, ev.status, now, dirty);
        dirty.add('sessions').add(`s:${ev.session_id}`);
        return;
      }
      case 'usage_updated': {
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        e.meta = { ...e.meta, usage: ev.totals };
        if (ev.context) e.context = ev.context;
        dirty.add('sessions').add(`s:${ev.session_id}`);
        return;
      }
      case 'message_started': {
        const e = this.sessions.get(ev.session_id);
        if (!e || e.history !== 'full') return;
        const m = ev.message;
        const old = e.msgs.get(m.id);
        e.msgs.set(m.id, m);
        if (old) {
          // A re-announced message (step retry) replaces the old one in place.
          if (old.parts.some((p) => p.type === 'tool_call')) dirty.add(`f:${ev.session_id}`);
        } else {
          e.order = [...e.order, m.id];
          dirty.add(`o:${ev.session_id}`);
          if (m.role === 'assistant' && isActiveStatus(e.meta.status)) {
            e.step++;
            e.turnStartedAt ??= m.created_at;
            if (!this.daemonReportsActivity && e.activity) {
              e.activity = { ...e.activity, step: e.step, turn_started_at: e.turnStartedAt };
              dirty.add('sessions').add(`s:${ev.session_id}`);
            }
          }
        }
        this.reconcileLocal(ev.session_id, null, m, dirty);
        dirty.add(`m:${m.id}`);
        return;
      }
      case 'part_started':
      case 'part_updated': {
        const e = this.sessions.get(ev.session_id);
        const m = e?.msgs.get(ev.message_id);
        if (!e || !m) return;
        const before = m.parts[ev.index];
        e.msgs.set(m.id, setPart(m, ev.index, ev.part));
        dirty.add(`m:${m.id}`);
        if (ev.part.type === 'tool_call' || before?.type === 'tool_call') dirty.add(`f:${ev.session_id}`);
        if (ev.part.type === 'tool_call') this.deriveToolActivity(e, ev.part, now, dirty);
        return;
      }
      case 'message_finished': {
        const e = this.sessions.get(ev.session_id);
        const m = e?.msgs.get(ev.message_id);
        if (!e || !m) return;
        e.msgs.set(m.id, finishMessage(m, ev));
        dirty.add(`m:${m.id}`);
        return;
      }
      case 'messages_discarded': {
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        for (const id of ev.message_ids) {
          const m = e.msgs.get(id);
          if (!m || m.discarded) continue;
          e.msgs.set(id, { ...m, discarded: true, removed_at: ev.removed_at ?? null });
          dirty.add(`m:${id}`);
        }
        // A removal can change any turn, also those the transcript does not watch message by message.
        dirty.add(`o:${ev.session_id}`);
        return;
      }
      case 'messages_restored':
      case 'messages_erased': {
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        for (const id of ev.message_ids) {
          const m = e.msgs.get(id);
          if (!m) continue;
          e.msgs.set(id, ev.type === 'messages_restored' ? { ...m, discarded: false, removed_at: null } : { ...m, parts: [] });
          dirty.add(`m:${id}`);
        }
        dirty.add(`o:${ev.session_id}`);
        return;
      }
      case 'permission_requested': {
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        e.permissions = [...e.permissions.filter((r) => r.id !== ev.request.id), ev.request];
        dirty.add('perm').add('sessions').add(`s:${ev.session_id}`);
        return;
      }
      case 'permission_resolved': {
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        const next = e.permissions.filter((r) => r.id !== ev.request_id);
        if (next.length === e.permissions.length) return;
        e.permissions = next;
        dirty.add('perm').add('sessions').add(`s:${ev.session_id}`);
        return;
      }
      case 'notice': {
        const n: Notice = { id: ++this.noticeSeq, session_id: ev.session_id, level: ev.level, message: ev.message, at: now };
        if (ev.session_id) {
          const e = this.sessions.get(ev.session_id);
          if (!e) return;
          e.notices = [...e.notices, n].slice(-NOTICE_CAP);
          dirty.add(`s:${ev.session_id}`);
          if (ev.level === 'error') dirty.add('sessions');
        } else {
          this.globalNotices = [...this.globalNotices, n].slice(-NOTICE_CAP);
          dirty.add('conn');
        }
        return;
      }
      case 'session_activity': {
        const e = this.sessions.get(ev.session_id);
        this.daemonReportsActivity = true;
        if (!e) return;
        const { type: _t, ...activity } = ev;
        e.activity = activity;
        if (activity.last_token_at) e.lastTokenAt = Math.max(e.lastTokenAt ?? 0, activity.last_token_at);
        if (activity.turn_started_at) e.turnStartedAt = activity.turn_started_at;
        if (activity.step) e.step = activity.step;
        dirty.add('sessions').add(`s:${ev.session_id}`);
        return;
      }
      case 'provider_status': {
        const list = this.providers ?? [];
        const i = list.findIndex((p) => p.id === ev.status.id);
        this.providers = i < 0 ? [...list, ev.status] : list.map((p, j) => (j === i ? ev.status : p));
        dirty.add('providers');
        return;
      }
      case 'job_started': {
        // `job_started` always precedes its `job_exited`, but a `kill_job` result may have
        // recorded the exit already: never resurrect an exited job.
        const cur = this.jobs.get(ev.job.job_id);
        if (cur && cur.status === 'exited') return;
        this.jobs.set(ev.job.job_id, ev.job);
        dirty.add('jobs');
        return;
      }
      case 'job_exited':
        this.jobs.set(ev.job.job_id, ev.job);
        dirty.add('jobs');
        return;
      case 'config_updated':
        this.config = ev.config;
        dirty.add('config');
        return;
      case 'watch_status': {
        // The watch lives in the session's meta (`meta.watchguard`); the event carries its newest state.
        const e = this.sessions.get(ev.session_id);
        if (!e) return;
        e.meta = { ...e.meta, meta: withWatch(e.meta.meta, ev.watch) };
        dirty.add('sessions').add(`s:${ev.session_id}`);
        return;
      }
      case 'agent_link': {
        const list = this.agentLinks.get(ev.session_id) ?? [];
        this.agentLinks.set(ev.session_id, [...list, ev.link].slice(-AGENT_LINKS_CAP));
        dirty.add('links');
        return;
      }
      case 'models_updated':
      case 'part_delta':
      case 'unknown':
        return;
    }
  }

  /** The links of a group as `get_agent_group` reported them (the daemon keeps the latest). */
  setAgentLinks(root: SessionId, links: readonly AgentLink[]): void {
    this.agentLinks.set(root, links.slice(-AGENT_LINKS_CAP));
    this.notify(['links']);
  }

  private removeSession(sid: SessionId, dirty: Set<StoreKey>): void {
    const e = this.sessions.get(sid);
    if (!e) return;
    this.sessions.delete(sid);
    this.internals.delete(sid);
    this.deleting.delete(sid);
    // Forgotten after the notify that announces the removal (which re-creates them).
    for (const id of e.msgs.keys()) this.pendingPrune.push(`m:${id}`);
    this.pendingPrune.push(`s:${sid}`, `o:${sid}`, `f:${sid}`, `q:${sid}`);
    if (e.permissions.length) dirty.add('perm');
    dirty.add('sessions').add(`s:${sid}`).add(`o:${sid}`).add(`f:${sid}`);
    if (this.localQueued.delete(sid)) dirty.add(`q:${sid}`);
    if (this.agentLinks.delete(sid)) dirty.add('links');
    const { activeSessionId, splitSessionId, unread } = this.ui;
    if (activeSessionId === sid || splitSessionId === sid || unread.has(sid)) {
      const nextUnread = new Set(unread);
      nextUnread.delete(sid);
      this.ui = {
        activeSessionId: activeSessionId === sid ? null : activeSessionId,
        splitSessionId: splitSessionId === sid ? null : splitSessionId,
        unread: nextUnread,
      };
      dirty.add('ui');
    }
  }

  /** Status transition side effects: turn start, unread when a turn ends off screen, activity. */
  private onStatus(e: SessionEntry, from: SessionStatus, to: SessionStatus, now: number, dirty: Set<StoreKey>): void {
    if (from === to) return;
    const sid = e.meta.id;
    const was = isActiveStatus(from);
    const active = isActiveStatus(to);
    if (!was && active) {
      this.inner(sid).rate.reset();
      // The daemon's activity for THIS turn may have arrived just before the status event: keep it.
      const a = e.activity;
      const fresh = this.daemonReportsActivity && a !== null && a.kind !== 'idle' && a.turn_started_at !== null && Math.abs(now - a.turn_started_at) < 10_000;
      if (fresh) {
        e.turnStartedAt = a.turn_started_at;
        e.step = a.step;
      } else {
        e.turnStartedAt = now;
        e.step = 0;
        // A fresh turn: never show the previous turn's step/elapsed, even when the daemon reports
        // activity (its first `session_activity` for this turn replaces this within ~1 s). The turn
        // start is the stall baseline: no first token for 5 min is a stall, an old token is not.
        e.activity = makeActivity(sid, to === 'awaiting_permission' ? 'waiting' : 'unknown', { turn_started_at: now, last_token_at: now });
      }
    } else if (was && !active) {
      e.turnStartedAt = null;
      if (!this.isOnScreen(sid) && !this.ui.unread.has(sid)) {
        const unread = new Set(this.ui.unread);
        unread.add(sid);
        this.ui = { ...this.ui, unread };
        dirty.add('ui');
      }
      if (e.activity && (e.activity.kind !== 'idle' || e.activity.turn_started_at !== null))
        e.activity = { ...e.activity, kind: 'idle', tool: null, title: null, tokens_per_sec: null, turn_started_at: null };
    } else if (active && !this.daemonReportsActivity) {
      // running ⇄ awaiting_permission
      const kind = to === 'awaiting_permission' ? 'waiting' : 'unknown';
      e.activity = makeActivity(sid, kind, { step: e.step, turn_started_at: e.turnStartedAt, last_token_at: e.lastTokenAt });
    }
    dirty.add('sessions').add(`s:${sid}`);
  }

  private applyDeltas(sid: SessionId, mid: MessageId, list: PendingDelta[], dirty: Set<StoreKey>, streamed: Map<SessionId, Streamed>): void {
    const e = this.sessions.get(sid);
    const m = e?.msgs.get(mid);
    if (!e || !m) return;
    const r = applyPendingDeltas(m, list);
    if (!r) return;
    e.msgs.set(mid, r.message);
    dirty.add(`m:${mid}`);
    // Model tokens only (tool_output is the tool talking, not the model).
    let chars = 0;
    let kind: DeltaKind | null = null;
    let tool: string | null = null;
    let title: string | null = null;
    for (const p of list) {
      if (p.kind === 'tool_output') continue;
      const part = r.message.parts[p.index];
      if (!part || (p.kind === 'tool_input' ? part.type !== 'tool_call' : part.type !== (p.kind === 'text' ? 'text' : 'reasoning'))) continue;
      for (const c of p.chunks) chars += c.length;
      kind = p.kind;
      if (part.type === 'tool_call') {
        tool = part.name;
        title = part.title;
      }
    }
    if (!kind) return;
    const s = streamed.get(sid);
    if (s) {
      s.chars += chars;
      s.kind = kind;
      s.tool = tool ?? s.tool;
      s.title = title ?? s.title;
    } else streamed.set(sid, { chars, kind, tool, title });
  }

  /** Token rate + activity for subscribed sessions (daemon numbers win when it reports activity). */
  private updateRates(streamed: Map<SessionId, Streamed>, now: number, dirty: Set<StoreKey>): void {
    for (const [sid, s] of streamed) {
      const e = this.sessions.get(sid);
      if (!e) continue;
      e.lastTokenAt = now;
      const inner = this.inner(sid);
      const tps = inner.rate.add(s.chars, now);
      if (this.daemonReportsActivity) continue;
      const kind = s.kind === 'reasoning' ? 'thinking' : s.kind === 'text' ? 'text' : 'tool';
      const prev = e.activity;
      // The first measured rate shows at once (not after the 1 s throttle).
      const changed = !prev || prev.kind !== kind || (kind === 'tool' && prev.tool !== s.tool) || (prev.tokens_per_sec === null && tps > 0);
      if (!changed && now - inner.activityAt < ACTIVITY_THROTTLE_MS) continue;
      inner.activityAt = now;
      e.activity = makeActivity(sid, kind, {
        tool: kind === 'tool' ? s.tool : null,
        title: kind === 'tool' ? s.title : null,
        tokens_per_sec: tps > 0 ? Math.round(tps * 10) / 10 : (prev?.tokens_per_sec ?? null),
        step: e.step,
        turn_started_at: e.turnStartedAt,
        last_token_at: now,
      });
      dirty.add('sessions').add(`s:${sid}`);
    }
  }

  private deriveToolActivity(e: SessionEntry, part: Extract<Part, { type: 'tool_call' }>, now: number, dirty: Set<StoreKey>): void {
    if (this.daemonReportsActivity) return;
    const live = part.state === 'running' || part.state === 'streaming' || part.state === 'pending' || part.state === 'awaiting_permission';
    const prev = e.activity;
    if (live) {
      if (prev && prev.kind === 'tool' && prev.tool === part.name && prev.title === part.title) return;
      e.activity = makeActivity(e.meta.id, 'tool', {
        tool: part.name,
        title: part.title,
        step: e.step,
        turn_started_at: e.turnStartedAt ?? part.started_at ?? now,
        last_token_at: prev?.last_token_at ?? e.lastTokenAt,
      });
    } else if (prev && prev.kind === 'tool' && prev.tool === part.name && isActiveStatus(e.meta.status)) {
      // The tool finished: the model is up again (kind becomes thinking/text on its next token).
      e.activity = { ...prev, kind: 'unknown', tool: null, title: null };
    } else return;
    this.inner(e.meta.id).activityAt = now;
    dirty.add('sessions').add(`s:${e.meta.id}`);
  }

  private isOnScreen(sid: SessionId): boolean {
    const visible = typeof document === 'undefined' || document.visibilityState !== 'hidden';
    return visible && !this.windowHidden && this.sessionViewShown && (this.ui.activeSessionId === sid || this.ui.splitSessionId === sid);
  }

  private inner(sid: SessionId): Internals {
    let x = this.internals.get(sid);
    if (!x) this.internals.set(sid, (x = { held: [], holding: false, rate: new RateMeter(), activityAt: 0, changed: null }));
    return x;
  }
}

function newEntry(meta: Session): SessionEntry {
  return {
    meta,
    order: [],
    msgs: new Map(),
    permissions: [],
    history: 'none',
    context: null,
    activity: null,
    notices: [],
    lastTokenAt: null,
    turnStartedAt: null,
    step: 0,
  };
}

/** Loaded messages of an entry in transcript order. */
export function messagesOf(e: SessionEntry): Message[] {
  const out: Message[] = [];
  for (const id of e.order) {
    const m = e.msgs.get(id);
    if (m) out.push(m);
  }
  return out;
}

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

/** Structural equality of two messages (re-snapshot identity reuse). */
export function sameMessage(a: Message, b: Message): boolean {
  if (a === b) return true;
  if (
    a.id !== b.id ||
    a.seq !== b.seq ||
    a.role !== b.role ||
    a.origin !== b.origin ||
    a.created_at !== b.created_at ||
    a.model !== b.model ||
    a.finish !== b.finish ||
    a.error !== b.error ||
    (a.finished_at ?? null) !== (b.finished_at ?? null) ||
    !!a.discarded !== !!b.discarded ||
    a.parts.length !== b.parts.length ||
    !sameJson(a.usage, b.usage)
  )
    return false;
  for (let i = 0; i < a.parts.length; i++) if (!samePart(a.parts[i]!, b.parts[i]!)) return false;
  return true;
}

function samePart(a: Part, b: Part): boolean {
  if (a.type !== b.type) return false;
  switch (a.type) {
    case 'text':
      return a.text === (b as typeof a).text;
    case 'reasoning':
      return a.text === (b as typeof a).text && a.duration_ms === (b as typeof a).duration_ms;
    case 'tool_call': {
      const c = b as typeof a;
      return (
        a.call_id === c.call_id &&
        a.name === c.name &&
        a.state === c.state &&
        a.title === c.title &&
        a.started_at === c.started_at &&
        a.ended_at === c.ended_at &&
        a.input === c.input &&
        (a.output === c.output || (a.output !== null && c.output !== null && a.output.content === c.output.content && sameJson(a.output, c.output)))
      );
    }
    case 'attachment':
      return sameJson(a.attachment, (b as typeof a).attachment);
    default:
      return true;
  }
}

function sameJson(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  return JSON.stringify(a) === JSON.stringify(b);
}

/** The process-wide store. */
export const store = new AppStore();
