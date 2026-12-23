import { ChevronDown, ShieldQuestion } from 'lucide-react';
import { useEffect, useMemo } from 'react';
import { usePendingPermissions, useSessions, useSplitSessionId, useActiveSessionId } from '@/lib/api';
import { agentMetaOf, agentName } from '@/lib/agents';
import type { PermissionRequest, Session, SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Tooltip } from '../common';
import { openSession, TRAY_OPEN_KEY, useActivePane, type PaneId } from '../app/route';
import { PermissionBoundary, PermissionCard } from '../transcript';
import { describePermission } from '../transcript/PermissionCard';

/** Requests the tray may show: sessions not on screen (neither pane), oldest first. */
export function trayRequests(all: readonly PermissionRequest[], onScreen: ReadonlyArray<SessionId | null>): PermissionRequest[] {
  return all.filter((r) => !onScreen.includes(r.session_id));
}

/**
 * How the tray names the session a request comes from: its title, or for an agent (a child
 * session with `meta.agent`) the agent's description and its parent's title.
 */
export function trayRequester(sessions: readonly Session[], sid: SessionId): { title: string; agent: { name: string; parentTitle: string | null } | null } {
  const s = sessions.find((x) => x.id === sid);
  if (!s) return { title: 'Another session', agent: null };
  if (!agentMetaOf(s)) return { title: s.title || 'Another session', agent: null };
  const parent = sessions.find((x) => x.id === s.parent_id);
  return { title: s.title || 'An agent', agent: { name: agentName(s), parentTitle: parent ? parent.title || 'Untitled' : null } };
}

/**
 * Approval bar (DESIGN.md §6.11): when a session that is not on screen requests permission, one line
 * docks above the composer (above the queued tab): "<title> wants to run a shell command · <command>
 * · +N more". Clicking it opens the full card (the same one as in the session, with "Open session ↗",
 * or "Open agent ↗" for an agent's request). The approval keys belong to that card, so they never
 * decide on a request the user has only seen one line of. The oldest request comes first. Once
 * nothing waits it folds again. In split view only the active pane shows it.
 */
export function ApprovalTray({ currentSessionId, pane = 'main' }: { currentSessionId: SessionId; pane?: PaneId }) {
  const all = usePendingPermissions('all');
  const sessions = useSessions();
  const active = useActiveSessionId();
  const split = useSplitSessionId();
  const activePane = useActivePane();
  const [open, setOpen] = useUiValue(TRAY_OPEN_KEY, false);
  const others = useMemo(() => trayRequests(all, [currentSessionId, active, split]), [all, currentSessionId, active, split]);
  const top = others[0];
  const who = useMemo(() => (top ? trayRequester(sessions, top.session_id) : null), [sessions, top]);
  const what = useMemo(() => (top ? describePermission(top, null, sessions.find((s) => s.id === top.session_id)?.cwd).what : ''), [sessions, top]);
  const idle = !top;
  useEffect(() => {
    if (idle) setOpen(false);
  }, [idle, setOpen]);
  if (!top || !who) return null;
  if (split && pane !== activePane) return null;
  const more = others.length - 1;
  if (!open) {
    return (
      <button
        type="button"
        data-approval-bar
        aria-expanded={false}
        onClick={() => setOpen(true)}
        className="mb-2.5 flex h-10 w-full min-w-0 items-center gap-2.5 rounded-lg border border-warn-border bg-raised px-3.5 text-left text-sm text-fg-2 transition-colors duration-(--dur-fast) hover:bg-hover"
      >
        <ShieldQuestion size={16} strokeWidth={1.75} className="shrink-0 text-warn" aria-hidden />
        <span className="max-w-[65%] shrink-0 truncate">
          <b className="font-semibold text-fg">{who.agent ? who.agent.name : who.title}</b> wants to {what}
        </span>
        {top.detail ? <code className="min-w-0 truncate text-code-sm text-fg-3">{top.detail}</code> : null}
        <span className="flex-1" />
        {more > 0 ? <span className="tnum shrink-0 text-xs text-fg-3">+{more} more</span> : null}
        <span className="shrink-0 text-xs font-semibold text-accent-text">Review</span>
      </button>
    );
  }
  return (
    <div className="group/tray relative mb-2.5">
      <PermissionBoundary request={top}>
        <PermissionCard request={top} variant="tray" sessionTitle={who.title} agent={who.agent} moreCount={more} onOpenSession={() => openSession(top.session_id)} />
      </PermissionBoundary>
      <Tooltip content="Fold to one line (approvals stay pending)" side="left">
        <button
          type="button"
          aria-label="Fold approval"
          onClick={() => setOpen(false)}
          className="absolute -top-2.5 -right-2.5 grid size-6 place-items-center rounded-full border border-border bg-raised text-fg-3 shadow-1 transition-colors duration-(--dur-fast) hover:text-fg"
        >
          <ChevronDown size={14} strokeWidth={2} aria-hidden />
        </button>
      </Tooltip>
    </div>
  );
}
