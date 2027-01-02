import { Bot, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { listAgentTypes, useConnection, useSession } from '@/lib/api';
import type { AgentTypeView, SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { openSettings } from '../app/route';
import { AGENT_TYPES_CHANGED_KEY } from './agentTypeForm';

/** "Not now", by project folder and what waits there: another type asks again. */
const dismissed = new Set<string>();

/**
 * Banner on top of a session whose project brings agent types (`.codado/agents`) that wait for
 * approval (docs/AGENT_TYPES.md), like `McpBanner`: no agent uses them before.
 */
export function AgentTypesBanner({ sessionId }: { sessionId: SessionId }) {
  const connected = useConnection().status === 'connected';
  const cwd = useSession(sessionId)?.cwd ?? null;
  const [pending, setPending] = useState<readonly AgentTypeView[]>([]);
  const [changed] = useUiValue(AGENT_TYPES_CHANGED_KEY, 0);
  const [, setTick] = useState(0);
  useEffect(() => {
    let on = true;
    setPending([]);
    if (connected && cwd)
      void listAgentTypes(cwd).then(
        (r) => on && setPending((r?.types ?? []).filter((t) => t.source === 'project' && t.state === 'pending')),
        () => undefined,
      );
    return () => void (on = false);
  }, [connected, cwd, changed]);
  if (!cwd || !pending.length) return null;
  const key = `${cwd}\n${pending.map((t) => t.fingerprint ?? t.name).join('\n')}`;
  if (dismissed.has(key)) return null;
  const names = pending.map((t) => t.name);
  return (
    <div
      role="note"
      aria-label="Agent types waiting for approval"
      data-agent-types-banner
      className="flex h-8.5 shrink-0 items-center gap-2 border-b border-border-subtle bg-app pr-2 pl-6 text-xs whitespace-nowrap text-fg-3"
    >
      <Bot size={14} strokeWidth={1.75} className="shrink-0" aria-hidden />
      <span className="min-w-0 truncate" title={names.join('\n')}>
        {names.length === 1 ? `This project has an agent type, ${names[0]}, that is not used until you approve it.` : `This project has ${names.length} agent types (${names.join(', ')}) that are not used until you approve them.`}
      </span>
      <button type="button" className="shrink-0 font-semibold text-fg-2 underline-offset-2 hover:text-fg hover:underline" onClick={() => openSettings('agents', undefined, cwd)}>
        Review
      </button>
      <span className="flex-1" />
      <button
        type="button"
        aria-label="Not now"
        title="Not now"
        className="grid size-6 shrink-0 place-items-center rounded text-fg-3 hover:bg-hover hover:text-fg"
        onClick={() => {
          dismissed.add(key);
          setTick((t) => t + 1);
        }}
      >
        <X size={14} strokeWidth={1.75} aria-hidden />
      </button>
    </div>
  );
}
