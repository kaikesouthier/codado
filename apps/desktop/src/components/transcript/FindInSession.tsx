import { ChevronDown, ChevronUp, Search, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type RefObject } from 'react';
import { getMessages } from '@/lib/api';
import type { Message, MessageId, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { IconButton } from '../common';
import { foldsKey, type Row } from './rows';
import { thinkingKey } from './ThinkingBlock';

export interface FindInSessionProps {
  sessionId: SessionId;
  rows: readonly Row[];
  scrollRef: RefObject<HTMLDivElement | null>;
  /** Scroll the row with this key into view. */
  onReveal(key: string): void;
  onClose(): void;
}

export interface FindHit {
  mid: MessageId;
  index: number;
  /** Occurrence of the query inside that part (0-based). */
  occurrence: number;
  /** Turn key (fold summaries expand to reveal hidden rows). */
  turn: string;
  /** UI-state keys to open so the match is visible (thinking, tool card, explored group). */
  open: string[];
}

const MAX_HITS = 2000;

function occurrences(hay: string, needle: string): number {
  if (!needle) return 0;
  let n = 0;
  for (let i = hay.indexOf(needle); i >= 0 && n < MAX_HITS; i = hay.indexOf(needle, i + needle.length)) n++;
  return n;
}

/** Search the loaded store data (not the DOM: rows outside the viewport are not mounted). Pure. */
export function findInMessages(messages: readonly Message[], query: string): FindHit[] {
  const q = query.trim().toLowerCase();
  const hits: FindHit[] = [];
  if (q.length < 1) return hits;
  let turn = '';
  for (const m of messages) {
    if (m.role === 'user' || !turn) turn = m.role === 'user' ? m.id : `t0:${m.id}`;
    for (let i = 0; i < m.parts.length && hits.length < MAX_HITS; i++) {
      const p = m.parts[i]!;
      let hay = '';
      const open: string[] = [];
      if (p.type === 'text') hay = p.text;
      else if (p.type === 'reasoning') {
        hay = p.text;
        open.push(thinkingKey(m.id, i));
      } else if (p.type === 'tool_call') {
        hay = `${p.title ?? ''}\n${p.output?.content ?? ''}`;
        open.push(`tool:${m.id}:${i}:open`);
      } else continue;
      const n = occurrences(hay.toLowerCase(), q);
      for (let k = 0; k < n && hits.length < MAX_HITS; k++) hits.push({ mid: m.id, index: i, occurrence: k, turn, open });
    }
  }
  return hits;
}

/** The row showing a part, or null when it is folded into a turn summary. */
export function rowKeyFor(rows: readonly Row[], mid: MessageId, index: number): { key: string; group: string | null } | null {
  for (const r of rows) {
    switch (r.kind) {
      case 'user':
        if (r.mid === mid) return { key: r.key, group: null };
        break;
      case 'prose':
      case 'thinking':
      case 'tool':
      case 'image':
        if (r.mid === mid && r.index === index) return { key: r.key, group: null };
        break;
      case 'group': {
        const c = r.calls.find((x) => x.mid === mid && x.index === index);
        if (c) return { key: r.key, group: `tool:group:${r.calls[0]!.mid}:${r.calls[0]!.index}` };
        break;
      }
      default:
        break;
    }
  }
  return null;
}

const HIGHLIGHT = 'tx-find';
const HIGHLIGHT_CURRENT = 'tx-find-current';

interface HighlightRegistry {
  set(name: string, h: unknown): void;
  delete(name: string): void;
}

function registry(): { reg: HighlightRegistry; Highlight: new (...r: Range[]) => unknown } | null {
  const c = (globalThis as { CSS?: { highlights?: HighlightRegistry } }).CSS;
  const H = (globalThis as { Highlight?: new (...r: Range[]) => unknown }).Highlight;
  return c?.highlights && H ? { reg: c.highlights, Highlight: H } : null;
}

/** Mark matches in the mounted rows with the CSS Custom Highlight API (no DOM rewriting). */
function paint(root: HTMLElement | null, query: string, current: { key: string; occurrence: number } | null): void {
  const r = registry();
  if (!r) return;
  const q = query.trim().toLowerCase();
  if (!root || !q) {
    r.reg.delete(HIGHLIGHT);
    r.reg.delete(HIGHLIGHT_CURRENT);
    return;
  }
  const all: Range[] = [];
  const inCurrent: Range[] = [];
  const currentRow = current ? root.querySelector(`[data-row-key="${CSS.escape(current.key)}"]`) : null;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node && all.length < MAX_HITS; node = walker.nextNode()) {
    const text = node.nodeValue?.toLowerCase() ?? '';
    for (let i = text.indexOf(q); i >= 0; i = text.indexOf(q, i + q.length)) {
      const range = document.createRange();
      range.setStart(node, i);
      range.setEnd(node, i + q.length);
      all.push(range);
      if (currentRow?.contains(node)) inCurrent.push(range);
    }
  }
  r.reg.set(HIGHLIGHT, new r.Highlight(...all));
  const cur = current && inCurrent.length ? inCurrent[Math.min(current.occurrence, inCurrent.length - 1)]! : null;
  if (cur) r.reg.set(HIGHLIGHT_CURRENT, new r.Highlight(cur));
  else r.reg.delete(HIGHLIGHT_CURRENT);
}

/**
 * Find in session (Ctrl F, DESIGN.md §6.6, frontend-perf pitfall 5): a compact field in the
 * top-right of the stage. Searches the store (prose, thinking, tool targets and outputs), scrolls
 * the hit's row into view (expanding thinking blocks, tool cards, explored groups and fold
 * summaries as needed) and marks matches with the CSS Custom Highlight API. Enter / Shift+Enter
 * cycle; Esc closes. Lane "transcript".
 */
export function FindInSession({ sessionId, rows, scrollRef, onReveal, onClose }: FindInSessionProps) {
  const [query, setQuery] = useState('');
  const [debounced, setDebounced] = useState('');
  const [cur, setCur] = useState(0);
  const revealed = useRef<FindHit | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const t = setTimeout(() => setDebounced(query), 120);
    return () => clearTimeout(t);
  }, [query]);
  const hits = useMemo(() => findInMessages(getMessages(sessionId), debounced), [sessionId, debounced]);
  useEffect(() => setCur(0), [hits]);
  const hit = hits[Math.min(cur, hits.length - 1)] ?? null;

  const currentKey = useMemo(() => (hit ? rowKeyFor(rows, hit.mid, hit.index)?.key ?? null : null), [hit, rows]);

  const repaint = useCallback(() => {
    paint(scrollRef.current, debounced, currentKey && hit ? { key: currentKey, occurrence: hit.occurrence } : null);
  }, [scrollRef, debounced, currentKey, hit]);
  const repaintRef = useRef(repaint);
  repaintRef.current = repaint;

  // Reveal the current hit (open what hides it; unfold a summarized turn first).
  // `rows` re-runs this once an unfold made the hit's row exist; `revealed` makes it run once per hit.
  useEffect(() => {
    if (!hit || revealed.current === hit) return;
    for (const k of hit.open) setUiValue(k, true);
    const loc = rowKeyFor(rows, hit.mid, hit.index);
    if (!loc) {
      const folds = getUiValue<readonly string[]>(foldsKey(sessionId), []);
      if (!folds.includes(hit.turn)) setUiValue(foldsKey(sessionId), [...folds, hit.turn]);
      return;
    }
    revealed.current = hit;
    if (loc.group) setUiValue(loc.group, true);
    onReveal(loc.key);
    requestAnimationFrame(() => requestAnimationFrame(() => repaintRef.current()));
  }, [hit, rows, sessionId, onReveal]);

  // Keep highlights in sync while scrolling (rows mount) and streaming.
  useEffect(() => {
    repaint();
    const el = scrollRef.current;
    let raf = 0;
    const onScroll = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(repaint);
    };
    el?.addEventListener('scroll', onScroll, { passive: true });
    const timer = setInterval(repaint, 500);
    return () => {
      el?.removeEventListener('scroll', onScroll);
      cancelAnimationFrame(raf);
      clearInterval(timer);
    };
  }, [repaint, scrollRef]);
  useEffect(() => () => paint(null, '', null), []);

  const step = (d: 1 | -1) => {
    if (!hits.length) return;
    setCur((c) => (c + d + hits.length) % hits.length);
  };
  const close = () => {
    onClose();
    scrollRef.current?.focus({ preventScroll: true });
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };

  useEffect(() => inputRef.current?.focus(), []);

  const status = !debounced.trim() ? '' : hits.length ? `${Math.min(cur, hits.length - 1) + 1} of ${hits.length >= MAX_HITS ? `${MAX_HITS}+` : hits.length}` : 'No results';
  return (
    <div className="tx-find" role="search" aria-label="Find in session">
      <Search size={14} strokeWidth={1.75} aria-hidden className="tx-find-icon" />
      <input
        ref={inputRef}
        data-find=""
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={onKeyDown}
        placeholder="Find in session"
        aria-label="Find in session"
        spellCheck={false}
        className="tx-find-input"
      />
      <span className="tx-find-count tnum" aria-live="polite">
        {status}
      </span>
      <IconButton label="Previous match" shortcut="Shift Enter" size={24} disabled={!hits.length} onClick={() => step(-1)}>
        <ChevronUp size={14} strokeWidth={1.75} />
      </IconButton>
      <IconButton label="Next match" shortcut="Enter" size={24} disabled={!hits.length} onClick={() => step(1)}>
        <ChevronDown size={14} strokeWidth={1.75} />
      </IconButton>
      <IconButton label="Close" shortcut="Esc" size={24} onClick={close}>
        <X size={14} strokeWidth={1.75} />
      </IconButton>
    </div>
  );
}
