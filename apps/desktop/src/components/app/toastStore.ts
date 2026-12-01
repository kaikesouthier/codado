/**
 * Toast queue (DESIGN.md §6.22): bottom-right above the status bar, max 3 visible, newest on top.
 * Needs-you and error toasts stay until handled; finished toasts leave after 6 s. Hover pauses
 * dismissal (the Toasts component owns the timers).
 */
import { useSyncExternalStore } from 'react';
import type { SessionId } from '@/lib/protocol/types';

export type ToastKind = 'needs_you' | 'finished' | 'error' | 'info';

export interface ToastAction {
  label: string;
  primary?: boolean;
  onClick(): void;
}

export interface Toast {
  id: string;
  kind: ToastKind;
  title: string;
  body?: string;
  sessionId?: SessionId | null;
  /** Dedupe/replace key (e.g. `perm:<requestId>`). */
  key?: string;
  actions?: ToastAction[];
  /** Auto-dismiss after this many ms (undefined = stays until handled). */
  ttl?: number;
  at: number;
}

let toasts: readonly Toast[] = [];
const listeners = new Set<() => void>();
let seq = 0;

function emit(next: readonly Toast[]) {
  toasts = next;
  listeners.forEach((l) => l());
}

export function pushToast(t: Omit<Toast, 'id' | 'at'> & { id?: string }): string {
  const id = t.id ?? `toast_${++seq}`;
  const toast: Toast = { ...t, id, at: Date.now() };
  const rest = t.key ? toasts.filter((x) => x.key !== t.key) : toasts;
  // keep a short history; only 3 render
  emit([toast, ...rest].slice(0, 12));
  return id;
}

export function dismissToast(id: string): void {
  if (toasts.some((t) => t.id === id)) emit(toasts.filter((t) => t.id !== id));
}

export function dismissToastsWhere(pred: (t: Toast) => boolean): void {
  if (toasts.some(pred)) emit(toasts.filter((t) => !pred(t)));
}

export function getToasts(): readonly Toast[] {
  return toasts;
}

export function useToasts(): readonly Toast[] {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => toasts,
    () => toasts,
  );
}
