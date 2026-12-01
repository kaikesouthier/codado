import { ChevronRight } from 'lucide-react';
import { memo, useMemo, useRef } from 'react';
import { getMessage, useStoreValue } from '@/lib/api';
import type { SessionId, ToolCallPart } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../../common';
import type { CallRef } from '../rows';
import { ToolRow } from './ToolRow';

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** "2 files, 1 search" (DESIGN.md §6.10 grouping). */
export function exploredSummary(parts: readonly ToolCallPart[]): string {
  let files = 0;
  let searches = 0;
  let lists = 0;
  let pages = 0;
  for (const p of parts) {
    if (p.name === 'read') files++;
    else if (p.name === 'grep' || p.name === 'glob') searches++;
    else if (p.name === 'list') lists++;
    else if (p.name === 'webfetch') pages++;
  }
  const out: string[] = [];
  if (files) out.push(plural(files, 'file', 'files'));
  if (searches) out.push(plural(searches, 'search', 'searches'));
  if (lists) out.push(plural(lists, 'listing', 'listings'));
  if (pages) out.push(plural(pages, 'page', 'pages'));
  return out.join(', ');
}

export interface ToolGroupProps {
  sessionId: SessionId;
  calls: readonly CallRef[];
  /** Expanded by default only while the turn runs. */
  turnOpen: boolean;
  cwd?: string;
}

/**
 * Consecutive completed read-only calls folded into one row, "Explored 2 files, 1 search";
 * expanded rows hang off a 1 px guide line (DESIGN.md §6.10). Lane "transcript".
 */
export const ToolGroup = memo(function ToolGroup({ sessionId, calls, turnOpen, cwd }: ToolGroupProps) {
  const first = calls[0]!;
  const [open, setOpen] = useUiValue<boolean | null>(`tool:group:${first.mid}:${first.index}`, null);
  const keys = useMemo(() => [...new Set(calls.map((c) => `m:${c.mid}` as const))], [calls]);
  const prev = useRef<Array<{ ref: CallRef; part: ToolCallPart }>>([]);
  // Same part objects → same array (the live message streaming elsewhere must not re-render us).
  const items = useStoreValue(
    keys,
    () => {
      const next: Array<{ ref: CallRef; part: ToolCallPart }> = [];
      for (const ref of calls) {
        const p = getMessage(sessionId, ref.mid)?.parts[ref.index];
        if (p?.type === 'tool_call') next.push({ ref, part: p });
      }
      const old = prev.current;
      if (old.length === next.length && old.every((o, i) => o.part === next[i]!.part && o.ref === next[i]!.ref)) return old;
      prev.current = next;
      return next;
    },
    [sessionId, calls],
  );
  const isOpen = open ?? turnOpen;
  const summary = exploredSummary(items.map((it) => it.part));
  return (
    <div className="tx-group">
      <button type="button" aria-expanded={isOpen} onClick={() => setOpen(!isOpen)} className="tx-group-head">
        <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', isOpen && 'is-open')} />
        <b>Explored</b>
        <span>{summary}</span>
      </button>
      {isOpen ? (
        <div className="tx-group-rows animate-fade-in">
          {items.map(({ ref, part }) => (
            <ToolRow key={`${ref.mid}:${ref.index}`} part={part} uiKey={`tool:${ref.mid}:${ref.index}`} cwd={cwd} />
          ))}
        </div>
      ) : null}
    </div>
  );
});
