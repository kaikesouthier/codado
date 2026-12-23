import { defaultRangeExtractor, useVirtualizer, type Range } from '@tanstack/react-virtual';
import { Loader2 } from 'lucide-react';
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { clearRevealRequest, getMessage, useAllowRules, useRevealRequest, useServerEvents, useSession, useSessionHistory, useSplitSessionId } from '@/lib/api';
import type { MessageId, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { getActivePane } from '../app/route';
import { cx } from '../common';
import { TranscriptContext, type TranscriptContextValue } from './context';
import { FindInSession } from './FindInSession';
import { JumpToLatest } from './JumpToLatest';
import { TranscriptRow } from './MessageRow';
import { useTranscriptRows, type Row } from './rows';
import { anchorAt, initialOffsetFor, leftAtEnd, rememberView, returningView } from './scrollMemory';
import { thinkingKey } from './ThinkingBlock';
import { forgetReasoningStarts, recordReasoningStart } from './AssistantMessage';
import { recordFinish } from './TurnFooter';
import { messageText } from './UserMessage';

export interface TranscriptProps {
  sessionId: SessionId;
  /** Space below the last row so it clears the dock's fade (px). Default 40. */
  bottomInset?: number;
}

/** Unpin threshold (DESIGN.md §6.6: stick unless the user scrolled up more than 48 px). */
const PIN_DISTANCE = 48;
/** How far from the end the view must be before "jump to latest" is offered (the unpin band is
 * smaller: a nudge off the end is still at the end as far as a reader is concerned). */
const JUMP_DISTANCE = 96;
/** A scroll counts as the user's when it follows an input event within this window. */
const INTENT_MS = 500;

// ---------------------------------------------------------------------------------------------
// row height estimates (frontend-perf §7.4): cheap, cached per row object

const estimates = new WeakMap<Row, number>();

function estimateRow(sid: SessionId, r: Row): number {
  const hit = estimates.get(r);
  if (hit) return hit;
  const gap = r.gap === 'turn' ? 32 : r.gap === 'block' ? 16 : r.gap === 'tight' ? 12 : 0;
  let h = 40;
  switch (r.kind) {
    case 'user': {
      const m = getMessage(sid, r.mid);
      let len = 0;
      let att = false;
      for (const p of m?.parts ?? []) {
        if (p.type === 'text') len += p.text.length;
        else if (p.type === 'attachment') att = true;
      }
      h = 44 + Math.ceil(len / 80) * 22 + (att ? 123 : 0);
      break;
    }
    case 'prose': {
      const p = getMessage(sid, r.mid)?.parts[r.index];
      const t = p?.type === 'text' ? p.text : '';
      const fences = t.match(/```/g)?.length ?? 0;
      const lines = t.split('\n').length;
      h = Math.ceil(t.length / 88) * 26 + lines * 4 + (fences / 2) * 70;
      break;
    }
    case 'thinking':
      h = r.live ? 130 : 28;
      break;
    case 'tool':
      h = 38;
      break;
    case 'group':
      h = 30;
      break;
    case 'summary':
      h = 34;
      break;
    case 'end':
      h = 46;
      break;
    case 'discarded':
    case 'removed':
      h = 28;
      break;
    case 'footer':
      h = 28;
      break;
    case 'status':
      h = 0;
      break;
    case 'image':
      h = 240;
      break;
  }
  const v = Math.max(1, Math.round(h + gap));
  estimates.set(r, v);
  return v;
}

// ---------------------------------------------------------------------------------------------
// stick-to-bottom (frontend-perf §3.3, §7.4): follow while pinned, unpin only on user intent

export function useFollowBottom(ref: RefObject<HTMLDivElement | null>, initiallyStuck: boolean) {
  const stuck = useRef(initiallyStuck);
  const intentAt = useRef(0);
  const held = useRef(false);
  /** scrollTop at the previous scroll event: which way the view moved. */
  const lastTop = useRef<number | null>(null);
  const [atBottom, setAtBottom] = useState(initiallyStuck);
  // More than a screen from the end: reason enough to offer the way back, whatever the session does.
  const [far, setFar] = useState(false);
  // Actually away from the end by enough to offer the way back. `atBottom` is the follow intent
  // (unpinned at the first upward intent, however close), so it cannot answer this: a view nudged
  // 20 px off the end while a turn streams is "unpinned" but has nothing to jump to.
  const [detached, setDetached] = useState(false);
  const checkFar = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
    setFar(dist > el.clientHeight);
    setDetached(dist > JUMP_DISTANCE);
  }, [ref]);
  const set = useCallback((v: boolean) => {
    if (stuck.current !== v) {
      stuck.current = v;
      setAtBottom(v);
    }
  }, []);
  const stick = useCallback(() => {
    const el = ref.current;
    if (el && stuck.current) el.scrollTop = el.scrollHeight;
  }, [ref]);
  useEffect(() => {
    const up = () => {
      held.current = false;
    };
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', up);
    return () => {
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', up);
    };
  }, []);
  const handlers = useMemo(() => {
    const intent = () => {
      intentAt.current = performance.now();
    };
    const byUser = () => held.current || performance.now() - intentAt.current < INTENT_MS;
    return {
      onScroll: () => {
        const el = ref.current;
        if (!el) return;
        const top = el.scrollTop;
        const movedUp = lastTop.current !== null && top < lastTop.current - 0.5;
        lastTop.current = top;
        const dist = el.scrollHeight - top - el.clientHeight;
        setFar(dist > el.clientHeight);
        setDetached(dist > JUMP_DISTANCE);
        // Content that shrinks (an approved card folding into its line) clamps the view upwards, right
        // after the click that caused it: still at the end, so not the user scrolling away.
        if (movedUp && dist <= 1) return;
        // Scrolling up is always leaving the end, however close to it: a trackpad, a smooth wheel
        // tick, ArrowUp or a scrollbar drag starts inside PIN_DISTANCE, and re-pinning there made
        // the next streamed token pull the view straight back down. Only a way down re-pins.
        if (movedUp && byUser()) {
          set(false);
          return;
        }
        if (dist <= PIN_DISTANCE) {
          if (byUser() || dist <= 2) set(true);
        } else if (byUser()) set(false);
      },
      onWheel: (e: React.WheelEvent) => {
        intent();
        // Only a scroller that can actually move up leaves the end: a short transcript (or one
        // already at the top) fires no scroll event after the wheel, so unpinning there would never
        // re-pin and the next streamed text would not be followed.
        const el = e.currentTarget as HTMLElement;
        if (e.deltaY < 0 && el.scrollTop > 0 && el.scrollHeight > el.clientHeight + 1) set(false);
      },
      onKeyDown: (e: React.KeyboardEvent) => {
        if (/^(PageUp|PageDown|ArrowUp|ArrowDown|Home|End| )$/.test(e.key)) intent();
      },
      onPointerDown: () => {
        held.current = true;
        intent();
      },
      onTouchMove: intent,
      // Keyboard or assistive-technology focus moving to a control inside a row: the browser's
      // scroll-into-view that follows is the user's scroll (Shift+Tab into rows above the fold must
      // not be snapped back to the bottom). Focus on the scroller itself (find) is excluded.
      onFocus: (e: React.FocusEvent) => {
        if (e.target !== e.currentTarget) intent();
      },
    };
  }, [ref, set]);
  return { stuck, atBottom, detached, far, checkFar, set, stick, handlers };
}

/** Whether a row renders (part of) message `mid` (reveal requests). */
function rowHasMessage(r: Row, mid: MessageId): boolean {
  switch (r.kind) {
    case 'group':
      return r.calls.some((c) => c.mid === mid);
    case 'footer':
    case 'removed':
      return r.mids.includes(mid);
    case 'summary':
    case 'status':
      return false;
    default:
      return r.mid === mid;
  }
}

// ---------------------------------------------------------------------------------------------
// selection pins (frontend-perf pitfall 4): rows holding the selection's ends stay mounted

function rowKeyOf(node: Node | null, root: HTMLElement | null): string | null {
  const el = node instanceof Element ? node : node?.parentElement;
  const row = el?.closest<HTMLElement>('[data-row-key]');
  return row && root?.contains(row) ? row.dataset.rowKey ?? null : null;
}

function useSelectionPins(ref: RefObject<HTMLDivElement | null>): readonly string[] {
  const [pins, setPins] = useState<readonly string[]>([]);
  useEffect(() => {
    const onChange = () => {
      const sel = document.getSelection();
      const root = ref.current;
      const next: string[] = [];
      if (sel && !sel.isCollapsed) {
        const a = rowKeyOf(sel.anchorNode, root);
        const f = rowKeyOf(sel.focusNode, root);
        if (a) next.push(a);
        if (f && f !== a) next.push(f);
      }
      setPins((prev) => (prev.length === next.length && prev.every((k, i) => k === next[i]) ? prev : next));
    };
    document.addEventListener('selectionchange', onChange);
    return () => document.removeEventListener('selectionchange', onChange);
  }, [ref]);
  return pins;
}

// ---------------------------------------------------------------------------------------------

/**
 * Virtualized transcript (DESIGN.md §6.6, frontend-perf §7.4): one virtual row per part group
 * (./rows), TanStack Virtual with stable keys and dynamic measurement, custom stick-to-bottom that
 * unpins only on user intent, "Jump to latest" in a fade, rows holding a selection stay mounted,
 * the scroll anchor per session restored on return, find in session (Ctrl F), End / Ctrl End,
 * Ctrl T / Ctrl Shift T for thinking blocks. Lane "transcript".
 */
export function Transcript({ sessionId, bottomInset = 40 }: TranscriptProps) {
  return <TranscriptView key={sessionId} sessionId={sessionId} bottomInset={bottomInset} />;
}

function TranscriptView({ sessionId, bottomInset }: { sessionId: SessionId; bottomInset: number }) {
  const rows = useTranscriptRows(sessionId);
  const history = useSessionHistory(sessionId);
  const session = useSession(sessionId);
  const allowRules = useAllowRules(sessionId);
  const splitId = useSplitSessionId();
  const rootRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const sizerRef = useRef<HTMLDivElement>(null);
  const [saved] = useState(() => returningView(sessionId, Date.now()));
  const follow = useFollowBottom(scrollRef, saved?.stuck ?? true);
  const { stick, checkFar, set: setStuck, stuck } = follow;
  const pins = useSelectionPins(scrollRef);
  const [findOpen, setFindOpen] = useState(false);
  const live = session?.status === 'running' || session?.status === 'awaiting_permission';

  // Messages that finish while we watch get an exact duration in their turn footer; reasoning that
  // starts while we watch times "Thinking Ns" from its first delta.
  useServerEvents((ev) => {
    if (ev.type === 'message_finished' && ev.session_id === sessionId) {
      recordFinish(ev.message_id);
      forgetReasoningStarts(ev.message_id);
    } else if (ev.type === 'part_started' && ev.session_id === sessionId && ev.part.type === 'reasoning') recordReasoningStart(ev.message_id, ev.index);
    else if (ev.type === 'message_started' && ev.session_id === sessionId) forgetReasoningStarts(ev.message.id);
  });

  const keyIndex = useMemo(() => {
    const m = new Map<string, number>();
    rows.forEach((r, i) => m.set(r.key, i));
    return m;
  }, [rows]);

  const getItemKey = useCallback((i: number) => rows[i]?.key ?? i, [rows]);
  const estimateSize = useCallback((i: number) => (rows[i] ? estimateRow(sessionId, rows[i]) : 40), [rows, sessionId]);
  const pinIdx = useMemo(() => pins.map((k) => keyIndex.get(k)).filter((i): i is number => i !== undefined), [pins, keyIndex]);
  const rangeExtractor = useCallback(
    (r: Range) => {
      const base = defaultRangeExtractor(r);
      const extra = pinIdx.filter((i) => !base.includes(i));
      return extra.length ? [...base, ...extra].sort((a, b) => a - b) : base;
    },
    [pinIdx],
  );

  const v = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    getItemKey,
    estimateSize,
    rangeExtractor,
    overscan: 6,
    paddingEnd: bottomInset,
    initialOffset: () => initialOffsetFor(saved),
    initialMeasurementsCache: saved?.snapshot,
  });
  const vRef = useRef(v);
  vRef.current = v;

  // Remember where we were (anchor row + offset) when the session is switched away. A layout effect:
  // by the time a passive effect's cleanup runs, React has cleared the scroller's ref, and the position
  // would read as 0, the first message.
  const rowsRef = useRef(rows);
  rowsRef.current = rows;
  useLayoutEffect(
    () => () => {
      const el = scrollRef.current;
      if (!el) return;
      const virt = vRef.current;
      const top = el.scrollTop;
      rememberView(sessionId, {
        stuck: leftAtEnd(stuck.current, el.scrollHeight - top - el.clientHeight, el.clientHeight),
        ...anchorAt(virt.getVirtualItems(), top),
        snapshot: virt.takeSnapshot(),
        leftAt: Date.now(),
        rowCount: rowsRef.current.length,
      });
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [sessionId],
  );

  // Back to where we were, once the messages are here: a session whose history was released has no
  // rows yet when the view mounts, so the initial offset had nothing to scroll. An anchor that is gone
  // (its turn was removed) leaves the end.
  const restoring = useRef(saved && !saved.stuck ? saved : null);
  // Until then the list is empty, so it looks like being at the end: that must not pin it.
  const followHandlers = follow.handlers;
  const scrollHandlers = useMemo(
    () => ({
      ...followHandlers,
      onScroll: () => {
        if (!restoring.current) followHandlers.onScroll();
      },
    }),
    [followHandlers],
  );
  useLayoutEffect(() => {
    const want = restoring.current;
    if (!want || !rows.length) return;
    restoring.current = null;
    const index = rows.findIndex((r) => r.key === want.anchorKey);
    if (index < 0) {
      setStuck(true);
      stick();
      return;
    }
    const apply = () => {
      const at = vRef.current.getOffsetForIndex(index, 'start');
      if (at) vRef.current.scrollToOffset(Math.max(0, at[0] + want.anchorDelta));
    };
    apply();
    // The rows around it are measured over the next frames.
    requestAnimationFrame(() => {
      apply();
      requestAnimationFrame(apply);
    });
  }, [rows, setStuck, stick]);

  // Growth that is not a streaming leaf (cards expanding, Shiki swapping in, images): follow it.
  // The viewport too: it shrinks when the dock grows (attachment chips, warnings, the queued tab,
  // a window resize), and a pinned transcript must stay pinned (stick() is a no-op when unpinned).
  useEffect(() => {
    const sizer = sizerRef.current;
    const scroller = scrollRef.current;
    if (!sizer || !scroller || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      stick();
      checkFar();
    });
    ro.observe(sizer);
    ro.observe(scroller);
    return () => ro.disconnect();
  }, [stick, checkFar]);
  useLayoutEffect(() => {
    stick();
    // The virtualizer learns the offset from scroll events. When everything fits (a short
    // session), its initial "scroll to the end" write moves nothing, no event fires, and it would
    // keep rendering as if scrolled far down: hand it the real offset.
    const el = scrollRef.current;
    const off = vRef.current.scrollOffset;
    if (el && off != null && Math.abs(off - el.scrollTop) > 1 && el.scrollHeight <= el.clientHeight + 1) {
      queueMicrotask(() => el.dispatchEvent(new Event('scroll')));
    }
  });

  // "N new" rows since the user scrolled away, also those that came while they were in another session.
  const unpinnedAt = useRef<number | null>(saved && !saved.stuck ? saved.rowCount : null);
  if (follow.atBottom) unpinnedAt.current = null;
  else if (unpinnedAt.current === null && rows.length) unpinnedAt.current = rows.length;
  let newCount = 0;
  if (unpinnedAt.current !== null) {
    for (let i = unpinnedAt.current; i < rows.length; i++) {
      const k = rows[i]!.kind;
      if (k !== 'status' && k !== 'footer' && k !== 'end') newCount++;
    }
  }

  const jump = useCallback(() => {
    setStuck(true);
    const n = rowsRef.current.length;
    if (n) vRef.current.scrollToIndex(n - 1, { align: 'end' });
    requestAnimationFrame(() => {
      stick();
      requestAnimationFrame(stick);
    });
  }, [setStuck, stick]);

  /** Scroll a row into view (find); unpins so the stream does not pull us away. */
  const reveal = useCallback(
    (key: string) => {
      const i = keyIndex.get(key);
      if (i === undefined) return;
      setStuck(false);
      vRef.current.scrollToIndex(i, { align: 'center' });
    },
    [keyIndex, setStuck],
  );

  // A palette content-search hit (or a notification) asked for a message: scroll its first row into
  // view once it is loaded, flash it once, and mark the request handled.
  const revealReq = useRevealRequest(sessionId);
  const [flashKey, setFlashKey] = useState<string | null>(null);
  useEffect(() => {
    if (!revealReq) return;
    // The text a search matched lives in the prose (or the user's bubble): prefer that row.
    const textRow = rows.findIndex((r) => (r.kind === 'prose' || r.kind === 'user') && r.mid === revealReq.messageId);
    const i = textRow >= 0 ? textRow : rows.findIndex((r) => rowHasMessage(r, revealReq.messageId));
    if (i < 0) return; // not loaded yet: rows change when it is
    const key = rows[i]!.key;
    reveal(key);
    // The virtualizer settles over a couple of frames once the row is measured.
    requestAnimationFrame(() => requestAnimationFrame(() => reveal(key)));
    setFlashKey(key);
    clearRevealRequest(sessionId, revealReq.seq);
  }, [revealReq, rows, reveal, sessionId]);
  // The flash ends on its own timer: clearing the request (or new rows while streaming) re-runs the
  // effect above, so its cleanup must not be what cancels the flash.
  useEffect(() => {
    if (!flashKey) return;
    const t = setTimeout(() => setFlashKey((k) => (k === flashKey ? null : k)), 1600);
    return () => clearTimeout(t);
  }, [flashKey]);

  // Session-scope keys: End / Ctrl End, Ctrl F, Ctrl T / Ctrl Shift T (DESIGN.md §7).
  const isMine = useCallback(() => {
    if (!splitId) return true;
    const pane = rootRef.current?.closest<HTMLElement>('[data-pane]')?.dataset.pane;
    return !pane || pane === getActivePane();
  }, [splitId]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.altKey) return;
      if (!isMine() || document.querySelector('[role="dialog"]')) return;
      const t = e.target instanceof Element ? e.target : null;
      const editing = !!t?.matches('input, textarea, select, [contenteditable=""], [contenteditable="true"]');
      const mod = e.ctrlKey || e.metaKey;
      const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
      // Bare End only from the transcript itself (lists use Home/End for roving focus).
      const fromHere = !t || t === document.body || !!rootRef.current?.contains(t);
      if (key === 'End' && !e.shiftKey && (mod || (!editing && fromHere))) {
        e.preventDefault();
        jump();
      } else if (mod && key === 'f' && !e.shiftKey) {
        e.preventDefault();
        setFindOpen(true);
        requestAnimationFrame(() => rootRef.current?.querySelector<HTMLInputElement>('input[data-find]')?.select());
      } else if (mod && key === 't') {
        e.preventDefault();
        toggleThinking(rowsRef.current, e.shiftKey);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [isMine, jump]);

  // A selection whose ends are pinned but whose middle rows are virtualized away would copy with a
  // hole: serialize those rows from the store instead (frontend-perf pitfall 4).
  const onCopy = (e: React.ClipboardEvent) => {
    const sel = document.getSelection();
    const root = scrollRef.current;
    if (!sel || sel.isCollapsed || !root) return;
    const a = keyIndex.get(rowKeyOf(sel.anchorNode, root) ?? '');
    const f = keyIndex.get(rowKeyOf(sel.focusNode, root) ?? '');
    if (a === undefined || f === undefined || a === f) return;
    const [i, j] = a < f ? [a, f] : [f, a];
    const mounted = new Set(v.getVirtualItems().map((it) => it.index));
    let hole = false;
    for (let k = i + 1; k < j && !hole; k++) hole = !mounted.has(k);
    if (!hole) return;
    e.preventDefault();
    e.clipboardData.setData('text/plain', serializeRows(sessionId, rows.slice(i, j + 1)));
  };

  const ctx = useMemo<TranscriptContextValue>(
    () => ({ sessionId, cwd: session?.cwd, allowRules, stick }),
    [sessionId, session?.cwd, allowRules, stick],
  );

  const items = v.getVirtualItems();
  const empty = rows.length === 0;
  return (
    <TranscriptContext.Provider value={ctx}>
      <div ref={rootRef} className="tx-root">
        <div
          ref={scrollRef}
          tabIndex={-1}
          role="log"
          aria-live="off"
          aria-label="Transcript"
          className="tx-scroller"
          onCopy={onCopy}
          {...scrollHandlers}
        >
          <div ref={sizerRef} className="tx-sizer" style={{ height: v.getTotalSize() }}>
            {items.map((it) => {
              const row = rows[it.index]!;
              return (
                <div
                  key={it.key}
                  data-index={it.index}
                  data-row-key={row.key}
                  data-kind={row.kind}
                  ref={v.measureElement}
                  className={cx('tx-vrow', flashKey === row.key && 'is-revealed')}
                  style={{ transform: `translateY(${it.start}px)` }}
                >
                  <TranscriptRow row={row} sessionId={sessionId} />
                </div>
              );
            })}
          </div>
          {empty ? <EmptyState history={history} /> : null}
        </div>
        <JumpToLatest visible={follow.detached && !empty && (live || newCount > 0 || follow.far)} live={live} newCount={newCount} onJump={jump} />
        {findOpen ? <FindInSession sessionId={sessionId} rows={rows} scrollRef={scrollRef} onReveal={reveal} onClose={() => setFindOpen(false)} /> : null}
      </div>
    </TranscriptContext.Provider>
  );
}

/** Plain text of whole rows (multi-row copy): user and assistant text, tool headers. */
export function serializeRows(sid: SessionId, rows: readonly Row[]): string {
  const out: string[] = [];
  for (const r of rows) {
    if (r.kind === 'user') {
      const m = getMessage(sid, r.mid);
      if (m) out.push(messageText(m));
    } else if (r.kind === 'prose') {
      const p = getMessage(sid, r.mid)?.parts[r.index];
      if (p?.type === 'text') out.push(p.text);
    } else if (r.kind === 'tool') {
      const p = getMessage(sid, r.mid)?.parts[r.index];
      if (p?.type === 'tool_call') out.push(`[${p.name}] ${p.title ?? ''}`.trim());
    }
  }
  return out.filter(Boolean).join('\n\n');
}

/** Ctrl T: the latest thinking block; Ctrl Shift T: all of them (one direction for all). */
function toggleThinking(rows: readonly Row[], all: boolean): void {
  const thinking = rows.filter((r): r is Extract<Row, { kind: 'thinking' }> => r.kind === 'thinking' && !r.live);
  if (!thinking.length) return;
  const keys = thinking.map((r) => thinkingKey(r.mid, r.index));
  if (!all) {
    const k = keys[keys.length - 1]!;
    setUiValue(k, !getUiValue(k, false));
    return;
  }
  const open = !keys.every((k) => getUiValue(k, false));
  for (const k of keys) setUiValue(k, open);
}

const EmptyState = memo(function EmptyState({ history }: { history: string }) {
  if (history === 'error') {
    return (
      <div className="tx-empty col" role="status">
        Couldn't load this conversation. It will retry when the daemon is reachable.
      </div>
    );
  }
  if (history === 'loading' || history === 'none') {
    return (
      <div className={cx('tx-empty col')} role="status" aria-label="Loading conversation">
        <Loader2 size={16} strokeWidth={1.75} className="animate-spin" aria-hidden />
        Loading conversation…
      </div>
    );
  }
  return null;
});
