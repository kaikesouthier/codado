/**
 * Small keyed store for UI-only state that must survive virtualization unmounts and session
 * switches (expanded tool cards, open thinking blocks, diff layout, composer drafts, scroll
 * anchors). Never stored inside protocol objects (frontend-perf §7.1). Any lane may use it;
 * prefix keys by owner, e.g. `tool:<messageId>:<index>:open`, `draft:<sessionId>`.
 * Owner: data lane.
 */
import { useCallback, useSyncExternalStore } from 'react';

const values = new Map<string, unknown>();
const listeners = new Map<string, Set<() => void>>();

/**
 * The main view ('session' | 'home' | 'settings'). Written by the ui lane's route helpers
 * (components/app/route.ts `ROUTE_KEY` is this key); the data layer reads it to know whether the
 * session panes are on screen (unread marks).
 */
export const MAIN_VIEW_KEY = 'app:view';

export function getUiValue<T>(key: string, fallback: T): T {
  return values.has(key) ? (values.get(key) as T) : fallback;
}

export function setUiValue<T>(key: string, value: T): void {
  if (Object.is(values.get(key), value)) return;
  values.set(key, value);
  listeners.get(key)?.forEach((cb) => cb());
}

/** Observe one key outside React (called after every change of its value). */
export function subscribeUiValue(key: string, cb: () => void): () => void {
  let set = listeners.get(key);
  if (!set) listeners.set(key, (set = new Set()));
  set.add(cb);
  return () => {
    set.delete(cb);
    if (!set.size && listeners.get(key) === set) listeners.delete(key);
  };
}

export function deleteUiValue(key: string): void {
  if (!values.delete(key)) return;
  listeners.get(key)?.forEach((cb) => cb());
}

/** `useState` that lives outside the component (keyed). */
export function useUiValue<T>(key: string, fallback: T): [T, (next: T | ((prev: T) => T)) => void] {
  const subscribe = useCallback(
    (cb: () => void) => {
      let set = listeners.get(key);
      if (!set) listeners.set(key, (set = new Set()));
      set.add(cb);
      return () => {
        set.delete(cb);
        if (!set.size) listeners.delete(key);
      };
    },
    [key],
  );
  const value = useSyncExternalStore(
    subscribe,
    () => getUiValue(key, fallback),
    () => getUiValue(key, fallback),
  );
  const set = useCallback(
    (next: T | ((prev: T) => T)) => setUiValue(key, typeof next === 'function' ? (next as (p: T) => T)(getUiValue(key, fallback)) : next),
    [key],
  );
  return [value, set];
}
