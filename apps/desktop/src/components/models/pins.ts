/**
 * Pinned models (picker "Pinned" filter): a per-viewer convenience kept in localStorage, wrapped in
 * try/catch so private windows and blocked storage simply start empty.
 */
import { useSyncExternalStore } from 'react';
import type { ModelRef } from '@/lib/protocol/types';

const KEY = 'codado:pinned-models';
const listeners = new Set<() => void>();
let pins: ReadonlySet<ModelRef> = load();

function load(): ReadonlySet<ModelRef> {
  try {
    const raw = typeof localStorage !== 'undefined' ? localStorage.getItem(KEY) : null;
    const list = raw ? (JSON.parse(raw) as unknown) : [];
    return new Set(Array.isArray(list) ? list.filter((x): x is string => typeof x === 'string') : []);
  } catch {
    return new Set();
  }
}

export function togglePin(ref: ModelRef): void {
  const next = new Set(pins);
  if (next.has(ref)) next.delete(ref);
  else next.add(ref);
  pins = next;
  try {
    localStorage.setItem(KEY, JSON.stringify([...next]));
  } catch {
    /* storage unavailable: keep in memory */
  }
  listeners.forEach((l) => l());
}

export function usePinnedModels(): ReadonlySet<ModelRef> {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => pins,
    () => pins,
  );
}
