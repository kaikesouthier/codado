import { ChevronRight, ListCollapse } from 'lucide-react';
import { memo } from 'react';
import { formatDuration } from '@/lib/format';
import type { SessionId } from '@/lib/protocol/types';
import { setUiValue, getUiValue } from '@/lib/uiState';
import { cx } from '../../common';
import { foldsKey, type TurnStats } from '../rows';

/** "23 tools · 5 edits · 2 shell · +120 −40 · 6m 10s" (DESIGN.md §6.10). */
export function summaryParts(s: TurnStats): Array<{ text: string; tone?: 'add' | 'del' }> {
  const out: Array<{ text: string; tone?: 'add' | 'del' }> = [{ text: `${s.tools} tools` }];
  if (s.edits) out.push({ text: `${s.edits} ${s.edits === 1 ? 'edit' : 'edits'}` });
  if (s.shells) out.push({ text: `${s.shells} shell` });
  if (s.added || s.removed) {
    if (s.added) out.push({ text: `+${s.added}`, tone: 'add' });
    if (s.removed) out.push({ text: `−${s.removed}`, tone: 'del' });
  }
  if (s.durationMs) out.push({ text: formatDuration(s.durationMs) });
  return out;
}

export function toggleFold(sessionId: SessionId, turn: string): void {
  const key = foldsKey(sessionId);
  const cur = getUiValue<readonly string[]>(key, []);
  setUiValue(key, cur.includes(turn) ? cur.filter((t) => t !== turn) : [...cur, turn]);
}

export interface TurnSummaryProps {
  sessionId: SessionId;
  turn: string;
  stats: TurnStats;
  expanded: boolean;
  /** Rows folded into the summary. */
  hidden: number;
}

/**
 * Turn summary row for finished turns with more than 12 tool calls: everything between the first
 * and the last prose block folds into one line (DESIGN.md §6.10); click to expand / collapse.
 * Lane "transcript".
 */
export const TurnSummary = memo(function TurnSummary({ sessionId, turn, stats, expanded, hidden }: TurnSummaryProps) {
  const parts = summaryParts(stats);
  return (
    <button
      type="button"
      aria-expanded={expanded}
      aria-label={`${parts.map((p) => p.text).join(', ')}. ${expanded ? 'Collapse' : `Show ${hidden} folded steps`}`}
      onClick={() => toggleFold(sessionId, turn)}
      className="tx-summary"
    >
      <ListCollapse size={14} strokeWidth={1.75} aria-hidden className="text-fg-3" />
      <span className="tx-summary-text tnum">
        {parts.map((p, i) => (
          <span key={i} className={cx(p.tone === 'add' && 'tx-plus', p.tone === 'del' && 'tx-minus')}>
            {i > 0 && !(p.tone === 'del' && parts[i - 1]?.tone === 'add') ? (
              <span aria-hidden className="tx-sep">
                ·
              </span>
            ) : null}
            {p.text}
          </span>
        ))}
      </span>
      <span className="tx-summary-action">{expanded ? 'Collapse' : 'Show steps'}</span>
      <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', expanded && 'is-open')} />
    </button>
  );
});
