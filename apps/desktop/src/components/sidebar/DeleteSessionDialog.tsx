import { deleteSession, useAgents } from '@/lib/api';
import type { Session } from '@/lib/protocol/types';
import { ConfirmDialog } from '../common';
import { forgetSession } from '../app/route';
import { pushToast } from '../app/toastStore';

/**
 * Delete confirmation; never stops a running turn silently ("This session is running; deleting
 * stops it"). The destructive button goes last (DESIGN.md §6.2, §6.24). Deleting a parent deletes
 * its agents too (the daemon does it after the parent), so the dialog says so.
 */
export function DeleteSessionDialog({ session, open, onOpenChange }: { session: Session; open: boolean; onOpenChange(open: boolean): void }) {
  const agents = useAgents(session.id);
  const running = session.status === 'running' || session.status === 'awaiting_permission';
  const agentsRunning = agents.some((a) => a.status === 'running' || a.status === 'awaiting_permission');
  const agentsNote = agents.length ? ` Its ${agents.length === 1 ? 'agent is' : `${agents.length} agents are`} deleted too${agentsRunning && !running ? ' (running ones stop)' : ''}.` : '';
  return (
    <ConfirmDialog
      open={open}
      onOpenChange={onOpenChange}
      title={`Delete “${session.title || 'Untitled'}”?`}
      body={
        running ? (
          <>
            <b className="font-semibold text-warn">This session is running; deleting stops it.</b> The transcript is removed for every client of this daemon.{agentsNote}
          </>
        ) : (
          `The transcript is removed for every client of this daemon.${agentsNote} This cannot be undone.`
        )
      }
      confirmLabel={running || agentsRunning ? 'Stop and delete' : 'Delete'}
      destructive
      onConfirm={() => {
        forgetSession(session.id);
        for (const a of agents) forgetSession(a.id);
        void deleteSession(session.id).catch((e: unknown) => pushToast({ kind: 'error', title: 'Could not delete the session', body: e instanceof Error ? e.message : String(e) }));
      }}
    />
  );
}
