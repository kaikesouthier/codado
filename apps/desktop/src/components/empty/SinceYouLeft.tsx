import { History, X } from 'lucide-react';
import type { ReactNode } from 'react';
import { useSessionList, useUsageSummary } from '@/lib/api';
import { formatClock, formatCost, hasEstimatedCost } from '@/lib/format';
import { setUiValue } from '@/lib/uiState';
import { IconButton, StatusGlyph } from '../common';
import { jumpToNextError, jumpToNextNeedsYou, jumpToNextUnread } from '../app/GlobalShortcuts';
import { SIDEBAR_VIEW_KEY } from '../app/route';
import { dismissAway } from './away';

export interface AwayDigest {
  finished: number;
  needsYou: number;
  errors: number;
}

/** Pure: what happened since `since` (finished = unread sessions updated since then). */
export function awayDigest(rows: ReadonlyArray<{ session: { status: string; updated_at: number }; glyph: string; unread: boolean }>, since: number): AwayDigest {
  let finished = 0;
  let needsYou = 0;
  let errors = 0;
  for (const r of rows) {
    if (r.glyph === 'needs_you') needsYou++;
    else if (r.glyph === 'error' && r.session.updated_at >= since) errors++;
    else if (r.unread && r.session.status === 'idle' && r.session.updated_at >= since) finished++;
  }
  return { finished, needsYou, errors };
}

function Link({ onClick, children }: { onClick(): void; children: ReactNode }) {
  return (
    <button type="button" onClick={onClick} className="inline-flex h-6 items-center gap-1.5 rounded-sm px-2 font-medium text-fg-2 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg">
      {children}
    </button>
  );
}

/**
 * "Since 23:40 · ✓ 3 finished · ● 1 needs you · ⓘ 1 error · $8.42 spent" (DESIGN.md §6.20): only
 * after ≥ 60 min without interaction, dismissible; each count jumps to those sessions.
 */
export function SinceYouLeft({ since }: { since: number }) {
  const groups = useSessionList({});
  const usage = useUsageSummary();
  const d = awayDigest(
    groups.flatMap((g) => g.rows),
    since,
  );
  const sameDay = new Date(since).toDateString() === new Date().toDateString();
  return (
    <div role="status" className="ui-card tnum flex min-h-9.5 items-center gap-2.5 overflow-hidden rounded-lg border border-border-subtle bg-raised py-1.5 pr-1.5 pl-3 text-xs whitespace-nowrap text-fg-3 shadow-1">
      <History size={14} strokeWidth={1.75} aria-hidden />
      <span>
        Since <b className="font-semibold text-fg">{sameDay ? formatClock(since) : new Date(since).toLocaleDateString(undefined, { weekday: 'short', hour: '2-digit', minute: '2-digit' })}</b>
      </span>
      <span className="flex min-w-0 items-center gap-1">
        {d.finished ? (
          <Link
            onClick={() => {
              setUiValue(SIDEBAR_VIEW_KEY, 'unread');
              jumpToNextUnread();
            }}
          >
            <StatusGlyph kind="done" size={14} />
            {d.finished} finished
          </Link>
        ) : null}
        {d.needsYou ? (
          <Link onClick={() => jumpToNextNeedsYou()}>
            <StatusGlyph kind="needs_you" size={14} />
            {d.needsYou} needs you
          </Link>
        ) : null}
        {d.errors ? (
          <Link
            onClick={() => {
              setUiValue(SIDEBAR_VIEW_KEY, 'error');
              jumpToNextError();
            }}
          >
            <StatusGlyph kind="error" size={14} />
            {d.errors} {d.errors === 1 ? 'error' : 'errors'}
          </Link>
        ) : null}
        {!d.finished && !d.needsYou && !d.errors ? <span className="px-2">Nothing new: every session is where you left it</span> : null}
      </span>
      {usage ? (
        <>
          <span aria-hidden className="text-faint">
            ·
          </span>
          <span>
            <b className="font-semibold text-fg">{formatCost(usage.total_usd, { estimated: hasEstimatedCost(usage.estimated_usd) })}</b> spent today
          </span>
        </>
      ) : null}
      <span className="flex-1" />
      <IconButton label="Dismiss" size={24} onClick={dismissAway}>
        <X size={14} strokeWidth={1.75} />
      </IconButton>
    </div>
  );
}
