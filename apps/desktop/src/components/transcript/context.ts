/**
 * Context shared by every row of one transcript: the session, its cwd (tool targets relative to
 * it), remembered allow rules (shell footer "Auto-allowed by rule …") and `stick()`, which the
 * growing leaf (streaming prose, live thinking, live terminal) calls in its layout effect so the
 * scroller follows the bottom in the SAME frame as the commit (frontend-perf §3.3, pitfall 1).
 * Lane "transcript".
 */
import { createContext, useContext, useLayoutEffect, useRef, useState, useEffect, type RefObject } from 'react';
import type { AllowRule, SessionId } from '@/lib/protocol/types';

export interface TranscriptContextValue {
  sessionId: SessionId | null;
  cwd: string | undefined;
  allowRules: readonly AllowRule[] | null;
  /** Scroll to the bottom if the transcript is pinned (no-op otherwise). */
  stick(): void;
}

const noop = () => {};

export const TranscriptContext = createContext<TranscriptContextValue>({ sessionId: null, cwd: undefined, allowRules: null, stick: noop });

export function useTranscript(): TranscriptContextValue {
  return useContext(TranscriptContext);
}

/** Call `stick()` after every commit of this component while `live` (same-frame follow). */
export function useStickOnCommit(live: boolean): void {
  const { stick } = useContext(TranscriptContext);
  useLayoutEffect(() => {
    if (live) stick();
  });
}

/**
 * Width of an element via one shared ResizeObserver (cards toggle Unified/Split at ≥ 720 px).
 * Returns 0 until measured.
 */
const widthListeners = new Map<Element, (w: number) => void>();
let sharedRo: ResizeObserver | null = null;

function ro(): ResizeObserver | null {
  if (sharedRo || typeof ResizeObserver === 'undefined') return sharedRo;
  sharedRo = new ResizeObserver((entries) => {
    for (const e of entries) widthListeners.get(e.target)?.(Math.round(e.contentRect.width));
  });
  return sharedRo;
}

export function useElementWidth(ref: RefObject<HTMLElement | null>): number {
  const [w, setW] = useState(0);
  const last = useRef(0);
  useEffect(() => {
    const el = ref.current;
    const obs = ro();
    if (!el || !obs) return;
    const set = (v: number) => {
      if (v !== last.current) {
        last.current = v;
        setW(v);
      }
    };
    widthListeners.set(el, set);
    obs.observe(el);
    set(Math.round(el.getBoundingClientRect().width));
    return () => {
      widthListeners.delete(el);
      obs.unobserve(el);
    };
  }, [ref]);
  return w;
}
