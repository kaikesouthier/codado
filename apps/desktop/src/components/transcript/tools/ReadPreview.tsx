import { Check, ChevronDown, Circle, CircleDot } from 'lucide-react';
import { memo, useMemo, useRef, useState, type ReactElement, type ReactNode } from 'react';
import type { ReadMetadata, TodoItem, ToolCallPart } from '@/lib/protocol/types';
import { metadataOf, parseToolInput, symbolCounts } from '@/lib/tools';
import { useUiValue } from '@/lib/uiState';
import { Lightbox, cx } from '../../common';
import { AttachmentThumb, fitBox } from '../AttachmentThumb';
import { TokenSpans, useHighlight } from '../CodeBlock';
import { isOpenableLink, openLink } from '../Markdown';
import { langFromPath } from './diffModel';
import { TerminalOutput } from './TerminalOutput';
import { Windowed } from './Windowed';

/** Read preview length (DESIGN.md §6.10 "Read: expands to a 20-line preview"). */
export const PREVIEW_LINES = 20;
/** Expanded output cap before the windowed "Show all" (frontend-perf §7.7). */
export const LINES_CAP = 200;
const LINE_H = 20;

/** preview (20 lines) → cap (200) → all (windowed, any size). */
export type LinesView = 'preview' | 'cap' | 'all';

const CAT_N = /^\s*(\d+)\t(.*)$/;

/** `read` output in `cat -n` form → line numbers + code. */
export function parseNumbered(content: string): Array<{ no: number | null; text: string }> {
  return content.split('\n').map((l) => {
    const m = CAT_N.exec(l);
    return m ? { no: Number(m[1]), text: m[2]! } : { no: null, text: l };
  });
}

/** Lines shown for a view, and the button that moves to the next one. */
export function linesPlan(total: number, view: LinesView): { shown: number; next: LinesView | null; label: string | null } {
  if (view === 'all') return { shown: total, next: 'preview', label: 'Show less' };
  const limit = view === 'preview' ? PREVIEW_LINES : LINES_CAP;
  const shown = Math.min(total, limit);
  if (total <= limit) return { shown, next: view === 'cap' ? 'preview' : null, label: view === 'cap' ? 'Show less' : null };
  if (view === 'preview') {
    const more = Math.min(total, LINES_CAP) - shown;
    return { shown, next: 'cap', label: `Show ${more.toLocaleString('en-US')} more ${more === 1 ? 'line' : 'lines'}` };
  }
  return { shown, next: 'all', label: `Show all ${total.toLocaleString('en-US')} lines` };
}

function MoreButton({ label, onClick, less }: { label: string; onClick(): void; less: boolean }) {
  return (
    <button type="button" className="tx-preview-more is-btn" onClick={onClick}>
      <ChevronDown size={12} strokeWidth={2} aria-hidden className={less ? 'rotate-180' : undefined} />
      {label}
    </button>
  );
}

/** A capped list of fixed-height lines: 20, then 200, then a windowed view of everything. */
function CappedLines({ total, uiKey, renderLine, plain, footer }: { total: number; uiKey: string; renderLine(i: number): ReactNode; plain?: boolean; footer?: ReactNode }) {
  const [view, setView] = useUiValue<LinesView>(`${uiKey}:lines`, 'preview');
  const plan = linesPlan(total, view);
  const items: ReactNode[] = [];
  if (view !== 'all') for (let i = 0; i < plan.shown; i++) items.push(renderLine(i));
  return (
    <div className="tx-preview">
      {view === 'all' ? (
        <Windowed count={total} lineHeight={LINE_H} label="All lines" className={cx('tx-preview-code tx-preview-window selectable', plain && 'is-plain')} renderLine={renderLine} />
      ) : (
        <pre className={cx('tx-preview-code selectable', plain && 'is-plain')}>{items}</pre>
      )}
      {footer}
      {plan.label && plan.next ? <MoreButton label={plan.label} less={plan.next === 'preview'} onClick={() => setView(plan.next!)} /> : null}
    </div>
  );
}

function ReadLines({ part, uiKey }: { part: ToolCallPart; uiKey: string }) {
  const content = part.output?.content ?? '';
  const md = metadataOf<ReadMetadata>(part);
  const input = parseToolInput(part);
  const path = md.path ?? (typeof input?.path === 'string' ? input.path : null) ?? part.title;
  const lines = useMemo(() => parseNumbered(content.replace(/\n$/, '')), [content]);
  const [view] = useUiValue<LinesView>(`${uiKey}:lines`, 'preview');
  // Syntax colors for what is on screen without windowing (the windowed view stays plain).
  const hlCount = view === 'preview' ? PREVIEW_LINES : view === 'cap' ? LINES_CAP : 0;
  const hlCode = useMemo(() => (hlCount ? lines.slice(0, hlCount).map((l) => l.text).join('\n') : ''), [lines, hlCount]);
  const tokens = useHighlight(hlCode, langFromPath(path), hlCount > 0);
  const fileLines = md.end_line != null && md.start_line != null ? md.end_line - md.start_line + 1 : lines.length;
  const unread = fileLines - lines.length;
  return (
    <CappedLines
      total={lines.length}
      uiKey={uiKey}
      renderLine={(i) => {
        const l = lines[i]!;
        const t = view !== 'all' ? tokens?.[i] : undefined;
        return (
          <span key={i} className="tx-preview-ln">
            <span className="tx-preview-no tnum" aria-hidden>
              {l.no ?? ''}
            </span>
            <span>{t ? <TokenSpans tokens={t} /> : l.text}</span>
            {view !== 'all' ? '\n' : null}
          </span>
        );
      }}
      footer={unread > 0 ? <div className="tx-preview-note tnum">{unread.toLocaleString('en-US')} more lines in the file were not read</div> : null}
    />
  );
}

function PlainLines({ text, highlight, uiKey }: { text: string; highlight?: string | null; uiKey: string }) {
  const lines = useMemo(() => text.replace(/\n$/, '').split('\n'), [text]);
  const [view] = useUiValue<LinesView>(`${uiKey}:lines`, 'preview');
  const re = useMemo(() => highlightRegex(highlight), [highlight]);
  /** A line took too long to mark: the rest of this output stays unmarked (last line of defence). */
  const slow = useRef(false);
  const mark = (line: string) => {
    if (!re || slow.current) return line;
    const t0 = performance.now();
    const parts = splitMatches(line, re);
    if (performance.now() - t0 > HL_SLOW_MS) slow.current = true;
    return parts;
  };
  return (
    <CappedLines
      total={lines.length}
      uiKey={uiKey}
      plain
      renderLine={(i) => (
        <span key={i} className="tx-preview-ln">
          {mark(lines[i]!)}
          {view !== 'all' ? '\n' : null}
        </span>
      )}
    />
  );
}

/** Longest grep pattern the preview marks matches of (the pattern is the model's, run on the UI thread). */
const HL_MAX_PATTERN = 120;
/** Longer output lines are shown unmarked: a regex's cost grows with the line. */
export const HL_MAX_LINE = 400;
/** Unbounded quantifiers (`*`, `+`, `{n,}`) a highlight pattern may have: each one multiplies the backtracking. */
const HL_MAX_UNBOUNDED = 2;
/** One line taking longer than this to mark stops the marking of that output. */
const HL_SLOW_MS = 16;

/**
 * Whether `pattern` is safe to run with a backtracking engine (JS). The grep tool runs it with
 * Rust's linear-time engine; the same text in a JS RegExp can backtrack catastrophically and freeze
 * the renderer. Refused (conservatively): a repeated group that itself contains a quantifier or an
 * alternation (`(x+)+`, `(x*)*`, `(a|aa)+`, `(\w+\s?)*`), back-references, and more than
 * `HL_MAX_UNBOUNDED` unbounded quantifiers.
 */
export function regexIsSafe(pattern: string): boolean {
  // One frame per open group: did it contain a quantifier / an alternation?
  const stack: Array<{ quant: boolean; alt: boolean }> = [{ quant: false, alt: false }];
  let unbounded = 0;
  /** The quantifier at `i` (after an atom or group): its length and whether it repeats (more than once). */
  const quantifierAt = (i: number): { len: number; repeats: boolean; unbounded: boolean } | null => {
    const c = pattern[i];
    let len = 0;
    let repeats = false;
    let open = false;
    if (c === '*' || c === '+') {
      len = 1;
      repeats = open = true;
    } else if (c === '?') {
      len = 1;
    } else if (c === '{') {
      const m = /^\{(\d*)(,?)(\d*)\}/.exec(pattern.slice(i));
      if (!m || (!m[1] && !m[3])) return null; // a literal "{"
      len = m[0].length;
      open = !!m[2] && !m[3];
      repeats = open || (m[2] ? Number(m[3]) > 1 : Number(m[1]) > 1);
    } else return null;
    if (pattern[i + len] === '?') len++; // lazy
    return { len, repeats, unbounded: open };
  };
  for (let i = 0; i < pattern.length; ) {
    const c = pattern[i]!;
    const top = stack[stack.length - 1]!;
    if (c === '\\') {
      const n = pattern[i + 1] ?? '';
      if (/[1-9k]/.test(n)) return false; // back-reference
      i += 2;
    } else if (c === '[') {
      // A character class is one atom: skip to its closing bracket (a leading "]" or "^]" is literal).
      let j = i + 1;
      if (pattern[j] === '^') j++;
      if (pattern[j] === ']') j++;
      while (j < pattern.length && pattern[j] !== ']') j += pattern[j] === '\\' ? 2 : 1;
      i = j + 1;
    } else if (c === '(') {
      stack.push({ quant: false, alt: false });
      i++;
      // "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<name>": the "?" is not a quantifier.
      if (pattern[i] === '?') {
        const m = /^\?(?::|=|!|<=|<!|<[A-Za-z_]\w*>)/.exec(pattern.slice(i));
        i += m ? m[0].length : 1;
      }
      continue;
    } else if (c === ')') {
      if (stack.length < 2) return false; // unbalanced (invalid anyway)
      const group = stack.pop()!;
      const parent = stack[stack.length - 1]!;
      i++;
      const q = quantifierAt(i);
      if (q) {
        if (q.repeats && (group.quant || group.alt)) return false; // nested quantifier
        if (q.unbounded && ++unbounded > HL_MAX_UNBOUNDED) return false;
        i += q.len;
      }
      parent.quant ||= group.quant || !!q;
      parent.alt ||= group.alt;
      continue;
    } else if (c === '|') {
      top.alt = true;
      i++;
      continue;
    } else {
      i++;
    }
    // After an atom: its quantifier, if any.
    const q = quantifierAt(i);
    if (q) {
      top.quant = true;
      if (q.unbounded && ++unbounded > HL_MAX_UNBOUNDED) return false;
      i += q.len;
    }
  }
  return true;
}

/**
 * The RegExp marking a grep pattern's matches in its output, or null when it is not worth the risk:
 * too long, invalid in JS, or one that could backtrack catastrophically (`regexIsSafe`).
 */
export function highlightRegex(pattern: string | null | undefined): RegExp | null {
  if (!pattern || pattern.length > HL_MAX_PATTERN || !regexIsSafe(pattern)) return null;
  try {
    return new RegExp(pattern, 'gi');
  } catch {
    return null;
  }
}

export function splitMatches(line: string, re: RegExp): Array<string | ReactElement> | string {
  if (line.length > HL_MAX_LINE) return line;
  const out: Array<string | ReactElement> = [];
  let last = 0;
  re.lastIndex = 0;
  for (let m = re.exec(line), n = 0; m && n < 50; m = re.exec(line), n++) {
    if (!m[0]) {
      re.lastIndex++;
      continue;
    }
    if (m.index > last) out.push(line.slice(last, m.index));
    out.push(
      <mark key={m.index} className="tx-match">
        {m[0]}
      </mark>,
    );
    last = m.index + m[0].length;
  }
  if (last < line.length) out.push(line.slice(last));
  return out;
}

function TodoList({ part }: { part: ToolCallPart }) {
  const todos = metadataOf<{ todos?: TodoItem[] }>(part).todos ?? [];
  if (!todos.length) return null;
  return (
    <ul className="tx-todos">
      {todos.map((t, i) => (
        <li key={i} className={cx(t.status === 'completed' && 'is-done', t.status === 'in_progress' && 'is-active')}>
          <span className="tx-todo-glyph" aria-label={t.status.replace('_', ' ')} role="img">
            {t.status === 'completed' ? <Check size={11} strokeWidth={2.5} /> : t.status === 'in_progress' ? <CircleDot size={14} strokeWidth={2} /> : <Circle size={14} strokeWidth={1.75} />}
          </span>
          <span>{t.content}</span>
        </li>
      ))}
    </ul>
  );
}

/** Items rendered by the structured views below before "N more" (frontend-perf §7.7). */
const ITEMS_CAP = LINES_CAP;

function MoreItems({ count, noun }: { count: number; noun: string }) {
  return count > 0 ? <div className="tx-preview-note tnum">{`${count.toLocaleString('en-US')} more ${noun}`}</div> : null;
}

function str(v: unknown): string | null {
  return typeof v === 'string' && v ? v : null;
}

/** Search results open in the OS browser like markdown links; anything that is not a web URL is plain text. */
function isWebLink(url: string): boolean {
  return /^https?:/i.test(url) && isOpenableLink(url);
}

export interface WebSearchItem {
  title: string;
  url: string;
  snippet: string;
  /** The engines that found it (absent from older daemons). */
  engines: string[];
}

/** `web_search` metadata `{ query, count, results: [{ title, url, snippet, engines }] }` (web_search/mod.rs). */
export function webSearchItems(part: ToolCallPart): WebSearchItem[] | null {
  const md = metadataOf<{ results?: unknown }>(part);
  if (!Array.isArray(md.results)) return null;
  return md.results.flatMap((r: unknown) => {
    const o = r && typeof r === 'object' ? (r as Record<string, unknown>) : null;
    const url = str(o?.url);
    const engines = Array.isArray(o?.engines) ? o.engines.filter((e): e is string => typeof e === 'string') : [];
    return url ? [{ title: str(o?.title) ?? url, url, snippet: str(o?.snippet) ?? '', engines }] : [];
  });
}

export interface WebSearchEngineLine {
  id: string;
  label: string;
  status: string;
  count: number;
  /** Why it gave nothing (`failed`, `resting`, `too_slow`, `off_topic`). */
  detail: string | null;
}

/** How each engine's part of a search ended: `metadata.engines` (absent from older daemons). */
export function webSearchEngines(part: ToolCallPart): WebSearchEngineLine[] {
  const md = metadataOf<{ engines?: unknown }>(part);
  if (!Array.isArray(md.engines)) return [];
  return md.engines.flatMap((e: unknown) => {
    const o = e && typeof e === 'object' ? (e as Record<string, unknown>) : null;
    const id = str(o?.id);
    if (!id) return [];
    return [{ id, label: str(o?.label) ?? id, status: str(o?.status) ?? '', count: typeof o?.count === 'number' ? o.count : 0, detail: str(o?.detail) ?? null }];
  });
}

export function WebSearchResults({ part, uiKey }: { part: ToolCallPart; uiKey: string }) {
  const items = webSearchItems(part);
  const text = part.output?.content ?? '';
  const engines = webSearchEngines(part);
  // Results from several engines say where each came from; one engine's would only repeat itself.
  const labels = new Map(engines.map((e) => [e.id, e.label]));
  const tagged = new Set(items?.flatMap((r) => r.engines)).size > 1;
  const trouble = engines.filter((e) => e.detail);
  if (!items) return text ? <PlainLines text={text} uiKey={uiKey} /> : null;
  if (!items.length) return <div className="tx-preview-note">{text || 'No results.'}</div>;
  return (
    <div className="tx-preview">
      {trouble.length ? (
        <div className="tx-preview-note">
          {trouble.map((e) => (
            <div key={e.id}>
              {e.label} {e.detail}
            </div>
          ))}
        </div>
      ) : null}
      <ol className="tx-search-results">
        {items.slice(0, ITEMS_CAP).map((r, i) => (
          <li key={i} className="tx-search-item">
            {isWebLink(r.url) ? (
              <a href={r.url} title={r.url} onClick={(e) => openLink(e, r.url)} onAuxClick={(e) => openLink(e, r.url)} className="tx-search-title">
                {r.title}
              </a>
            ) : (
              <span className="tx-search-title is-plain">{r.title}</span>
            )}
            <span className="tx-search-url selectable">
              {r.url}
              {tagged && r.engines.length ? <span className="tx-search-engines"> · {r.engines.map((e) => labels.get(e) ?? e).join(', ')}</span> : null}
            </span>
            {r.snippet ? <span className="tx-search-snippet selectable">{r.snippet}</span> : null}
          </li>
        ))}
      </ol>
      <MoreItems count={items.length - ITEMS_CAP} noun="results" />
    </div>
  );
}

export interface OutlineItem {
  line: number;
  kind: string;
  name: string;
  indent: number;
}

const OUTLINE_LINE = /^( *)- L(\d+)\s+(\S+)\s+(.+)$/;

/**
 * `file_outline` symbols: `metadata.symbols` (`[{ line, kind, name, indent }]`) when the tool sends
 * them, else parsed from its text (`  - L12   fn        name`, two spaces per level; metadata
 * today carries only `{ path, total_lines, symbols_count }`). Null when neither has any.
 */
export function outlineItems(part: ToolCallPart): OutlineItem[] | null {
  const md = metadataOf<{ symbols?: unknown }>(part);
  if (Array.isArray(md.symbols)) {
    const list = md.symbols.flatMap((x: unknown) => {
      const o = x && typeof x === 'object' ? (x as Record<string, unknown>) : null;
      const name = str(o?.name);
      return name && typeof o?.line === 'number' ? [{ line: o.line, kind: str(o.kind) ?? '', name, indent: typeof o.indent === 'number' ? o.indent : 0 }] : [];
    });
    if (list.length) return list;
  }
  const out: OutlineItem[] = [];
  for (const l of (part.output?.content ?? '').split('\n')) {
    const m = OUTLINE_LINE.exec(l.replace(/\r$/, ''));
    if (m) out.push({ indent: Math.floor(m[1]!.length / 2), line: Number(m[2]), kind: m[3]!, name: m[4]!.trim() });
  }
  return out.length ? out : null;
}

export function FileOutlineView({ part, uiKey }: { part: ToolCallPart; uiKey: string }) {
  const items = useMemo(() => outlineItems(part), [part]);
  const text = part.output?.content ?? '';
  if (!items) return text ? <PlainLines text={text} uiKey={uiKey} /> : null;
  return (
    <div className="tx-preview">
      <ul className="tx-outline-list selectable">
        {items.slice(0, ITEMS_CAP).map((s, i) => (
          <li key={i} className="tx-outline-item" style={{ paddingLeft: `calc(var(--sp-3) + ${Math.min(s.indent, 8)} * var(--sp-4))` }}>
            <span className="tx-outline-line tnum">{s.line}</span>
            <span className={cx('tx-outline-kind', `is-${s.kind.replace(/[^\w-]/g, '')}`)}>{s.kind}</span>
            <span className="tx-outline-name">{s.name}</span>
          </li>
        ))}
      </ul>
      <MoreItems count={items.length - ITEMS_CAP} noun="symbols" />
    </div>
  );
}

export interface SymbolHit {
  file: string;
  line: number;
  text: string;
}

function symbolHits(v: unknown): SymbolHit[] {
  if (!Array.isArray(v)) return [];
  return v.flatMap((x: unknown) => {
    const o = x && typeof x === 'object' ? (x as Record<string, unknown>) : null;
    const file = str(o?.file);
    return file && typeof o?.line === 'number' ? [{ file, line: o.line, text: typeof o.text === 'string' ? o.text : '' }] : [];
  });
}

/**
 * `find_symbol` (and `grep` with `symbol`) metadata `{ query, definitions: [{ file, line, text }], references: [...],
 * definitions_count, references_count }`, or null without it. The lists are capped (30 / 60); the
 * counts are every match (`symbolCounts`).
 */
export function symbolGroups(part: ToolCallPart): { definitions: SymbolHit[]; references: SymbolHit[]; definitionsCount: number; referencesCount: number } | null {
  const md = metadataOf<{ definitions?: unknown; references?: unknown }>(part);
  const counts = symbolCounts(part);
  if (!counts) return null;
  const definitions = symbolHits(md.definitions);
  const references = symbolHits(md.references);
  return { definitions, references, definitionsCount: Math.max(counts.definitions, definitions.length), referencesCount: Math.max(counts.references, references.length) };
}

function SymbolGroup({ label, hits, total, def }: { label: string; hits: SymbolHit[]; total: number; def: boolean }) {
  if (!hits.length) return null;
  const shown = Math.min(hits.length, ITEMS_CAP);
  return (
    <section className="tx-symbol-group" aria-label={label}>
      <div className="tx-symbol-head">
        {label} <span className="tnum">{total.toLocaleString('en-US')}</span>
      </div>
      <ul className="tx-symbol-list selectable">
        {hits.slice(0, ITEMS_CAP).map((m, i) => (
          <li key={i} className={cx('tx-symbol-item', def && 'is-def')}>
            <span className="tx-symbol-loc" title={`${m.file}:${m.line}`}>
              {m.file}:<span className="tnum">{m.line}</span>
            </span>
            <span className="tx-symbol-text">{m.text}</span>
          </li>
        ))}
      </ul>
      <MoreItems count={total - shown} noun={def ? 'definitions' : 'references'} />
    </section>
  );
}

export function FindSymbolView({ part, uiKey }: { part: ToolCallPart; uiKey: string }) {
  const groups = symbolGroups(part);
  const text = part.output?.content ?? '';
  if (!groups) return text ? <PlainLines text={text} uiKey={uiKey} /> : null;
  if (!groups.definitions.length && !groups.references.length) return <div className="tx-preview-note">{text || 'No matches.'}</div>;
  return (
    <div className="tx-preview">
      <SymbolGroup label="Definitions" hits={groups.definitions} total={groups.definitionsCount} def />
      <SymbolGroup label="References" hits={groups.references} total={groups.referencesCount} def={false} />
    </div>
  );
}

/**
 * Expanded body of a borderless read-only row (DESIGN.md §6.10): read → 20-line preview with line
 * numbers and syntax (image results show the image → lightbox); grep → matches with the pattern
 * marked; glob / list → the listing; webfetch → the text; todo → the plan; job_output → terminal.
 * Lane "transcript".
 */
export const ReadPreview = memo(function ReadPreview({ part, uiKey }: { part: ToolCallPart; uiKey: string }) {
  const [viewer, setViewer] = useState(false);
  const out = part.output;
  if (!out) return null;
  if (out.is_error || part.state === 'error') return <div className="tx-preview-error selectable">{out.content || 'The tool failed without output.'}</div>;
  const img = out.attachments.find((a) => a.kind.type === 'image');
  if (img) {
    const box = fitBox(img, 320, 240);
    return (
      <div className="tx-preview is-image">
        <AttachmentThumb attachment={img} width={box.width} height={box.height} onOpen={() => setViewer(true)} />
        {viewer ? <Lightbox images={[img]} index={0} onIndexChange={() => {}} onClose={() => setViewer(false)} /> : null}
      </div>
    );
  }
  switch (part.name) {
    case 'read':
      return <ReadLines part={part} uiKey={uiKey} />;
    case 'grep': {
      // `symbol: true`: definitions and uses, as find_symbol gave them.
      if (symbolGroups(part)) return <FindSymbolView part={part} uiKey={uiKey} />;
      const input = parseToolInput(part);
      return <PlainLines text={out.content} uiKey={uiKey} highlight={typeof input?.pattern === 'string' ? input.pattern : null} />;
    }
    case 'web_search':
      return <WebSearchResults part={part} uiKey={uiKey} />;
    case 'file_outline':
      return <FileOutlineView part={part} uiKey={uiKey} />;
    case 'find_symbol':
      return <FindSymbolView part={part} uiKey={uiKey} />;
    case 'todo':
      return <TodoList part={part} />;
    case 'git':
    case 'job_output':
    case 'shell':
    case 'job_kill':
      return (
        <div className="tx-preview is-term">
          <TerminalOutput text={out.content} live={false} uiKey={uiKey} />
        </div>
      );
    default:
      return <PlainLines text={out.content} uiKey={uiKey} />;
  }
});
