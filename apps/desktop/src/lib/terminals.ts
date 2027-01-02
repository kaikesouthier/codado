/**
 * What the user's terminals print (`terminal_output`): to the panel that shows one, past the store
 * (it belongs to no session's history). docs/TERMINAL_PLAN.md.
 */
import type { EventOf } from './protocol/types';

export type TerminalOutputEvent = EventOf<'terminal_output'>;

const listeners = new Map<string, Set<(ev: TerminalOutputEvent) => void>>();

/** Listen to one terminal's output; returns the unsubscribe. */
export function onTerminalOutput(id: string, cb: (ev: TerminalOutputEvent) => void): () => void {
  let set = listeners.get(id);
  if (!set) listeners.set(id, (set = new Set()));
  set.add(cb);
  return () => {
    set.delete(cb);
    if (!set.size && listeners.get(id) === set) listeners.delete(id);
  };
}

/** The client's event loop delivers here (also tests). */
export function emitTerminalOutput(ev: TerminalOutputEvent): void {
  for (const cb of [...(listeners.get(ev.terminal_id) ?? [])]) {
    try {
      cb(ev);
    } catch (e) {
      console.error('terminal output listener failed', e);
    }
  }
}
