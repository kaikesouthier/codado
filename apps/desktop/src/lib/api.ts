/**
 * THE store/hook API for UI code (SHARED CONTRACT, foundation). UI lanes import only from here
 * (plus pure helpers in ./format, ./tools, ./derive, ./markdown, ./highlight, ./uiState).
 * The data lane may optimize or complete the implementations but must keep these signatures.
 *
 * Reading: hooks built on `useSyncExternalStore` over the store in ./store/store.ts. Each hook
 * subscribes to the narrowest key, so a streaming token re-renders only that message's row.
 * Writing: async actions that send daemon commands; they reject with `ProtocolError`
 * (`.code`), and optional commands (PROTOCOL_ADDITIONS) resolve `null` / hide via `useFeature`
 * when the daemon does not support them.
 */
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { agentMetaOf, bySpawn, costWithAgents, isAgentSession, isHiddenSession, isSubagentJob, type CostWithAgents } from './agents';
import { AttachmentDrafts, placeholderMeta, useDrafts, type AttachmentDraft, type AttachmentInput, type AttachmentOptions } from './attachments';
import { getBridge, type AppSettings, type BridgePickedFile, type ConnectionInfo, type ConnectionStatus, type DaemonRestartPlan, type DaemonRestartResult, type RequestOptions, type RestartDaemonResult } from './bridge';
import { client, Client, COMPACT_TIMEOUT_MS } from './client';
import { canRetryTurn, sessionGlyph, sessionLine2, turnDurationMs, type Line2, type StatusGlyphKind } from './derive';
import { readMcpResource } from './mcp';
import { baseName, displayPath, findModel, recencyGroup, sshHost, type RecencyGroup } from './format';
import type {
  AgentGroup,
  AgentLink,
  AgentMeta,
  AgentOptions,
  AgentWorktreeDiff,
  AllowRule,
  AttachmentId,
  AttachmentMeta,
  CompactionState,
  CompactSessionResult,
  DiscardMessagesResult,
  DiscardScope,
  EraseMessagesResult,
  FileRewindPreview,
  FileRewindRecord,
  ForkPosition,
  ForkSessionResult,
  PromptHelperResult,
  RestoreMessagesResult,
  RewindFilesResult,
  ConfigPatch,
  ConfigView,
  ContextBreakdown,
  Delivery,
  Effort,
  Event,
  Job,
  ListFilesResult,
  Message,
  MessageId,
  MessageOrigin,
  ModelInfo,
  ModelRef,
  OptionalCommand,
  Part,
  PermissionDecision,
  PermissionMode,
  PermissionRequest,
  ProviderStatus,
  QueuedMessage,
  SearchHit,
  SendResult,
  Session,
  SessionActivity,
  SessionId,
  SearchEngineStatus,
  LspStatusResult,
  DesktopActivityResult,
  SetApiKeyResult,
  SetSearchKeyResult,
  TestSearchEngineResult,
  BrowserLoginsResult,
  BrowserStatusResult,
  BrowserInputEvent,
  BrowserViewState,
  TerminalInfo,
  TerminalListResult,
  AgentType,
  AgentTypesResult,
  AgentTypeView,
  ListMemoriesResult,
  MemoryKind,
  MemoryNote,
  RevealBrowserLoginResult,
  SetSolverKeyResult,
  TestSolverResult,
  ProviderPreset,
  AddProviderResult,
  ProviderEdit,
  UpdateProviderResult,
  TestProviderResult,
  UsageSummary,
  WatchSettings,
  WatchStatus,
  WorkspaceInfo,
  WorktreeAction,
  ResolveWorktreeResult,
} from './protocol/types';
import { FileSearch, fileSearchStateFor, scalarRangesToUtf16, SessionSearch, sessionSearchStateFor, type FileSearchState, type FileSearchWhere, type SessionSearchState } from './search';
import { compareSessions, orderProjectGroups, recencyTime, type SessionSort } from './sessionOrder';
import { getUiValue, setUiValue, useUiValue } from './uiState';
import { agentOptionsFromMeta, compactionFromMeta, fileRewindsFromMeta, forkFromMeta, ProtocolError, watchFromMeta } from './protocol/schemas';
import { isCopyOf, messagesOf, store, type CompactingState, type HistoryState, type LocalQueued, type Notice, type StoreKey } from './store/store';
import { changedFiles, type ChangedFile } from './tools';

export type { Line2, StatusGlyphKind } from './derive';
export type { CompactingState, HistoryState, Notice } from './store/store';
export type { ChangedFile } from './tools';
export type { CostWithAgents } from './agents';
export type { AttachmentDraft, AttachmentDraftKind, AttachmentDraftStatus, AttachmentInput } from './attachments';
export type { FileSearchState, FileSearchWhere, SessionSearchState, SearchStatus } from './search';
export { estimateComposerTokens, estimateAttachmentTokens, attachmentKind } from './attachments';
export { canRetryTurn, endedByRestart, turnDurationMs } from './derive';

// =============================================================================================
// internals

function sameArray(a: readonly unknown[], b: readonly unknown[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (!Object.is(a[i], b[i])) return false;
  return true;
}

/**
 * Subscribe to store keys and compute a value, recomputed only when one of the keys' versions or
 * `deps` change (stable identity otherwise, as `useSyncExternalStore` requires).
 */
export function useStoreValue<T>(keys: readonly StoreKey[], compute: () => T, deps: readonly unknown[] = []): T {
  const keyStr = keys.join('\u0000');
  const cache = useRef<{ keyStr: string; versions: number[]; deps: readonly unknown[]; value: T } | null>(null);
  const keysRef = useRef(keys);
  keysRef.current = keys;
  const subscribe = useCallback((cb: () => void) => store.subscribeMany(keysRef.current, cb), [keyStr]);
  const getSnapshot = (): T => {
    const c = cache.current;
    if (c && c.keyStr === keyStr && sameArray(c.deps, deps)) {
      let same = true;
      for (let i = 0; i < keys.length; i++) {
        if (c.versions[i] !== store.version(keys[i]!)) {
          same = false;
          break;
        }
      }
      if (same) return c.value;
    }
    const versions = keys.map((k) => store.version(k));
    const value = compute();
    cache.current = { keyStr, versions, deps, value };
    return value;
  };
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

const EMPTY_IDS: readonly MessageId[] = Object.freeze([]);
const EMPTY_PERMS: readonly PermissionRequest[] = Object.freeze([]);
const EMPTY_NOTICES: readonly Notice[] = Object.freeze([]);
const EMPTY_FILES: readonly ChangedFile[] = Object.freeze([]);
const NO_KEYS: readonly StoreKey[] = Object.freeze([]);

// =============================================================================================
// connection, settings, clock

export interface ConnectionView {
  status: ConnectionStatus;
  info: ConnectionInfo;
}

/** Daemon connection status + info (banner, status bar). */
export function useConnection(): ConnectionView {
  return useStoreValue(['conn'], () => store.connection);
}

/** Global (session-less) notices from the daemon. */
export function useGlobalNotices(): readonly Notice[] {
  return useStoreValue(['conn'], () => store.globalNotices);
}

/**
 * Whether an optional command (PROTOCOL_ADDITIONS) is supported: true, false (older daemon:
 * hide the dependent UI) or undefined (not probed yet: render optimistically or a skeleton).
 */
export function useFeature(cmd: OptionalCommand): boolean | undefined {
  return useStoreValue(['features'], () => store.features[cmd]);
}

/** App-level preferences (theme, density, zoom, …). */
export function useAppSettings(): AppSettings {
  return useStoreValue(['settings'], () => store.settings);
}

/** Persist a settings patch through the bridge (store updates when the bridge confirms). */
export async function setAppSettings(patch: Partial<AppSettings>): Promise<AppSettings> {
  const next = await getBridge().setSettings(patch);
  store.setSettings(next);
  return next;
}

const clock = {
  now: Date.now(),
  listeners: new Map<number, { set: Set<() => void>; timer: ReturnType<typeof setInterval>; now: number }>(),
};

/** A ticking clock for elapsed times ("Running · 4m 12s"). One shared timer per interval. */
export function useNow(intervalMs = 1000): number {
  const subscribe = useCallback(
    (cb: () => void) => {
      let slot = clock.listeners.get(intervalMs);
      if (!slot) {
        const s = { set: new Set<() => void>(), timer: 0 as unknown as ReturnType<typeof setInterval>, now: Date.now() };
        s.timer = setInterval(() => {
          s.now = Date.now();
          s.set.forEach((f) => f());
        }, intervalMs);
        clock.listeners.set(intervalMs, (slot = s));
      }
      slot.set.add(cb);
      return () => {
        const sl = clock.listeners.get(intervalMs);
        if (!sl) return;
        sl.set.delete(cb);
        if (!sl.set.size) {
          clearInterval(sl.timer);
          clock.listeners.delete(intervalMs);
        }
      };
    },
    [intervalMs],
  );
  const get = () => clock.listeners.get(intervalMs)?.now ?? clock.now;
  return useSyncExternalStore(subscribe, get, get);
}

/** Observe every applied server event (toasts, OS notifications, live region). */
export function useServerEvents(cb: (ev: Event) => void): void {
  const ref = useRef(cb);
  ref.current = cb;
  useEffect(() => store.tap((ev) => ref.current(ev)), []);
}

// =============================================================================================
// sessions

/** All sessions, most recently updated first. */
export function useSessions(): readonly Session[] {
  return useStoreValue(['sessions'], () => [...store.sessions.values()].map((e) => e.meta).filter((m) => listed(m)).sort((a, b) => b.updated_at - a.updated_at));
}

/** Whether a session appears in lists: not a hidden helper, and not one the user is deleting. */
function listed(m: Session): boolean {
  return !isHiddenSession(m) && !store.isDeleting(m.id);
}

export interface SessionRowModel {
  session: Session;
  glyph: StatusGlyphKind;
  /** Sidebar line 2, or null for idle + read rows (one line). */
  line2: Line2 | null;
  unread: boolean;
  /** Open in the main pane or the split pane. */
  open: boolean;
  pendingPermissions: number;
  /** The parent session when this session is one of its agents (`parent_id` + `meta.agent`), else null. */
  agentOf: SessionId | null;
}

export interface SessionGroupModel {
  key: string;
  kind: 'project' | 'recency';
  /** Project name (basename of cwd) or "Today" / "Yesterday" / "Previous 7 days" / "Older". */
  label: string;
  /** Display path ("~/Documents/codado") for project groups. */
  path: string | null;
  cwd: string | null;
  sshHost: string | null;
  /** Top-level rows (agents are nested under their parent in `agents`). */
  rows: SessionRowModel[];
  /**
   * Agents of the rows (and of those agents) by parent id, in spawn order; only parents with
   * agents that pass the filter have an entry. An agent whose parent is not listed is a row.
   */
  agents: Readonly<Record<SessionId, readonly SessionRowModel[]>>;
}

export interface SessionListFilter {
  /**
   * Default 'all'. Active = running, needs you or stalled; error = in error (the status bar's
   * filter). A parent stays listed when one of its agents matches (the agent nested under it).
   */
  /** `archived` shows only archived sessions; every other view leaves them out. */
  view?: 'all' | 'active' | 'unread' | 'error' | 'archived';
  /** Default 'project'. */
  groupBy?: 'project' | 'recency';
  /** Default 'activity'; the sidebar passes the user's choice (see ./sessionOrder). */
  sort?: SessionSort;
  /** Case-insensitive title filter. */
  query?: string;
}

export interface SessionCounts {
  all: number;
  active: number;
  unread: number;
  running: number;
  needsYou: number;
  error: number;
  /** Archived top-level sessions; the other counters leave them out. */
  archived: number;
}

const ACTIVE_GLYPHS: ReadonlySet<StatusGlyphKind> = new Set(['running', 'needs_you', 'stalled']);
const RECENCY_LABEL: Record<RecencyGroup, string> = { today: 'Today', yesterday: 'Yesterday', week: 'Previous 7 days', older: 'Older' };

function sameLine2(a: Line2 | null, b: Line2 | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.kind === b.kind && a.text === b.text && a.code === b.code && a.suffix === b.suffix && a.tone === b.tone;
}

/** Row models shared by every list/counter hook; unchanged rows keep identity (memoized rows skip). */
const rowsMemo: { key: string; rows: SessionRowModel[]; byId: Map<SessionId, SessionRowModel> } = { key: '', rows: [], byId: new Map() };

function buildRows(now: number): SessionRowModel[] {
  const key = `${store.version('sessions')}|${store.version('ui')}|${now}`;
  if (rowsMemo.key === key) return rowsMemo.rows;
  const { unread, activeSessionId, splitSessionId } = store.ui;
  const byId = new Map<SessionId, SessionRowModel>();
  const rows: SessionRowModel[] = [];
  for (const e of store.sessions.values()) {
    if (!listed(e.meta)) continue;
    const sid = e.meta.id;
    const isUnread = unread.has(sid);
    const glyph = sessionGlyph(e, isUnread, now);
    const line2 = sessionLine2(e, glyph, now, glyph === 'unread' && e.history === 'full' ? store.changedFiles(sid) : undefined);
    const open = sid === activeSessionId || sid === splitSessionId;
    const agentOf = agentMetaOf(e.meta) ? e.meta.parent_id : null;
    const prev = rowsMemo.byId.get(sid);
    const row =
      prev &&
      prev.session === e.meta &&
      prev.glyph === glyph &&
      prev.unread === isUnread &&
      prev.open === open &&
      prev.pendingPermissions === e.permissions.length &&
      prev.agentOf === agentOf &&
      sameLine2(prev.line2, line2)
        ? prev
        : { session: e.meta, glyph, line2, unread: isUnread, open, pendingPermissions: e.permissions.length, agentOf };
    byId.set(sid, row);
    rows.push(row);
  }
  rows.sort((a, b) => b.session.updated_at - a.session.updated_at);
  rowsMemo.key = key;
  rowsMemo.rows = rows;
  rowsMemo.byId = byId;
  return rows;
}

/**
 * The clock row models are built against: every second while a session runs (line 2 shows the
 * turn's elapsed time), every 15 s otherwise (stalls, relative times). `useSessionList` and
 * `useSessionCounts` must share it: the row memo is keyed by `now`. Unchanged rows (and groups)
 * keep identity, so only the running rows re-render each second.
 */
function useRowsClock(): number {
  const anyRunning = useStoreValue(['sessions'], () => {
    for (const e of store.sessions.values()) if (e.meta.status === 'running' && listed(e.meta)) return true;
    return false;
  });
  return useNow(anyRunning ? 1_000 : 15_000);
}

function sameAgents(a: SessionGroupModel['agents'], b: SessionGroupModel['agents']): boolean {
  const ka = Object.keys(a);
  if (ka.length !== Object.keys(b).length) return false;
  return ka.every((k) => !!b[k] && sameArray(a[k]!, b[k]!));
}

/** Reuse the previous groups (and list) when their rows are the same objects in the same order. */
function stableGroups(next: SessionGroupModel[], prev: readonly SessionGroupModel[]): SessionGroupModel[] {
  const byKey = new Map(prev.map((g) => [g.key, g]));
  let same = next.length === prev.length;
  const out = next.map((g, i) => {
    const p = byKey.get(g.key);
    const reuse = p && p.label === g.label && p.path === g.path && sameArray(p.rows, g.rows) && sameAgents(p.agents, g.agents) ? p : g;
    if (reuse !== prev[i]) same = false;
    return reuse;
  });
  return same ? (prev as SessionGroupModel[]) : out;
}

/** Sidebar groups (DESIGN.md §6.2) with row models (glyph + line 2). Re-evaluates every second while a session runs, else every 15 s. */
export function useSessionList(filter: SessionListFilter = {}): SessionGroupModel[] {
  const now = useRowsClock();
  const prevGroups = useRef<SessionGroupModel[]>([]);
  const view = filter.view ?? 'all';
  const groupBy = filter.groupBy ?? 'project';
  const sort = filter.sort ?? 'activity';
  const query = (filter.query ?? '').trim().toLowerCase();
  return useStoreValue(
    ['sessions', 'ui'],
    () => {
      const matches = (r: SessionRowModel) =>
        (view === 'archived'
          ? !!r.session.archived_at
          : !r.session.archived_at &&
            (view === 'active' ? ACTIVE_GLYPHS.has(r.glyph) : view === 'unread' ? r.unread : view === 'error' ? r.glyph === 'error' : true)) &&
        (!query || r.session.title.toLowerCase().includes(query));
      const { top, children } = nestAgents(buildRows(now));
      // `buildRows` is newest activity first, which is also the 'activity' sort.
      const compare = compareSessions(sort);
      const sorted = sort === 'activity' ? top : [...top].sort((a, b) => compare(a.session, b.session));
      const groups = new Map<string, SessionGroupModel & { agents: Record<SessionId, readonly SessionRowModel[]> }>();
      for (const r of sorted) {
        // A row stays when it matches, or when one of its agents does (shown under it).
        const agents: Record<SessionId, SessionRowModel[]> = {};
        if (!keepWithAgents(r, children, matches, agents, new Set())) continue;
        const key = groupBy === 'project' ? r.session.cwd : recencyGroup(recencyTime(r.session, sort), now);
        let g = groups.get(key);
        if (!g) {
          g =
            groupBy === 'project'
              ? { key, kind: 'project', label: baseName(r.session.cwd) || r.session.cwd, path: displayPath(r.session.cwd), cwd: r.session.cwd, sshHost: sshHost(r.session.cwd), rows: [], agents: {} }
              : { key, kind: 'recency', label: RECENCY_LABEL[key as RecencyGroup], path: null, cwd: null, sshHost: null, rows: [], agents: {} };
          groups.set(key, g);
        }
        g.rows.push(r);
        Object.assign(g.agents, agents);
      }
      let list = [...groups.values()];
      if (groupBy === 'project' && sort !== 'activity') list = orderProjectGroups(list, top.map((r) => r.session));
      if (groupBy === 'recency') {
        const order: RecencyGroup[] = ['today', 'yesterday', 'week', 'older'];
        list.sort((a, b) => order.indexOf(a.key as RecencyGroup) - order.indexOf(b.key as RecencyGroup));
      }
      const stable = stableGroups(list, prevGroups.current);
      prevGroups.current = stable;
      return stable;
    },
    [now, view, groupBy, query, sort],
  );
}

/**
 * Rows split into top-level rows (sessions, and agents whose parent is not listed) and agents by
 * parent id in spawn order. Agents stay rows of `buildRows` (glyphs, counts).
 */
function nestAgents(rows: readonly SessionRowModel[]): { top: SessionRowModel[]; children: Map<SessionId, SessionRowModel[]> } {
  const ids = new Set(rows.map((r) => r.session.id));
  const top: SessionRowModel[] = [];
  const children = new Map<SessionId, SessionRowModel[]>();
  for (const r of rows) {
    const p = r.agentOf;
    if (p && p !== r.session.id && ids.has(p)) {
      let list = children.get(p);
      if (!list) children.set(p, (list = []));
      list.push(r);
    } else top.push(r);
  }
  for (const list of children.values()) list.sort((a, b) => bySpawn(a.session, b.session));
  return { top, children };
}

/** Whether `r` passes the filter itself or through an agent below it; fills `out` with the agents shown per parent. */
function keepWithAgents(
  r: SessionRowModel,
  children: ReadonlyMap<SessionId, readonly SessionRowModel[]>,
  matches: (r: SessionRowModel) => boolean,
  out: Record<SessionId, SessionRowModel[]>,
  seen: Set<SessionId>,
): boolean {
  const id = r.session.id;
  if (seen.has(id)) return false;
  seen.add(id);
  const kids = (children.get(id) ?? []).filter((k) => keepWithAgents(k, children, matches, out, seen));
  if (kids.length) out[id] = kids;
  return kids.length > 0 || matches(r);
}

/** Counters for the sidebar filter segment and the status bar. `all` counts top-level sessions; the others count agents too. */
export function useSessionCounts(): SessionCounts {
  const now = useRowsClock();
  const counts = useStoreValue(
    ['sessions', 'ui'],
    () => {
      const c: SessionCounts = { all: 0, active: 0, unread: 0, running: 0, needsYou: 0, error: 0, archived: 0 };
      const rows = buildRows(now);
      const ids = new Set(rows.map((r) => r.session.id));
      for (const r of rows) {
        const top = !r.agentOf || !ids.has(r.agentOf);
        if (r.session.archived_at) {
          if (top) c.archived++;
          continue;
        }
        if (top) c.all++;
        if (ACTIVE_GLYPHS.has(r.glyph)) c.active++;
        if (r.unread) c.unread++;
        if (r.glyph === 'running' || r.glyph === 'stalled') c.running++;
        if (r.glyph === 'needs_you') c.needsYou++;
        if (r.glyph === 'error') c.error++;
      }
      return c;
    },
    [now],
  );
  // Same numbers → same object (consumers can depend on it).
  const prev = useRef(counts);
  const p = prev.current;
  if (p !== counts && (p.all !== counts.all || p.active !== counts.active || p.unread !== counts.unread || p.running !== counts.running || p.needsYou !== counts.needsYou || p.archived !== counts.archived || p.error !== counts.error)) prev.current = counts;
  return prev.current;
}

/** The session in the main pane (null = Home / empty state). */
export function useActiveSessionId(): SessionId | null {
  return useStoreValue(['ui'], () => store.ui.activeSessionId);
}

/** Open a session in the main pane (subscribes + loads its history; marks it read). */
export function setActiveSession(sid: SessionId | null): void {
  if (store.ui.activeSessionId !== sid) store.setUi({ activeSessionId: sid });
  if (sid) {
    store.markRead(sid);
    void client.openSession(sid).catch((e) => console.warn('[codado] open session failed', e));
    void getBridge()
      .setSettings({ lastSessionId: sid })
      .catch(() => {});
  }
}

/** The session in the split pane, or null when not split. */
export function useSplitSessionId(): SessionId | null {
  return useStoreValue(['ui'], () => store.ui.splitSessionId);
}

export function setSplitSession(sid: SessionId | null): void {
  if (store.ui.splitSessionId !== sid) store.setUi({ splitSessionId: sid });
  if (sid) {
    store.markRead(sid);
    void client.openSession(sid).catch((e) => console.warn('[codado] open split session failed', e));
  }
}

/** Session meta (title, model, status, usage, queued, todos…); re-renders on that session's changes only. */
export function useSession(sid: SessionId | null | undefined): Session | undefined {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => (sid ? store.sessions.get(sid)?.meta : undefined), [sid]);
}

/** History load state of a session: 'none' | 'loading' | 'full' | 'error'. During a resync a loaded session stays 'full' (stale messages remain visible until the new snapshot swaps in). */
export function useSessionHistory(sid: SessionId | null | undefined): HistoryState {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => (sid ? store.sessions.get(sid)?.history ?? 'none' : 'none'), [sid]);
}

export function useUnread(sid: SessionId): boolean {
  return useStoreValue(['ui'], () => store.ui.unread.has(sid), [sid]);
}

export function markRead(sid: SessionId): void {
  store.markRead(sid);
}

/** Row menu "Mark as unread" / "Mark as read". Unread is per window (persisted locally). */
export function setUnread(sid: SessionId, unread: boolean): void {
  store.setUnread(sid, unread);
}

/** Live activity (thinking / tool / tok/s / step / turn start) or null. */
export function useActivity(sid: SessionId | null | undefined): SessionActivity | null {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => (sid ? store.sessions.get(sid)?.activity ?? null : null), [sid]);
}

export interface TurnInfo {
  /** Epoch ms the current turn started (header state pill elapsed), or null when unknown. */
  startedAt: number | null;
  /** Requests (steps) in the current turn. */
  step: number;
}

/** Current turn of a running session (daemon activity when reported, else derived); null when not running. */
export function useTurn(sid: SessionId | null | undefined): TurnInfo | null {
  const value = useStoreValue(
    sid ? [`s:${sid}`] : NO_KEYS,
    () => {
      const e = sid ? store.sessions.get(sid) : undefined;
      if (!e || (e.meta.status !== 'running' && e.meta.status !== 'awaiting_permission')) return null;
      return `${e.activity?.turn_started_at ?? e.turnStartedAt ?? ''}|${e.activity?.step || e.step}`;
    },
    [sid],
  );
  return useMemoTurn(value);
}

function useMemoTurn(v: string | null): TurnInfo | null {
  const ref = useRef<{ v: string | null; t: TurnInfo | null }>({ v: null, t: null });
  if (ref.current.v !== v) {
    if (v === null) ref.current = { v, t: null };
    else {
      const [s, step] = v.split('|');
      ref.current = { v, t: { startedAt: s ? Number(s) : null, step: Number(step) || 0 } };
    }
  }
  return ref.current.t;
}

/** Estimated live-context breakdown from `usage_updated.context` (null until the daemon sends one). */
export function useContextBreakdown(sid: SessionId | null | undefined): ContextBreakdown | null {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => (sid ? store.sessions.get(sid)?.context ?? null : null), [sid]);
}

/** Inline notices of a session (retries, slow provider), newest last. */
export function useNotices(sid: SessionId | null | undefined): readonly Notice[] {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => (sid ? store.sessions.get(sid)?.notices ?? EMPTY_NOTICES : EMPTY_NOTICES), [sid]);
}

// =============================================================================================
// transcript

/** Message ids of a session in transcript order. Stable array until a message is added/removed. */
export function useMessageIds(sid: SessionId | null | undefined): readonly MessageId[] {
  const subscribe = useCallback((cb: () => void) => (sid ? store.subscribe(`o:${sid}`, cb) : () => {}), [sid]);
  const get = () => (sid ? store.sessions.get(sid)?.order ?? EMPTY_IDS : EMPTY_IDS);
  return useSyncExternalStore(subscribe, get, get);
}

/** One message; a new object whenever it changes (per-message subscription). */
export function useMessage(sid: SessionId, mid: MessageId): Message | undefined {
  const subscribe = useCallback((cb: () => void) => store.subscribe(`m:${mid}`, cb), [mid]);
  const get = () => store.sessions.get(sid)?.msgs.get(mid);
  return useSyncExternalStore(subscribe, get, get);
}

/** One part of a message; identity is stable while that part does not change. */
export function usePart(sid: SessionId, mid: MessageId, index: number): Part | undefined {
  const subscribe = useCallback((cb: () => void) => store.subscribe(`m:${mid}`, cb), [mid]);
  const get = () => store.sessions.get(sid)?.msgs.get(mid)?.parts[index];
  return useSyncExternalStore(subscribe, get, get);
}

/** Non-reactive read of a message (estimators, copy handlers). */
export function getMessage(sid: SessionId, mid: MessageId): Message | undefined {
  return store.sessions.get(sid)?.msgs.get(mid);
}

/** All loaded messages of a session in order (non-reactive; for copy/export/find). */
export function getMessages(sid: SessionId): Message[] {
  const e = store.sessions.get(sid);
  return e ? messagesOf(e) : [];
}

/** The assistant message currently streaming in this session, or null. */
export function useLiveMessageId(sid: SessionId | null | undefined): MessageId | null {
  // The last message's own key too: `message_finished` touches only `m:<id>`. The value is an id
  // (or null), so streaming tokens recompute it but never re-render the caller.
  const e = sid ? store.sessions.get(sid) : undefined;
  const lastId = e?.order[e.order.length - 1];
  return useStoreValue(
    sid ? (lastId ? [`o:${sid}`, `s:${sid}`, `m:${lastId}`] : [`o:${sid}`, `s:${sid}`]) : NO_KEYS,
    () => {
      const e = sid ? store.sessions.get(sid) : undefined;
      if (!e || (e.meta.status !== 'running' && e.meta.status !== 'awaiting_permission')) return null;
      const last = e.order[e.order.length - 1];
      const m = last ? e.msgs.get(last) : undefined;
      return m && m.role === 'assistant' && m.finish === null ? m.id : null;
    },
    [sid],
  );
}

/**
 * Whether the session's last turn can be run again with `retry_turn` (it failed, was stopped, or
 * ended with tool results the model has not seen) and the daemon has the command. False while a
 * turn runs and after a completed turn (then "Retry" means sending the prompt again, which
 * `retryTurn` does by itself). Recomputed on status and message changes only.
 */
export function useCanRetryTurn(sid: SessionId | null | undefined): boolean {
  const e = sid ? store.sessions.get(sid) : undefined;
  const lastId = e?.order[e.order.length - 1];
  return useStoreValue(
    sid ? (lastId ? [`o:${sid}`, `s:${sid}`, `m:${lastId}`, 'features'] : [`o:${sid}`, `s:${sid}`, 'features']) : NO_KEYS,
    () => {
      const e = sid ? store.sessions.get(sid) : undefined;
      if (!e || store.features.retry_turn === false) return false;
      return canRetryTurn(e.meta.status, messagesTail(e));
    },
    [sid],
  );
}

/** The messages from the last user message on (what `canRetryTurn` looks at). */
function messagesTail(e: { order: readonly MessageId[]; msgs: ReadonlyMap<MessageId, Message> }): Message[] {
  const out: Message[] = [];
  for (let i = e.order.length - 1; i >= 0; i--) {
    const m = e.msgs.get(e.order[i]!);
    if (!m) continue;
    out.push(m);
    if (m.role === 'user') break;
  }
  return out.reverse();
}

/**
 * Exact duration of the turn `mids` (its assistant step messages) started by `userMid`, from the
 * daemon's `finished_at` (estimated from part times for messages stored by older daemons); null
 * while it streams. Re-renders only when one of those messages changes.
 */
export function useTurnDuration(sid: SessionId, userMid: MessageId | null, mids: readonly MessageId[]): number | null {
  const keys = (userMid ? [userMid, ...mids] : mids).map((id) => `m:${id}` as const);
  return useStoreValue(
    keys,
    () => {
      const e = store.sessions.get(sid);
      if (!e) return null;
      const msgs = mids.map((id) => e.msgs.get(id)).filter((m): m is Message => !!m);
      return turnDurationMs(userMid ? e.msgs.get(userMid) : undefined, msgs);
    },
    [sid, userMid, mids],
  );
}

/**
 * Files changed by completed edit/write calls in the loaded history (inspector, review sheet).
 * Recomputed only when a tool call of that session changes (`f:<sid>`), never per token.
 */
export function useChangedFiles(sid: SessionId | null | undefined): ChangedFile[] {
  return useStoreValue(sid ? [`f:${sid}`] : NO_KEYS, () => (sid ? store.changedFiles(sid) : (EMPTY_FILES as ChangedFile[])), [sid]);
}

// =============================================================================================
// permissions

/** Pending permission requests of one session, or of every session (`'all'`, oldest first). */
export function usePendingPermissions(scope: SessionId | 'all'): readonly PermissionRequest[] {
  return useStoreValue(
    ['perm'],
    () => {
      if (scope !== 'all') return store.sessions.get(scope)?.permissions ?? EMPTY_PERMS;
      const all: PermissionRequest[] = [];
      for (const e of store.sessions.values()) if (!store.isDeleting(e.meta.id)) all.push(...e.permissions);
      return all.length ? all.sort((a, b) => a.created_at - b.created_at) : EMPTY_PERMS;
    },
    [scope],
  );
}

/** Requests this window answered (bounded): a card that closes for another reason can say so. */
const answeredHere = new Set<string>();

/**
 * Answer a permission request (Allow once / Always allow / Deny [+ note]). `pattern`: one of the
 * request's `always_options` to remember instead of its own pattern.
 */
export async function respondPermission(requestId: string, decision: PermissionDecision, note?: string, pattern?: string): Promise<void> {
  answeredHere.add(requestId);
  if (answeredHere.size > 200) answeredHere.delete(answeredHere.values().next().value!);
  try {
    await client.call({ type: 'respond_permission', request_id: requestId, decision, note: note ?? null, ...(pattern ? { pattern } : {}) });
  } catch (e) {
    answeredHere.delete(requestId);
    throw e;
  }
}

/**
 * Whether this window answered the request (or is answering it). A `permission_resolved` for a
 * request it did not answer came from another client, or from the turn ending.
 */
export function answeredInThisWindow(requestId: string): boolean {
  return answeredHere.has(requestId);
}

/** When this window last asked to stop each session's turn (its pending requests close as denied). */
const stoppedAt = new Map<SessionId, number>();

/** Whether this window asked to stop the session's turn in the last `withinMs`. */
export function stoppedRecently(sid: SessionId, withinMs = 15_000): boolean {
  const t = stoppedAt.get(sid);
  return t != null && Date.now() - t < withinMs;
}

// =============================================================================================
// models

/** Model catalog (all providers), as the daemon lists it. */
export function useModels(): readonly ModelInfo[] {
  return useStoreValue(['models'], () => store.models);
}

/** Whether the catalog has arrived: until then the list is unknown, not empty. */
export function useModelsLoaded(): boolean {
  return useStoreValue(['models'], () => store.modelsLoaded);
}

/** One model by ref (`provider/model`). */
export function useModel(ref: ModelRef | null | undefined): ModelInfo | undefined {
  return useStoreValue(['models'], () => findModel(store.models, ref), [ref]);
}

/** Re-fetch live model lists from every provider. */
export async function refreshModels(): Promise<ModelInfo[]> {
  return client.refreshModels();
}

// =============================================================================================
// optional daemon state (PROTOCOL_ADDITIONS) — null when unsupported or not loaded

export function useConfig(): ConfigView | null {
  return useStoreValue(['config'], () => store.config);
}

export function useProviders(): readonly ProviderStatus[] | null {
  return useStoreValue(['providers'], () => store.providers);
}

/**
 * Background jobs of a session (or all sessions when `sid` is omitted/null), newest first. Older
 * daemons listed background subagents as jobs; agents are sessions now (agents strip, sidebar),
 * so those entries are left out.
 */
export function useJobs(sid?: SessionId | null): readonly Job[] {
  return useStoreValue(
    ['jobs'],
    () => [...store.jobs.values()].filter((j) => (!sid || j.session_id === sid) && !isSubagentJob(j)).sort((a, b) => b.started_at - a.started_at),
    [sid ?? null],
  );
}

// ---- agents (child sessions with `meta.agent`; docs/SUBAGENTS_PLAN.md) --------------------

/** The session's agent state (`meta.agent`), or null when it is not an agent. */
export function useAgent(sid: SessionId | null | undefined): AgentMeta | null {
  const session = useSession(sid);
  return useMemo(() => (session ? agentMetaOf(session) : null), [session]);
}

const EMPTY_SESSIONS: readonly Session[] = Object.freeze([]);

/** The connected daemon lists `feature` in its hello `features`. */
export function useDaemonFeature(feature: string): boolean {
  return useStoreValue(['conn'], () => store.hasDaemonFeature(feature), [feature]);
}

/** How many agents anywhere below `sid` are running (or waiting for a permission). */
export function useRunningAgentCount(sid: SessionId | null | undefined): number {
  return useStoreValue(
    sid ? ['sessions'] : NO_KEYS,
    () => {
      if (!sid) return 0;
      const children = new Map<SessionId, SessionId[]>();
      for (const e of store.sessions.values()) {
        const parent = e.meta.parent_id;
        if (parent && isAgentSession(e.meta)) children.set(parent, [...(children.get(parent) ?? []), e.meta.id]);
      }
      let running = 0;
      const todo = [...(children.get(sid) ?? [])];
      for (let i = 0; i < todo.length && i < 10_000; i++) {
        const id = todo[i]!;
        const status = store.sessions.get(id)?.meta.status;
        if (status === 'running' || status === 'awaiting_permission') running++;
        todo.push(...(children.get(id) ?? []));
      }
      return running;
    },
    [sid],
  );
}

/** The agents of a session in spawn order (the same array while none of them changed). */
export function useAgents(sid: SessionId | null | undefined): readonly Session[] {
  const prev = useRef<readonly Session[]>(EMPTY_SESSIONS);
  return useStoreValue(
    sid ? ['sessions'] : NO_KEYS,
    () => {
      if (!sid) return EMPTY_SESSIONS;
      const list: Session[] = [];
      for (const e of store.sessions.values()) if (e.meta.parent_id === sid && e.meta.id !== sid && isAgentSession(e.meta)) list.push(e.meta);
      list.sort(bySpawn);
      const next = list.length ? list : EMPTY_SESSIONS;
      if (!sameArray(next, prev.current)) prev.current = next;
      return prev.current;
    },
    [sid],
  );
}

/** Non-reactive read of a session's meta (event handlers). */
export function getSession(sid: SessionId): Session | undefined {
  return store.sessions.get(sid)?.meta;
}

const NO_COST: CostWithAgents = Object.freeze({ total: 0, own: 0, agents: 0, estimated: 0, count: 0 });

function* sessionMetas(): Iterable<Session> {
  for (const e of store.sessions.values()) yield e.meta;
}

/**
 * The session's cost including its agents (the parent header's "$0.42 incl. agents"): its own
 * `usage.cost_usd` plus every agent's below it; `count` = 0 when it has no agents. The same object
 * while the numbers stay.
 */
export function useCostWithAgents(sid: SessionId | null | undefined): CostWithAgents {
  const prev = useRef<CostWithAgents>(NO_COST);
  return useStoreValue(
    sid ? ['sessions'] : NO_KEYS,
    () => {
      const c = sid ? costWithAgents(sessionMetas(), sid) : null;
      const p = prev.current;
      if (!c) prev.current = NO_COST;
      else if (c.total !== p.total || c.own !== p.own || c.agents !== p.agents || c.estimated !== p.estimated || c.count !== p.count) prev.current = c;
      return prev.current;
    },
    [sid],
  );
}

// ---- agent worktrees and groups (docs/AGENT_WORKTREES_PLAN.md, docs/CONNECTED_AGENTS_PLAN.md) --

/** A merge or a checkout of a large repository can take a while. */
const WORKTREE_TIMEOUT_MS = 5 * 60_000;

/** What an agent changed in its git worktree (`agent_worktree_diff`); null on an older daemon. */
export function agentWorktreeDiff(sid: SessionId): Promise<AgentWorktreeDiff | null> {
  return client.callOptional({ type: 'agent_worktree_diff', session_id: sid }, { timeoutMs: WORKTREE_TIMEOUT_MS });
}

/**
 * The user's Merge / Keep / Discard of an agent's worktree (`resolve_agent_worktree`). A conflict
 * or a blocked merge resolves (`outcome`); null on an older daemon.
 */
export function resolveAgentWorktree(sid: SessionId, action: WorktreeAction): Promise<ResolveWorktreeResult | null> {
  return client.callOptional({ type: 'resolve_agent_worktree', session_id: sid, action }, { timeoutMs: WORKTREE_TIMEOUT_MS });
}

/** Sets a session's agent defaults (fields left out keep their value); the session's meta follows. */
export function setAgentOptions(sid: SessionId, patch: Partial<AgentOptions>): Promise<AgentOptions | null> {
  return client.callOptional({ type: 'set_agent_options', session_id: sid, ...patch });
}

/** A session's agent defaults (`meta.agent_options`). */
export function useAgentOptions(sid: SessionId | null | undefined): AgentOptions {
  const session = useSession(sid);
  const meta = session?.meta;
  return useMemo(() => agentOptionsFromMeta(meta), [meta]);
}

/** The group a session belongs to (root, board, recent links); the links go to the store. Null on an older daemon. */
export async function loadAgentGroup(sid: SessionId): Promise<AgentGroup | null> {
  const g = await client.callOptional({ type: 'get_agent_group', session_id: sid });
  if (g) store.setAgentLinks(g.root, g.links);
  return g;
}

const NO_LINKS: readonly AgentLink[] = Object.freeze([]);

/** The links between the members of the group whose root is `root`, oldest first. */
export function useAgentLinks(root: SessionId | null | undefined): readonly AgentLink[] {
  return useStoreValue(root ? ['links'] : NO_KEYS, () => (root ? store.agentLinks.get(root) ?? NO_LINKS : NO_LINKS), [root ?? null]);
}

/** The root of the agent group `sid` belongs to: up through agent parents to the top-level session. */
export function useAgentRoot(sid: SessionId | null | undefined): SessionId | null {
  return useStoreValue(
    sid ? ['sessions'] : NO_KEYS,
    () => {
      let cur = sid ? store.sessions.get(sid)?.meta : undefined;
      for (let i = 0; cur && i < 1_000; i++) {
        const parent = cur.parent_id ? store.sessions.get(cur.parent_id)?.meta : undefined;
        if (!parent || !isAgentSession(cur)) break;
        cur = parent;
      }
      return cur?.id ?? null;
    },
    [sid ?? null],
  );
}

/** Every agent anywhere below `root`, with its depth (1 = a child of the root), in spawn order per level. */
export function useAgentTree(root: SessionId | null | undefined): readonly { session: Session; depth: number }[] {
  const prev = useRef<readonly { session: Session; depth: number }[]>([]);
  return useStoreValue(
    root ? ['sessions'] : NO_KEYS,
    () => {
      if (!root) return [];
      const children = new Map<SessionId, Session[]>();
      for (const e of store.sessions.values()) {
        const p = e.meta.parent_id;
        if (p && e.meta.id !== root && isAgentSession(e.meta)) children.set(p, [...(children.get(p) ?? []), e.meta]);
      }
      const out: { session: Session; depth: number }[] = [];
      const walk = (id: SessionId, depth: number) => {
        for (const c of (children.get(id) ?? []).sort(bySpawn)) {
          if (out.length >= 500 || out.some((o) => o.session.id === c.id)) continue;
          out.push({ session: c, depth });
          walk(c.id, depth + 1);
        }
      };
      walk(root, 1);
      const p = prev.current;
      if (p.length === out.length && p.every((o, i) => o.session === out[i]!.session && o.depth === out[i]!.depth)) return p;
      prev.current = out;
      return out;
    },
    [root ?? null],
  );
}

// ---- watchguard (PROTOCOL_ADDITIONS "Watchguard") -----------------------------------------

/** The session's watch (from `Session.meta.watchguard`, kept current by `watch_status`), or null. */
export function useWatch(sid: SessionId | null | undefined): WatchStatus | null {
  const session = useSession(sid);
  const meta = session?.meta;
  // Parsed once per meta object (a new object arrives with every change).
  return useMemo(() => watchFromMeta(meta), [meta]);
}

/** The text the Watch form starts with: the session's first message from the user (or ''). */
export function firstUserText(sid: SessionId): string {
  for (const m of getMessages(sid)) {
    if (m.role !== 'user' || m.origin !== 'user' || m.discarded) continue;
    const text = m.parts.flatMap((p) => (p.type === 'text' ? [p.text] : [])).join('\n').trim();
    if (text) return text;
  }
  return '';
}

/**
 * Start or change the session's watchguard (optional command: hide the Watch UI when
 * `useFeature('set_watch') === false`). Resolves with the stored watch; the store also gets it
 * through `watch_status`. Rejects with `invalid` for an empty objective or bad settings.
 */
export async function setWatch(sid: SessionId, objective: string, settings: Partial<WatchSettings> = {}): Promise<WatchStatus> {
  const r = await client.call({ type: 'set_watch', session_id: sid, objective, settings }, laneOptions(sid));
  store.applyWatch(sid, r.watch);
  return r.watch;
}

/** Stop watching the session (its watch is forgotten). */
export async function clearWatch(sid: SessionId): Promise<void> {
  await client.call({ type: 'clear_watch', session_id: sid }, laneOptions(sid));
  store.applyWatch(sid, null);
}

// ---- compaction (`Session.meta.compaction`, `compact_session`) ----------------------------

/**
 * Client timeout for `compact_session`: the daemon gives the summarization request 90 s
 * (`compact.rs` SUMMARY_TIMEOUT) plus the time to build and store the checkpoint.
 */
export { COMPACT_TIMEOUT_MS };

/** In-flight compactions by session: a second request (composer, inspector, palette) joins the first. */
const compactions = new Map<SessionId, Promise<CompactSessionResult | null>>();

/** The session's compaction state (from `Session.meta.compaction`), or null. */
export function useCompaction(sid: SessionId | null | undefined): CompactionState | null {
  const session = useSession(sid);
  const meta = session?.meta;
  return useMemo(() => compactionFromMeta(meta), [meta]);
}

/**
 * A compaction this window started for the session and is still waiting for (`startedAt`,
 * `focus`), or null. Per session in the store, so every composer, the inspector and the palette
 * of that session agree, and another session never shows it.
 */
export function useCompacting(sid: SessionId | null | undefined): CompactingState | null {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => (sid ? (store.compacting.get(sid) ?? null) : null), [sid]);
}

/** Non-hook form of `useCompacting` (event handlers). */
export function isCompacting(sid: SessionId | null | undefined): boolean {
  return !!sid && store.compacting.has(sid);
}

/**
 * Summarize older turns into a structured handoff checkpoint while preserving active plans,
 * todos, watchguard objective, modified files, and recent messages (optional command
 * `compact_session`; null when unsupported). Also unlocks sessions stuck in `error` due to
 * context overflow. One compaction per session at a time: a call while one runs returns the
 * running one's promise. The daemon announces the result itself (a `notice`), so callers toast
 * only failures.
 *
 * The session's actor is busy for the whole compaction, so the daemon answers other commands for
 * that session only afterwards; the session actions below give them `COMPACT_TIMEOUT_MS` while
 * `isCompacting(sid)`, and the composer does not send.
 */
export function compactSession(sid: SessionId, focus?: string | null): Promise<CompactSessionResult | null> {
  const running = compactions.get(sid);
  if (running) return running;
  const trimmed = focus?.trim() || null;
  store.startCompacting(sid, trimmed);
  const p = (async () => {
    try {
      // The result's session is not pushed into the store: the daemon emitted `usage_updated` and
      // `session_upserted` before it answered, and a push here (no frame ordinal) would count as
      // newer than events that followed the answer and overwrite them.
      return await client.callOptional({ type: 'compact_session', session_id: sid, ...(trimmed ? { focus: trimmed } : {}) }, { timeoutMs: COMPACT_TIMEOUT_MS });
    } finally {
      compactions.delete(sid);
      store.endCompacting(sid);
    }
  })();
  compactions.set(sid, p);
  return p;
}

/** Request options for a command the session's actor answers (it waits while the session compacts). */
function laneOptions(sid: SessionId): RequestOptions | undefined {
  return client.sessionLane(sid);
}

/**
 * Stop a background job (the inspector's Stop button; optional command `kill_job`, so hide the
 * button when `useFeature('kill_job') === false`). No permission prompt: it is the user's own
 * action. Resolves with the job afterwards (`exited`, `exit_code: null`), or still `running` when
 * the daemon could not reap it within 5 s (its `job_exited` follows). Null when unsupported.
 * Rejects with code `not_found` for a job the daemon no longer knows (the store then drops it).
 */
export async function killJob(jobId: string): Promise<Job | null> {
  try {
    const r = await client.callOptional({ type: 'kill_job', job_id: jobId });
    if (r) store.upsertJob(r.job);
    return r?.job ?? null;
  } catch (e) {
    if (e instanceof Error && (e as { code?: string }).code === 'not_found') store.removeJob(jobId);
    throw e;
  }
}

/**
 * Stop the daemon and reconnect to a fresh one (the connection banner's Restart after a long
 * outage). Electron only: other bridges resolve `{ ok: false, message: 'not available' }`. Never
 * rejects; `ok: false` carries the reason for a toast.
 */
export async function restartDaemon(): Promise<RestartDaemonResult> {
  try {
    return await getBridge().restartDaemon();
  } catch (e) {
    return { ok: false, message: e instanceof Error ? e.message : String(e) };
  }
}

// ---------------------------------------------------------------------------------------------
// Settings › Daemon & about: "Restart daemon"

const RESTART_PLAN_KEY = 'app:daemon-restart-plan';
let planAsking: Promise<void> | null = null;
/** The daemon pid the plan was last asked for (once per pid, so a plan that cannot name it never loops). */
let planAskedFor: number | null | undefined;

/**
 * Ask the shell what "Restart daemon" would do now (main runs `<installed codado> version --json`
 * and compares it with the running daemon). Concurrent calls share one question.
 */
export function refreshDaemonRestartPlan(): Promise<void> {
  planAsking ??= getBridge()
    .planDaemonRestart()
    .catch((e: unknown): DaemonRestartPlan => ({ kind: 'unavailable', running: null, reason: e instanceof Error ? e.message : String(e) }))
    .then((plan) => setUiValue(RESTART_PLAN_KEY, plan))
    .finally(() => {
      planAsking = null;
    });
  return planAsking;
}

/**
 * What "Restart daemon" would do for the daemon this app is connected to: null while it is being
 * worked out (and while not connected). Asked once per daemon pid, so a restart (new pid) asks
 * again; `fresh` asks again on mount too (the Restart row: a newer codado may have been installed
 * since the last look).
 */
export function useDaemonRestartPlan(fresh = false): DaemonRestartPlan | null {
  const [plan] = useUiValue<DaemonRestartPlan | null>(RESTART_PLAN_KEY, null);
  const { status, info } = useConnection();
  const pid = status === 'connected' ? (info.daemon?.pid ?? null) : null;
  useEffect(() => {
    if (pid === null || (planAskedFor === pid && !fresh)) return;
    planAskedFor = pid;
    void refreshDaemonRestartPlan();
  }, [pid, fresh]);
  if (pid === null || !plan) return null;
  // A plan for another daemon (the one before a restart) is stale: still working it out.
  return plan.running && plan.running.pid !== pid ? null : plan;
}

/**
 * Settings' "Restart daemon": the live hand-off restart (onto a newer installed codado, else on the
 * daemon's own build). Never rejects; afterwards the plan is asked again for the new daemon.
 */
export async function restartDaemonWithHandoff(): Promise<DaemonRestartResult> {
  let r: DaemonRestartResult;
  try {
    r = await getBridge().restartDaemonWithHandoff();
  } catch (e) {
    const reason = e instanceof Error ? e.message : String(e);
    r = { ok: false, message: reason, plan: { kind: 'unavailable', running: null, reason } };
  }
  planAskedFor = undefined;
  return r;
}

/** Spend totals since the start of today (status bar), refreshed by `refreshUsageSummary` and after usage changes. */
export function useUsageSummary(): UsageSummary | null {
  return useStoreValue(['usage'], () => store.usageSummary);
}

export async function refreshUsageSummary(since: number): Promise<UsageSummary | null> {
  const r = await client.callOptional({ type: 'usage_summary', since });
  if (r) store.setUsageSummary(r);
  return r;
}

/** What a session did since `since`, for a notification or the "since you left" digest. */
export interface SessionOutcome {
  /** The start of its last answer, on one line; empty when it ended without one. */
  answer: string;
  files: number;
}

const OUTCOME_CHARS = 240;

/** Pure: see [`SessionOutcome`]. Markdown marks that only make sense rendered are left out. */
export function outcomeOf(messages: readonly Message[], since: number): SessionOutcome {
  const recent = messages.filter((m) => m.created_at >= since || (m.finished_at ?? 0) >= since);
  let answer = '';
  for (let i = recent.length - 1; i >= 0 && !answer; i--) {
    const m = recent[i]!;
    if (m.role !== 'assistant') continue;
    const text = m.parts.map((p) => (p.type === 'text' ? p.text : '')).join('\n');
    answer = text
      .replace(/```[\s\S]*?(```|$)/g, ' ')
      .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
      .replace(/^\s*(#{1,6}|[-*>]|\d+\.)\s+/gm, '')
      .replace(/[*`]/g, '')
      .replace(/\s+/g, ' ')
      .trim();
  }
  return { answer: answer.length > OUTCOME_CHARS ? `${answer.slice(0, OUTCOME_CHARS - 1).trimEnd()}…` : answer, files: changedFiles(recent).length };
}

/** From the loaded history, else from the daemon. Null when that cannot say. */
export async function fetchSessionOutcome(sid: SessionId, since: number): Promise<SessionOutcome | null> {
  if (store.sessions.get(sid)?.history === 'full') return outcomeOf(getMessages(sid), since);
  try {
    const { result, ord } = await client.callOrdered({ type: 'get_session', session_id: sid }, laneOptions(sid));
    // The daemon does not send the events this answer covers any more: its state must be taken over.
    if (store.sessions.get(sid)?.history !== 'full') store.applySummary(result, ord);
    return outcomeOf(result.messages, since);
  } catch {
    return null;
  }
}

/** Spend since `since`, without touching the status bar's "today" total. */
export async function fetchSpentSince(since: number): Promise<UsageSummary | null> {
  return client.callOptional({ type: 'usage_summary', since }).catch(() => null);
}

const workspaceCache = new Map<string, { at: number; value: WorkspaceInfo | null; inflight?: Promise<WorkspaceInfo | null> }>();

/** Git branch / dirty state of a workspace (null while loading or unsupported). Cached 15 s. */
export function useWorkspaceInfo(cwd: string | null | undefined): WorkspaceInfo | null {
  const [value, setValue] = useState<WorkspaceInfo | null>(() => (cwd ? workspaceCache.get(cwd)?.value ?? null : null));
  useEffect(() => {
    if (!cwd) return setValue(null);
    let alive = true;
    void getWorkspaceInfo(cwd).then((v) => alive && setValue(v));
    return () => {
      alive = false;
    };
  }, [cwd]);
  return value;
}

export async function getWorkspaceInfo(cwd: string): Promise<WorkspaceInfo | null> {
  const c = workspaceCache.get(cwd);
  if (c && Date.now() - c.at < 15_000) return c.inflight ?? c.value;
  const inflight = client.callOptional({ type: 'get_workspace_info', cwd }).catch(() => null);
  workspaceCache.set(cwd, { at: Date.now(), value: c?.value ?? null, inflight });
  const value = await inflight;
  workspaceCache.set(cwd, { at: Date.now(), value });
  return value;
}

/** Remembered allow rules of a session (null while loading or unsupported). */
export function useAllowRules(sid: SessionId | null | undefined): readonly AllowRule[] | null {
  const [rules, setRules] = useState<readonly AllowRule[] | null>(null);
  const permVersion = useStoreValue(['perm'], () => store.version('perm'));
  useEffect(() => {
    if (!sid) return setRules(null);
    let alive = true;
    void listAllowRules(sid).then((r) => alive && setRules(r));
    return () => {
      alive = false;
    };
  }, [sid, permVersion]);
  return rules;
}

export async function listAllowRules(sid: SessionId): Promise<AllowRule[] | null> {
  return (await client.callOptional({ type: 'list_allow_rules', session_id: sid }, laneOptions(sid)).catch(() => null))?.rules ?? null;
}

/** Forget a remembered rule. A rule that is already gone (`not_found`) counts as removed. */
export async function removeAllowRule(sid: SessionId, ruleId: string): Promise<void> {
  try {
    await client.call({ type: 'remove_allow_rule', session_id: sid, rule_id: ruleId }, laneOptions(sid));
  } catch (e) {
    if (!isNotFound(e)) throw e;
  } finally {
    store.notify(['perm']);
  }
}

/** The daemon's `not_found` (a queued message already delivered or removed, an unknown rule or job). */
function isNotFound(e: unknown): boolean {
  return e instanceof Error && (e as { code?: string }).code === 'not_found';
}

// =============================================================================================
// session actions

export interface CreateSessionOptions {
  cwd: string;
  model?: ModelRef;
  title?: string;
  effort?: Effort;
  permissionMode?: PermissionMode;
  /** Open it in the main pane (default true). */
  open?: boolean;
}

/** Create a session (daemon defaults for omitted fields) and open it. */
export async function createSession(opts: CreateSessionOptions): Promise<Session> {
  const session = await client.call({
    type: 'create_session',
    cwd: opts.cwd,
    model: opts.model ?? null,
    title: opts.title ?? null,
    effort: opts.effort ?? null,
    permission_mode: opts.permissionMode ?? null,
  });
  store.push({ type: 'session_upserted', session });
  store.flush();
  if (opts.open !== false) setActiveSession(session.id);
  return session;
}

// ---- forks, rewind, removing messages (docs/FORKS_PLAN.md) ------------------------------------

/** Forks a session at a message; null when the daemon cannot. The fork is in the store on return. */
export async function forkSession(sid: SessionId, mid: MessageId, position: ForkPosition): Promise<ForkSessionResult | null> {
  const r = await client.callOptional({ type: 'fork_session', session_id: sid, message_id: mid, position });
  if (r) {
    store.push({ type: 'session_upserted', session: r.session });
    store.flush();
  }
  return r;
}

export function discardMessages(sid: SessionId, mid: MessageId, scope: DiscardScope, allowSummaryReset = false): Promise<DiscardMessagesResult | null> {
  return client.callOptional({ type: 'discard_messages', session_id: sid, message_id: mid, scope, allow_summary_reset: allowSummaryReset }, laneOptions(sid));
}

export function restoreMessages(sid: SessionId, ids: readonly MessageId[], allowSummaryReset = false): Promise<RestoreMessagesResult | null> {
  return client.callOptional({ type: 'restore_messages', session_id: sid, message_ids: [...ids], allow_summary_reset: allowSummaryReset }, laneOptions(sid));
}

export function eraseMessages(sid: SessionId, ids: readonly MessageId[]): Promise<EraseMessagesResult | null> {
  return client.callOptional({ type: 'erase_messages', session_id: sid, message_ids: [...ids] }, laneOptions(sid));
}

// ---- rewinding files (docs/CHECKPOINTS_PLAN.md) -----------------------------------------------

/** What a file rewind is about: back to before a message, or undoing an earlier rewind. */
export type FileRewindTarget = { messageId: MessageId; rewindId?: undefined } | { rewindId: string; messageId?: undefined };

function rewindTarget(t: FileRewindTarget): { message_id: MessageId } | { rewind_id: string } {
  return t.rewindId !== undefined ? { rewind_id: t.rewindId } : { message_id: t.messageId };
}

/** What rewinding the files would do (changes nothing); null when the daemon cannot rewind files. */
export function previewFileRewind(sid: SessionId, target: FileRewindTarget): Promise<FileRewindPreview | null> {
  return client.callOptional({ type: 'preview_file_rewind', session_id: sid, ...rewindTarget(target) }, laneOptions(sid));
}

export interface RewindFilesOptions {
  /** Conflicts (changed since the agent's edit) to write over; the others are kept. */
  overwrite?: readonly string[];
  /** Ready files to keep as they are. */
  skip?: readonly string[];
  /** The message and everything after it also leave the context (only with `messageId`). */
  conversation?: boolean;
  allowSummaryReset?: boolean;
}

/** Rewinds the files as the preview described; null when the daemon cannot. */
export function rewindFiles(sid: SessionId, target: FileRewindTarget, opts: RewindFilesOptions = {}): Promise<RewindFilesResult | null> {
  return client.callOptional(
    {
      type: 'rewind_files',
      session_id: sid,
      ...rewindTarget(target),
      ...(opts.overwrite?.length ? { overwrite: [...opts.overwrite] } : {}),
      ...(opts.skip?.length ? { skip: [...opts.skip] } : {}),
      ...(opts.conversation ? { conversation: true } : {}),
      ...(opts.allowSummaryReset ? { allow_summary_reset: true } : {}),
    },
    laneOptions(sid),
  );
}

/** The session's latest file rewinds (`meta.file_rewinds`, latest first). */
export function useFileRewinds(sid: SessionId | null | undefined): readonly FileRewindRecord[] {
  return useStoreValue(sid ? [`s:${sid}`] : NO_KEYS, () => fileRewindsFromMeta(sid ? store.sessions.get(sid)?.meta.meta : null), [sid]);
}

/** Every fork by the message it was forked from, built once per change of the session list. */
let forkIndex: { version: number; forks: Map<MessageId, Session[]> } | null = null;

function forksByMessage(): Map<MessageId, Session[]> {
  const version = store.version('sessions');
  if (forkIndex?.version === version) return forkIndex.forks;
  const forks = new Map<MessageId, Session[]>();
  for (const e of store.sessions.values()) {
    const fork = forkFromMeta(e.meta.meta);
    if (!fork) continue;
    const list = forks.get(fork.from_message);
    if (list) list.push(e.meta);
    else forks.set(fork.from_message, [e.meta]);
  }
  forkIndex = { version, forks };
  return forks;
}

const NO_SESSIONS: readonly Session[] = Object.freeze([]);

/** The sessions forked from these messages, newest first; the same array while they stay. */
export function useForksOf(mids: readonly MessageId[]): readonly Session[] {
  const last = useRef<readonly Session[]>(NO_SESSIONS);
  const key = mids.join();
  return useStoreValue(
    ['sessions'],
    () => {
      const index = forksByMessage();
      const found = mids.flatMap((id) => index.get(id) ?? []).sort((a, b) => b.created_at - a.created_at);
      const prev = last.current;
      if (found.length === prev.length && found.every((s, i) => s === prev[i])) return prev;
      last.current = found;
      return found;
    },
    [key],
  );
}

/** Non-reactive read of a session (actions). */
export function getSessionMeta(sid: SessionId): Session | undefined {
  return store.sessions.get(sid)?.meta;
}

/** Loads a session's history (actions that need its messages). */
export function loadSession(sid: SessionId): Promise<void> {
  return client.openSession(sid);
}

// ---- optimize prompt (docs/PROMPT_HELPER_PLAN.md) ---------------------------------------------

export interface StartPromptHelperOptions {
  sessionId: SessionId | null;
  cwd: string | null;
  draft: string;
  attachments: readonly string[];
  model: string | null;
}

/** Starts a prompt helper and keeps its session loaded; null when the daemon cannot. */
export async function startPromptHelper(opts: StartPromptHelperOptions): Promise<PromptHelperResult | null> {
  const r = await client.callOptional({
    type: 'start_prompt_helper',
    session_id: opts.sessionId,
    cwd: opts.cwd,
    draft: opts.draft,
    attachments: [...opts.attachments],
    model: opts.model,
  });
  if (r) {
    store.push({ type: 'session_upserted', session: r.session });
    store.flush();
    holdPromptHelper(r.helper_id);
  }
  return r;
}

/** Keeps the helper of a panel loaded after a window reload. */
export function holdPromptHelper(helperId: SessionId): void {
  void client.holdSession(helperId).catch((e) => console.warn('[codado] open helper failed', e));
}

export async function closePromptHelper(helperId: SessionId): Promise<void> {
  client.releaseSession(helperId);
  await client.callOptional({ type: 'close_prompt_helper', helper_id: helperId });
}

/** Puts messages' attachments back into a composer as ready chips. */
export function restoreAttachmentMetas(key: string, metas: readonly AttachmentMeta[]): void {
  if (metas.length) attachmentDrafts.restore(key, metas);
}

/**
 * Send a message. `delivery`: 'queue' (default; runs after the current turn, immediately when
 * idle), 'steer' (next step boundary), 'interrupt' (abort the step, then deliver).
 * While a turn runs, queue/steer sends appear at once in `useQueued`. Without a daemon connection
 * the message waits in the local outbox and is sent on reconnect (result: local id, `queued: true`).
 */
export async function sendMessage(
  sid: SessionId,
  text: string,
  attachments: readonly AttachmentId[] = [],
  delivery: Delivery = 'queue',
): Promise<SendResult> {
  return client.send(sid, text, attachments, delivery);
}

export interface ComposerSendOptions {
  delivery?: Delivery;
  /** With `steer`: leave running commands alone (`send_message.keep_tools`). */
  keepTools?: boolean;
  /** Attachment drafts key (default: the session id). */
  draftKey?: string;
}

/** `notes`: what was cut or left out of the attached MCP resources, in plain words. */
export type ComposerSendResult = SendResult & { notes?: string[] };

/** Reads attached MCP resources, as they are now. One that fails rejects: the message is not sent without it. */
async function readResources(sid: SessionId, list: ReturnType<AttachmentDrafts['unreadOf']>): Promise<{ read: Map<string, AttachmentId[]>; notes: string[] }> {
  const got = await Promise.all(list.map((r) => readMcpResource({ sessionId: sid }, r.server, r.uri)));
  return { read: new Map(list.map((r, i) => [r.localId, got[i]!.attachments.map((a) => a.id)])), notes: got.flatMap((g) => g.notes) };
}

/**
 * Send what a composer holds: waits for its uploads, reads its MCP resources, sends the text with the uploaded
 * attachments, and removes those drafts only when the send succeeded (or went to the outbox).
 * The batch is the drafts present when Send was pressed: chips added while it waits (the next
 * message's screenshot) are neither sent nor cleared.
 */
export async function sendComposer(sid: SessionId, text: string, opts: ComposerSendOptions = {}): Promise<ComposerSendResult> {
  const key = opts.draftKey ?? sid;
  const batch = attachmentDrafts.localIds(key);
  await attachmentDrafts.settledIds(batch);
  const { read, notes } = await readResources(sid, attachmentDrafts.unreadOf(batch));
  const ids = attachmentDrafts.readyIdsOf(batch, read);
  const r = await client.send(sid, text, ids, opts.delivery ?? 'queue', opts.keepTools);
  attachmentDrafts.removeMany(batch, { deferRevoke: true });
  return notes.length ? { ...r, notes } : r;
}

/**
 * Stop the running turn. Resolves with the queued messages the daemon handed back (restore their
 * text to the composer). Their attachments are put back into the session composer's chips here
 * (drafts key = the session id), so a re-send carries them again.
 */
/**
 * Stop a session's turn. Its running agents stop too, unless `keepAgents` (and the daemon supports
 * it, see `FEATURE_ABORT_KEEP_AGENTS`): then they keep working and their reports wait in the session
 * until the user writes again.
 */
export async function abort(sid: SessionId, opts: { keepAgents?: boolean } = {}): Promise<QueuedMessage[]> {
  stoppedAt.set(sid, Date.now());
  const cmd = opts.keepAgents ? { type: 'abort' as const, session_id: sid, keep_agents: true } : { type: 'abort' as const, session_id: sid };
  const returned = (await client.call(cmd, laneOptions(sid))).returned_queue;
  const ids = returned.flatMap((q) => q.attachments);
  if (ids.length) restoreAttachments(sid, ids);
  return returned;
}

/**
 * Put uploaded attachments (by id) back into a composer as ready chips. Ids uploaded in this
 * window keep their name, size and thumbnail; others get a generic chip (the id still rides along).
 */
export function restoreAttachments(key: string, ids: readonly AttachmentId[]): AttachmentDraft[] {
  return attachmentDrafts.restore(
    key,
    ids.map((id) => attachmentDrafts.metaFor(id) ?? placeholderMeta(id)),
  );
}

/**
 * "Retry" on a turn. When the session's last turn failed, was stopped, or ended with unseen tool
 * results (`useCanRetryTurn`), this runs it again with `retry_turn`: no duplicate user message,
 * the failed attempt stays visible as `discarded`, and the request reuses the prompt cache. For a
 * turn that completed (or a daemon without `retry_turn`) it sends the turn's prompt (text and
 * attachments of `userMid`) again as a new message. Rejects with `ProtocolError` (e.g. `invalid`
 * when a turn started meanwhile).
 */
export async function retryTurn(sid: SessionId, userMid?: MessageId | null): Promise<'retried' | 'resent' | null> {
  const e = store.sessions.get(sid);
  const tail = e ? messagesTail(e) : [];
  // retry_turn always runs the session's LAST turn: only use it for that turn (an older turn's
  // Retry sends its prompt again).
  const isLastTurn = !userMid || (tail[0]?.role === 'user' && tail[0].id === userMid);
  if (e && isLastTurn && store.features.retry_turn !== false && canRetryTurn(e.meta.status, tail)) {
    const r = await client.callOptional({ type: 'retry_turn', session_id: sid }, laneOptions(sid));
    if (r) return 'retried';
  }
  const u = userMid ? e?.msgs.get(userMid) : undefined;
  if (!u) return null;
  const atts: AttachmentId[] = [];
  const texts: string[] = [];
  for (const p of u.parts) {
    if (p.type === 'attachment') atts.push(p.attachment.id);
    else if (p.type === 'text') texts.push(p.text);
  }
  await client.send(sid, texts.join('\n\n'), atts);
  return 'resent';
}

/** Apply an optimistic meta patch, run the command, and roll back if it fails (unless something newer replaced it). */
async function withOptimisticPatch(sid: SessionId, patch: Partial<Session>, run: () => Promise<unknown>): Promise<void> {
  const before = store.sessions.get(sid)?.meta;
  store.patchSession(sid, patch);
  const patched = store.sessions.get(sid)?.meta;
  try {
    await run();
  } catch (e) {
    const now = store.sessions.get(sid)?.meta;
    if (before && now && now === patched) {
      const revert: Partial<Session> = {};
      for (const k of Object.keys(patch) as Array<keyof Session>) (revert as Record<string, unknown>)[k] = before[k];
      store.patchSession(sid, revert);
    }
    throw e;
  }
}

export async function renameSession(sid: SessionId, title: string): Promise<void> {
  await withOptimisticPatch(sid, { title }, () => client.call({ type: 'rename_session', session_id: sid, title }, laneOptions(sid)));
}

/** Archive a session with its agents (out of the default lists, kept, searchable), or bring it back. */
export async function archiveSession(sid: SessionId, archived: boolean): Promise<void> {
  await client.call({ type: 'archive_session', session_id: sid, archived });
}

/**
 * Delete a session and its agents. They leave every list at once; the daemon's `session_deleted`
 * removes each for good (the agents' follow the parent's), and a failed delete brings them back.
 */
export async function deleteSession(sid: SessionId): Promise<void> {
  const ids = [sid, ...agentTreeOf(sid)];
  store.markDeleting(ids, true);
  try {
    await client.call({ type: 'delete_session', session_id: sid }, laneOptions(sid));
  } catch (e) {
    store.markDeleting(ids, false);
    throw e;
  }
}

/** Every agent below `sid` (agents of agents included). */
function agentTreeOf(sid: SessionId): SessionId[] {
  const children = new Map<SessionId, SessionId[]>();
  for (const e of store.sessions.values()) {
    const parent = e.meta.parent_id;
    if (parent && parent !== e.meta.id && isAgentSession(e.meta)) children.set(parent, [...(children.get(parent) ?? []), e.meta.id]);
  }
  const out: SessionId[] = [];
  const todo = [...(children.get(sid) ?? [])];
  for (let i = 0; i < todo.length && i < 10_000; i++) {
    const id = todo[i]!;
    out.push(id);
    todo.push(...(children.get(id) ?? []));
  }
  return out;
}

/** Change model (and optionally effort) for the next turn. */
export async function setModel(sid: SessionId, model: ModelRef, effort?: Effort): Promise<void> {
  await withOptimisticPatch(sid, effort ? { model, effort } : { model }, () => client.call({ type: 'set_model', session_id: sid, model, effort: effort ?? null }, laneOptions(sid)));
}

/** Change effort only (sent as `set_model` with the session's current model). */
export async function setEffort(sid: SessionId, effort: Effort): Promise<void> {
  const s = store.sessions.get(sid)?.meta;
  if (!s) return;
  await setModel(sid, s.model, effort);
}

export async function setPermissionMode(sid: SessionId, mode: PermissionMode): Promise<void> {
  await withOptimisticPatch(sid, { permission_mode: mode }, () => client.call({ type: 'set_permission_mode', session_id: sid, mode }, laneOptions(sid)));
}

// ---------------------------------------------------------------------------------------------
// queued messages (daemon queue + optimistic/offline entries)

export type QueuedStatus = 'queued' | 'sending' | 'offline' | 'failed';

export interface QueuedItem {
  /** Daemon message id, or a local id (`local_…`) until the daemon accepted it. */
  id: string;
  text: string;
  attachments: AttachmentId[];
  delivery: Delivery;
  /** Waits for the running command; "Steer now" does not. */
  keepTools: boolean;
  origin: MessageOrigin;
  created_at: number;
  /** queued: in the daemon's queue · sending: on its way · offline: sent on reconnect · failed: see `error` (Retry / remove). */
  status: QueuedStatus;
  local: boolean;
  error: string | null;
  /** The quick reply to it, while it waits. */
  quickReply: string | null;
}

/** A note the daemon queued itself (for the model's next turn): nothing the user can edit or steer. */
function isDaemonNote(q: QueuedMessage): boolean {
  return q.origin === 'system' || q.origin.startsWith('subagent:');
}

function mergeQueued(allDaemon: readonly QueuedMessage[], local: readonly LocalQueued[], exact: boolean): QueuedItem[] {
  const daemon = allDaemon.filter((q) => !isDaemonNote(q));
  const out: QueuedItem[] = daemon.map((q) => ({ id: q.id, text: q.text, attachments: q.attachments, delivery: q.delivery, keepTools: !!q.keep_tools, origin: q.origin, created_at: q.created_at, status: 'queued', local: false, error: null, quickReply: q.quick_reply ?? null }));
  if (!local.length) return out;
  const ids = new Set(daemon.map((q) => q.id));
  // A send in flight (or whose outcome is unknown) whose daemon entry already arrived (the upsert
  // can precede the response): show the daemon's copy only.
  const unmatched = daemon.filter((q) => !local.some((l) => l.messageId === q.id));
  for (const l of local) {
    if (l.messageId && ids.has(l.messageId)) continue;
    // Removed while its send was in flight: gone for the user (the client removes the daemon's copy).
    if (l.pendingRemove) continue;
    if (l.state === 'sending' || l.state === 'unconfirmed' || (l.state === 'failed' && l.maybeSent)) {
      const i = unmatched.findIndex((q) => isCopyOf(q, l, exact, 5_000) && q.delivery === l.delivery);
      if (i >= 0) {
        unmatched.splice(i, 1);
        continue;
      }
    }
    out.push({
      id: l.messageId ?? l.localId,
      text: l.pendingText ?? l.text,
      attachments: l.attachments,
      delivery: l.delivery,
      keepTools: !!l.keepTools,
      origin: 'user',
      created_at: l.createdAt,
      // `unconfirmed` (checking whether a dropped send arrived) reads as "sending…".
      status: l.state === 'sent' ? 'queued' : l.state === 'unconfirmed' ? 'sending' : l.state,
      local: true,
      quickReply: null,
      error: l.error,
    });
  }
  return out;
}

const EMPTY_QUEUED: readonly QueuedItem[] = Object.freeze([]);

/** The queued tab: the daemon's queue plus this window's optimistic and offline entries, in send order. */
export function useQueued(sid: SessionId | null | undefined): readonly QueuedItem[] {
  return useStoreValue(
    sid ? [`s:${sid}`, `q:${sid}`] : NO_KEYS,
    () => {
      const e = sid ? store.sessions.get(sid) : undefined;
      if (!sid || !e) return EMPTY_QUEUED;
      const local = store.getLocalQueued(sid);
      if (!e.meta.queued.length && !local.length) return EMPTY_QUEUED;
      return mergeQueued(e.meta.queued, local, store.exactClientIds());
    },
    [sid],
  );
}

/** The local entry behind an id (a `local_…` id, or the daemon id of an accepted local send). */
function localFor(sid: SessionId, id: string): LocalQueued | null {
  return store.getLocalQueued(sid).find((l) => l.localId === id || l.messageId === id) ?? null;
}

/**
 * Edit a queued message's text (optional command for daemon entries; local entries edit in place).
 * An entry whose send is still in flight shows the new text at once; the edit is applied to the
 * daemon's copy as soon as the daemon accepts the message.
 */
export async function updateQueued(sid: SessionId, messageId: MessageId, text: string): Promise<void> {
  const l = localFor(sid, messageId);
  if (l && (l.state === 'offline' || (l.state === 'failed' && !l.maybeSent))) {
    store.updateLocalQueued(l.localId, { text });
    return;
  }
  if (l && !l.messageId && (l.state === 'sending' || l.state === 'unconfirmed' || l.state === 'failed')) {
    store.updateLocalQueued(l.localId, { pendingText: text });
    return;
  }
  const id = l?.messageId ?? messageId;
  if (Client.isLocalId(id)) throw new ProtocolError({ code: 'not_found', message: 'That queued message is gone.' });
  await client.call({ type: 'update_queued', session_id: sid, message_id: id, text }, laneOptions(sid));
}

/**
 * Remove a queued message (optional command for daemon entries; local entries are dropped here).
 * An entry whose send is still in flight disappears at once and is taken out of the daemon's
 * queue as soon as the daemon accepts it.
 */
export async function removeQueued(sid: SessionId, messageId: MessageId): Promise<void> {
  const l = localFor(sid, messageId);
  if (l && (l.state === 'offline' || (l.state === 'failed' && !l.maybeSent))) {
    store.removeLocalQueued(l.localId);
    return;
  }
  if (l && !l.messageId && (l.state === 'sending' || l.state === 'unconfirmed' || l.state === 'failed')) {
    if (l.state === 'failed') store.removeLocalQueued(l.localId);
    else store.updateLocalQueued(l.localId, { pendingRemove: true });
    return;
  }
  const id = l?.messageId ?? messageId;
  if (Client.isLocalId(id)) return;
  try {
    await client.call({ type: 'remove_queued', session_id: sid, message_id: id }, laneOptions(sid));
  } catch (e) {
    // Already delivered or removed (`not_found`): it is not queued any more, which is what was asked.
    if (!isNotFound(e)) throw e;
  }
  if (l) store.removeLocalQueued(l.localId);
}

/**
 * "Steer now": promote a queued message to `delivery: steer` (optional command). Falls back to
 * remove + re-send with `steer` when the daemon lacks `promote_queued` but has `remove_queued`.
 * Local (offline) entries just switch to steer.
 */
export async function promoteQueued(sid: SessionId, messageId: MessageId): Promise<void> {
  const l = localFor(sid, messageId);
  if (l && (l.state === 'offline' || l.state === 'failed')) {
    store.updateLocalQueued(l.localId, { delivery: 'steer', keepTools: false });
    return;
  }
  const id = l?.messageId ?? messageId;
  if (Client.isLocalId(id)) return;
  let r: unknown;
  try {
    r = await client.callOptional({ type: 'promote_queued', session_id: sid, message_id: id }, laneOptions(sid));
  } catch (e) {
    // Delivered meanwhile (`not_found`): it already reached the model, nothing left to promote.
    if (isNotFound(e)) return;
    throw e;
  }
  if (r) return;
  const q = store.sessions.get(sid)?.meta.queued.find((m) => m.id === id);
  if (!q) return;
  await removeQueued(sid, id);
  await sendMessage(sid, q.text, q.attachments, 'steer');
}

/** Retry a failed local send (queued tab "Retry"). */
export function retryQueued(localId: string): void {
  client.retryLocal(localId);
}

// =============================================================================================
// files and attachments

/** Upload dropped/pasted Files or picked files; resolves in input order. (Composer chips: use the drafts API below.) */
export async function uploadFiles(files: ReadonlyArray<File | BridgePickedFile>, sid?: SessionId | null): Promise<AttachmentMeta[]> {
  const bridge = getBridge();
  const out: AttachmentMeta[] = [];
  for (const f of files) {
    if (typeof File !== 'undefined' && f instanceof File) {
      out.push(await bridge.uploadAttachment({ name: f.name, mime: f.type || 'application/octet-stream', bytes: await f.arrayBuffer() }, sid));
    } else {
      const p = f as BridgePickedFile;
      if (p.path) out.push(await bridge.uploadPath(p.path, sid));
      else if (p.file) out.push(await bridge.uploadAttachment({ name: p.name, mime: p.mime, bytes: await p.file.arrayBuffer() }, sid));
    }
  }
  return out;
}

/** Native picker + upload (composer paperclip, Ctrl U). */
export async function pickAndUploadFiles(sid?: SessionId | null): Promise<AttachmentMeta[]> {
  const picked = await getBridge().pickFiles({ multiple: true });
  return picked.length ? uploadFiles(picked, sid) : [];
}

/** Composer attachment drafts (process-wide; keyed per composer). */
export const attachmentDrafts = new AttachmentDrafts(getBridge);

function maxAttachmentBytes(): number | undefined {
  return store.config?.limits.max_attachment_bytes || undefined;
}

/** The attachment chips of one composer (`key` = session id, or e.g. 'home'). */
export function useAttachmentDrafts(key: string): readonly AttachmentDraft[] {
  return useDrafts(attachmentDrafts, key);
}

/** Add files to a composer and start uploading (chips appear at once with a thumbnail and ≈ tokens). */
export function addAttachments(key: string, inputs: readonly AttachmentInput[], opts: Omit<AttachmentOptions, 'maxBytes'> = {}): AttachmentDraft[] {
  return attachmentDrafts.add(key, inputs, { ...opts, maxBytes: maxAttachmentBytes() });
}

/** Drop handler: uses real paths in Electron (upload in main, `source_path` kept), bytes elsewhere. */
export function addDroppedFiles(key: string, files: FileList | readonly File[], sid?: SessionId | null): AttachmentDraft[] {
  const list = Array.from(files);
  if (!list.length) return [];
  let paths: string[] = [];
  try {
    paths = getBridge().pathsForDroppedFiles(list);
  } catch {
    /* no paths: bytes */
  }
  return attachmentDrafts.add(key, list, { sessionId: sid ?? null, paths, maxBytes: maxAttachmentBytes() });
}

/**
 * Paste handler: image Files from the clipboard event when present, else the native clipboard
 * image (Electron). Returns the added drafts (empty when the clipboard had no file/image).
 */
export async function pasteAttachments(key: string, clipboardFiles: FileList | readonly File[] | null, sid?: SessionId | null): Promise<AttachmentDraft[]> {
  const files = clipboardFiles ? Array.from(clipboardFiles) : [];
  if (files.length) return attachmentDrafts.add(key, files, { sessionId: sid ?? null, maxBytes: maxAttachmentBytes() });
  const img = await getBridge()
    .readClipboardImage()
    .catch(() => null);
  return img ? attachmentDrafts.add(key, [img], { sessionId: sid ?? null, maxBytes: maxAttachmentBytes() }) : [];
}

/** Paperclip / Ctrl U: native picker, then drafts. */
export async function pickAttachments(key: string, sid?: SessionId | null): Promise<AttachmentDraft[]> {
  const picked = await getBridge().pickFiles({ multiple: true });
  return picked.length ? attachmentDrafts.add(key, picked, { sessionId: sid ?? null, maxBytes: maxAttachmentBytes() }) : [];
}

export function removeAttachment(key: string, localId: string): void {
  attachmentDrafts.remove(key, localId);
}

export function retryAttachment(key: string, localId: string): void {
  attachmentDrafts.retry(key, localId);
}

export function clearAttachments(key: string): void {
  attachmentDrafts.clear(key);
}

/** Move a composer's drafts to another key (Home composer → the session it created). */
export function moveAttachments(from: string, to: string): void {
  attachmentDrafts.move(from, to);
}

/**
 * `@` mention search (optional command). Pass the session, or a cwd for Home. Null when the
 * daemon does not support `list_files`.
 */
export async function listFiles(query: string, where: { sessionId?: SessionId; cwd?: string }, limit = 50): Promise<ListFilesResult | null> {
  return client.callOptional({ type: 'list_files', session_id: where.sessionId, cwd: where.cwd, query, limit });
}

/**
 * Full-text session search for the palette (optional command). Null when unsupported. Highlight
 * ranges come back as JS string (UTF-16) offsets into `snippet` (the daemon counts Unicode scalar
 * values; converted here), so `snippet.slice(start, end)` is the matched text.
 */
export async function searchSessions(query: string, limit = 30): Promise<SearchHit[] | null> {
  const r = await client.callOptional({ type: 'search_sessions', query, limit });
  return r ? r.results.map((h) => ({ ...h, highlights: scalarRangesToUtf16(h.snippet, h.highlights) })) : null;
}

// ---------------------------------------------------------------------------------------------
// reveal a message (search hits, notifications)

export interface RevealRequest {
  messageId: MessageId;
  /** Increments per request, so asking for the same message twice scrolls twice. */
  seq: number;
}

let revealSeq = 0;
const revealKey = (sid: SessionId) => `app:reveal:${sid}`;

/**
 * Ask the transcript of `sid` to scroll `messageId` into view once it is loaded (a palette
 * content-search hit: `requestReveal(hit.session_id, hit.message_id)` right after opening the
 * session). The transcript reads it with `useRevealRequest` and calls `clearRevealRequest` when
 * done. A null id clears the request.
 */
export function requestReveal(sid: SessionId, messageId: MessageId | null): void {
  setUiValue<RevealRequest | null>(revealKey(sid), messageId ? { messageId, seq: ++revealSeq } : null);
}

/** The pending reveal request of a session's transcript (see `requestReveal`), or null. */
export function useRevealRequest(sid: SessionId | null | undefined): RevealRequest | null {
  return useUiValue<RevealRequest | null>(sid ? revealKey(sid) : 'app:reveal:none', null)[0];
}

/** Mark a reveal request handled (only if it is still the current one). */
export function clearRevealRequest(sid: SessionId, seq?: number): void {
  const cur = getUiValue<RevealRequest | null>(revealKey(sid), null);
  if (cur && (seq === undefined || cur.seq === seq)) setUiValue<RevealRequest | null>(revealKey(sid), null);
}

const fileSearchCache = new Map<string, { at: number; result: ListFilesResult }>();
let fileCacheTap: (() => void) | null = null;

function ensureFileCacheInvalidation(): void {
  // Edits and shell commands change the tree: drop cached listings when one completes.
  fileCacheTap ??= store.tap((ev) => {
    if (ev.type === 'part_updated' && ev.part.type === 'tool_call' && ev.part.state === 'completed' && /^(edit|write|shell)$/.test(ev.part.name)) fileSearchCache.clear();
  });
}

/**
 * Debounced `@` file search with latest-wins cancellation (80 ms; cached 10 s; instant provisional
 * results from a cached prefix). `query` null = popover closed (idle). Status `unsupported` when the
 * daemon has no `list_files` (hide the `@` button).
 */
export function useFileSearch(query: string | null, where: FileSearchWhere): FileSearchState {
  const [searcher] = useState(() => {
    ensureFileCacheInvalidation();
    return new FileSearch((q, w, limit) => listFiles(q, { sessionId: w.sessionId ?? undefined, cwd: w.cwd ?? undefined }, limit), {
      cache: fileSearchCache,
      isSupported: () => store.features.list_files,
    });
  });
  const sessionId = where.sessionId ?? null;
  const cwd = where.cwd ?? null;
  useEffect(() => {
    searcher.search(query, { sessionId, cwd });
  }, [searcher, query, sessionId, cwd]);
  useEffect(() => () => searcher.dispose(), [searcher]);
  const subscribe = useCallback((cb: () => void) => searcher.subscribe(cb), [searcher]);
  const get = () => fileSearchStateFor(searcher.get(), query);
  return useSyncExternalStore(subscribe, get, get);
}

const localCorpus = {
  sessions: () => [...store.sessions.values()].map((e) => e.meta).filter((m) => listed(m)),
  messages: (sid: SessionId) => getMessages(sid),
};

/**
 * Debounced palette session search (`search_sessions`, latest wins). Falls back to titles + loaded
 * transcripts when the daemon lacks it (`source: 'local'`). Empty/null query = idle.
 */
export function useSessionSearch(query: string | null): SessionSearchState {
  const [searcher] = useState(() => new SessionSearch(searchSessions, localCorpus, { isSupported: () => store.features.search_sessions }));
  useEffect(() => {
    searcher.search(query);
  }, [searcher, query]);
  useEffect(() => () => searcher.dispose(), [searcher]);
  const subscribe = useCallback((cb: () => void) => searcher.subscribe(cb), [searcher]);
  const get = () => sessionSearchStateFor(searcher.get(), query);
  return useSyncExternalStore(subscribe, get, get);
}

const blobUrls = new Map<AttachmentId, { url: string | null; refs: number; promise: Promise<string>; revokeTimer?: ReturnType<typeof setTimeout> }>();
/** A mounted image whose download failed retries this many times (after 2, 5, 15 s, or on reconnect). */
const ATTACHMENT_RETRIES = 3;
const ATTACHMENT_RETRY_MS = [2_000, 5_000, 15_000];

/** Blob URL for an attachment (images: thumbnails/lightbox). Refcounted; revoked 30 s after the last user unmounts. */
export function useAttachmentUrl(att: Pick<AttachmentMeta, 'id' | 'mime'> | null | undefined): string | null {
  const id = att?.id ?? null;
  const mime = att?.mime ?? 'application/octet-stream';
  const [url, setUrl] = useState<string | null>(() => (id ? blobUrls.get(id)?.url ?? null : null));
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!id) return setUrl(null);
    let entry = blobUrls.get(id);
    if (!entry) {
      const e: { url: string | null; refs: number; promise: Promise<string>; revokeTimer?: ReturnType<typeof setTimeout> } = {
        url: null,
        refs: 0,
        promise: getBridge()
          .downloadAttachment(id)
          .then((bytes) => (e.url = URL.createObjectURL(new Blob([bytes], { type: mime })))),
      };
      // A failed download is never reused (daemon restarting): the next user downloads again.
      e.promise.catch(() => {
        if (blobUrls.get(id) === e) blobUrls.delete(id);
      });
      blobUrls.set(id, (entry = e));
    }
    const ent = entry;
    ent.refs++;
    clearTimeout(ent.revokeTimer);
    let alive = true;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    let offConn: (() => void) | undefined;
    ent.promise
      .then((u) => alive && setUrl(u))
      .catch((err: unknown) => {
        if (!alive) return;
        setUrl(null);
        // Mounted and failed: try again when the daemon is back (or after a short backoff for
        // other errors), a few times; never for a file the daemon does not have or refuses.
        const msg = err instanceof Error ? err.message : String(err);
        if (/not.?found|404|too large|413/i.test(msg) || attempt >= ATTACHMENT_RETRIES) return;
        const again = () => {
          if (!alive) return;
          offConn?.();
          clearTimeout(retryTimer);
          setAttempt((n) => n + 1);
        };
        if (store.connection.status !== 'connected') {
          offConn = store.subscribe('conn', () => store.connection.status === 'connected' && again());
        } else retryTimer = setTimeout(again, ATTACHMENT_RETRY_MS[attempt] ?? 15_000);
      });
    return () => {
      alive = false;
      offConn?.();
      clearTimeout(retryTimer);
      ent.refs--;
      if (ent.refs <= 0) {
        ent.revokeTimer = setTimeout(() => {
          if (ent.refs > 0) return;
          if (ent.url) URL.revokeObjectURL(ent.url);
          if (blobUrls.get(id) === ent) blobUrls.delete(id);
        }, 30_000);
      }
    };
  }, [id, mime, attempt]);
  return url;
}

interface LocalImageEntry {
  /** Settled read: the blob URL and the file's real path, or null (refused, missing, not an image). */
  value: LocalImage | null;
  settled: boolean;
  refs: number;
  promise: Promise<LocalImage | null>;
  timer?: ReturnType<typeof setTimeout>;
  /** Evicted from the cache: a read that settles afterwards revokes its URL at once. */
  dead: boolean;
  /** Mounted users to tell when a failed read expires while they are still on screen (they read again). */
  retry: Set<() => void>;
}

/** A local image read through the bridge: blob URL + the real path main read it from. */
export interface LocalImage {
  url: string;
  path: string | null;
}

/** Raster image types a `data:` URL may have to be shown (never SVG: a document, not a bitmap). */
export const RASTER_DATA_TYPES: Readonly<Record<string, string>> = { 'image/png': 'png', 'image/jpeg': 'jpg', 'image/jpg': 'jpg', 'image/gif': 'gif', 'image/webp': 'webp', 'image/bmp': 'bmp' };

/** The MIME type of a `data:` URL (lowercased), or null for anything else. */
export function dataUrlType(src: string): string | null {
  return /^data:([^;,]+)/i.exec(src)?.[1]?.trim().toLowerCase() ?? null;
}

/** A `data:` URL of a raster image type (`RASTER_DATA_TYPES`). */
export function isRasterDataUrl(src: string): boolean {
  const t = dataUrlType(src);
  return !!t && Object.hasOwn(RASTER_DATA_TYPES, t);
}

const localImages = new Map<string, LocalImageEntry>();
/**
 * A refused or failed read is remembered this long (a re-render does not ask main again); an image
 * still on screen then reads again, waiting twice as long after each further failure (up to
 * `LOCAL_IMAGE_FAIL_MAX_MS`).
 */
const LOCAL_IMAGE_FAIL_TTL_MS = 10_000;
const LOCAL_IMAGE_FAIL_MAX_MS = 5 * 60_000;
/** Failed reads in a row per image key (while it stays on screen). */
const localImageFailures = new Map<string, number>();
/** Blob URLs of unmounted images are kept this long (scrolling back re-uses them). */
const LOCAL_IMAGE_KEEP_MS = 30_000;
/** At most this many reads in flight (a message with 40 images does not start 40 file reads at once). */
const LOCAL_IMAGE_CONCURRENCY = 3;
let localImageActive = 0;
const localImageWaiting: Array<() => void> = [];

async function withLocalImageSlot<T>(fn: () => Promise<T>): Promise<T> {
  if (localImageActive >= LOCAL_IMAGE_CONCURRENCY) await new Promise<void>((r) => localImageWaiting.push(r));
  localImageActive++;
  try {
    return await fn();
  } finally {
    localImageActive--;
    localImageWaiting.shift()?.();
  }
}

function evictLocalImage(key: string, ent: LocalImageEntry): void {
  ent.dead = true;
  if (ent.value) URL.revokeObjectURL(ent.value.url);
  if (localImages.get(key) === ent) localImages.delete(key);
}

function readLocalImage(key: string, src: string, cwd: string): LocalImageEntry {
  const ent: LocalImageEntry = { value: null, settled: false, refs: 0, promise: Promise.resolve(null), dead: false, retry: new Set() };
  ent.promise = withLocalImageSlot(async () => {
    const bridge = getBridge();
    if (!bridge.readImage) return null;
    const res = await bridge.readImage(src, cwd);
    if (!res) return null;
    return { url: URL.createObjectURL(new Blob([res.bytes], { type: res.mime })), path: res.path ?? null };
  })
    .catch(() => null)
    .then((v) => {
      ent.settled = true;
      if (ent.dead) {
        // Evicted while the read was pending (unmounted for 30 s): never leak its URL.
        if (v) URL.revokeObjectURL(v.url);
        return null;
      }
      ent.value = v;
      if (v) {
        localImageFailures.delete(key);
      } else {
        // Refused or failed: forget it soon (or when the last user unmounts) so a later mount
        // retries; users still mounted then read again (the file may exist by now, or the
        // session's cwd become known to main).
        const failures = (localImageFailures.get(key) ?? 0) + 1;
        localImageFailures.set(key, failures);
        clearTimeout(ent.timer);
        ent.timer = setTimeout(
          () => {
            evictLocalImage(key, ent);
            for (const retry of [...ent.retry]) retry();
          },
          Math.min(LOCAL_IMAGE_FAIL_TTL_MS * 2 ** (failures - 1), LOCAL_IMAGE_FAIL_MAX_MS),
        );
      }
      return v;
    });
  return ent;
}

/**
 * A local image path from markdown (`![](shots/a.png)`), read through the bridge (Electron main
 * checks that it is an image inside the session's workspace; see `Bridge.readImage`) and shown as
 * a blob URL. Raster `data:image/…` URLs (`isRasterDataUrl`) and `blob:` sources pass through;
 * any other `data:` URL (SVG…) shows nothing and is never sent to main. Relative paths resolve
 * against `cwd`; without a `cwd` (no session) nothing is read. Refcounted; a blob URL is revoked
 * 30 s after its last user unmounts; a refused read is retried after 10 s at the earliest, and
 * again (backing off) while the image stays mounted.
 */
export function useLocalImage(src: string | null | undefined, cwd?: string | null): LocalImage | null {
  const isDirect = !!src && (isRasterDataUrl(src) || src.startsWith('blob:'));
  const key = src && !isDirect && !/^data:/i.test(src) && cwd ? `${cwd}::${src}` : null;
  const [value, setValue] = useState<LocalImage | null>(() => (key ? (localImages.get(key)?.value ?? null) : null));
  /** Bumped when a failed read expires while this image is mounted: the effect reads again. */
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!key || !src || !cwd) {
      setValue(null);
      return;
    }
    let ent = localImages.get(key);
    if (!ent) localImages.set(key, (ent = readLocalImage(key, src, cwd)));
    const e = ent;
    e.refs++;
    if (e.settled && e.value) clearTimeout(e.timer);
    let alive = true;
    const retry = () => {
      if (alive) setAttempt((n) => n + 1);
    };
    e.retry.add(retry);
    void e.promise.then(
      (v) => alive && setValue(v),
      () => alive && setValue(null),
    );
    return () => {
      alive = false;
      e.retry.delete(retry);
      e.refs--;
      if (e.refs > 0) return;
      if (e.settled && !e.value) {
        // Unmounted (not a retry, which finds the entry already evicted): the next mount starts over.
        if (!e.dead) localImageFailures.delete(key);
        evictLocalImage(key, e);
        return;
      }
      clearTimeout(e.timer);
      e.timer = setTimeout(() => {
        if (e.refs <= 0) evictLocalImage(key, e);
      }, LOCAL_IMAGE_KEEP_MS);
    };
  }, [key, src, cwd, attempt]);

  if (isDirect) return { url: src, path: null };
  return key ? value : null;
}

/** Blob URL for a local workspace image path (Markdown images): `useLocalImage(...)?.url`. */
export function useLocalImageUrl(src: string | null | undefined, cwd?: string | null): string | null {
  return useLocalImage(src, cwd)?.url ?? null;
}

// =============================================================================================
// settings / providers (optional commands)

/** Store a provider API key in the daemon (never read back). `null` removes it. */
export async function setApiKey(provider: string, key: string | null): Promise<SetApiKeyResult> {
  const r = await client.call({ type: 'set_api_key', provider, key });
  const cfg = store.config;
  const p = cfg?.providers[provider];
  if (cfg && p) store.setConfig({ ...cfg, providers: { ...cfg.providers, [provider]: { ...p, has_api_key: r.has_api_key, api_key_hint: r.api_key_hint } } });
  return r;
}

/** JSON merge-patch on config.toml (allowlisted fields only; see ConfigPatch). */
export async function updateConfig(patch: ConfigPatch): Promise<ConfigView> {
  const { config } = await client.call({ type: 'update_config', patch });
  store.setConfig(config);
  return config;
}

/** How often {@link updateConfigFrom} builds its patch again after a `stale` refusal. */
const STALE_RETRIES = 3;

/** The daemon refused a change built from settings that have changed since (`base_revision`). */
export function isStale(e: unknown): boolean {
  return e instanceof Error && (e as { code?: string }).code === 'stale';
}

/**
 * A change that rewrites a list (`safety.allow`, `lsp.trusted_dirs`, `search.disabled`…): `build`
 * makes the patch from the settings as the daemon has them now (it reads config.toml again first),
 * and the patch goes with their `revision`, so nothing added by hand in between is dropped. When the
 * settings changed meanwhile the daemon refuses it (`stale`) and the patch is built again. `build`
 * returns null when there is nothing to change. A daemon without revisions takes the patch as before.
 */
export async function updateConfigFrom(build: (config: ConfigView) => ConfigPatch | null): Promise<ConfigView> {
  for (let attempt = 0; ; attempt++) {
    const { config: fresh } = await client.call({ type: 'get_config' });
    store.setConfig(fresh);
    const patch = build(fresh);
    if (!patch) return fresh;
    try {
      const { config } = await client.call(
        fresh.revision ? { type: 'update_config', patch, base_revision: fresh.revision } : { type: 'update_config', patch },
      );
      store.setConfig(config);
      return config;
    } catch (e) {
      if (attempt < STALE_RETRIES && isStale(e)) continue;
      throw e;
    }
  }
}

/** Takes a notice about config.toml away (`ConfigView.notices`). */
export async function dismissConfigNotice(id: string): Promise<ConfigView> {
  const { config } = await client.call({ type: 'dismiss_config_notice', id });
  store.setConfig(config);
  return config;
}

/** Probe a provider (latency, model count, redacted error). */
export async function testProvider(provider: string): Promise<TestProviderResult> {
  return client.call({ type: 'test_provider', provider });
}

/** Every `web_search` engine and how it stands now, by priority (`null` on an older daemon). */
export async function fetchSearchEngines(): Promise<readonly SearchEngineStatus[] | null> {
  const r = await client.callOptional({ type: 'list_search_engines' });
  return r?.engines ?? null;
}

/** What the `desktop` tool did lately, newest first (`null` on an older daemon). */
export async function fetchDesktopActivity(): Promise<DesktopActivityResult | null> {
  return client.callOptional({ type: 'desktop_activity' });
}

/** The language servers: which are installed, which run where (`null` on an older daemon). */
export async function fetchLspStatus(): Promise<LspStatusResult | null> {
  return client.callOptional({ type: 'lsp_status' });
}

/** Store a search engine's API key in the daemon (never read back). `null` removes it. */
export async function setSearchKey(engine: string, key: string | null): Promise<SetSearchKeyResult> {
  return client.call({ type: 'set_search_key', engine, key });
}

/** One real search on one engine; it spends a search where searches cost money. */
export async function testSearchEngine(engine: string): Promise<TestSearchEngineResult> {
  return client.call({ type: 'test_search_engine', engine });
}

/** Chrome for Testing is a ~210 MB download and unzip: give `install_browser` time. */
export const INSTALL_BROWSER_TIMEOUT_MS = 30 * 60_000;

/** The `browser` tool's browser, solving services, spending and saved logins (`null` on an older daemon). */
export async function fetchBrowserStatus(): Promise<BrowserStatusResult | null> {
  return client.callOptional({ type: 'browser_status' });
}

/** Download Chrome for Testing into codado's data directory (minutes); the status afterwards. */
export async function installBrowser(): Promise<BrowserStatusResult> {
  return client.call({ type: 'install_browser' }, { timeoutMs: INSTALL_BROWSER_TIMEOUT_MS });
}

/** Close codado's browser and delete its profile (every site signed out; saved logins stay). */
export async function clearBrowserProfile(): Promise<BrowserStatusResult> {
  return client.call({ type: 'clear_browser_profile' });
}

/** Store a captcha-solving service's key in the daemon (never read back). `null` removes it. */
export async function setSolverKey(service: string, key: string | null): Promise<SetSolverKeyResult> {
  return client.call({ type: 'set_solver_key', service, key });
}

/** Ask a solving service for the account's balance (free); a failure is `ok: false`. */
export async function testSolver(service: string): Promise<TestSolverResult> {
  return client.call({ type: 'test_solver', service });
}

/** Add or replace a saved login; `password: null` keeps the stored one. The list afterwards. */
export async function setBrowserLogin(login: { name: string; site: string; username: string; password: string | null }): Promise<BrowserLoginsResult> {
  return client.call({ type: 'set_browser_login', ...login });
}

/** Delete a saved login. The list afterwards. */
export async function removeBrowserLogin(name: string): Promise<BrowserLoginsResult> {
  return client.call({ type: 'remove_browser_login', name });
}

/** A saved login's password, for the user to see. Keep it only while it is on screen. */
export async function revealBrowserLogin(name: string): Promise<RevealBrowserLoginResult> {
  return client.call({ type: 'reveal_browser_login', name });
}

// ---- the browser pane (components/browser/BrowserPane.tsx) ----

/**
 * This connection's live view of a session's browser: the tab to show (null: follow the agent),
 * the pane's CSS size and devicePixelRatio. `sessionId: null` stops it. The state now (`null` on a
 * daemon without the pane). Frames and state changes arrive as events (lib/browserView.ts).
 */
export async function browserView(view: { sessionId: SessionId | null; tab?: string | null; width?: number; height?: number; scale?: number }): Promise<BrowserViewState | null> {
  if (view.sessionId === null) return client.callOptional({ type: 'browser_view', session_id: null });
  return client.callOptional({
    type: 'browser_view',
    session_id: view.sessionId,
    tab: view.tab ?? null,
    width: view.width === undefined ? null : Math.max(0, Math.round(view.width)),
    height: view.height === undefined ? null : Math.max(0, Math.round(view.height)),
    scale: view.scale ?? null,
  });
}

/** `browser_frame` `frame` was drawn (or dropped): the next one may come. Never throws. */
export function browserViewAck(frame: number): void {
  client.callOptional({ type: 'browser_view_ack', frame }).catch(() => {});
}

/** The user's input in the pane, to the viewed tab (or `tab`). */
export async function browserInput(sessionId: SessionId, input: BrowserInputEvent, tab?: string | null): Promise<void> {
  await client.callOptional({ type: 'browser_input', session_id: sessionId, tab: tab ?? null, input });
}

/** Pop the session's browser out as its own window (`popped: true`) or dock it back in the pane. The state afterwards. */
export async function browserWindow(sessionId: SessionId, popped: boolean): Promise<BrowserViewState | null> {
  return client.callOptional({ type: 'browser_window', session_id: sessionId, popped });
}

// ---- the user's terminals (components/terminal) ----

interface TerminalSize {
  cols: number;
  rows: number;
}

/** The notes sessions keep for later ones (`null` on a daemon without memory). */
export async function listMemories(): Promise<ListMemoriesResult | null> {
  return client.callOptional({ type: 'list_memories' });
}

/** Write a note; one of the same name and project is replaced. As stored. */
export async function saveMemory(note: { project: string | null; name: string; description: string; kind: MemoryKind; text: string }): Promise<MemoryNote> {
  return client.call({ type: 'save_memory', ...note });
}

export async function deleteMemory(project: string | null, name: string): Promise<void> {
  await client.call({ type: 'delete_memory', project, name });
}

/** The agent types: built in, the user's, and those of the folder `project` (`null` on an older daemon). */
export async function listAgentTypes(project: string | null): Promise<AgentTypesResult | null> {
  return client.callOptional({ type: 'list_agent_types', project });
}

/** Write a type (`replaces`, `path`: the name and the file it had; null = a new one). As stored. */
export async function saveAgentType(project: string | null, replaces: string | null, path: string | null, agentType: AgentType): Promise<AgentTypeView> {
  return client.call({ type: 'save_agent_type', project, replaces, path, agent_type: agentType });
}

/** `path`: its file as listed (two files can say the same name). */
export async function deleteAgentType(project: string | null, name: string, path: string | null): Promise<void> {
  await client.call({ type: 'delete_agent_type', project, name, path });
}

/** Approve or refuse a project's type; `path` and `fingerprint` are the file and the content that was shown. */
export async function trustAgentType(project: string, name: string, path: string | null, allow: boolean, fingerprint: string | null): Promise<AgentTypeView> {
  return client.call({ type: 'trust_agent_type', project, name, path, allow, fingerprint });
}

/** A session's terminals and the shells this computer has (`null` on a daemon without terminals). */
export async function terminalList(sessionId: SessionId): Promise<TerminalListResult | null> {
  return client.callOptional({ type: 'terminal_list', session_id: sessionId });
}

/** How many terminals of any session have something running (0 when the daemon cannot tell). */
export async function busyTerminals(): Promise<number> {
  const r = await client.callOptional({ type: 'terminal_list', session_id: null }).catch(() => null);
  return r?.terminals.length ?? 0;
}

/** Open a terminal in the session's folder (`shell` null: the default one). */
export async function terminalOpen(sessionId: SessionId, shell: string | null, size: TerminalSize): Promise<TerminalInfo | null> {
  return client.callOptional({ type: 'terminal_open', session_id: sessionId, shell, ...size });
}

/** Type a command at a free prompt of that shell, in a new terminal when there is none. */
export async function terminalRun(sessionId: SessionId, command: string, shell: string | null, size: TerminalSize): Promise<TerminalInfo | null> {
  return client.callOptional({ type: 'terminal_run', session_id: sessionId, command, shell, ...size });
}

/** Get a terminal's output here (lib/terminals.ts), what it printed so far first. */
export async function terminalAttach(id: string, cols: number, rows: number): Promise<TerminalInfo | null> {
  return client.callOptional({ type: 'terminal_attach', terminal_id: id, cols, rows });
}

export async function terminalClose(id: string): Promise<void> {
  await client.callOptional({ type: 'terminal_close', terminal_id: id });
}

/** These four never throw: the terminal may have ended, and its panel says so. */
export function terminalDetach(id: string): void {
  client.callOptional({ type: 'terminal_detach', terminal_id: id }).catch(() => {});
}

export function terminalAck(id: string, offset: number): void {
  client.callOptional({ type: 'terminal_ack', terminal_id: id, offset }).catch(() => {});
}

export function terminalInput(id: string, data: string): void {
  client.callOptional({ type: 'terminal_input', terminal_id: id, data }).catch(() => {});
}

export function terminalResize(id: string, cols: number, rows: number): void {
  client.callOptional({ type: 'terminal_resize', terminal_id: id, cols, rows }).catch(() => {});
}

/** Whether this client shows the browser in its pane (main sends it in Electron; tests, the dev page). */
export async function browserClient(dock: boolean, home?: { x: number; y: number } | null): Promise<void> {
  await client.callOptional({ type: 'browser_client', dock, ...(home ? { home } : {}) });
}

/** The services a provider can be added from (`null` on a daemon without presets). */
export async function fetchProviderPresets(): Promise<readonly ProviderPreset[] | null> {
  const r = await client.callOptional({ type: 'list_provider_presets' });
  return r?.presets ?? null;
}

/**
 * Add a provider from a preset and/or a base URL. The daemon tests the connection first and saves
 * nothing when it fails (unless `force`); on success its `config_updated` brings the new entry.
 */
export async function addProvider(args: { id: string; preset: string | null; baseUrl: string | null; apiKey: string | null; force?: boolean }): Promise<AddProviderResult> {
  const r = await client.call({ type: 'add_provider', id: args.id, preset: args.preset, base_url: args.baseUrl, api_key: args.apiKey, force: args.force ?? false });
  if (r.added) void refreshProviders();
  return r;
}

/**
 * Change a provider's address, extra headers or model-list settings. A changed connection is
 * tested first and nothing is saved when it fails (unless `force`); on another origin the key and
 * header values it had stay behind, and only `apiKey` goes there. `config_updated` brings the entry.
 */
export async function updateProvider(args: { id: string; edit: ProviderEdit; apiKey: string | null; force?: boolean }): Promise<UpdateProviderResult> {
  const r = await client.call({ type: 'update_provider', id: args.id, ...args.edit, api_key: args.apiKey, force: args.force ?? false });
  if (r.updated) void refreshProviders();
  return r;
}

/** Remove a provider and the key the daemon stored for it. */
export async function removeProvider(id: string): Promise<void> {
  await client.call({ type: 'remove_provider', id });
  const cfg = store.config;
  if (cfg?.providers[id]) {
    const { [id]: _gone, ...rest } = cfg.providers;
    store.setConfig({ ...cfg, providers: rest });
  }
  void refreshProviders();
}

/** Re-read provider health (status bar, picker, settings). */
export async function refreshProviders(): Promise<readonly ProviderStatus[] | null> {
  const r = await client.callOptional({ type: 'list_providers' });
  if (r) store.setProviders(r.providers);
  return r?.providers ?? null;
}
