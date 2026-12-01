import { CircleAlert, Info, X } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';
import { isHiddenSession } from '@/lib/agents';
import { getMessages, useServerEvents, useSessions } from '@/lib/api';
import { store } from '@/lib/store/store';
import { formatCost, formatDuration } from '@/lib/format';
import type { Message, Session, SessionId } from '@/lib/protocol/types';
import { changedFiles } from '@/lib/tools';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { Button, IconButton, StatusGlyph, cx } from '../common';
import { turnStartedAt } from './GlobalShortcuts';
import { currentActive, currentSplit, getMainView, openSession, TRAY_COLLAPSED_KEY } from './route';
import { dismissToast, dismissToastsWhere, pushToast, useToasts, type Toast } from './toastStore';
import { watchNotification } from '../watch/watchModel';

/** A session is "on screen" when a pane shows it in the session view. */
export function isOnScreen(sid: SessionId): boolean {
  return getMainView() === 'session' && (currentActive() === sid || currentSplit() === sid);
}

/** The approval tray shows other sessions' requests above the composer (a needs-you toast would repeat it). */
export function trayShowsRequests(): boolean {
  return getMainView() === 'session' && !!currentActive() && !getUiValue(TRAY_COLLAPSED_KEY, false);
}

/** "2 files · +14 −3" for the turn that just ended (messages after the last user message), or null. */
export function turnChanges(msgs: readonly Message[], cwd?: string): string | null {
  let lastUser = -1;
  for (let i = msgs.length - 1; i >= 0; i--) {
    if (msgs[i]!.role === 'user') {
      lastUser = i;
      break;
    }
  }
  const files = changedFiles(msgs.slice(lastUser + 1), cwd);
  if (!files.length) return null;
  const added = files.reduce((n, f) => n + f.added, 0);
  const removed = files.reduce((n, f) => n + f.removed, 0);
  return `${files.length} ${files.length === 1 ? 'file' : 'files'} · +${added} −${removed}`;
}

/**
 * Turns server events about BACKGROUND sessions into toasts (the open session reports inline):
 * needs you (stays until resolved), finished (6 s), error (stays). DESIGN.md §6.22.
 */
function ToastSources() {
  const sessions = useSessions();
  const byId = useRef(new Map<SessionId, Session>());
  const prevStatus = useRef(new Map<SessionId, Session['status']>());
  const turnStart = useRef(new Map<SessionId, number>());
  /** Session cost as of the latest `usage_updated` (event order; the render snapshot lags a frame). */
  const costSeen = useRef(new Map<SessionId, number>());
  /** Session cost when the current turn started (the "finished" toast shows this turn's cost). */
  const turnBase = useRef(new Map<SessionId, number>());
  byId.current = new Map(sessions.map((s) => [s.id, s]));
  const costNow = (sid: SessionId): number | null => costSeen.current.get(sid) ?? byId.current.get(sid)?.usage.cost_usd ?? null;

  useServerEvents((ev) => {
    // A prompt helper's panel shows everything about it.
    const helper = 'session_id' in ev && ev.session_id ? store.sessions.get(ev.session_id) : undefined;
    if (helper && isHiddenSession(helper.meta)) return;
    switch (ev.type) {
      case 'usage_updated':
        costSeen.current.set(ev.session_id, ev.totals.cost_usd);
        return;
      case 'permission_requested': {
        const sid = ev.session_id;
        // On screen: the card is inline. In a session view the tray already shows it (and the
        // announcer speaks it): no toast on top of the composer.
        if (isOnScreen(sid) || trayShowsRequests()) return;
        const title = byId.current.get(sid)?.title || 'A session';
        pushToast({
          kind: 'needs_you',
          key: `perm:${ev.request.id}`,
          sessionId: sid,
          title: `${title} needs you`,
          body: ev.request.title,
          actions: [
            {
              label: 'Review',
              primary: true,
              onClick: () => {
                setUiValue(TRAY_COLLAPSED_KEY, false);
                if (getMainView() !== 'session' || !currentActive()) openSession(sid);
              },
            },
            { label: 'Open session', onClick: () => openSession(sid) },
          ],
        });
        return;
      }
      case 'permission_resolved':
        dismissToastsWhere((t) => t.key === `perm:${ev.request_id}`);
        return;
      case 'session_status': {
        const sid = ev.session_id;
        const was = prevStatus.current.get(sid) ?? byId.current.get(sid)?.status;
        prevStatus.current.set(sid, ev.status);
        if (ev.status === 'running' && was !== 'running') {
          turnStart.current.set(sid, turnStartedAt(sid) ?? Date.now());
          // Resuming after an approval keeps the turn's baseline.
          if (was !== 'awaiting_permission' || !turnBase.current.has(sid)) {
            const c = costNow(sid);
            if (c != null) turnBase.current.set(sid, c);
            else turnBase.current.delete(sid);
          }
          dismissToastsWhere((t) => t.sessionId === sid && t.kind !== 'needs_you');
          return;
        }
        const ended = ev.status === 'idle' || ev.status === 'error' || ev.status === 'interrupted';
        const base = turnBase.current.get(sid);
        const started = turnStart.current.get(sid);
        if (ended) {
          turnBase.current.delete(sid);
          turnStart.current.delete(sid);
        }
        if (isOnScreen(sid)) return;
        const s = byId.current.get(sid);
        const title = s?.title || 'A session';
        if (ev.status === 'error') {
          pushToast({
            kind: 'error',
            key: `err:${sid}`,
            sessionId: sid,
            title: `${title} stopped with an error`,
            body: 'Open the session to see what happened and retry.',
            actions: [{ label: 'Open session', primary: true, onClick: () => openSession(sid) }],
          });
        } else if (ev.status === 'idle' && (was === 'running' || was === 'awaiting_permission')) {
          // This turn's cost (never the session total) and, when its messages are loaded, files · diff
          // (DESIGN.md §6.22). Opened mid-turn (no baseline): the cost is left out.
          const now = costNow(sid);
          const turnCost = base != null && now != null ? Math.max(0, now - base) : null;
          const parts = [turnChanges(getMessages(sid), s?.cwd), turnCost != null ? formatCost(turnCost) : null, started ? formatDuration(Date.now() - started) : null].filter(Boolean);
          pushToast({
            kind: 'finished',
            key: `done:${sid}`,
            sessionId: sid,
            title: `${title} finished`,
            body: parts.join(' · ') || undefined,
            ttl: 6000,
            actions: [{ label: 'Open session', onClick: () => openSession(sid) }],
          });
        }
        return;
      }
      case 'notice': {
        if (!ev.session_id || ev.level !== 'error' || isOnScreen(ev.session_id)) return;
        const title = byId.current.get(ev.session_id)?.title || 'A session';
        const sid = ev.session_id;
        pushToast({ kind: 'error', key: `notice:${sid}`, sessionId: sid, title, body: ev.message, actions: [{ label: 'Open session', onClick: () => openSession(sid) }] });
        return;
      }
      case 'watch_status': {
        // A watch ended (done, needs you, a limit): `notify` is set once, on the check that ended it.
        const sid = ev.session_id;
        if (!ev.notify || !ev.watch || isOnScreen(sid)) return;
        const n = watchNotification(ev.watch, byId.current.get(sid)?.title || 'A session');
        if (!n) return;
        const done = ev.watch.state === 'done';
        pushToast({
          kind: done ? 'finished' : 'needs_you',
          key: `watch:${sid}`,
          sessionId: sid,
          title: n.title,
          body: n.body,
          ttl: done ? 8000 : undefined,
          actions: [{ label: 'Open session', primary: !done, onClick: () => openSession(sid) }],
        });
        return;
      }
      case 'session_deleted':
        dismissToastsWhere((t) => t.sessionId === ev.session_id);
        return;
      default:
        return;
    }
  });

  // Opening a session handles its toasts; a visible approval tray handles needs-you toasts.
  useEffect(() => {
    const id = setInterval(() => {
      const tray = trayShowsRequests();
      // The tray lists permission requests only: other needs-you toasts (a watch that needs you) stay.
      dismissToastsWhere((t) => !!t.sessionId && t.kind !== 'info' && (isOnScreen(t.sessionId) || (tray && t.kind === 'needs_you' && !!t.key?.startsWith('perm:'))));
    }, 1000);
    return () => clearInterval(id);
  }, []);
  return null;
}

const TOAST_W = 360;
const TOAST_INSET = 16;

/**
 * Bottom offset (px) that keeps the toast stack clear of the composer docks it would overlap
 * horizontally (it spans [innerWidth − 376, innerWidth − 16]); null = the default spot above the
 * status bar. Pure (rects in, offset out).
 */
export function toastBottom(docks: ReadonlyArray<Pick<DOMRect, 'left' | 'right' | 'top' | 'width'>>, innerWidth: number, innerHeight: number): number | null {
  const right = innerWidth - TOAST_INSET;
  const left = Math.max(TOAST_INSET, right - TOAST_W);
  let top = Infinity;
  for (const r of docks) if (r.width > 0 && r.left < right && r.right > left) top = Math.min(top, r.top);
  return top === Infinity ? null : Math.max(0, innerHeight - top + 12);
}

/** Keeps `toastBottom` current while toasts show (docks resize as the composer grows). */
function useToastBottom(active: boolean, sig: string): number | null {
  const [bottom, setBottom] = useState<number | null>(null);
  useLayoutEffect(() => {
    if (!active) return;
    const docks = Array.from(document.querySelectorAll<HTMLElement>('[data-dock]'));
    const measure = () => setBottom(toastBottom(docks.map((d) => d.getBoundingClientRect()), window.innerWidth, window.innerHeight));
    measure();
    const ro = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure);
    for (const d of docks) ro?.observe(d);
    window.addEventListener('resize', measure);
    return () => {
      ro?.disconnect();
      window.removeEventListener('resize', measure);
    };
  }, [active, sig]);
  return active ? bottom : null;
}

/**
 * Toasts bottom-right above the status bar, 360 px, max 3, newest on top; hover pauses. When the
 * stack would cover a composer (the dock reaches the right edge: inspector closed, or docked with a
 * narrow stage), it sits above the dock instead (LIVE-06).
 */
export function Toasts() {
  const toasts = useToasts();
  const [paused, setPaused] = useState(false);
  const visible = toasts.slice(0, 3);
  const bottom = useToastBottom(visible.length > 0, visible.map((t) => t.id).join(' '));
  const style: CSSProperties | undefined = bottom != null ? { bottom } : undefined;
  return (
    <>
      <ToastSources />
      <div
        role="region"
        aria-label="Notifications"
        onPointerEnter={() => setPaused(true)}
        onPointerLeave={() => setPaused(false)}
        style={style}
        className="pointer-events-none fixed right-4 bottom-[calc(var(--statusbar-h)+16px)] z-(--z-toast) grid w-90 max-w-[calc(100vw-32px)] gap-2"
      >
        {visible.map((t) => (
          <ToastCard key={t.id} toast={t} paused={paused} />
        ))}
      </div>
    </>
  );
}

function ToastCard({ toast, paused }: { toast: Toast; paused: boolean }) {
  const remaining = useRef(toast.ttl ?? 0);
  useEffect(() => {
    if (!toast.ttl || paused) return;
    const started = Date.now();
    const id = setTimeout(() => dismissToast(toast.id), remaining.current);
    return () => {
      clearTimeout(id);
      remaining.current = Math.max(800, remaining.current - (Date.now() - started));
    };
  }, [toast.id, toast.ttl, paused]);

  const glyph =
    toast.kind === 'needs_you' ? (
      <StatusGlyph kind="needs_you" />
    ) : toast.kind === 'finished' ? (
      <StatusGlyph kind="done" />
    ) : toast.kind === 'error' ? (
      <CircleAlert size={16} strokeWidth={2} className="text-st-error" aria-label="Error" />
    ) : (
      <Info size={16} strokeWidth={1.75} className="text-fg-3" aria-hidden />
    );

  return (
    <div
      // Needs-you events are announced (throttled) by the LiveAnnouncer; a live role here would say
      // them twice. Background errors have no other announcement: they stay assertive.
      role={toast.kind === 'error' ? 'alert' : toast.kind === 'needs_you' ? undefined : 'status'}
      className={cx(
        'ui-toast pointer-events-auto grid grid-cols-[20px_minmax(0,1fr)_auto] items-start gap-2.5 rounded-lg border bg-raised py-3 pr-2 pl-3 text-sm text-fg shadow-pop',
        toast.kind === 'needs_you' ? 'border-warn-border' : 'border-border',
      )}
    >
      <span className="mt-px flex size-5 items-center justify-center">{glyph}</span>
      <div className="min-w-0">
        <div className="font-semibold">{toast.title}</div>
        {toast.body ? <div className="tnum mt-0.5 line-clamp-2 text-xs break-words text-fg-3">{toast.body}</div> : null}
        {toast.actions?.length ? (
          <div className="mt-2 flex gap-1.5">
            {toast.actions.map((a) => (
              <Button
                key={a.label}
                size="sm"
                variant={a.primary ? 'primary' : 'secondary'}
                onClick={() => {
                  a.onClick();
                  // Review brings the request on screen (the tray un-collapses or its session opens).
                  dismissToast(toast.id);
                }}
              >
                {a.label}
              </Button>
            ))}
          </div>
        ) : null}
      </div>
      <IconButton label="Dismiss" size={24} onClick={() => dismissToast(toast.id)}>
        <X size={14} strokeWidth={1.75} />
      </IconButton>
    </div>
  );
}

