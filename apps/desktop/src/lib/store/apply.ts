/**
 * Pure event application, ported from crates/codado-core/src/state.rs (`SessionView::apply`,
 * `apply_delta`) and protocol.rs (`Delta::try_merge`). Changed messages/parts get NEW objects;
 * untouched ones keep identity, which is what memoized rows and `useSyncExternalStore` rely on.
 *
 * `SessionView` below is a literal, unbatched port used as the reference implementation in tests
 * (the app store in ./store.ts batches deltas per frame and must end in exactly the same state).
 * Owner: data lane.
 */
import type { Delta, Event, Message, MessageId, Part, PermissionRequest, Session, SessionSnapshot, ToolOutput } from '../protocol/types';
import { eventSessionId } from '../protocol/types';

export type DeltaKind = Exclude<Delta['kind'], 'unknown'>;

const EMPTY_TOOL_OUTPUT: ToolOutput = {
  content: '',
  is_error: false,
  truncated: false,
  metadata: null,
  attachments: [],
  full_output_blob: null,
};

/**
 * Returns a new Part with the delta text appended, or null when kinds do not match
 * (mirrors `apply_delta`: text↔text, reasoning↔reasoning, tool_call↔tool_input/tool_output; a
 * tool_output delta into a call without output creates `ToolOutput::default()`).
 */
export function appendDeltaText(part: Part, kind: Delta['kind'], text: string): Part | null {
  if (part.type === 'text' && kind === 'text') return { ...part, text: part.text + text };
  if (part.type === 'reasoning' && kind === 'reasoning') return { ...part, text: part.text + text };
  if (part.type === 'tool_call' && kind === 'tool_input') return { ...part, input: part.input + text };
  if (part.type === 'tool_call' && kind === 'tool_output') {
    const out = part.output ?? EMPTY_TOOL_OUTPUT;
    return { ...part, output: { ...out, content: out.content + text } };
  }
  return null;
}

/** `Delta::try_merge`: concatenates same-kind deltas; returns null for different (or unknown) kinds. */
export function mergeDeltas(a: Delta, b: Delta): Delta | null {
  if (a.kind === 'unknown' || b.kind === 'unknown' || a.kind !== b.kind) return null;
  return { kind: a.kind, text: a.text + (b as { text: string }).text } as Delta;
}

/** `part_started` / `part_updated`: set parts[index], padding with Unknown parts (mirrors state.rs). */
export function setPart(message: Message, index: number, part: Part): Message {
  const parts = message.parts.slice();
  while (parts.length < index) parts.push({ type: 'unknown' });
  parts[index] = part;
  return { ...message, parts };
}

/**
 * `message_finished`: usage (when sent), finish, error and `finished_at` (kept when the event has
 * none, as state.rs does for older daemons). Returns a new message.
 */
export function finishMessage(m: Message, ev: Extract<Event, { type: 'message_finished' }>): Message {
  const finishedAt = ev.finished_at ?? m.finished_at ?? null;
  return { ...m, usage: ev.usage ?? m.usage, finish: ev.finish, error: ev.error, finished_at: finishedAt };
}

/** One part's deltas collected during a frame (same kind, concatenated once). */
export interface PendingDelta {
  index: number;
  kind: DeltaKind;
  chunks: string[];
}

/**
 * Apply several parts' batched deltas to a message with ONE parts copy and ONE message copy.
 * Returns the new message and how many characters landed, or null when nothing applied.
 * Entries are applied in their arrival order, so a reasoning delta into a text part is dropped
 * exactly like the sequential `apply_delta`.
 */
export function applyPendingDeltas(message: Message, pending: readonly PendingDelta[]): { message: Message; chars: number; lastKind: DeltaKind } | null {
  let parts: Part[] | null = null;
  let chars = 0;
  let lastKind: DeltaKind = 'text';
  for (const p of pending) {
    const src = (parts ?? message.parts)[p.index];
    if (!src) continue;
    const text = p.chunks.length === 1 ? p.chunks[0]! : p.chunks.join('');
    const next = appendDeltaText(src, p.kind, text);
    if (!next) continue;
    parts ??= message.parts.slice();
    parts[p.index] = next;
    chars += text.length;
    lastKind = p.kind;
  }
  return parts ? { message: { ...message, parts }, chars, lastKind } : null;
}

/** Insert `id` into `order` keeping seq order (fast path: append). Returns a new array. */
export function insertOrdered(order: readonly string[], id: string, seq: number, seqOf: (id: string) => number): string[] {
  const n = order.length;
  if (n === 0 || seqOf(order[n - 1]!) <= seq) return [...order, id];
  let i = n - 1;
  while (i >= 0 && seqOf(order[i]!) > seq) i--;
  const next = order.slice();
  next.splice(i + 1, 0, id);
  return next;
}

// ---------------------------------------------------------------------------------------------
// Reference implementation: a literal port of `codado_core::state::SessionView`.

/** What an applied event changed (mirrors `state::Applied`). */
export type Applied =
  | { kind: 'nothing' }
  | { kind: 'session' }
  | { kind: 'message'; message: number; part: number | null }
  | { kind: 'permissions' };

export class SessionView {
  session: Session;
  messages: Message[];
  pendingPermissions: PermissionRequest[];
  private readonly index = new Map<MessageId, number>();

  constructor(session: Session, messages: Message[] = [], pendingPermissions: PermissionRequest[] = []) {
    this.session = session;
    this.messages = messages.slice();
    this.pendingPermissions = pendingPermissions.slice();
    this.messages.forEach((m, i) => this.index.set(m.id, i));
  }

  static fromSnapshot(s: SessionSnapshot): SessionView {
    return new SessionView(s.session, s.messages, s.pending_permissions);
  }

  messageIndex(id: MessageId): number | undefined {
    return this.index.get(id);
  }

  apply(ev: Event): Applied {
    if (eventSessionId(ev) !== this.session.id) return { kind: 'nothing' };
    switch (ev.type) {
      case 'session_upserted':
        this.session = ev.session;
        return { kind: 'session' };
      case 'session_status':
        this.session = { ...this.session, status: ev.status };
        return { kind: 'session' };
      case 'usage_updated':
        this.session = { ...this.session, usage: ev.totals };
        return { kind: 'session' };
      case 'message_started': {
        let i = this.index.get(ev.message.id);
        if (i !== undefined) this.messages[i] = ev.message;
        else {
          this.messages.push(ev.message);
          i = this.messages.length - 1;
          this.index.set(ev.message.id, i);
        }
        return { kind: 'message', message: i, part: null };
      }
      case 'part_started':
      case 'part_updated': {
        const mi = this.index.get(ev.message_id);
        if (mi === undefined) return { kind: 'nothing' };
        this.messages[mi] = setPart(this.messages[mi]!, ev.index, ev.part);
        return { kind: 'message', message: mi, part: ev.index };
      }
      case 'part_delta': {
        const mi = this.index.get(ev.message_id);
        if (mi === undefined) return { kind: 'nothing' };
        const m = this.messages[mi]!;
        const part = m.parts[ev.index];
        if (!part || ev.delta.kind === 'unknown') return { kind: 'nothing' };
        const next = appendDeltaText(part, ev.delta.kind, ev.delta.text);
        if (!next) return { kind: 'nothing' };
        const parts = m.parts.slice();
        parts[ev.index] = next;
        this.messages[mi] = { ...m, parts };
        return { kind: 'message', message: mi, part: ev.index };
      }
      case 'message_finished': {
        const mi = this.index.get(ev.message_id);
        if (mi === undefined) return { kind: 'nothing' };
        this.messages[mi] = finishMessage(this.messages[mi]!, ev);
        return { kind: 'message', message: mi, part: null };
      }
      case 'messages_discarded': {
        // Flags the known messages; the earliest one is reported (they are the history's tail).
        let first: number | null = null;
        for (const id of ev.message_ids) {
          const mi = this.index.get(id);
          if (mi === undefined) continue;
          this.messages[mi] = { ...this.messages[mi]!, discarded: true, removed_at: ev.removed_at ?? null };
          first = first === null ? mi : Math.min(first, mi);
        }
        return first === null ? { kind: 'nothing' } : { kind: 'message', message: first, part: null };
      }
      case 'messages_restored':
      case 'messages_erased': {
        let first: number | null = null;
        for (const id of ev.message_ids) {
          const mi = this.index.get(id);
          if (mi === undefined) continue;
          const m = this.messages[mi]!;
          this.messages[mi] = ev.type === 'messages_restored' ? { ...m, discarded: false, removed_at: null } : { ...m, parts: [] };
          first = first === null ? mi : Math.min(first, mi);
        }
        return first === null ? { kind: 'nothing' } : { kind: 'message', message: first, part: null };
      }
      case 'permission_requested':
        this.pendingPermissions = [...this.pendingPermissions.filter((r) => r.id !== ev.request.id), ev.request];
        return { kind: 'permissions' };
      case 'permission_resolved':
        this.pendingPermissions = this.pendingPermissions.filter((r) => r.id !== ev.request_id);
        return { kind: 'permissions' };
      default:
        // session_deleted, notice, models_updated, unknown, and the PROTOCOL_ADDITIONS events
        // (session_activity, job_*, provider_status, config_updated) do not change the view.
        return { kind: 'nothing' };
    }
  }

  /** The view as a snapshot (what serde would serialize from the Rust view). */
  toSnapshot(): SessionSnapshot {
    return { session: this.session, messages: this.messages.slice(), pending_permissions: this.pendingPermissions.slice() };
  }
}
