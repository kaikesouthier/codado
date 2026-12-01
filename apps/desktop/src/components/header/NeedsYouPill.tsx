import { usePendingPermissions, useSession, useSessionCounts } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { StatusGlyph, Tooltip } from '../common';
import { jumpToNextNeedsYou } from '../app/GlobalShortcuts';
import { useBreakpoint } from '../app/layout';
import { TRAY_COLLAPSED_KEY, useMainView } from '../app/route';

/** Sessions other than `current` that wait for an approval. */
export function useOtherNeedsYou(current: SessionId | null): number {
  const counts = useSessionCounts();
  const session = useSession(current);
  const perms = usePendingPermissions(current ?? '');
  const currentNeeds = !!current && (perms.length > 0 || session?.status === 'awaiting_permission');
  return Math.max(0, counts.needsYou - (currentNeeds ? 1 : 0));
}

/**
 * Amber "N needs you" pill: only when OTHER sessions wait and no approval tray shows them (tray
 * collapsed, Home, Settings), and always below 1100 px (DESIGN.md §6.5: the rail has no line 2,
 * so the header carries the count); click = Ctrl J.
 */
/** Whether the pill shows (header compression includes it in its content key). */
export function useNeedsYouPillVisible(currentSessionId: SessionId | null): boolean {
  const n = useOtherNeedsYou(currentSessionId);
  const view = useMainView();
  const narrow = useBreakpoint() === 'narrow';
  const [trayCollapsed] = useUiValue(TRAY_COLLAPSED_KEY, false);
  // The tray shows other sessions' requests above the composer; at ≥ 1100 the pill would repeat it.
  const trayShows = view === 'session' && !!currentSessionId && !trayCollapsed;
  return n > 0 && !(trayShows && !narrow);
}

export function NeedsYouPill({ currentSessionId }: { currentSessionId: SessionId | null }) {
  const n = useOtherNeedsYou(currentSessionId);
  const visible = useNeedsYouPillVisible(currentSessionId);
  if (!visible) return null;
  return (
    <Tooltip content="Next session that needs you" shortcut="Ctrl J">
      <button
        type="button"
        aria-label={`${n} ${n === 1 ? 'session needs' : 'sessions need'} you (Ctrl J)`}
        onClick={() => jumpToNextNeedsYou()}
        className="tnum inline-flex h-7.5 shrink-0 items-center gap-1.75 rounded-md border border-warn-border bg-warn-soft px-2.5 text-sm font-semibold whitespace-nowrap text-warn transition-colors duration-(--dur-fast) hover:bg-hover"
      >
        <StatusGlyph kind="needs_you" size={14} />
        {/* Count and words share one flex item: the pill's gap separates only the glyph (as a
            separate item the count got the gap plus the space, "1  needs you"). */}
        <span>
          {n}
          {/* Header compression step 6 (the minimum window): glyph + count; the label keeps the words. */}
          <span data-hide="6" data-hid="needs-text">
            {'\u00a0'}needs you
          </span>
        </span>
      </button>
    </Tooltip>
  );
}
