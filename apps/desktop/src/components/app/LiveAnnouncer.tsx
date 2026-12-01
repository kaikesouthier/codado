import { useEffect, useRef, useState } from 'react';
import { useServerEvents, useSessions } from '@/lib/api';
import type { Session, SessionId } from '@/lib/protocol/types';
import { focusedSessionId } from './route';

let push: ((text: string) => void) | null = null;

/** Announce a short message in the app's polite live region. */
export function announce(text: string): void {
  push?.(text);
}

/**
 * One polite live region (DESIGN.md §8): "Turn finished", "Permission needed: <title>", "Error: …",
 * and other sessions' needs-you events (throttled to one per 5 s). The transcript itself is
 * aria-live=off.
 */
export function LiveAnnouncer() {
  const [text, setText] = useState('');
  const sessions = useSessions();
  const byId = useRef(new Map<SessionId, Session>());
  byId.current = new Map(sessions.map((s) => [s.id, s]));
  const lastOther = useRef(0);
  const prev = useRef(new Map<SessionId, Session['status']>());
  /** Focused sessions whose turn error was already announced with its message (message_finished). */
  const errAnnounced = useRef(new Set<SessionId>());

  useEffect(() => {
    let clear: ReturnType<typeof setTimeout> | undefined;
    push = (t) => {
      // Re-announce identical text by clearing first.
      setText('');
      requestAnimationFrame(() => setText(t));
      clearTimeout(clear);
      clear = setTimeout(() => setText(''), 5000);
    };
    return () => {
      push = null;
      clearTimeout(clear);
    };
  }, []);

  useServerEvents((ev) => {
    const focused = focusedSessionId();
    if (ev.type === 'permission_requested') {
      if (ev.session_id === focused) announce(ev.request.tool === 'ask_user' ? `Question from the agent: ${ev.request.title}` : `Permission needed: ${ev.request.title}`);
      else if (Date.now() - lastOther.current > 5000) {
        lastOther.current = Date.now();
        announce(`${byId.current.get(ev.session_id)?.title || 'Another session'} needs you`);
      }
    } else if (ev.type === 'session_status') {
      const was = prev.current.get(ev.session_id) ?? byId.current.get(ev.session_id)?.status;
      prev.current.set(ev.session_id, ev.status);
      if (ev.status === 'running') errAnnounced.current.delete(ev.session_id);
      if (ev.session_id !== focused) return;
      if (ev.status === 'idle' && was === 'running') announce('Turn finished');
      // message_finished(error) comes first and already said what went wrong: announce once.
      else if (ev.status === 'error' && !errAnnounced.current.delete(ev.session_id)) announce('Error: the turn stopped');
    } else if (ev.type === 'message_finished' && ev.session_id === focused && ev.error) {
      errAnnounced.current.add(ev.session_id);
      announce(`Error: ${ev.error}`);
    }
  });

  return (
    <div aria-live="polite" aria-atomic="true" className="sr-only">
      {text}
    </div>
  );
}
