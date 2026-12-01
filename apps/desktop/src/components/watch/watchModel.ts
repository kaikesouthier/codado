/**
 * Watchguard UI model (PROTOCOL_ADDITIONS "Watchguard"): which session's Watch dialog is open, and
 * how a watch reads in the pill, the inspector and notifications. Pure helpers + a tiny external
 * store, so the header menu, the inspector and the pill share one dialog.
 */
import { useSyncExternalStore } from 'react';
import { formatCost } from '@/lib/format';
import type { SessionId, WatchStatus } from '@/lib/protocol/types';

let openFor: SessionId | null = null;
const listeners = new Set<() => void>();

/** Opens the Watch dialog for a session (one at a time). */
export function openWatchDialog(sid: SessionId): void {
  openFor = sid;
  listeners.forEach((l) => l());
}

export function closeWatchDialog(): void {
  if (openFor === null) return;
  openFor = null;
  listeners.forEach((l) => l());
}

export function useWatchDialog(): SessionId | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => openFor,
    () => openFor,
  );
}

export type WatchTone = 'accent' | 'ok' | 'warn' | 'neutral';

/** The pill: watching / nudged / done / needs you (a limit that stopped the watch needs you too). Null: nothing to show. */
export function watchPill(w: WatchStatus | null): { label: string; tone: WatchTone } | null {
  if (!w) return null;
  switch (w.state) {
    case 'watching':
      return { label: 'Watching', tone: 'neutral' };
    case 'nudged':
      return { label: `Nudged ${w.nudges_used}/${w.settings.max_nudges}`, tone: 'accent' };
    case 'done':
      return { label: 'Done', tone: 'ok' };
    case 'needs_user':
    case 'stopped':
      return { label: 'Needs you', tone: 'warn' };
    default:
      return null;
  }
}

/** One line on where the watch stands (pill tooltip, inspector, notification body). */
export function watchSummary(w: WatchStatus): string {
  switch (w.state) {
    case 'done':
      return withReason('Objective met.', w);
    case 'needs_user':
      return withReason('The session needs you.', w);
    case 'stopped':
      return w.stop_reason === 'budget'
        ? `Stopped: the checks cost ${formatCost(w.cost_usd)} of the ${formatCost(w.settings.budget_usd)} budget.`
        : withReason(`Stopped after ${w.nudges_used} of ${w.settings.max_nudges} nudges.`, w);
    case 'off':
      return 'Paused: nothing is checked.';
    case 'nudged':
      return withReason(`Nudged ${w.nudges_used} of ${w.settings.max_nudges} times.`, w);
    default:
      return w.last_verdict ? withReason('On track.', w) : 'Waiting for the next turn to end.';
  }
}

function withReason(head: string, w: WatchStatus): string {
  const reason = w.last_verdict?.reason?.trim();
  return reason ? `${head} ${reason}` : head;
}

/** "2 of 5 nudges · 3 checks · $0.003". */
export function watchCounters(w: WatchStatus): string {
  const checks = `${w.checks} ${w.checks === 1 ? 'check' : 'checks'}`;
  return `${w.nudges_used} of ${w.settings.max_nudges} nudges · ${checks} · ${formatCost(w.cost_usd)}`;
}

/** When the watch checks: "After each turn" or "Every 10 min while idle". */
export function watchTriggerLabel(w: Pick<WatchStatus, 'settings'>): string {
  return w.settings.trigger === 'interval' ? `Every ${w.settings.interval_minutes} min while idle` : 'After each turn';
}

/** Title and body of the notification a watch that just ended raises (null: not an ending state). */
export function watchNotification(w: WatchStatus, title: string): { title: string; body: string } | null {
  switch (w.state) {
    case 'done':
      return { title: `${title}: objective met`, body: w.last_verdict?.reason || w.objective };
    case 'needs_user':
    case 'stopped':
      return { title: `${title} needs you`, body: `Watchguard: ${watchSummary(w)}` };
    default:
      return null;
  }
}
