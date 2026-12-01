/**
 * Transcript row model (DESIGN.md §6.6, §6.10): one virtual row per message part group — a user
 * message, a thinking block, a prose block, a tool call (or an "Explored …" group of read-only
 * calls), a turn summary, an end-of-turn footer, the per-turn footer and the live status row.
 *
 * The daemon writes one assistant message per step, so a turn (user message → N assistant
 * messages) is assembled here: tool groups and the per-turn footer span step messages.
 *
 * Performance (frontend-perf §7): rows are cached per turn and compared structurally, so a text
 * delta in the live message returns the SAME rows array (the virtualizer keeps its measurements
 * and no row re-renders except the one subscribed to that part). Lane "transcript".
 */
import { useEffect, useMemo } from 'react';
import { endedByRestart, getMessage, useMessageIds, useSession, useStoreValue } from '@/lib/api';
import type { Message, MessageId, Part, SessionId, SessionStatus, ToolCallPart } from '@/lib/protocol/types';
import { diffStatOf } from '@/lib/tools';
import { useUiValue } from '@/lib/uiState';

/** Space above a row: turn (32 / 24 compact), block (16 / 12), tight (12), none. */
export type Gap = 'turn' | 'block' | 'tight' | 'none';

export interface CallRef {
  mid: MessageId;
  index: number;
}

export interface TurnStats {
  tools: number;
  edits: number;
  shells: number;
  added: number;
  removed: number;
  durationMs: number | null;
}

export type EndReason = 'error' | 'aborted' | 'length' | 'content_filter' | 'interrupted' | 'unknown';

interface RowBase {
  /** Stable React / virtualizer key. */
  key: string;
  gap: Gap;
  /** Key of the turn this row belongs to (the user message id, or `t0:<first id>`). */
  turn: string;
}

export type Row =
  | (RowBase & { kind: 'user'; mid: MessageId; last: boolean })
  | (RowBase & { kind: 'thinking'; mid: MessageId; index: number; live: boolean })
  | (RowBase & { kind: 'prose'; mid: MessageId; index: number; live: boolean })
  | (RowBase & { kind: 'image'; mid: MessageId; index: number })
  /** One tool call. `latest`: the newest call of a running turn (a shell stays open). */
  | (RowBase & { kind: 'tool'; mid: MessageId; index: number; latest: boolean; turnOpen: boolean })
  /** Consecutive completed read-only calls: "Explored 2 files, 1 search". */
  | (RowBase & { kind: 'group'; calls: CallRef[]; turnOpen: boolean })
  /** Finished turn with > 12 tool calls: the middle folds into this row. */
  | (RowBase & { kind: 'summary'; stats: TurnStats; expanded: boolean; hidden: number })
  | (RowBase & { kind: 'end'; mid: MessageId; reason: EndReason; abortedTools: number; last: boolean })
  /** A failed or stopped answer that `retry_turn` replaced (`Message.discarded`): one quiet line. */
  | (RowBase & { kind: 'discarded'; mid: MessageId })
  /** What one action took out of the context (`Message.removed_at`): one quiet line with Restore. */
  | (RowBase & { kind: 'removed'; mids: MessageId[]; at: number })
  | (RowBase & { kind: 'footer'; mids: MessageId[]; userMid: MessageId | null; last: boolean })
  /** Last turn only: notices, stall, "waiting for the model", streaming rate. */
  | (RowBase & { kind: 'status'; since: number; open: boolean; waiting: boolean });

export type RowKind = Row['kind'];

/** Read-only tools that fold into "Explored …" groups (todo / job_output stay separate rows). */
const GROUPABLE: ReadonlySet<string> = new Set(['read', 'grep', 'glob', 'list', 'webfetch']);
/** A finished turn with more tool calls than this folds into a summary row. */
export const FOLD_THRESHOLD = 12;

export function isGroupable(p: ToolCallPart): boolean {
  return GROUPABLE.has(p.name) && p.state === 'completed';
}

export function isLiveStatus(status: SessionStatus | undefined): boolean {
  return status === 'running' || status === 'awaiting_permission';
}

function visiblePart(p: Part, live: boolean): boolean {
  switch (p.type) {
    case 'text':
      return live || p.text.trim().length > 0;
    case 'reasoning':
      return live || p.text.trim().length > 0;
    case 'tool_call':
    case 'attachment':
      return true;
    default:
      return false;
  }
}

function toolDuration(calls: ToolCallPart[]): number | null {
  let start = Infinity;
  let end = -Infinity;
  for (const c of calls) {
    if (c.started_at != null) start = Math.min(start, c.started_at);
    if (c.ended_at != null) end = Math.max(end, c.ended_at);
  }
  return Number.isFinite(start) && Number.isFinite(end) && end > start ? end - start : null;
}

export function turnStats(calls: ToolCallPart[]): TurnStats {
  let edits = 0;
  let shells = 0;
  let added = 0;
  let removed = 0;
  for (const c of calls) {
    if (c.name === 'edit' || c.name === 'write') {
      edits++;
      const s = diffStatOf(c);
      if (s) {
        added += s.added;
        removed += s.removed;
      }
    } else if (c.name === 'shell') shells++;
  }
  return { tools: calls.length, edits, shells, added, removed, durationMs: toolDuration(calls) };
}

export interface TurnContext {
  /** First turn of the session (no turn gap above the first row). */
  first: boolean;
  /** Last turn of the session (status row; end-footer actions). */
  last: boolean;
  /** The turn is still running (last turn + session running / awaiting permission). */
  open: boolean;
  /** The user expanded this turn's fold summary. */
  expanded: boolean;
  /** The streaming assistant message (last message, unfinished, session live). */
  liveMid: MessageId | null;
  /**
   * Last turn of a session whose status is `interrupted` (the daemon stopped mid-turn). A user Stop
   * always leaves the session idle, so an `aborted` last answer here was cut by a shutdown
   * (`codado stop --now`, a handoff), not "Stopped by you".
   */
  interrupted?: boolean;
  /**
   * Last turn of a session whose status is `error`. A turn can fail before any answer exists (the
   * daemon could not build the request: no key, unknown model…); it then gets an end row anyway.
   */
  failed?: boolean;
}

/** Build the rows of one turn (a user message, if any, plus the assistant messages after it). Pure. */
export function buildTurnRows(msgs: readonly Message[], ctx: TurnContext): Row[] {
  const rows: Row[] = [];
  const head = msgs[0];
  if (!head) return rows;
  const turn = head.role === 'user' ? head.id : `t0:${head.id}`;
  let userMid: MessageId | null = null;
  const assistant: Message[] = [];
  for (const m of msgs) {
    if (m.role === 'user' && m === head) {
      rows.push({ kind: 'user', key: `u:${m.id}`, gap: 'turn', turn, mid: m.id, last: ctx.last });
      userMid = m.id;
    } else if (m.role === 'assistant') assistant.push(m);
  }

  // Assistant content rows, grouping consecutive completed read-only calls (across step messages).
  const content: Row[] = [];
  const calls: ToolCallPart[] = [];
  let lastToolRow = -1;
  let pendingGroup: { refs: CallRef[]; parts: ToolCallPart[] } | null = null;
  let prevKind: RowKind | null = null;
  const nextGap = (kind: RowKind): Gap => {
    // The first assistant row is a new turn (32 px below the user bubble); then blocks.
    const g: Gap = content.length === 0 ? 'turn' : prevKind === 'prose' && kind === 'prose' ? 'tight' : 'block';
    prevKind = kind;
    return g;
  };
  const flushGroup = () => {
    if (!pendingGroup) return;
    const first = pendingGroup.refs[0]!;
    const key = `t:${first.mid}:${first.index}`;
    if (pendingGroup.refs.length === 1) content.push({ kind: 'tool', key, gap: nextGap('tool'), turn, mid: first.mid, index: first.index, latest: false, turnOpen: ctx.open });
    else content.push({ kind: 'group', key, gap: nextGap('group'), turn, calls: pendingGroup.refs, turnOpen: ctx.open });
    lastToolRow = content.length - 1;
    pendingGroup = null;
  };

  for (const m of assistant) {
    if (m.discarded) {
      // Retried attempt: it never ran a tool (tools run only after a response ended normally), so
      // nothing it did is lost; show it as one line, not as the answer.
      flushGroup();
      content.push({ kind: 'discarded', key: `d:${m.id}`, gap: nextGap('discarded'), turn, mid: m.id });
      continue;
    }
    const isLive = m.id === ctx.liveMid;
    const lastIdx = m.parts.length - 1;
    m.parts.forEach((p, i) => {
      const livePart = isLive && i === lastIdx;
      if (!visiblePart(p, livePart)) return;
      if (p.type === 'tool_call') {
        calls.push(p);
        if (isGroupable(p)) {
          (pendingGroup ??= { refs: [], parts: [] }).refs.push({ mid: m.id, index: i });
          pendingGroup.parts.push(p);
          return;
        }
        flushGroup();
        content.push({ kind: 'tool', key: `t:${m.id}:${i}`, gap: nextGap('tool'), turn, mid: m.id, index: i, latest: false, turnOpen: ctx.open });
        lastToolRow = content.length - 1;
        return;
      }
      flushGroup();
      if (p.type === 'reasoning') content.push({ kind: 'thinking', key: `p:${m.id}:${i}`, gap: nextGap('thinking'), turn, mid: m.id, index: i, live: livePart });
      else if (p.type === 'text') content.push({ kind: 'prose', key: `p:${m.id}:${i}`, gap: nextGap('prose'), turn, mid: m.id, index: i, live: livePart });
      else if (p.type === 'attachment') content.push({ kind: 'image', key: `p:${m.id}:${i}`, gap: nextGap('image'), turn, mid: m.id, index: i });
    });
  }
  flushGroup();

  if (ctx.open && lastToolRow >= 0) {
    const r = content[lastToolRow]!;
    if (r.kind === 'tool') content[lastToolRow] = { ...r, latest: true };
  }

  // Fold the middle of long finished turns into a summary row.
  const kept = assistant.filter((m) => !m.discarded);
  const lastMsg = kept[kept.length - 1];
  const finished = !ctx.open && !!lastMsg;
  if (finished && calls.length > FOLD_THRESHOLD) {
    const firstTool = content.findIndex((r) => r.kind === 'tool' || r.kind === 'group');
    const firstProse = content.findIndex((r) => r.kind === 'prose');
    let lastProse = -1;
    for (let i = content.length - 1; i >= 0; i--) {
      if (content[i]!.kind === 'prose') {
        lastProse = i;
        break;
      }
    }
    const a = firstProse >= 0 && firstProse < firstTool ? firstProse + 1 : 0;
    const b = lastProse > a ? lastProse : content.length;
    if (b - a >= 2) {
      const stats = turnStats(calls);
      const summary: Row = { kind: 'summary', key: `s:${turn}`, gap: content[a]!.gap, turn, stats, expanded: ctx.expanded, hidden: b - a };
      if (ctx.expanded) {
        const first = content[a]!;
        content.splice(a, 1, summary, { ...first, gap: 'block' } as Row);
      } else {
        content.splice(a, b - a, summary);
        // The row after the fold keeps a block gap (it may have been 'tight' after prose).
        const after = content[a + 1];
        if (after && after.gap === 'tight') content[a + 1] = { ...after, gap: 'block' } as Row;
      }
    }
  }
  rows.push(...content);

  // Last turn: live status (notices, stall, waiting, streaming rate).
  if (ctx.last) {
    const waiting = ctx.open && content.length === 0;
    rows.push({ kind: 'status', key: `st:${turn}`, gap: rows.length ? 'block' : 'turn', turn, since: head.created_at, open: ctx.open, waiting });
  }

  // Finished turn: abnormal end footer + per-turn footer.
  if (finished && lastMsg) {
    const f = lastMsg.finish;
    // `null` on a turn that is not running = the daemon stopped mid-stream (restart). The daemon's
    // crash recovery instead records `aborted` with no `finished_at` (endedByRestart): that is an
    // interruption too, not "Stopped by you". A turn that ends on `tool_calls` stopped at
    // limits.max_steps; the daemon's notice explains it.
    const user = head.role === 'user' ? head : null;
    const reason: EndReason | null =
      f === null || endedByRestart(lastMsg, user) || (f === 'aborted' && ctx.interrupted) ? 'interrupted' : f === 'stop' || f === 'tool_calls' ? null : f;
    if (reason) {
      const abortedTools = calls.filter((c) => c.state === 'aborted').length;
      rows.push({ kind: 'end', key: `e:${turn}`, gap: 'block', turn, mid: lastMsg.id, reason, abortedTools, last: ctx.last });
    }
    rows.push({ kind: 'footer', key: `f:${turn}`, gap: 'tight', turn, mids: assistant.map((m) => m.id), userMid, last: ctx.last });
  } else if (!ctx.open && !lastMsg && ctx.last && head.role === 'user' && (ctx.failed || ctx.interrupted)) {
    // Failed (or cut off) before any answer, or every attempt was discarded: the end row still
    // offers Retry / Resume. It names the user message; EndFooter takes the error from the
    // turn's notice.
    rows.push({ kind: 'end', key: `e:${turn}`, gap: 'block', turn, mid: head.id, reason: ctx.failed ? 'error' : 'interrupted', abortedTools: 0, last: true });
  }
  return rows;
}

// ---------------------------------------------------------------------------------------------
// structural equality (keeps array identity across text deltas)

function sameRefs(a: readonly CallRef[], b: readonly CallRef[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i]!.mid !== b[i]!.mid || a[i]!.index !== b[i]!.index) return false;
  return true;
}

function sameStrings(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

export function sameRow(x: Row, y: Row): boolean {
  if (x === y) return true;
  if (x.kind !== y.kind || x.key !== y.key || x.gap !== y.gap || x.turn !== y.turn) return false;
  const a = x as unknown as Record<string, unknown>;
  const b = y as unknown as Record<string, unknown>;
  for (const k of Object.keys(a)) {
    const va = a[k];
    const vb = b[k];
    if (va === vb) continue;
    if (k === 'calls') {
      if (!sameRefs(va as CallRef[], vb as CallRef[])) return false;
    } else if (k === 'mids') {
      if (!sameStrings(va as string[], vb as string[])) return false;
    } else if (k === 'stats') {
      const s = va as TurnStats;
      const t = vb as TurnStats;
      if (s.tools !== t.tools || s.edits !== t.edits || s.shells !== t.shells || s.added !== t.added || s.removed !== t.removed || s.durationMs !== t.durationMs) return false;
    } else return false;
  }
  return true;
}

export function sameRows(a: readonly Row[], b: readonly Row[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (!sameRow(a[i]!, b[i]!)) return false;
  return true;
}

/**
 * `next` with every row that did not change replaced by its previous object (memoized row
 * components and height estimates key on row identity); `prev` itself when nothing changed.
 */
export function reuseRows(prev: readonly Row[], next: Row[]): Row[] {
  if (sameRows(prev, next)) return prev as Row[];
  const byKey = new Map<string, Row>();
  for (const r of prev) byKey.set(r.key, r);
  return next.map((r) => {
    const p = byKey.get(r.key);
    return p && sameRow(p, r) ? p : r;
  });
}

// ---------------------------------------------------------------------------------------------
// session-level assembly with per-turn caching

interface TurnCache {
  msgs: Array<Message | undefined>;
  ctx: string;
  rows: Row[];
}

interface SessionCache {
  ids: readonly MessageId[];
  /** `ids` without removed messages, and a signature of what was removed. */
  live: readonly MessageId[];
  removedSig: string;
  bounds: Array<[number, number]>;
  turns: Map<string, TurnCache>;
  removed: Map<string, Row>;
  rows: Row[];
}

const caches = new Map<SessionId, SessionCache>();
const CACHE_SESSIONS = 12;

/** Turn boundaries: a turn starts at every user-role message. */
export function turnBounds(ids: readonly MessageId[], get: (id: MessageId) => Message | undefined): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  let start = 0;
  for (let i = 1; i < ids.length; i++) {
    if (get(ids[i]!)?.role === 'user') {
      out.push([start, i]);
      start = i;
    }
  }
  if (ids.length) out.push([start, ids.length]);
  return out;
}

/** What one action removed, and how many live messages come before it. */
export interface RemovedGroup {
  at: number;
  mids: MessageId[];
  position: number;
}

/**
 * Splits a session's messages: those in the context (and retried attempts, which their turn shows),
 * and the groups the user removed. Erased messages have nothing to show and drop out.
 */
export function splitRemoved(ids: readonly MessageId[], get: (id: MessageId) => Message | undefined): { live: MessageId[]; groups: RemovedGroup[] } {
  const live: MessageId[] = [];
  const groups: RemovedGroup[] = [];
  for (const id of ids) {
    const m = get(id);
    if (m?.removed_at == null) {
      live.push(id);
      continue;
    }
    if (!m.parts.length) continue;
    const last = groups[groups.length - 1];
    if (last && last.at === m.removed_at && last.position === live.length) last.mids.push(id);
    else groups.push({ at: m.removed_at, mids: [id], position: live.length });
  }
  return { live, groups };
}

export interface BuildInput {
  ids: readonly MessageId[];
  get(id: MessageId): Message | undefined;
  status: SessionStatus | undefined;
  /** Turn keys whose fold summary is expanded. */
  folds: readonly string[];
}

/** Rows for a whole session; identical input structure returns the previous array. */
export function buildRows(sid: SessionId, input: BuildInput): Row[] {
  const { ids, get, status, folds } = input;
  let cache = caches.get(sid);
  if (!cache) {
    if (caches.size >= CACHE_SESSIONS) caches.delete(caches.keys().next().value as SessionId);
    cache = { ids: [], live: [], removedSig: '', bounds: [], turns: new Map(), removed: new Map(), rows: [] };
  } else caches.delete(sid); // LRU: re-inserted below as the most recent
  caches.set(sid, cache);
  const { live: liveIds, groups } = splitRemoved(ids, get);
  const removedSig = groups.map((g) => `${g.at}:${g.position}:${g.mids.length}`).join();
  const removedChanged = removedSig !== cache.removedSig;
  if (cache.ids !== ids || removedChanged) {
    cache.live = liveIds;
    cache.bounds = turnBounds(liveIds, get);
    cache.ids = ids;
    cache.removedSig = removedSig;
  }
  const visibleIds = cache.live;
  const lastId = visibleIds[visibleIds.length - 1];
  const lastMsg = lastId ? get(lastId) : undefined;
  const live = isLiveStatus(status);
  const liveMid = live && lastMsg && lastMsg.role === 'assistant' && lastMsg.finish === null ? lastMsg.id : null;

  const out: Row[][] = [];
  let changed = removedChanged;
  const nextTurns = new Map<string, TurnCache>();
  const nTurns = cache.bounds.length;
  // Removed groups stand where they were, between turns; one that was inside a turn (a steering
  // message, a rewind cut mid-turn) follows that turn.
  const nextRemoved = new Map<string, Row>();
  let nextGroup = 0;
  const emitRemoved = (upTo: number) => {
    while (nextGroup < groups.length && groups[nextGroup]!.position <= upTo) {
      const g = groups[nextGroup++]!;
      const key = `r:${g.at}:${g.position}`;
      const row: Row = { kind: 'removed', key, gap: 'block', turn: key, mids: g.mids, at: g.at };
      const prev = cache!.removed.get(key);
      const kept = prev && sameRow(prev, row) ? prev : row;
      nextRemoved.set(key, kept);
      out.push([kept]);
    }
  };
  cache.bounds.forEach(([a, b], t) => {
    emitRemoved(a);
    const msgs: Array<Message | undefined> = [];
    for (let i = a; i < b; i++) msgs.push(get(visibleIds[i]!));
    const head = msgs[0];
    const key = head ? (head.role === 'user' ? head.id : `t0:${head.id}`) : `x:${a}`;
    const isLast = t === nTurns - 1;
    const ctx: TurnContext = {
      first: t === 0,
      last: isLast,
      open: isLast && live,
      expanded: folds.includes(key),
      liveMid: isLast ? liveMid : null,
      interrupted: isLast && status === 'interrupted',
      failed: isLast && status === 'error',
    };
    const ctxSig = `${ctx.first ? 1 : 0}${ctx.last ? 1 : 0}${ctx.open ? 1 : 0}${ctx.expanded ? 1 : 0}${ctx.interrupted ? 1 : 0}${ctx.failed ? 1 : 0}${ctx.liveMid ?? ''}`;
    const prev = cache!.turns.get(key);
    let rows: Row[];
    if (prev && prev.ctx === ctxSig && prev.msgs.length === msgs.length && prev.msgs.every((m, i) => m === msgs[i])) {
      rows = prev.rows;
    } else {
      const built = buildTurnRows(msgs.filter((m): m is Message => !!m), ctx);
      rows = prev ? reuseRows(prev.rows, built) : built;
    }
    if (!prev || rows !== prev.rows) changed = true;
    nextTurns.set(key, { msgs, ctx: ctxSig, rows });
    out.push(rows);
    emitRemoved(b - 1);
  });
  emitRemoved(Infinity);
  if (nextTurns.size !== cache.turns.size) changed = true;
  cache.turns = nextTurns;
  cache.removed = nextRemoved;
  if (!changed && cache.rows.length) return cache.rows;
  const flat = out.flat();
  if (sameRows(flat, cache.rows)) return cache.rows;
  cache.rows = flat;
  return flat;
}

/** Forget a session's cached rows (tests). */
export function resetRowCache(sid?: SessionId): void {
  if (sid) caches.delete(sid);
  else caches.clear();
}

/** Whether a session's rows are cached (tests). */
export function hasRowCache(sid: SessionId): boolean {
  return caches.has(sid);
}

/**
 * Drop the cached rows of sessions whose history the data layer released (`clearHistory` once a
 * session leaves the visible + recent set) or that were deleted: the cache holds their messages,
 * which would otherwise stay in memory until 12 other sessions were opened.
 */
export function sweepRowCache(keep?: SessionId): void {
  for (const [sid, c] of caches) {
    if (sid === keep) continue;
    const first = c.ids[0];
    if (!first || !getMessage(sid, first)) caches.delete(sid);
  }
}

const EMPTY_FOLDS: readonly string[] = Object.freeze([]);

export function foldsKey(sid: SessionId): string {
  return `tx:folds:${sid}`;
}

/**
 * Rows of a session, reactive. Subscribes to the message order and to the messages of the last two
 * turns (the only ones whose structure changes while a turn runs).
 */
export function useTranscriptRows(sid: SessionId): readonly Row[] {
  const ids = useMessageIds(sid);
  const status = useSession(sid)?.status;
  const [folds] = useUiValue<readonly string[]>(foldsKey(sid), EMPTY_FOLDS);
  // Opening / leaving a transcript is when the data layer releases older sessions' history.
  useEffect(() => {
    sweepRowCache(sid);
    return () => sweepRowCache();
  }, [sid]);
  const keys = useMemo(() => {
    // `s:` too: a resync snapshot may rewrite older messages (their turns are re-checked by identity).
    const out: Array<`o:${string}` | `m:${string}` | `s:${string}`> = [`o:${sid}`, `s:${sid}`];
    let users = 0;
    for (let i = ids.length - 1; i >= 0; i--) {
      out.push(`m:${ids[i]!}`);
      if (getMessage(sid, ids[i]!)?.role === 'user' && ++users === 2) break;
    }
    return out;
  }, [sid, ids]);
  return useStoreValue(keys, () => buildRows(sid, { ids, get: (id) => getMessage(sid, id), status, folds }), [sid, ids, status, folds]);
}
