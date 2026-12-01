/**
 * The session list's sort choice (kept across restarts) and the hold that stops rows moving while you
 * point at them (docs/SIDEBAR_SCROLL_PLAN.md). Lane "ui".
 */
import { useEffect, useMemo, useRef, useState, type PointerEvent } from 'react';
import type { SessionGroupModel } from '@/lib/api';
import { DEFAULT_SESSION_SORT, holdGroupOrder, SESSION_SORTS, snapshotOrder, type HeldOrder, type SessionSort } from '@/lib/sessionOrder';
import { useUiValue } from '@/lib/uiState';
import { SIDEBAR_SORT_KEY } from '../app/route';

const STORE_KEY = 'codado.sidebarSort';

function storedSort(): SessionSort {
  try {
    const v = localStorage.getItem(STORE_KEY);
    return SESSION_SORTS.some((s) => s.value === v) ? (v as SessionSort) : DEFAULT_SESSION_SORT;
  } catch {
    return DEFAULT_SESSION_SORT;
  }
}

export function useSidebarSort(): [SessionSort, (sort: SessionSort) => void] {
  const [sort, setSort] = useUiValue<SessionSort>(SIDEBAR_SORT_KEY, storedSort());
  return [
    sort,
    (next) => {
      setSort(next);
      try {
        localStorage.setItem(STORE_KEY, next);
      } catch {
        /* a convenience: without storage it is chosen again next time */
      }
    },
  ];
}

/** After the pointer leaves, the order catches up this soon. */
export const HOLD_RELEASE_MS = 700;
/** A pointer resting over the list is not about to click: the hold ends after this long without moving. */
export const HOLD_REST_MS = 5_000;

export interface HeldList {
  groups: SessionGroupModel[];
  handlers: {
    onPointerEnter(e: PointerEvent): void;
    onPointerMove(e: PointerEvent): void;
    onPointerLeave(e: PointerEvent): void;
  };
}

/** `live` with its order frozen while the pointer moves over the list, so a click lands on what you aimed at. */
export function useHeldOrder(live: SessionGroupModel[]): HeldList {
  const [holding, setHolding] = useState(false);
  const held = useRef<HeldOrder | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  if (!holding) held.current = null;
  else if (!held.current) held.current = snapshotOrder(live);
  const groups = useMemo(() => (holding && held.current ? holdGroupOrder(live, held.current) : live), [live, holding]);
  const handlers = useMemo(() => {
    const releaseIn = (ms: number) => {
      clearTimeout(timer.current);
      timer.current = setTimeout(() => setHolding(false), ms);
    };
    const active = () => {
      setHolding(true);
      releaseIn(HOLD_REST_MS);
    };
    return { onPointerEnter: active, onPointerMove: active, onPointerLeave: () => releaseIn(HOLD_RELEASE_MS) };
  }, []);
  return { groups, handlers };
}
