import { ChevronDown } from 'lucide-react';
import { useMemo } from 'react';
import { usePendingPermissions, useSessions, useSplitSessionId, useActiveSessionId } from '@/lib/api';
import { agentMetaOf, agentName } from '@/lib/agents';
import type { PermissionRequest, Session, SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Tooltip } from '../common';
import { openSession, TRAY_COLLAPSED_KEY, useActivePane, type PaneId } from '../app/route';
import { PermissionBoundary, PermissionCard } from '../transcript';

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
 * Approval tray (DESIGN.md §6.11): when a session that is not on screen requests permission, the
 * same card docks above the composer (above the queued tab), headed "<title> wants to …" with
 * "Open session ↗"; an agent's request reads "Agent <description> wants to …" with "Open agent ↗".
 * The oldest request shows; a deck edge and "+N more" indicate the rest. It can be collapsed to
 * the header's needs-you pill. In split view only the active pane shows it.
 */
export function ApprovalTray({ currentSessionId, pane = 'main' }: { currentSessionId: SessionId; pane?: PaneId }) {
  const all = usePendingPermissions('all');
  const sessions = useSessions();
  const active = useActiveSessionId();
  const split = useSplitSessionId();
  const activePane = useActivePane();
  const [collapsed, setCollapsed] = useUiValue(TRAY_COLLAPSED_KEY, false);
  const others = useMemo(() => trayRequests(all, [currentSessionId, active, split]), [all, currentSessionId, active, split]);
  const top = others[0];
  const who = useMemo(() => (top ? trayRequester(sessions, top.session_id) : null), [sessions, top]);
  if (!top || !who || collapsed) return null;
  if (split && pane !== activePane) return null;
  return (
    <div className="group/tray relative mb-2.5">
      <PermissionBoundary request={top}>
        <PermissionCard request={top} variant="tray" sessionTitle={who.title} agent={who.agent} moreCount={others.length - 1} onOpenSession={() => openSession(top.session_id)} />
      </PermissionBoundary>
      <Tooltip content="Hide to the header (approvals stay pending)" side="left">
        <button
          type="button"
          aria-label="Hide approval tray"
          onClick={() => setCollapsed(true)}
          className="absolute -top-2.5 -right-2.5 grid size-6 place-items-center rounded-full border border-border bg-raised text-fg-3 opacity-0 shadow-1 transition-opacity duration-(--dur-fast) group-focus-within/tray:opacity-100 group-hover/tray:opacity-100 hover:text-fg focus-visible:opacity-100"
        >
          <ChevronDown size={14} strokeWidth={2} aria-hidden />
        </button>
      </Tooltip>
    </div>
  );
}
