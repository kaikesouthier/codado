/**
 * Derived, presentation-ready session state (DESIGN.md §6.2, §6.3, §11): the status glyph with its
 * priority rule and the sidebar "line 2" text. Pure; the store calls these through api.ts.
 * Owner: data lane.
 */
import { formatCost, formatElapsed, providerTile, relativeToCwd, splitModelRef } from './format';
import type { Message, PermissionRequest, Session, SessionActivity } from './protocol/types';
import { changedFiles, toolDisplayName, type ChangedFile } from './tools';
import type { SessionEntry } from './store/store';

/** One glyph per state (DESIGN.md §6.3). */
export type StatusGlyphKind = 'needs_you' | 'error' | 'stalled' | 'running' | 'interrupted' | 'unread' | 'idle' | 'done';

/** No token for this long while running = stalled. */
export const STALL_MS = 5 * 60_000;

/**
 * Running with no model token for ≥ 5 min (DESIGN.md §6.3). A tool that runs long (a build, a
 * test suite) is not a stall: the provider is not involved while it runs.
 */
export function isStalled(entry: Pick<SessionEntry, 'meta' | 'activity' | 'lastTokenAt'> & { turnStartedAt?: number | null }, now: number = Date.now()): boolean {
  if (entry.meta.status !== 'running' || entry.activity?.kind === 'tool') return false;
  // The newest sign of progress: a token (daemon or local) or the start of this turn (a token
  // from an earlier turn must not make a fresh turn look stalled).
  let last: number | null = null;
  for (const t of [entry.activity?.last_token_at, entry.lastTokenAt, entry.activity?.turn_started_at, entry.turnStartedAt]) {
    if (typeof t === 'number' && (last === null || t > last)) last = t;
  }
  return last !== null && now - last >= STALL_MS;
}

export function sessionGlyph(entry: SessionEntry, unread: boolean, now: number = Date.now()): StatusGlyphKind {
  const s = entry.meta.status;
  if (entry.permissions.length > 0 || s === 'awaiting_permission') return 'needs_you';
  if (s === 'error') return 'error';
  if (s === 'running') return isStalled(entry, now) ? 'stalled' : 'running';
  if (s === 'interrupted') return 'interrupted';
  if (unread) return 'unread';
  return 'idle';
}

export type Line2Tone = 'muted' | 'warn' | 'danger';

export interface Line2 {
  kind: 'thinking' | 'tool' | 'running' | 'needs_you' | 'stalled' | 'error' | 'interrupted' | 'done' | 'idle';
  /** Text before the mono part, e.g. "Shell · " or "Wants to run ". */
  text: string;
  /** Command / path shown in mono (11 px), or null. */
  code: string | null;
  /** Text after the mono part, e.g. " · 6m 12s". */
  suffix: string;
  tone: Line2Tone;
}

function permissionLine(req: PermissionRequest, cwd: string): Line2 {
  if (req.tool === 'shell') return { kind: 'needs_you', text: 'Wants to run ', code: req.pattern?.replace(/ \*$/, '') ?? req.title, suffix: '', tone: 'warn' };
  // Relative to the session folder ("apps/desktop/src/lib/api.ts", not the absolute path).
  if (req.tool === 'edit' || req.tool === 'write') return { kind: 'needs_you', text: 'Wants to edit ', code: relativeToCwd(req.pattern ?? req.title, cwd), suffix: '', tone: 'warn' };
  return { kind: 'needs_you', text: req.title, code: null, suffix: '', tone: 'warn' };
}

function providerName(model: string): string {
  return providerTile(splitModelRef(model).provider).label;
}

/**
 * "What the session is doing now" (DESIGN.md §6.2 line-2 table). Idle rows have one too, so a row keeps
 * its height whatever its status and the rows below it do not move.
 * `files`: the session's changed files when already computed (the store caches them per session).
 */
export function sessionLine2(entry: SessionEntry, glyph: StatusGlyphKind, now: number = Date.now(), files?: readonly ChangedFile[]): Line2 | null {
  const meta: Session = entry.meta;
  const act: SessionActivity | null = entry.activity;
  switch (glyph) {
    case 'needs_you': {
      const req = entry.permissions[0];
      return req ? permissionLine(req, meta.cwd) : { kind: 'needs_you', text: 'Needs you', code: null, suffix: '', tone: 'warn' };
    }
    case 'error': {
      const last = entry.order.length ? entry.msgs.get(entry.order[entry.order.length - 1]!) : undefined;
      const err = last?.error ?? entry.notices.findLast((n) => n.level === 'error')?.message ?? 'Stopped with an error';
      return { kind: 'error', text: err, code: null, suffix: '', tone: 'danger' };
    }
    case 'stalled': {
      const last = Math.max(act?.last_token_at ?? 0, entry.lastTokenAt ?? 0, act?.turn_started_at ?? 0, entry.turnStartedAt ?? 0) || now;
      return { kind: 'stalled', text: `Stalled · no tokens for ${formatElapsed(now - last).split(' ')[0]} · ${providerName(meta.model)} slow`, code: null, suffix: '', tone: 'warn' };
    }
    case 'running': {
      const started = act?.turn_started_at ?? entry.turnStartedAt ?? null;
      const elapsed = started ? formatElapsed(now - started) : null;
      if (act?.kind === 'thinking') {
        const parts = ['Thinking'];
        if (act.tokens_per_sec) parts.push(`${Math.round(act.tokens_per_sec)} tok/s`);
        if (act.step) parts.push(`step ${act.step}`);
        return { kind: 'thinking', text: parts.join(' · '), code: null, suffix: '', tone: 'muted' };
      }
      if (act?.kind === 'tool' && act.tool) {
        return { kind: 'tool', text: `${toolDisplayName(act.tool)} · `, code: act.title ?? act.tool, suffix: elapsed ? ` · ${elapsed}` : '', tone: 'muted' };
      }
      const parts = ['Running'];
      if (act?.step) parts.push(`step ${act.step}`);
      if (elapsed) parts.push(elapsed);
      return { kind: 'running', text: parts.join(' · '), code: null, suffix: '', tone: 'muted' };
    }
    case 'interrupted':
      return { kind: 'interrupted', text: 'Interrupted · daemon restarted · resumes on start', code: null, suffix: '', tone: 'muted' };
    case 'unread': {
      const parts = ['Done'];
      if (entry.history === 'full') {
        const list = files ?? changedFiles(entry.order.map((id) => entry.msgs.get(id)!).filter(Boolean));
        if (list.length) {
          const add = list.reduce((a, f) => a + f.added, 0);
          const del = list.reduce((a, f) => a + f.removed, 0);
          // DESIGN §6.10: a zero side is omitted ("+12", "−3", "+12 −3"; nothing when both are unknown).
          const diff = [add ? `+${add}` : null, del ? `−${del}` : null].filter(Boolean).join(' ');
          parts.push(`${list.length} ${list.length === 1 ? 'file' : 'files'}`);
          if (diff) parts.push(diff);
        }
      }
      if (meta.usage.cost_usd > 0) parts.push(formatCost(meta.usage.cost_usd));
      return { kind: 'done', text: parts.join(' · '), code: null, suffix: '', tone: 'muted' };
    }
    default: {
      const parts = ['Idle'];
      if (meta.message_count > 0) parts.push(`${meta.message_count.toLocaleString('en-US')} ${meta.message_count === 1 ? 'message' : 'messages'}`);
      if (meta.usage.cost_usd > 0) parts.push(formatCost(meta.usage.cost_usd));
      return { kind: 'idle', text: parts.join(' · '), code: null, suffix: '', tone: 'muted' };
    }
  }
}

// ---------------------------------------------------------------------------------------------
// Turns (transcript footers, retry)

type TurnMessage = Pick<Message, 'role' | 'created_at' | 'finish' | 'parts'> & { finished_at?: number | null; discarded?: boolean };

/**
 * Exact duration of a finished turn (PROTOCOL_ADDITIONS #11): `finished_at` of the turn's last
 * assistant message − `created_at` of its user message. Messages from older daemons (or an answer
 * a crash cut off) have no `finished_at`: then the latest time the messages carry (reasoning
 * durations, tool end times) stands in. Null while the turn streams or when nothing is known.
 * `msgs` = the turn's assistant (step) messages in order, discarded attempts included or not.
 */
export function turnDurationMs(user: Pick<Message, 'created_at'> | null | undefined, msgs: readonly TurnMessage[]): number | null {
  const live = msgs.filter((m) => !m.discarded);
  const steps = live.length ? live : msgs;
  const last = steps[steps.length - 1];
  if (!last) return null;
  const start = user?.created_at ?? steps[0]!.created_at;
  if (typeof last.finished_at === 'number') return last.finished_at > start ? last.finished_at - start : null;
  if (last.finish === null) return null;
  let end = -Infinity;
  for (const m of steps) {
    let t = m.created_at;
    for (const p of m.parts) {
      if (p.type === 'reasoning' && p.duration_ms) t += p.duration_ms;
      else if (p.type === 'tool_call' && p.ended_at != null) t = Math.max(t, p.ended_at);
    }
    end = Math.max(end, t);
  }
  return Number.isFinite(end) && end > start ? end - start : null;
}

/** A turn runs or waits for a permission answer. */
export function isRunningStatus(status: Session['status'] | undefined): boolean {
  return status === 'running' || status === 'awaiting_permission';
}

/**
 * Whether `retry_turn` applies to the session's history (mirrors the daemon's `retry_plan`): no
 * turn runs, and walking back from the end past discarded messages and failed answers (`finish`
 * error, aborted, or never finished), the first message kept still needs a reply: the user message
 * itself (the turn failed or was stopped before any answer, e.g. its provider is gone), or an
 * answer with tool calls whose results the model has not seen. A completed last turn is not
 * retryable: send the prompt again instead.
 */
export function canRetryTurn(status: Session['status'], messages: readonly TurnMessage[]): boolean {
  if (status === 'running' || status === 'awaiting_permission') return false;
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i]!;
    if (m.discarded) continue;
    if (m.role === 'user') return true;
    if (m.role === 'assistant' && (m.finish === 'error' || m.finish === 'aborted' || m.finish === null)) continue;
    // The daemon checks for tool-call parts; it ends such a step with `tool_calls` (a final answer
    // is a separate message), so the finish reason says the same and also fits older shapes.
    return m.finish === 'tool_calls';
  }
  return false;
}

/**
 * An answer the previous daemon's crash, kill or shutdown cut off (finished by the next daemon's
 * recovery): `finish` is `aborted` (or null) but it has no `finished_at`, while the user message of
 * its turn has one. A Stop by the user always records `finished_at`, and daemons that predate
 * `finished_at` leave the user message without one too (then this says false: unknown). Show such
 * an answer as "Interrupted when the daemon stopped", not "Stopped by you".
 */
export function endedByRestart(answer: Pick<Message, 'role' | 'finish'> & { finished_at?: number | null }, user: { finished_at?: number | null } | null | undefined): boolean {
  if (answer.role !== 'assistant' || (answer.finish !== 'aborted' && answer.finish !== null)) return false;
  return answer.finished_at == null && typeof user?.finished_at === 'number';
}
