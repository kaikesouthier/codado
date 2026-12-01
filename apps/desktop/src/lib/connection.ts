/**
 * `Connection` implemented over any raw-text-frame transport (Electron MessagePort, browser
 * WebSocket, the mock). Handles request ids, response matching, result validation, timeouts,
 * status, and FRAME ORDINALS: every incoming frame gets a monotonically increasing number that
 * survives reconnects, so the store can tell which queued events a snapshot already reflects
 * (`requestOrdered` + the second argument of `onEvent`).
 *
 * Failure codes of client-side origin: `disconnected` = the request was never written (no
 * connection, or the transport refused it); `connection_lost` = written, then the connection
 * dropped before the response (the daemon may have run it); `timeout` = written, no response in
 * time (the daemon may still run it). Owner: data lane.
 */
import type { Connection, OrderedResult, RequestOptions, Unsubscribe } from './bridge';
import { INITIAL_CONNECTION_INFO, type ConnectionInfo, type ConnectionStatus } from './ipc-contract';
import { parseResult, parseServerFrame, ProtocolError } from './protocol/schemas';
import type { Command, CommandResults, CommandType, Event } from './protocol/types';

export interface FrameTransportHandlers {
  /** One raw daemon text frame. */
  frame(text: string): void;
  status(status: ConnectionStatus, info: ConnectionInfo): void;
}

/** A transport delivers raw daemon frames and status; `hello` is the transport's job. */
export interface FrameTransport {
  start(handlers: FrameTransportHandlers): void;
  /** Send one raw ClientFrame text. Only called while connected. */
  send(text: string): void;
  close(): void;
}

interface Pending {
  type: CommandType;
  resolve(v: OrderedResult<unknown>): void;
  reject(e: unknown): void;
  timer: ReturnType<typeof setTimeout> | undefined;
}

const DEFAULT_TIMEOUT_MS = 30_000;

export class FrameConnection implements Connection {
  status: ConnectionStatus = 'connecting';
  info: ConnectionInfo = INITIAL_CONNECTION_INFO;
  private nextId = 1;
  /** Ordinal of the last frame received (events and responses share the sequence). */
  private frameOrd = 0;
  private readonly pending = new Map<number, Pending>();
  private readonly eventListeners = new Set<(e: Event, ord: number) => void>();
  private readonly statusListeners = new Set<(s: ConnectionStatus, i: ConnectionInfo) => void>();
  private closed = false;

  constructor(private readonly transport: FrameTransport) {
    transport.start({
      frame: (text) => this.handleFrame(text),
      status: (status, info) => this.handleStatus(status, info),
    });
  }

  /** Ordinal of the most recent frame (tests, diagnostics). */
  get lastFrameOrdinal(): number {
    return this.frameOrd;
  }

  request<C extends Command>(cmd: C, options?: RequestOptions): Promise<CommandResults[C['type']]> {
    return this.requestOrdered(cmd, options).then((r) => r.result);
  }

  requestOrdered<C extends Command>(cmd: C, options?: RequestOptions): Promise<OrderedResult<CommandResults[C['type']]>> {
    if (this.closed || this.status !== 'connected') {
      return Promise.reject(new ProtocolError({ code: 'disconnected', message: 'not connected to the daemon' }));
    }
    const id = this.nextId++;
    const timeoutMs = options?.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    return new Promise<OrderedResult<CommandResults[C['type']]>>((resolve, reject) => {
      const timer =
        timeoutMs > 0
          ? setTimeout(() => {
              if (this.pending.delete(id)) reject(new ProtocolError({ code: 'timeout', message: `${cmd.type} timed out after ${timeoutMs} ms` }));
            }, timeoutMs)
          : undefined;
      this.pending.set(id, { type: cmd.type, resolve: resolve as (v: OrderedResult<unknown>) => void, reject, timer });
      try {
        this.transport.send(JSON.stringify({ id, cmd }));
      } catch (e) {
        this.pending.delete(id);
        clearTimeout(timer);
        // Never written: the daemon did not see it.
        reject(new ProtocolError({ code: 'disconnected', message: String(e) }));
      }
    });
  }

  onEvent(cb: (event: Event, ord: number) => void): Unsubscribe {
    this.eventListeners.add(cb);
    return () => this.eventListeners.delete(cb);
  }

  onStatus(cb: (status: ConnectionStatus, info: ConnectionInfo) => void): Unsubscribe {
    this.statusListeners.add(cb);
    cb(this.status, this.info);
    return () => this.statusListeners.delete(cb);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.rejectAll('connection closed');
    this.transport.close();
    this.handleStatus('disconnected', { ...this.info, since: Date.now() });
  }

  private handleFrame(text: string): void {
    const frame = parseServerFrame(text);
    if (!frame) return;
    const ord = ++this.frameOrd;
    if (frame.type === 'event') {
      for (const cb of this.eventListeners) cb(frame.event, ord);
      return;
    }
    const p = this.pending.get(frame.id);
    if (!p) return;
    this.pending.delete(frame.id);
    clearTimeout(p.timer);
    if (!frame.ok) {
      p.reject(new ProtocolError(frame.error ?? { code: 'internal', message: 'request failed' }));
      return;
    }
    try {
      p.resolve({ result: parseResult(p.type, frame.result), ord });
    } catch (e) {
      p.reject(e);
    }
  }

  private handleStatus(status: ConnectionStatus, info: ConnectionInfo): void {
    if (status !== 'connected') this.rejectAll('the daemon connection dropped');
    this.status = status;
    this.info = info;
    for (const cb of this.statusListeners) cb(status, info);
  }

  /**
   * The connection went away with requests in flight. They were written to the transport, so the
   * daemon may have received and run them: `connection_lost` (outcome unknown), unlike
   * `disconnected` (never written). Senders must not assume a `connection_lost` command was lost.
   */
  private rejectAll(message: string): void {
    for (const [id, p] of this.pending) {
      clearTimeout(p.timer);
      p.reject(new ProtocolError({ code: 'connection_lost', message }));
      this.pending.delete(id);
    }
  }
}
