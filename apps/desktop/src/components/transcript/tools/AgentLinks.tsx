import { ArrowUpRight } from 'lucide-react';
import { memo, type KeyboardEvent, type MouseEvent } from 'react';
import { useActivity, useNow } from '@/lib/api';
import { AGENT_STATE_LABEL, agentElapsedText, agentName, isAgentLive } from '@/lib/agents';
import type { Session } from '@/lib/protocol/types';
import { AgentGlyph, openAgent, useAgentState } from '../../agents/agentUi';

const stop = (e: MouseEvent | KeyboardEvent) => e.stopPropagation();

/** One agent: glyph · "Running 1m 12s" / "Done" · "Open ↗" (a ghost button in the card header). */
const AgentLink = memo(function AgentLink({ session }: { session: Session }) {
  const { state } = useAgentState(session.id);
  const activity = useActivity(session.id);
  const live = isAgentLive(session.status);
  const now = useNow(live ? 1_000 : 60_000);
  const name = agentName(session);
  const label = AGENT_STATE_LABEL[state];
  return (
    <button
      type="button"
      className="tx-ghost-btn"
      data-agent-link={session.id}
      onClick={(e) => {
        e.stopPropagation();
        openAgent(session.id, e);
      }}
      onKeyDown={stop}
      title="Open the agent (Ctrl+click: split view)"
      aria-label={`Open agent ${name}, ${label}`}
    >
      <AgentGlyph state={state} />
      <span className="tnum">
        {label}
        {live ? ` ${agentElapsedText(session, activity, now)}` : ''}
      </span>
      <ArrowUpRight size={12} strokeWidth={1.75} aria-hidden />
    </button>
  );
});

/** A compact glyph-only link for one of several agents (`agent_wait` on many, `agent_read` of all). */
function AgentGlyphLink({ session }: { session: Session }) {
  const { state } = useAgentState(session.id);
  const name = agentName(session);
  return (
    <button
      type="button"
      className="tx-icon-btn"
      data-agent-link={session.id}
      onClick={(e) => {
        e.stopPropagation();
        openAgent(session.id, e);
      }}
      onKeyDown={stop}
      title={`${name} · ${AGENT_STATE_LABEL[state]}`}
      aria-label={`Open agent ${name}, ${AGENT_STATE_LABEL[state]}`}
    >
      <AgentGlyph state={state} />
    </button>
  );
}

const MAX_GLYPHS = 4;

/**
 * Header meta of a `task` / `agent_*` card: the live state of the agent(s) it is about, linking to
 * them (Ctrl/⌘ click: split pane). Agents the store does not know (older in-memory subagents, an
 * agent deleted since) show nothing.
 */
export function AgentLinks({ sessions }: { sessions: readonly Session[] }) {
  if (!sessions.length) return null;
  if (sessions.length === 1) return <AgentLink session={sessions[0]!} />;
  return (
    <span className="inline-flex items-center" role="group" aria-label={`${sessions.length} agents`}>
      {sessions.slice(0, MAX_GLYPHS).map((s) => (
        <AgentGlyphLink key={s.id} session={s} />
      ))}
      {sessions.length > MAX_GLYPHS ? <span className="tnum pl-1">+{sessions.length - MAX_GLYPHS}</span> : null}
    </span>
  );
}
