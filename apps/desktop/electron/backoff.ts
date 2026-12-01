/**
 * Reconnect backoff, identical to crates/codado-client/src/util.rs `Backoff`: 100 ms, 200 ms,
 * 400 ms … doubling, capped at 2 s. Pure (no Electron imports) so vitest covers it.
 * Lane "shell".
 */
export class Backoff {
  static readonly INITIAL_MS = 100;
  static readonly MAX_MS = 2_000;

  private nextMs: number;

  constructor(
    private readonly initialMs = Backoff.INITIAL_MS,
    private readonly maxMs = Backoff.MAX_MS,
  ) {
    this.nextMs = initialMs;
  }

  /** The delay to wait before the next attempt; doubles every call up to the cap. */
  next(): number {
    const current = this.nextMs;
    this.nextMs = Math.min(current * 2, this.maxMs);
    return current;
  }

  /** Back to the initial delay (after a successful connection). */
  reset(): void {
    this.nextMs = this.initialMs;
  }
}

/** Promise-based sleep that a stop signal can cut short. */
export function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal?.aborted) return resolve();
    const timer = setTimeout(done, ms);
    function done() {
      clearTimeout(timer);
      signal?.removeEventListener('abort', done);
      resolve();
    }
    signal?.addEventListener('abort', done, { once: true });
  });
}
