import { useCallback, useEffect, useRef, useState } from 'react';
import { useConnection } from '@/lib/api';
import { Button } from '../common';
import { SettingsCard } from './SettingsCard';

export interface DaemonList<T> {
  /** undefined: not loaded yet; null: the running daemon does not have it (an older one). */
  data: T | null | undefined;
  /** Why the last try failed; what was loaded before stays. */
  error: string | null;
  reload(): Promise<void>;
}

/**
 * A list a settings page reads from the daemon: when it opens, when `load` changes and each time
 * the daemon is connected again. `load` gives null when the daemon does not know the command, which
 * is the only thing that means "too old": everything else is an error to try again.
 */
export function useDaemonList<T>(load: () => Promise<T | null>): DaemonList<T> {
  const connected = useConnection().status === 'connected';
  const [data, setData] = useState<T | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef(0);
  const reload = useCallback(async () => {
    const turn = ++latest.current;
    try {
      const r = await load();
      if (turn !== latest.current) return;
      setData(r);
      setError(null);
    } catch (e) {
      if (turn === latest.current) setError(e instanceof Error ? e.message : String(e));
    }
  }, [load]);
  useEffect(() => {
    if (connected) void reload();
  }, [connected, reload]);
  return { data, error, reload };
}

/** Said above the page when its list could not be read. */
export function LoadError({ what, error, onRetry }: { what: string; error: string; onRetry(): Promise<void> }) {
  return (
    <SettingsCard>
      <div role="alert" className="flex items-center gap-3 border-t border-border-subtle px-4 py-3 text-xs text-fg-2">
        <span className="min-w-0 flex-1 break-words">
          Couldn't read {what}: {error}
        </span>
        <Button size="sm" onClick={() => void onRetry()}>
          Retry
        </Button>
      </div>
    </SettingsCard>
  );
}
