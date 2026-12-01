/**
 * "Since you left" (DESIGN.md §6.20): when the person comes back after ≥ 60 min without
 * interacting (window idle, or the app closed), Home shows a digest of what happened since. The last
 * interaction time is a per-viewer convenience in localStorage (try/catch: storage may be blocked).
 */
import { useSyncExternalStore } from 'react';

export const AWAY_MS = 60 * 60_000;
const KEY = 'codado:last-active';
const listeners = new Set<() => void>();
let awaySince: number | null = null;
let lastActive = 0;
let lastWrite = 0;
let installed = false;

function read(): number {
  try {
    const v = Number(localStorage.getItem(KEY));
    return Number.isFinite(v) ? v : 0;
  } catch {
    return 0;
  }
}

function write(t: number): void {
  try {
    localStorage.setItem(KEY, String(t));
  } catch {
    /* blocked storage: in-memory only */
  }
}

function emit(): void {
  listeners.forEach((l) => l());
}

/** Pure: the "since" time to report, or null when the gap is shorter than an hour. */
export function awayFrom(previousActivity: number, now: number): number | null {
  return previousActivity > 0 && now - previousActivity >= AWAY_MS ? previousActivity : null;
}

function onActivity(): void {
  const now = Date.now();
  const since = awayFrom(lastActive, now);
  if (since !== null && awaySince === null) {
    awaySince = since;
    emit();
  }
  lastActive = now;
  if (now - lastWrite > 30_000) {
    lastWrite = now;
    write(now);
  }
}

/** Start tracking (once, at app start). `?away=<minutes>` simulates a gap (screenshots, e2e). */
export function installAwayTracker(): void {
  if (installed || typeof window === 'undefined') return;
  installed = true;
  const sim = Number(new URLSearchParams(window.location.search).get('away'));
  const prev = sim > 0 ? Date.now() - sim * 60_000 : read();
  awaySince = awayFrom(prev, Date.now());
  lastActive = Date.now();
  write(lastActive);
  for (const ev of ['pointerdown', 'keydown', 'wheel'] as const) window.addEventListener(ev, onActivity, { passive: true, capture: true });
  window.addEventListener('beforeunload', () => write(lastActive));
}

export function dismissAway(): void {
  if (awaySince === null) return;
  awaySince = null;
  emit();
}

export function useAwaySince(): number | null {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => awaySince,
    () => awaySince,
  );
}
