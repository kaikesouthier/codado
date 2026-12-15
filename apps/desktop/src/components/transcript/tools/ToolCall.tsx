import { memo } from 'react';
import { usePart, usePendingPermissions } from '@/lib/api';
import type { MessageId, SessionId, ToolCallPart, ToolState } from '@/lib/protocol/types';
import { isReadOnlyTool } from '@/lib/tools';
import { useTranscript } from '../context';
import { PermissionBoundary } from '../Contained';
import { PermissionCard } from '../PermissionCard';
import { SafetyCard, safetyReport } from './SafetyCard';
import { ToolCard } from './ToolCard';
import { ToolRow } from './ToolRow';

export interface ToolCallProps {
  sessionId: SessionId;
  messageId: MessageId;
  /** Part index (UI-state keys: `tool:<messageId>:<index>:…`). */
  index: number;
  latest?: boolean;
  turnOpen?: boolean;
}

/**
 * States in which a mutating call has no body yet (or never will): it reads as a quiet one-line
 * row like the reference states page ("Edit … Writing input…", "Waiting git push", "Denied rm -rf",
 * "Stopped cargo bench"); it becomes an outlined card once it runs or completes.
 */
const ROW_STATES: ReadonlySet<ToolState> = new Set(['streaming', 'pending', 'awaiting_permission', 'denied', 'aborted']);

export function rendersAsRow(part: Pick<ToolCallPart, 'name' | 'state'>): boolean {
  // A task waiting for approval is its subagent asking mid-run: it keeps its card (and output so far).
  if (part.name === 'task' && part.state === 'awaiting_permission') return false;
  return isReadOnlyTool(part.name) || ROW_STATES.has(part.state);
}

/** The inline permission card for a call waiting for approval (only mounted in that state). */
function InlinePermission({ sessionId, callId }: { sessionId: SessionId; callId: string }) {
  const perms = usePendingPermissions(sessionId);
  const req = perms.find((r) => r.call_id === callId);
  return req ? (
    <PermissionBoundary request={req}>
      <PermissionCard request={req} variant="inline" />
    </PermissionBoundary>
  ) : null;
}

/**
 * One tool call row: read-only tools → borderless one-line rows; mutating / long-running →
 * outlined cards; `awaiting_permission` → the permission card right below the header, in place
 * of the body (DESIGN.md §6.10–6.11). Subscribes to its own part only. Lane "transcript".
 */
export const ToolCall = memo(function ToolCall({ sessionId, messageId, index, latest = false, turnOpen = false }: ToolCallProps) {
  const p = usePart(sessionId, messageId, index);
  const { cwd } = useTranscript();
  if (!p || p.type !== 'tool_call') return null;
  const part: ToolCallPart = p;
  const uiKey = `tool:${messageId}:${index}`;
  return (
    <div className="tx-tool">
      {rendersAsRow(part) ? <ToolRow part={part} uiKey={uiKey} cwd={cwd} /> : <ToolCard part={part} uiKey={uiKey} cwd={cwd} latest={latest} turnOpen={turnOpen} />}
      {part.state === 'awaiting_permission' ? <InlinePermission sessionId={sessionId} callId={part.call_id} /> : null}
      {part.state !== 'awaiting_permission' && safetyReport(part) ? <SafetyCard part={part} /> : null}
    </div>
  );
});
