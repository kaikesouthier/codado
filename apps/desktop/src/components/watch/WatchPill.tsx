import { Eye } from 'lucide-react';
import { useWatch } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { StatusGlyph, Tooltip, cx } from '../common';
import { openWatchDialog, watchCounters, watchPill, watchSummary } from './watchModel';

/**
 * The watchguard's pill next to the state pill (header row 1): Watching (neutral), Nudged n/m
 * (accent), Done (ok), Needs you (warn: the session needs the user, or a limit stopped the watch).
 * Nothing when the session is not watched or the watch is off. Click opens the Watch dialog.
 */
export function WatchPill({ sessionId }: { sessionId: SessionId }) {
  const watch = useWatch(sessionId);
  const pill = watchPill(watch);
  if (!watch || !pill) return null;
  return (
    <Tooltip
      card
      content={
        <span className="flex max-w-80 flex-col gap-1 text-left">
          <span className="font-semibold">Watchguard</span>
          <span className="line-clamp-3 break-words">{watch.objective}</span>
          <span className="text-fg-3">{watchSummary(watch)}</span>
          <span className="tnum text-fg-3">{watchCounters(watch)}</span>
        </span>
      }
    >
      <button
        type="button"
        data-watch-pill={watch.state}
        aria-label={`Watchguard: ${pill.label}. Open watch settings`}
        onClick={() => openWatchDialog(sessionId)}
        className={cx(
          'no-drag tnum inline-flex h-5.5 shrink-0 cursor-pointer items-center gap-1.25 rounded-full pr-2 pl-1.5 text-xs font-semibold whitespace-nowrap hover:brightness-110',
          pill.tone === 'neutral' && 'bg-sunken-2 text-fg-2',
          pill.tone === 'accent' && 'bg-accent-soft text-accent-text',
          pill.tone === 'ok' && 'bg-ok-soft text-ok',
          pill.tone === 'warn' && 'bg-warn-soft text-warn',
        )}
      >
        {pill.tone === 'warn' ? <StatusGlyph kind="needs_you" size={14} /> : pill.tone === 'ok' ? <StatusGlyph kind="done" size={14} /> : <Eye size={13} strokeWidth={2} aria-hidden />}
        <span>{pill.label}</span>
      </button>
    </Tooltip>
  );
}
