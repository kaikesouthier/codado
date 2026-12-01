/**
 * Client-side activity derivation for sessions when the daemon does not send `session_activity`
 * (older daemon; PROTOCOL_ADDITIONS #1): tokens/s from the streamed delta rate (chars / 4 over a
 * sliding window), the current kind (thinking / text / tool / waiting / idle), the step (assistant
 * requests in the current turn) and the turn start. Pure helpers; the store owns the state.
 * Owner: data lane.
 */
import type { Message, SessionActivity, SessionStatus } from '../protocol/types';

/** Sliding window for the token rate. */
export const RATE_WINDOW_MS = 2_000;
/** Derived activity objects are replaced at most this often (sidebar re-renders ≈ 1 Hz, like the daemon). */
export const ACTIVITY_THROTTLE_MS = 1_000;
/** Characters per token for estimates (DESIGN.md §6.9). */
export const CHARS_PER_TOKEN = 4;

export class RateMeter {
  private readonly t: number[] = [];
  private readonly c: number[] = [];
  private head = 0;
  private sum = 0;

  /** Record `chars` streamed at `now`; returns tokens per second over the window (0 with < 2 samples). */
  add(chars: number, now: number): number {
    this.t.push(now);
    this.c.push(chars);
    this.sum += chars;
    this.evict(now);
    return this.rate(now);
  }

  rate(now: number): number {
    this.evict(now);
    const n = this.t.length - this.head;
    if (n < 2) return 0;
    const first = this.t[this.head]!;
    // The first sample's chars arrived before its timestamp; measure from it, excluding them.
    const span = Math.max(now - first, 1);
    const chars = this.sum - this.c[this.head]!;
    return chars / CHARS_PER_TOKEN / (span / 1000);
  }

  reset(): void {
    this.t.length = 0;
    this.c.length = 0;
    this.head = 0;
    this.sum = 0;
  }

  private evict(now: number): void {
    while (this.head < this.t.length && now - this.t[this.head]! > RATE_WINDOW_MS) {
      this.sum -= this.c[this.head]!;
      this.head++;
    }
    if (this.head > 64 && this.head * 2 > this.t.length) {
      this.t.splice(0, this.head);
      this.c.splice(0, this.head);
      this.head = 0;
    }
  }
}

export function isActiveStatus(s: SessionStatus): boolean {
  return s === 'running' || s === 'awaiting_permission';
}

/**
 * Turn start and step from loaded messages (snapshot of a running session): the turn begins at the
 * last user message; step = assistant messages after it; start = the first of them (or the user
 * message when none started yet). DESIGN.md §11 "Header state pill elapsed".
 */
export function deriveTurn(messages: readonly Message[]): { startedAt: number | null; step: number } {
  let lastUser = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i]!.role === 'user') {
      lastUser = i;
      break;
    }
  }
  let step = 0;
  let firstAssistant: Message | null = null;
  for (let i = lastUser + 1; i < messages.length; i++) {
    const m = messages[i]!;
    if (m.role !== 'assistant') continue;
    step++;
    firstAssistant ??= m;
  }
  const startedAt = firstAssistant?.created_at ?? (lastUser >= 0 ? messages[lastUser]!.created_at : null);
  return { startedAt, step };
}

export function makeActivity(
  sessionId: string,
  kind: SessionActivity['kind'],
  fields: Partial<Omit<SessionActivity, 'session_id' | 'kind'>> = {},
): SessionActivity {
  return {
    session_id: sessionId,
    kind,
    tool: fields.tool ?? null,
    title: fields.title ?? null,
    tokens_per_sec: fields.tokens_per_sec ?? null,
    step: fields.step ?? 0,
    turn_started_at: fields.turn_started_at ?? null,
    last_token_at: fields.last_token_at ?? null,
  };
}
