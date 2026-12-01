import { useLayoutEffect, useState, type RefObject } from 'react';

/**
 * Whether an element is narrower than `px` (ResizeObserver → state, DESIGN.md §10: data
 * attributes from measurements instead of container queries). False until measured.
 */
export function useNarrow(ref: RefObject<HTMLElement | null>, px: number): boolean {
  const [narrow, setNarrow] = useState(false);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const check = (w: number) => setNarrow(w > 0 && w < px);
    check(el.getBoundingClientRect().width);
    const ro = new ResizeObserver(([entry]) => entry && check(entry.contentRect.width));
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref, px]);
  return narrow;
}
