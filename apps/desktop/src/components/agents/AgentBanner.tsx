import { ArrowLeft, Bot } from 'lucide-react';
import { useAgent, useSession } from '@/lib/api';
import { agentRemarks, agentTypeLabel } from '@/lib/agents';
import type { SessionId } from '@/lib/protocol/types';
import { openAgent } from './agentUi';

/**
 * Banner on top of an agent's session view (docs/SUBAGENTS_PLAN.md): "Agent of <parent title> ·
 * explore" with the parent as a link (Ctrl/⌘ click: split pane) and "Back" on the right.
 * Everything else is a normal session: the composer sends to the agent as the user.
 */
export function AgentBanner({ sessionId }: { sessionId: SessionId }) {
  const session = useSession(sessionId);
  const agent = useAgent(sessionId);
  const parent = useSession(session?.parent_id);
  if (!session || !agent) return null;
  const parentTitle = parent?.title || (parent ? 'Untitled' : 'a session that is gone');
  const kind = agentTypeLabel(agent);
  const remarks = agentRemarks(agent).join(' · ');
  const pid = parent?.id;
  return (
    <div
      role="note"
      aria-label={`Agent of ${parentTitle}, ${kind}`}
      data-agent-banner
      className="flex h-8.5 shrink-0 items-center gap-2 border-b border-border-subtle bg-app pr-2 pl-6 text-xs whitespace-nowrap text-fg-3"
    >
      <Bot size={14} strokeWidth={1.75} className="shrink-0" aria-hidden />
      <span className="flex min-w-0 items-center gap-1">
        <span className="shrink-0">Agent of</span>
        {pid ? (
          <a
            href={`#session/${pid}`}
            onClick={(e) => {
              e.preventDefault();
              openAgent(pid, e);
            }}
            title="Open the parent session (Ctrl+click: split view)"
            className="min-w-0 truncate font-semibold text-fg-2 underline-offset-2 hover:text-fg hover:underline"
          >
            {parentTitle}
          </a>
        ) : (
          <span className="min-w-0 truncate font-semibold text-fg-2">{parentTitle}</span>
        )}
        <span aria-hidden className="shrink-0 text-faint">
          ·
        </span>
        <span className="shrink-0">{kind}</span>
        {agent.spawned_by === 'user' ? <span className="shrink-0">· started by you</span> : null}
        {remarks ? (
          <span className="min-w-0 truncate text-warn" title={remarks}>
            · {remarks}
          </span>
        ) : null}
      </span>
      <span className="flex-1" />
      {pid ? (
        <button type="button" onClick={(e) => openAgent(pid, e)} className="tx-link-btn" aria-label={`Back to ${parentTitle}`}>
          <ArrowLeft size={12} strokeWidth={1.75} aria-hidden />
          Back
        </button>
      ) : null}
    </div>
  );
}
