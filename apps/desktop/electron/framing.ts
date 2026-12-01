/**
 * Frame plumbing between the daemon WebSocket and the renderer's MessagePort, kept pure (no
 * Electron imports) so vitest covers it:
 *
 * - `sniffResponse` / `parseOutgoing` read a frame's header (`type`, `id`, `ok`, command type)
 *   without parsing the whole JSON. Events, the hot path, are recognized by their prefix and are
 *   never parsed or copied by main; a multi-megabyte `get_session` response is identified from its
 *   first bytes.
 * - `rewriteResponseId` / `rewriteOutgoingId` swap request ids: main gives every request on the
 *   socket its own wire id, so a reloaded renderer (whose ids restart at 1) can never receive a
 *   response meant for its previous incarnation, and main's own requests (hello, re-subscribe,
 *   shutdown) never collide with the renderer's.
 * - `FrameBatcher` coalesces the frames that arrive within one event-loop turn into a single
 *   MessagePort message (`{ t: 'frames' }`) once the renderer opted in (`{ t: 'hello', batch: true }`);
 *   until then every frame is posted on its own, exactly as src/lib/ipc-contract.ts describes.
 *
 * Lane "shell".
 */
import type { PortDownMessage, PortUpMessage } from '../src/lib/ipc-contract';

// ---------------------------------------------------------------------------------------------
// Port protocol batching (part of src/lib/ipc-contract.ts)

/** Main → renderer: several raw daemon frames, in order. Only sent after `PortUpHello.batch`. */
export type PortDownBatch = Extract<PortDownMessage, { t: 'frames' }>;

/** Renderer → main: capabilities of this port's consumer. */
export type PortUpHello = Extract<PortUpMessage, { t: 'hello' }>;

export type PortDown = PortDownMessage;

// ---------------------------------------------------------------------------------------------
// Server frames (daemon → client)

const EVENT_PREFIX = '{"type":"event"';
/** serde's output for `ServerFrame::Response` (crates/codado-daemon/src/server.rs `response_frame`). */
const RESPONSE_FAST = /^\{"type":"response","id":(\d+),"ok":(true|false)/;
const RESPONSE_FAST_ID_START = '{"type":"response","id":'.length;
const HEAD_BYTES = 512;

export interface ResponseHead {
  id: number;
  ok: boolean;
  /** Offsets of the id digits in the text; -1 when only a full parse found them. */
  idStart: number;
  idEnd: number;
}

/** True for `{"type":"event",…}` frames (what the daemon sends for every event). */
export function isEventFrame(text: string): boolean {
  return text.startsWith(EVENT_PREFIX);
}

/**
 * The response header of a server frame, or null for events and anything unrecognizable.
 * Fast path: one anchored regex on the frame's first bytes. Fallbacks tolerate whitespace and
 * reordered keys (a different serializer), parsing the whole frame only as a last resort.
 */
export function sniffResponse(text: string): ResponseHead | null {
  if (isEventFrame(text)) return null;
  const fast = RESPONSE_FAST.exec(text);
  if (fast) {
    const id = Number(fast[1]);
    if (!Number.isSafeInteger(id)) return null;
    return { id, ok: fast[2] === 'true', idStart: RESPONSE_FAST_ID_START, idEnd: RESPONSE_FAST_ID_START + fast[1]!.length };
  }
  const head = text.slice(0, HEAD_BYTES);
  if (!/"type"\s*:\s*"response"/.test(head)) {
    // Could still be a response whose `type` key comes late; only small frames are worth a parse.
    if (text.length > 64 * 1024 || /"type"\s*:\s*"event"/.test(head)) return null;
    return parsedHead(text);
  }
  const idm = /^\{\s*"(?:type|ok)"[^{}]*?"id"\s*:\s*(\d+)/.exec(head) ?? /"id"\s*:\s*(\d+)/.exec(head);
  const okm = /"ok"\s*:\s*(true|false)/.exec(head);
  if (!idm || !okm) return parsedHead(text);
  const id = Number(idm[1]);
  if (!Number.isSafeInteger(id)) return null;
  const idStart = idm.index + idm[0].length - idm[1]!.length;
  return { id, ok: okm[1] === 'true', idStart, idEnd: idStart + idm[1]!.length };
}

function parsedHead(text: string): ResponseHead | null {
  try {
    const v = JSON.parse(text) as { type?: unknown; id?: unknown; ok?: unknown };
    if (v && v.type === 'response' && typeof v.id === 'number' && Number.isSafeInteger(v.id)) {
      return { id: v.id, ok: v.ok === true, idStart: -1, idEnd: -1 };
    }
  } catch {
    /* not JSON */
  }
  return null;
}

/** The same frame with its response id replaced (no re-encoding on the fast path). */
export function rewriteResponseId(text: string, head: ResponseHead, id: number): string {
  if (head.idStart >= 0) return text.slice(0, head.idStart) + String(id) + text.slice(head.idEnd);
  const v = JSON.parse(text) as Record<string, unknown>;
  v.id = id;
  return JSON.stringify(v);
}

/** A response frame produced by main itself (e.g. refusing a renderer `hello`). */
export function errorResponseFrame(id: number, code: string, message: string): string {
  return JSON.stringify({ type: 'response', id, ok: false, result: null, error: { code, message } });
}

// ---------------------------------------------------------------------------------------------
// Client frames (renderer → daemon)

/** `JSON.stringify({ id, cmd })` with `cmd.type` first, as src/lib/connection.ts writes it. */
const OUTGOING_FAST = /^\{"id":(\d+),"cmd":\{"type":"([a-z_]+)"/;
const OUTGOING_FAST_ID_START = '{"id":'.length;
/** Commands whose `session_id` main tracks (subscriptions are restored after a reconnect). */
const TRACKED = new Set(['subscribe', 'unsubscribe', 'delete_session']);

export interface OutgoingHead {
  id: number;
  idStart: number;
  idEnd: number;
  /** `cmd.type`, or null when it could not be read. */
  type: string | null;
  /** `cmd.session_id` for subscribe / unsubscribe / delete_session. */
  sessionId: string | null;
}

/** Header of a renderer ClientFrame, or null when it is not a valid frame. */
export function parseOutgoing(text: string): OutgoingHead | null {
  const fast = OUTGOING_FAST.exec(text);
  let head: OutgoingHead | null = null;
  if (fast) {
    const id = Number(fast[1]);
    if (!Number.isSafeInteger(id)) return null;
    head = { id, idStart: OUTGOING_FAST_ID_START, idEnd: OUTGOING_FAST_ID_START + fast[1]!.length, type: fast[2]!, sessionId: null };
    if (!TRACKED.has(head.type!)) return head;
  }
  // Slow path (and tracked commands, which are tiny): a real parse.
  let v: { id?: unknown; cmd?: { type?: unknown; session_id?: unknown } };
  try {
    v = JSON.parse(text) as typeof v;
  } catch {
    return null;
  }
  if (!v || typeof v !== 'object' || typeof v.id !== 'number' || !Number.isSafeInteger(v.id) || !v.cmd || typeof v.cmd !== 'object') return null;
  const type = typeof v.cmd.type === 'string' ? v.cmd.type : null;
  const sessionId = type && TRACKED.has(type) && typeof v.cmd.session_id === 'string' ? v.cmd.session_id : null;
  if (head) return { ...head, sessionId };
  return { id: v.id, idStart: -1, idEnd: -1, type, sessionId };
}

/** The same ClientFrame with its id replaced. */
export function rewriteOutgoingId(text: string, head: OutgoingHead, id: number): string {
  if (head.idStart >= 0) return text.slice(0, head.idStart) + String(id) + text.slice(head.idEnd);
  const v = JSON.parse(text) as Record<string, unknown>;
  v.id = id;
  return JSON.stringify(v);
}

// ---------------------------------------------------------------------------------------------
// Batching

/** Flush early once a batch holds this many UTF-16 code units (keeps single messages bounded). */
export const MAX_BATCH_CHARS = 4 * 1024 * 1024;
export const MAX_BATCH_FRAMES = 512;

export type Scheduler = (fn: () => void) => void;

const defaultScheduler: Scheduler = (fn) => {
  setImmediate(fn);
};

/**
 * Posts frames to one renderer port. With `batching` off every frame is its own message
 * (`{ t: 'frame' }`, the foundation contract). With it on, frames arriving in the same event-loop
 * turn (ws emits one `message` per frame of a TCP read, synchronously) go out as one
 * `{ t: 'frames' }` message on the next turn; a lone frame still goes as `{ t: 'frame' }`.
 * Control messages (`status`) flush pending frames first, so ordering is preserved.
 */
export class FrameBatcher {
  batching = false;
  private queue: string[] = [];
  private chars = 0;
  private scheduled = false;
  private disposed = false;

  constructor(
    private readonly post: (msg: PortDown) => void,
    private readonly schedule: Scheduler = defaultScheduler,
  ) {}

  push(text: string): void {
    if (this.disposed) return;
    if (!this.batching) {
      this.post({ t: 'frame', data: text });
      return;
    }
    this.queue.push(text);
    this.chars += text.length;
    if (this.chars >= MAX_BATCH_CHARS || this.queue.length >= MAX_BATCH_FRAMES) {
      this.flush();
      return;
    }
    if (!this.scheduled) {
      this.scheduled = true;
      this.schedule(() => {
        this.scheduled = false;
        this.flush();
      });
    }
  }

  /** Post a non-frame message after everything queued before it. */
  control(msg: PortDownMessage): void {
    if (this.disposed) return;
    this.flush();
    this.post(msg);
  }

  flush(): void {
    if (this.disposed || this.queue.length === 0) return;
    const frames = this.queue;
    this.queue = [];
    this.chars = 0;
    if (frames.length === 1) this.post({ t: 'frame', data: frames[0]! });
    else this.post({ t: 'frames', data: frames });
  }

  /** Drop anything queued and ignore later calls (the port is gone). */
  dispose(): void {
    this.disposed = true;
    this.queue = [];
    this.chars = 0;
  }
}
