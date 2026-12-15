import { ChevronRight } from 'lucide-react';
import { memo } from 'react';
import { useConfig, useNow } from '@/lib/api';
import { formatCount, formatDuration, formatElapsed } from '@/lib/format';
import type { TodoItem, ToolCallPart } from '@/lib/protocol/types';
import { metadataOf, toolDurationMs, toolMeta, toolTimeoutMs } from '@/lib/tools';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../../common';
import { ReadPreview } from './ReadPreview';
import { safetyReport } from './SafetyCard';
import { denialNote, headerTarget, isImageRead, stateVerb } from './toolText';
import { ToolStateSlot } from './ToolStateSlot';

function todoSummary(part: ToolCallPart): string {
  const todos = metadataOf<{ todos?: TodoItem[] }>(part).todos ?? [];
  if (!todos.length) return 'updated';
  return `updated · ${todos.filter((t) => t.status === 'completed').length} of ${todos.length} done`;
}

function RunningMeta({ part }: { part: ToolCallPart }) {
  const now = useNow(1000);
  const config = useConfig();
  const ms = toolDurationMs(part, now);
  const timeoutMs = toolTimeoutMs(part, config?.limits.shell_timeout_ms, config?.limits.shell_max_timeout_ms);
  const ratio = ms != null && timeoutMs != null && timeoutMs > 0 ? ms / timeoutMs : null;
  const tone = ratio != null && ratio >= 0.95 ? 'text-danger' : ratio != null && ratio >= 0.8 ? 'text-warn' : undefined;
  return (
    <span className={cx('tnum', tone)} title={timeoutMs != null ? `Timeout: ${formatDuration(timeoutMs)}` : undefined}>
      {ms != null ? (timeoutMs != null ? `${formatElapsed(ms)} / ${formatElapsed(timeoutMs)}` : formatElapsed(ms)) : 'running'}
    </span>
  );
}

/** Right-hand meta for a tool header by state (DESIGN.md §6.10 table). Shared with cards. */
export function StateMeta({ part }: { part: ToolCallPart }) {
  switch (part.state) {
    case 'streaming': {
      const chars = part.input.length;
      return (
        <span className="tx-shimmer is-meta tnum">
          Writing input…{chars >= 64 ? ` · ${formatCount(chars)} chars` : ''}
        </span>
      );
    }
    case 'pending':
      return <span>queued</span>;
    case 'awaiting_permission':
      return (
        <span>
          {/* A `task` with output so far is an older in-memory subagent asking mid-run; a new `task`
              waiting is the request to start the agent. */}
          {part.name === 'ask_user' ? 'waiting for your answer' : part.name === 'task' && part.output?.content ? 'the subagent needs approval' : 'needs approval'}{' '}
          <span aria-hidden className="text-faint">
            ·
          </span>{' '}
          see card below
        </span>
      );
    case 'running':
      return <RunningMeta part={part} />;
    case 'denied': {
      if (safetyReport(part)?.outcome === 'refused') return <span className="tx-meta-note">by a safety limit</span>;
      const note = denialNote(part);
      return (
        <span className="tx-meta-note">
          by you
          {note ? (
            <>
              {' '}
              <span aria-hidden className="text-faint">
                ·
              </span>{' '}
              “{note}”
            </>
          ) : null}
        </span>
      );
    }
    case 'aborted': {
      const ms = toolDurationMs(part);
      return <span className="tnum">{ms != null && ms >= 1000 ? `aborted after ${formatDuration(ms)}` : 'aborted'}</span>;
    }
    case 'error':
      return <span className="text-danger">failed</span>;
    default:
      return <span className="tnum">{toolMeta(part)}</span>;
  }
}

export interface ToolRowProps {
  part: ToolCallPart;
  /** UI-state key prefix (`tool:<messageId>:<index>`). */
  uiKey: string;
  cwd?: string;
}

/**
 * Borderless one-line row (32 px) for read-only tools: read, grep (Search), glob (Find), list,
 * webfetch (Fetched), todo (Plan), job_output (DESIGN.md §6.10). State slot · verb · mono target ·
 * meta · chevron; expands to a preview. Errors open by default. Lane "transcript".
 */
export const ToolRow = memo(function ToolRow({ part, uiKey, cwd }: ToolRowProps) {
  // Denied calls have nothing to show; an aborted shell keeps the output it produced.
  const expandable = !!part.output && part.state !== 'denied' && (part.output.content.length > 0 || part.output.attachments.length > 0);
  const [open, setOpen] = useUiValue(`${uiKey}:open`, part.state === 'error');
  const target = part.name === 'todo' ? todoSummary(part) : headerTarget(part, cwd);
  const label = `${stateVerb(part)} ${target}`;
  const isOpen = open && expandable;
  return (
    <div className="tx-tool-row-wrap">
      <button
        type="button"
        aria-expanded={expandable ? isOpen : undefined}
        aria-label={`${label}, ${part.state.replace('_', ' ')}`}
        disabled={!expandable}
        onClick={() => setOpen(!open)}
        className="tx-tool-row group"
      >
        <ToolStateSlot name={part.name} state={part.state} image={isImageRead(part)} part={part} />
        <span className="tx-tool-verb">{stateVerb(part)}</span>
        <span className={cx('tx-tool-target', part.name === 'todo' && 'is-sans')} title={target}>
          {target}
        </span>
        <span className="tx-tool-meta">
          <StateMeta part={part} />
        </span>
        {expandable ? <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', isOpen && 'is-open')} /> : <span className="tx-chev-space" aria-hidden />}
      </button>
      {isOpen ? (
        <div className="tx-tool-row-body animate-fade-in">
          <ReadPreview part={part} uiKey={uiKey} />
        </div>
      ) : null}
    </div>
  );
});
