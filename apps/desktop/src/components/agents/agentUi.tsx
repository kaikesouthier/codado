/**
 * Shared bits of the agent UI (docs/SUBAGENTS_PLAN.md "Desktop"): the state glyph, opening an
 * agent (tab, or split with Ctrl/⌘ like the sidebar rows), stopping one (`abort` on the child),
 * and the live state of agent sessions. Lane "ui".
 */
import { useMemo, type KeyboardEvent, type MouseEvent } from 'react';
import { abort, getSession, usePendingPermissions, useSession, useStoreValue, type StatusGlyphKind } from '@/lib/api';
import { agentState, type AgentState } from '@/lib/agents';
import type { Session, SessionId } from '@/lib/protocol/types';
import { StatusGlyph } from '../common';
import { openSession } from '../app/route';
import { pushToast } from '../app/toastStore';

const GLYPH: Record<AgentState, StatusGlyphKind> = {
  running: 'running',
  needs_you: 'needs_you',
  done: 'done',
  failed: 'error',
  stopped: 'interrupted',
  unknown: 'idle',
};

export function agentGlyph(state: AgentState): StatusGlyphKind {
  return GLYPH[state];
}

/** The agent's state glyph (a finished agent shows a check, not the empty idle box). */
export function AgentGlyph({ state, size = 14, className }: { state: AgentState; size?: 14 | 16; className?: string }) {
  return <StatusGlyph kind={GLYPH[state]} size={size} showIdle className={className} />;
}

/** Open an agent like a sidebar row: the active pane, or the split pane with Ctrl/⌘. */
export function openAgent(sid: SessionId, e?: Pick<MouseEvent | KeyboardEvent, 'ctrlKey' | 'metaKey'>): void {
  openSession(sid, { split: !!e && (e.ctrlKey || e.metaKey) });
}

/** Stop the agent's running turn (`abort` on its session); a failure says so in a toast. */
export function stopAgent(sid: SessionId, name: string): void {
  void abort(sid).catch((e: unknown) =>
    pushToast({ kind: 'error', title: `Couldn't stop ${name}`, body: e instanceof Error ? e.message : String(e), sessionId: sid, ttl: 5000 }),
  );
}

/** An agent session and its state (pending prompts count as "needs you"). */
export function useAgentState(sid: SessionId | null | undefined): { session: Session | undefined; state: AgentState } {
  const session = useSession(sid);
  const perms = usePendingPermissions(sid ?? '');
  return { session, state: session ? agentState(session.status, perms.length) : 'unknown' };
}

const EMPTY: readonly Session[] = Object.freeze([]);

/**
 * The sessions among `ids` the store knows, in `ids` order (a `task` card can render before its
 * agent's `session_upserted`). Re-renders only when one of those sessions changes.
 */
export function useKnownSessions(ids: readonly SessionId[]): readonly Session[] {
  const key = ids.join('\u0000');
  const keys = useMemo(() => (key ? key.split('\u0000').map((id) => `s:${id}` as const) : []), [key]);
  return useStoreValue(
    keys,
    () => {
      const out: Session[] = [];
      for (const id of key ? key.split('\u0000') : []) {
        const s = getSession(id);
        if (s) out.push(s);
      }
      return out.length ? out : EMPTY;
    },
    [key],
  );
}
