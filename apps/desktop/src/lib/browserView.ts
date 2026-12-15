/**
 * The browser pane's events (`browser_frame`, `browser_view_state`). They belong to this
 * connection's one live view (`browser_view`), not to a session's history: the client hands them
 * here instead of to the store, which would hold or drop them like any session event while a
 * snapshot loads (docs/BROWSER_PLAN.md, the pane).
 */
import type { EventOf } from './protocol/types';

export type BrowserViewEvent = EventOf<'browser_frame'> | EventOf<'browser_view_state'>;

const listeners = new Set<(ev: BrowserViewEvent) => void>();

export function isBrowserViewEvent(ev: { type: string }): ev is BrowserViewEvent {
  return ev.type === 'browser_frame' || ev.type === 'browser_view_state';
}

/** Listen to the live view's frames and state changes; returns the unsubscribe. */
export function onBrowserViewEvent(cb: (ev: BrowserViewEvent) => void): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

/** The client's event loop delivers here (also tests). */
export function emitBrowserViewEvent(ev: BrowserViewEvent): void {
  for (const cb of [...listeners]) {
    try {
      cb(ev);
    } catch (e) {
      console.error('browser view listener failed', e);
    }
  }
}
