import { useEffect, useRef } from 'react';
import { fetchSessionOutcome, useAppSettings, useServerEvents, useSessionCounts, useSessions, type SessionOutcome } from '@/lib/api';
import { isHiddenSession } from '@/lib/agents';
import type { AppSettings } from '@/lib/bridge';
import { getBridge } from '@/lib/bridge';
import { formatCost } from '@/lib/format';
import type { SafetyReport, Session, SessionId } from '@/lib/protocol/types';
import { jumpToNextNeedsYou, newSessionInCurrentProject } from './GlobalShortcuts';
import { openPalette, openSession, openSettings } from './route';
import { isOnScreen } from './Toasts';
import { watchNotification } from '../watch/watchModel';

function minutes(hhmm: string): number {
  const [h, m] = hhmm.split(':').map(Number);
  return (h ?? 0) * 60 + (m ?? 0);
}

/** Quiet hours window, wrapping midnight ("23:00" → "07:00"). */
export function inQuietHours(q: AppSettings['notifications']['quietHours'], at = new Date()): boolean {
  if (!q.enabled) return false;
  const now = at.getHours() * 60 + at.getMinutes();
  const from = minutes(q.from);
  const to = minutes(q.to);
  return from <= to ? now >= from && now < to : now >= from || now < to;
}

function windowAway(): boolean {
  return typeof document !== 'undefined' && (document.hidden || !document.hasFocus());
}

/**
 * OS notifications + tray badge (DESIGN.md §6.22): when the window is unfocused or the session is
 * not on screen — needs permission (also during quiet hours), finished, errors, a watch that ended
 * (done / needs you) — per Settings ›
 * Notifications; `setBadge` with needs-you / running counts; notification clicks and tray / argv
 * commands open the right place.
 */
/** The notification for a `safety_hit`: only refusals (asks notify as permission requests). */
export function safetyNotification(report: SafetyReport, sessionTitle: string): { title: string; body: string } | null {
  if (report.outcome !== 'refused' || !report.hits.length) return null;
  const first = report.hits[0]!;
  const more = report.hits.length > 1 ? ` (+${report.hits.length - 1} more)` : '';
  return { title: `${sessionTitle}: a safety limit stopped a step`, body: `${first.summary}${more}. The session goes on without it; open it to allow it.` };
}

/** The body for a finished session: what it answered, then the files it changed and its cost. */
export function finishedBody(outcome: SessionOutcome | null, costUsd: number): string {
  const facts = [outcome?.files ? `${outcome.files} ${outcome.files === 1 ? 'file' : 'files'} changed` : null, `session cost ${formatCost(costUsd)}`];
  const line = facts.filter(Boolean).join(' · ');
  return outcome?.answer ? `${outcome.answer}\n${line}` : line;
}

export function NotificationBridge() {
  const settings = useAppSettings();
  const counts = useSessionCounts();
  const sessions = useSessions();
  const byId = useRef(new Map<SessionId, Session>());
  const prev = useRef(new Map<SessionId, Session['status']>());
  const startedAt = useRef(new Map<SessionId, number>());
  byId.current = new Map(sessions.map((s) => [s.id, s]));
  const lastNotice = useRef(new Map<SessionId, number>());
  const lastSafety = useRef(new Map<SessionId, number>());
  const prefs = useRef(settings.notifications);
  prefs.current = settings.notifications;

  useEffect(() => {
    getBridge().setBadge({ needsYou: counts.needsYou, running: counts.running });
  }, [counts.needsYou, counts.running]);

  useEffect(() => {
    const bridge = getBridge();
    const offClick = bridge.onNotificationClick((sid) => {
      if (sid) openSession(sid);
    });
    const offCmd = bridge.onAppCommand((cmd) => {
      switch (cmd.type) {
        case 'new_session':
          return newSessionInCurrentProject();
        case 'open_session':
          return openSession(cmd.session_id);
        case 'open_settings':
          return openSettings();
        case 'command_palette':
          return openPalette('all');
        case 'next_needs_you':
          return void jumpToNextNeedsYou();
      }
    });
    return () => {
      offClick();
      offCmd();
    };
  }, []);

  useServerEvents((ev) => {
    const p = prefs.current;
    const about = 'session_id' in ev && ev.session_id ? byId.current.get(ev.session_id) : undefined;
    if (about && isHiddenSession(about)) return;
    const notify = (sid: SessionId, title: string, body: string) => void getBridge().notify(title, body, sid).catch(() => {});
    const relevant = (sid: SessionId) => windowAway() || !isOnScreen(sid);
    if (ev.type === 'permission_requested') {
      if (!p.needsPermission || !relevant(ev.session_id)) return;
      const s = byId.current.get(ev.session_id);
      notify(ev.session_id, `${s?.title || 'A session'} needs you`, ev.request.title);
      return;
    }
    if (ev.type === 'session_status') {
      const was = prev.current.get(ev.session_id) ?? byId.current.get(ev.session_id)?.status;
      prev.current.set(ev.session_id, ev.status);
      if (ev.status === 'running' && was !== 'running' && was !== 'awaiting_permission') startedAt.current.set(ev.session_id, Date.now());
      if (!relevant(ev.session_id) || inQuietHours(p.quietHours)) return;
      const s = byId.current.get(ev.session_id);
      if (ev.status === 'error' && p.errors) notify(ev.session_id, `${s?.title || 'A session'} stopped with an error`, 'Open it to see what happened.');
      else if (ev.status === 'idle' && was === 'running' && p.sessionFinished) {
        const sid = ev.session_id;
        // A little slack: the daemon stamps the messages, this clock the start.
        const since = (startedAt.current.get(sid) ?? s?.last_user_at ?? Date.now()) - 2_000;
        // A long history takes the daemon a while: the news matters more than the details.
        const late = new Promise<null>((resolve) => setTimeout(() => resolve(null), 3_000));
        void Promise.race([fetchSessionOutcome(sid, since), late]).then((o) => {
          const now = byId.current.get(sid);
          notify(sid, `${now?.title || 'A session'} finished`, now ? finishedBody(o, now.usage.cost_usd) : 'Done');
        });
      }
      return;
    }
    if (ev.type === 'watch_status') {
      // A watch ended: done, or it needs you (also a limit). Needs-you follows the permission
      // preference (it is the same kind of interruption, and also notifies in quiet hours); done
      // follows "session finished".
      if (!ev.notify || !ev.watch || !relevant(ev.session_id)) return;
      const n = watchNotification(ev.watch, byId.current.get(ev.session_id)?.title || 'A session');
      if (!n) return;
      const done = ev.watch.state === 'done';
      if (done ? !p.sessionFinished || inQuietHours(p.quietHours) : !p.needsPermission) return;
      notify(ev.session_id, n.title, n.body);
      return;
    }
    if (ev.type === 'safety_hit') {
      // A refusal does not stop the session (an ask arrives as permission_requested): it follows
      // the errors preference and quiet hours, at most once per session per 5 minutes.
      const n = safetyNotification(ev.report, byId.current.get(ev.session_id)?.title || 'A session');
      if (!n || !p.errors || !relevant(ev.session_id) || inQuietHours(p.quietHours)) return;
      const last = lastSafety.current.get(ev.session_id) ?? 0;
      if (Date.now() - last < 5 * 60_000) return;
      lastSafety.current.set(ev.session_id, Date.now());
      notify(ev.session_id, n.title, n.body);
      return;
    }
    if (ev.type === 'notice' && ev.session_id && ev.level !== 'info' && p.errors && relevant(ev.session_id) && !inQuietHours(p.quietHours)) {
      // Retries and rate limits repeat: one notification per session per 5 minutes.
      const last = lastNotice.current.get(ev.session_id) ?? 0;
      if (Date.now() - last < 5 * 60_000) return;
      lastNotice.current.set(ev.session_id, Date.now());
      const s = byId.current.get(ev.session_id);
      notify(ev.session_id, s?.title || 'codado', ev.message);
    }
  });
  return null;
}
