/**
 * A sliding-window crash counter, pure (no Electron imports; vitest covers it). The renderer is
 * reloaded automatically for the first few crashes; once the budget is spent the shell stops
 * looping and asks the user what to do. The same counter limits how many uncaught exceptions the
 * main process survives before it exits. Lane "shell".
 */
export interface CrashBudgetOptions {
  /** Crashes tolerated inside the window (the (max+1)th spends the budget). */
  max: number;
  /** Sliding window length. */
  windowMs: number;
  /** Test hook. */
  now?: () => number;
}

export interface CrashBudget {
  /** Records one crash; `exhausted` once more than `max` happened inside the window. */
  record(): { count: number; exhausted: boolean };
  /** Forget the history (the user chose to reload). */
  reset(): void;
}

export function createCrashBudget(opts: CrashBudgetOptions): CrashBudget {
  const now = opts.now ?? Date.now;
  let crashes: number[] = [];
  return {
    record() {
      const t = now();
      crashes = crashes.filter((c) => t - c < opts.windowMs);
      crashes.push(t);
      return { count: crashes.length, exhausted: crashes.length > opts.max };
    },
    reset() {
      crashes = [];
    },
  };
}
