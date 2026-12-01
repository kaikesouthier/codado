import { CircleAlert, RefreshCw } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { restartDaemon, useConnection, useNow } from '@/lib/api';
import { formatDuration } from '@/lib/format';
import { Button, Spinner, cx } from '../common';
import { pushToast } from './toastStore';

/** After this long without the daemon the banner turns red and offers Restart. */
export const OUTAGE_RESTART_MS = 30_000;

/**
 * Daemon connection banner below the header (DESIGN.md §6.23): silent for 2 s, then warn-soft
 * "Reconnecting to the daemon… attempt N. Sessions keep running.", danger-soft after 30 s with a
 * Restart button (stops the unreachable daemon and starts a fresh one; a toast says why when that
 * fails); a live daemon upgrade shows "Updating the daemon…" (neutral). The composer stays usable
 * meanwhile (sends wait in a local outbox).
 */
export function ConnectionBanner() {
  const { status, info } = useConnection();
  const down = status === 'reconnecting' || status === 'disconnected';
  const now = useNow(down || info.upgrading ? 1000 : 60_000);
  if (info.upgrading) {
    return (
      <Banner tone="neutral" icon={<RefreshCw size={14} strokeWidth={1.75} className="ui-spin animate-spin" />}>
        {/* A hand-off stops running turns at their next step; the new daemon resumes them. */}
        <b className="font-semibold text-fg">Updating the daemon…</b> Running turns pause at their next step and resume on the new daemon; this window
        reconnects by itself.
      </Banner>
    );
  }
  if (!down || !info.since) return null;
  const elapsed = now - info.since;
  if (elapsed < 2000) return null;
  if (elapsed >= OUTAGE_RESTART_MS) {
    return (
      <Banner tone="danger" icon={<CircleAlert size={15} strokeWidth={2} />} action={<RestartButton />}>
        <b className="font-semibold">Can't reach the daemon for {formatDuration(elapsed)}.</b>{' '}
        {info.error ? <span className="text-fg-2">{info.error}. </span> : null}
        <span className="text-fg-2">Still retrying{info.attempt ? ` (attempt ${info.attempt})` : ''}; messages you send now go out when it is back.</span>
      </Banner>
    );
  }
  return (
    <Banner tone="warn" icon={<Spinner size={13} decorative className="text-warn" progress={Math.min(1, Math.max(0, elapsed / OUTAGE_RESTART_MS))} />}>
      <b className="font-semibold">Reconnecting to the daemon…</b>
      <span className="tnum text-fg-2">
        {' '}
        {formatDuration(elapsed)} / 30s{info.attempt ? ` · attempt ${info.attempt}.` : '.'} Sessions keep running.
      </span>
    </Banner>
  );
}

/** Stops the daemon (`codado stop --now` in main) and reconnects to a fresh one; busy until main answers. */
function RestartButton() {
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const onClick = async () => {
    if (busy) return;
    setBusy(true);
    const r = await restartDaemon();
    if (mounted.current) setBusy(false);
    if (!r.ok) pushToast({ kind: 'error', key: 'daemon-restart', title: "Couldn't restart the daemon", body: r.message, ttl: 8000 });
  };
  return (
    <Button
      size="sm"
      disabled={busy}
      aria-busy={busy || undefined}
      icon={busy ? <Spinner size={12} decorative /> : <RefreshCw size={14} strokeWidth={1.75} aria-hidden />}
      onClick={() => void onClick()}
    >
      {busy ? 'Restarting…' : 'Restart daemon'}
    </Button>
  );
}

function Banner({ tone, icon, action, children }: { tone: 'warn' | 'danger' | 'neutral'; icon: React.ReactNode; action?: React.ReactNode; children: React.ReactNode }) {
  return (
    <div
      role="status"
      className={cx(
        'flex min-h-9 shrink-0 items-center gap-2.5 border-b border-border-subtle pr-2 pl-4 text-sm',
        tone === 'warn' && 'bg-warn-soft text-warn',
        tone === 'danger' && 'bg-danger-soft text-danger',
        tone === 'neutral' && 'bg-sunken-2 text-fg-2',
      )}
    >
      <span className="flex shrink-0">{icon}</span>
      <span className="min-w-0 flex-1 truncate">{children}</span>
      {action}
    </div>
  );
}
