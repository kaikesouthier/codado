/**
 * Header compression (DESIGN.md §3.4). The header measures itself (ResizeObserver) and hides items
 * in this order until the title block gets its natural width (floor 240 px):
 *   1 message count · 2 "/ 1.05M" · 3 permission-mode label · 4 provider prefix, elapsed, split button
 * When even step 4 does not give the title its natural width, the title truncates (ellipsis and
 * tooltip) at step 4. Only when step 4 cannot give the title block its 240 px floor (narrow
 * windows) does it go further:
 *   5 the pill chevrons, and the context pill reads "39%" instead of "412k" (reference narrow header)
 *   6 the needs-you pill drops "needs you", the context pill is the ring alone, the model pill is the
 *     provider tile + effort (the minimum window, 900 px)
 * Items carry `data-hide="<level>"` (hidden from that step on) and/or `data-show-at="<level>"`
 * (shown only from that step on) + `data-hid="<id>"` (+ optional `data-gap` px removed with them);
 * ui.css hides them from `data-hdr` on the header.
 *
 * Measurement errors (fonts loading, items never shown yet) can make two steps each say the other
 * fits. `settleStep` guarantees the loop ends: within one width/content epoch the header never steps
 * back to a step it already visited except to the most compressed one, so it settles in a few renders.
 */
import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';

export interface HideItem {
  id: string;
  /** Hidden from this step on (`data-hide`); `Infinity` when only `showAt` applies. */
  level: number;
  /** Shown only from this step on (`data-show-at`); 0 (default) = shown from the start. */
  showAt?: number;
  /** Own width (nested items excluded) including the gap removed with it. */
  width: number;
  /** Where the item lives: the title rows or the right cluster. */
  zone: 'row1' | 'row2' | 'right';
}

export interface HeaderMetrics {
  /** Header inner width available to title block + right cluster (padding/caption/gaps removed). */
  available: number;
  /** Natural widths with every hideable item at the CURRENT step removed or present as measured. */
  row1: number;
  row2: number;
  right: number;
  /** Items and whether each is currently shown. */
  items: Array<HideItem & { shown: boolean }>;
}

export const TITLE_FLOOR = 240;

export type Step = 1 | 2 | 3 | 4 | 5 | 6;
export const MAX_STEP = 6;
/** The spec's steps; later ones only when step 4 cannot give the title block its floor. */
export const SPEC_STEPS = 4;

/** Whether an item is visible at step `s`. */
export function visibleAt(it: Pick<HideItem, 'level' | 'showAt'>, s: number): boolean {
  return s >= (it.showAt ?? 0) && s < it.level;
}

/** Row and cluster widths at step `s`, from the measurement at the current step. Pure. */
export function widthsAt(m: HeaderMetrics, s: number): { row1: number; row2: number; right: number } {
  let row1 = m.row1;
  let row2 = m.row2;
  let right = m.right;
  for (const it of m.items) {
    const vis = visibleAt(it, s);
    const delta = vis === it.shown ? 0 : vis ? it.width : -it.width;
    if (it.zone === 'row1') row1 += delta;
    else if (it.zone === 'row2') row2 += delta;
    else right += delta;
  }
  return { row1, row2, right };
}

/**
 * Pure: the smallest of steps 0–4 at which the title block gets its natural width; else the
 * smallest step from 4 on at which it gets its 240 px floor (the title truncates); else the last.
 */
export function chooseStep(m: HeaderMetrics): 0 | Step {
  for (let s = 0; s <= SPEC_STEPS; s++) {
    const w = widthsAt(m, s);
    if (Math.max(TITLE_FLOOR, w.row1, w.row2) + w.right <= m.available + 0.5) return s as 0 | Step;
  }
  for (let s = SPEC_STEPS; s <= MAX_STEP; s++) {
    if (TITLE_FLOOR + widthsAt(m, s).right <= m.available + 0.5) return s as Step;
  }
  return MAX_STEP;
}

/**
 * Pure: the step to apply given the steps already visited in this epoch. A step visited before
 * becomes the most compressed step visited, so the header can oscillate at most once more and then
 * stays (re-renders are bounded by the number of steps). Records the result in `visited`.
 */
export function settleStep(visited: Set<number>, current: number, next: number): number {
  const out = next === current || !visited.has(next) ? next : Math.max(next, ...visited);
  visited.add(out);
  return out;
}

function px(v: string | null | undefined): number {
  const n = parseFloat(v ?? '');
  return Number.isFinite(n) ? n : 0;
}

/**
 * Natural width of a flex row: children's widths + gaps, corrected for truncating descendants
 * (`data-trunc`): a truncating element counts at its natural width, or with `data-trunc="<cap>"` at
 * `min(natural, cap)` (a path may truncate from the left down to `cap` px before any item is hidden,
 * so it never drives the step, DESIGN.md §3.4).
 */
export function naturalRowWidth(row: HTMLElement): number {
  const cs = getComputedStyle(row);
  const gap = px(cs.columnGap);
  let w = 0;
  let n = 0;
  for (const child of Array.from(row.children) as HTMLElement[]) {
    const r = child.getBoundingClientRect();
    if (!r.width && getComputedStyle(child).display === 'none') continue;
    w += r.width;
    n++;
  }
  w += Math.max(0, n - 1) * gap;
  for (const t of Array.from(row.querySelectorAll<HTMLElement>('[data-trunc]'))) {
    const cap = px(t.dataset.trunc);
    if (cap) {
      w += Math.min(t.scrollWidth, cap) - t.clientWidth;
      continue;
    }
    const extra = t.scrollWidth - t.clientWidth;
    if (extra > 0) w += extra;
  }
  return w;
}

function levelOf(v: string | undefined): number | null {
  if (v == null || v === '') return null;
  const n = Number(v);
  return n >= 1 && n <= MAX_STEP ? n : null;
}

/** Measure + choose. Returns the step; re-runs on resize and when `contentKey` changes. */
export function useHeaderCompression(ref: RefObject<HTMLElement | null>, contentKeyIn: string): number {
  const [step, setStep] = useState(0);
  // Web fonts finishing their load change every width: measure again (the header box itself does
  // not resize, so the ResizeObserver would not notice).
  const [fontGen, setFontGen] = useState(0);
  useEffect(() => {
    const fonts = typeof document !== 'undefined' ? document.fonts : undefined;
    if (!fonts?.addEventListener) return;
    const bump = () => setFontGen((g) => g + 1);
    fonts.addEventListener('loadingdone', bump);
    return () => fonts.removeEventListener('loadingdone', bump);
  }, []);
  const contentKey = `${contentKeyIn}|${fontGen}`;
  const cache = useRef(new Map<string, number>());
  const stepRef = useRef(step);
  stepRef.current = step;
  const epochRef = useRef('');
  const visitedRef = useRef(new Set<number>());
  const contentRef = useRef(contentKey);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    // New content (another session, a model name or pill that appeared, a renamed title): the
    // widths cached for items hidden at the current step are stale, so measure again from step 0
    // (synchronously, before paint: no flash).
    if (contentRef.current !== contentKey) {
      contentRef.current = contentKey;
      if (stepRef.current !== 0) {
        epochRef.current = '';
        setStep(0);
        return;
      }
    }
    const measure = () => {
      const row1 = el.querySelector<HTMLElement>('[data-hdr-row1]');
      const row2 = el.querySelector<HTMLElement>('[data-hdr-row2]');
      const right = el.querySelector<HTMLElement>('[data-hdr-right]');
      if (!row1 || !right) {
        // Home: nothing compresses; never keep a session's step (it would hide pill text).
        if (stepRef.current !== 0) setStep(0);
        return;
      }
      const epoch = `${el.clientWidth}|${contentKey}`;
      if (epoch !== epochRef.current) {
        epochRef.current = epoch;
        visitedRef.current = new Set();
      }
      const nodes = Array.from(el.querySelectorAll<HTMLElement>('[data-hid]'));
      const shownOf = new Map<HTMLElement, boolean>();
      for (const node of nodes) shownOf.set(node, getComputedStyle(node).display !== 'none');
      const items: HeaderMetrics['items'] = [];
      for (const node of nodes) {
        const id = node.dataset.hid!;
        const hide = levelOf(node.dataset.hide);
        const showAt = levelOf(node.dataset.showAt);
        if (hide == null && showAt == null) continue;
        const shown = shownOf.get(node)!;
        if (shown) {
          // Own width: shown nested items are counted on their own.
          let own = node.getBoundingClientRect().width + px(node.dataset.gap);
          for (const inner of Array.from(node.querySelectorAll<HTMLElement>('[data-hid]'))) {
            if (shownOf.get(inner)) own -= inner.getBoundingClientRect().width + px(inner.dataset.gap);
          }
          cache.current.set(id, Math.max(0, own));
        }
        const width = cache.current.get(id);
        if (width == null) continue;
        const zone = row2?.contains(node) ? 'row2' : row1.contains(node) ? 'row1' : 'right';
        items.push({ id, level: hide ?? Number.POSITIVE_INFINITY, showAt: showAt ?? 0, width, zone, shown });
      }
      const cs = getComputedStyle(el);
      const winctl = el.querySelector<HTMLElement>('[data-winctl]');
      const gap = px(cs.columnGap);
      const available = el.clientWidth - px(cs.paddingLeft) - px(cs.paddingRight) - (winctl ? winctl.getBoundingClientRect().width + gap : 0) - gap;
      const chosen = chooseStep({
        available,
        row1: naturalRowWidth(row1),
        row2: row2 ? naturalRowWidth(row2) : 0,
        // The cluster carries `-mx-1 p-1` (room for focus rings): its layout width is the
        // scroll width minus that padding, i.e. plus the (negative) margins.
        right: right.scrollWidth + px(getComputedStyle(right).marginLeft) + px(getComputedStyle(right).marginRight),
        items,
      });
      const next = settleStep(visitedRef.current, stepRef.current, chosen);
      if (next !== stepRef.current) setStep(next);
    };
    measure();
    const ro = new ResizeObserver(() => measure());
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref, contentKey, step]);

  return step;
}
