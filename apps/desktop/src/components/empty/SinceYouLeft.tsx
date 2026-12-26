import { History, X } from 'lucide-react';
import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { fetchSessionOutcome, fetchSpentSince, useSessionList, type SessionOutcome, type SessionRowModel } from '@/lib/api';
import { formatClock, formatCost, hasEstimatedCost } from '@/lib/format';
import type { SessionId, UsageSummary } from '@/lib/protocol/types';
import { setUiValue } from '@/lib/uiState';
import { IconButton, StatusGlyph } from '../common';
import { jumpToNextError, jumpToNextNeedsYou, jumpToNextUnread } from '../app/GlobalShortcuts';
import { openSession, SIDEBAR_VIEW_KEY } from '../app/route';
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

/** Sessions the digest describes; the counts cover the rest. */
const MOST_ROWS = 4;

/** Pure: the sessions worth a line, those that need the person first, then the latest. */
export function awayRows<R extends { session: { status: string; updated_at: number }; glyph: string; unread: boolean }>(rows: readonly R[], since: number): R[] {
  const rank = (r: R) => (r.glyph === 'needs_you' ? 0 : r.glyph === 'error' ? 1 : 2);
  return rows
    .filter((r) => r.glyph === 'needs_you' || (r.session.updated_at >= since && (r.glyph === 'error' || (r.unread && r.session.status === 'idle'))))
    .sort((a, b) => rank(a) - rank(b) || b.session.updated_at - a.session.updated_at)
    .slice(0, MOST_ROWS);
}

/** What one session did: its last answer and the files it changed. */
function AwayRow({ row, since }: { row: SessionRowModel; since: number }) {
  const { id, title, updated_at } = row.session;
  const [outcome, setOutcome] = useState<{ sid: SessionId; value: SessionOutcome | null } | null>(null);
  useEffect(() => {
    let live = true;
    void fetchSessionOutcome(id, since).then((value) => live && setOutcome({ sid: id, value }));
    return () => {
      live = false;
    };
  }, [id, since, updated_at]);
  const o = outcome?.sid === id ? outcome.value : null;
  const what = row.glyph === 'needs_you' ? 'Waiting for your answer' : row.glyph === 'error' ? 'Stopped with an error' : o?.answer;
  return (
    <li>
      <button type="button" onClick={() => openSession(id)} className="flex w-full min-w-0 items-center gap-2 rounded-sm px-2 py-1 text-left transition-colors duration-(--dur-fast) hover:bg-hover">
        <StatusGlyph kind={row.glyph === 'unread' ? 'done' : row.glyph} size={14} />
        <span className="max-w-[40%] shrink-0 truncate font-medium text-fg">{title || 'Untitled session'}</span>
        <span className="min-w-0 flex-1 truncate">{what}</span>
        {o?.files ? <span className="shrink-0">{o.files === 1 ? '1 file changed' : `${o.files} files changed`}</span> : null}
      </button>
    </li>
  );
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
 * after ≥ 60 min without interaction, dismissible; each count jumps to those sessions. Below it, what
 * the latest of them did.
 */
export function SinceYouLeft({ since }: { since: number }) {
  const groups = useSessionList({});
  const [usage, setUsage] = useState<UsageSummary | null>(null);
  useEffect(() => {
    let live = true;
    void fetchSpentSince(since).then((u) => live && setUsage(u));
    return () => {
      live = false;
    };
  }, [since]);
  const rows = useMemo(() => groups.flatMap((g) => g.rows), [groups]);
  const d = awayDigest(rows, since);
  const shown = awayRows(rows, since);
  const sameDay = new Date(since).toDateString() === new Date().toDateString();
  return (
    <div className="ui-card tnum overflow-hidden rounded-lg border border-border-subtle bg-raised py-1.5 text-xs whitespace-nowrap text-fg-3 shadow-1">
      <div role="status" className="flex min-h-6 items-center gap-2.5 pr-1.5 pl-3">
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
              <b className="font-semibold text-fg">{formatCost(usage.total_usd, { estimated: hasEstimatedCost(usage.estimated_usd) })}</b> spent
            </span>
          </>
        ) : null}
        <span className="flex-1" />
        <IconButton label="Dismiss" size={24} onClick={dismissAway}>
          <X size={14} strokeWidth={1.75} />
        </IconButton>
      </div>
      {shown.length ? (
        <ul className="m-0 mt-1 list-none border-t border-border-subtle px-1.5 pt-1">
          {shown.map((row) => (
            <AwayRow key={row.session.id} row={row} since={since} />
          ))}
        </ul>
      ) : null}
    </div>
  );
}
