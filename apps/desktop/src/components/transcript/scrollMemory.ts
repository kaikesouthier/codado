/**
 * Where a transcript was when you left it, per session (docs/SIDEBAR_SCROLL_PLAN.md): the anchor row
 * and the offset into it, not an index, so messages that arrive meanwhile do not move it. Pure, apart
 * from the map. Lane "transcript".
 */
import type { VirtualItem } from '@tanstack/react-virtual';
import type { SessionId } from '@/lib/protocol/types';

export interface SavedView {
  stuck: boolean;
  anchorKey: string | null;
  anchorDelta: number;
  snapshot: VirtualItem[];
  /** When you left (ms). */
  leftAt: number;
  /** Rows there were then: what comes after them is new. */
  rowCount: number;
}

/** Away longer than this, you come back to the end: whatever you were reading has gone stale. */
export const RETURN_TO_END_AFTER_MS = 30 * 60_000;

const MAX_VIEWS = 64;
const views = new Map<SessionId, SavedView>();

export function rememberView(sid: SessionId, view: SavedView): void {
  views.delete(sid);
  views.set(sid, view);
  if (views.size > MAX_VIEWS) views.delete(views.keys().next().value as SessionId);
}

/** Forget every saved position (tests). */
export function forgetViews(): void {
  views.clear();
}

/** What to come back to: the saved view, or the end (`stuck`) once you were away too long. */
export function returningView(sid: SessionId, now: number): SavedView | undefined {
  const saved = views.get(sid);
  if (!saved || saved.stuck || now - saved.leftAt <= RETURN_TO_END_AFTER_MS) return saved;
  return { ...saved, stuck: true };
}

/** Where a saved view starts the scroller; the end unless it has an anchor it can still find. */
export function initialOffsetFor(saved: SavedView | undefined): number {
  if (!saved || saved.stuck || !saved.anchorKey) return Number.MAX_SAFE_INTEGER;
  const item = saved.snapshot.find((it) => it.key === saved.anchorKey);
  return item ? Math.max(0, item.start + saved.anchorDelta) : Number.MAX_SAFE_INTEGER;
}

interface Measured {
  key: string | number | bigint;
  start: number;
  end: number;
}

/** The first row that reaches below the top of the view, and how far into it the top is. */
export function anchorAt(items: readonly Measured[], top: number): { anchorKey: string | null; anchorDelta: number } {
  const anchor = items.find((it) => it.end > top) ?? items[0];
  return anchor ? { anchorKey: String(anchor.key), anchorDelta: top - anchor.start } : { anchorKey: null, anchorDelta: 0 };
}

/**
 * Whether leaving at this position counts as being at the end: within one screen of it you were
 * following the conversation, so you come back to the end rather than a little above it.
 */
export function leftAtEnd(stuck: boolean, distanceFromEnd: number, viewport: number): boolean {
  return stuck || distanceFromEnd <= viewport;
}
