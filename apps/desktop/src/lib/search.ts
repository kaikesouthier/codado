/**
 * Search engines behind the composer `@` popover and the command palette, outside React:
 *
 * - `FileSearch` — `list_files` (PROTOCOL_ADDITIONS) with debounce, latest-wins cancellation, a
 *   short result cache per (workspace, query) and instant provisional results filtered client-side
 *   from the best cached prefix while the daemon answers. `unsupported` when the daemon lacks it.
 * - `SessionSearch` — `search_sessions` with debounce + latest-wins; when the daemon lacks it, a
 *   local fallback over session titles and loaded transcripts (plain-text snippets + ranges).
 *
 * UI code uses the hooks re-exported from ./api.ts. Owner: data lane.
 */
import type { FileEntry, ListFilesResult, Message, SearchHit, Session, SessionId } from './protocol/types';

export type SearchStatus = 'idle' | 'loading' | 'ready' | 'unsupported' | 'error';

export interface FileSearchState {
  status: SearchStatus;
  query: string;
  files: readonly FileEntry[];
  truncated: boolean;
  /** The files shown are a client-side filter of an earlier result (the daemon is still answering). */
  provisional: boolean;
  error: string | null;
}

export interface FileSearchWhere {
  sessionId?: SessionId | null;
  cwd?: string | null;
}

export type ListFilesFetcher = (query: string, where: FileSearchWhere, limit: number) => Promise<ListFilesResult | null>;

export const IDLE_FILES: FileSearchState = Object.freeze({ status: 'idle', query: '', files: [], truncated: false, provisional: false, error: null }) as FileSearchState;

/** Subsequence match (the daemon's fuzzy rule), case-insensitive. */
export function fuzzyMatch(path: string, query: string): boolean {
  if (!query) return true;
  const p = path.toLowerCase();
  const q = query.toLowerCase();
  let i = 0;
  for (let j = 0; j < p.length && i < q.length; j++) if (p[j] === q[i]) i++;
  return i === q.length;
}

/** Client-side score for provisional ordering: basename hits first, then contiguous, then shorter. */
export function fuzzyScore(path: string, query: string): number {
  const p = path.toLowerCase();
  const q = query.toLowerCase();
  const base = p.slice(Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\')) + 1);
  return (base.startsWith(q) ? 1000 : base.includes(q) ? 500 : 0) + (p.includes(q) ? 100 : 0) - p.length / 100;
}

export class FileSearch {
  private state: FileSearchState = IDLE_FILES;
  private readonly listeners = new Set<() => void>();
  private readonly cache: Map<string, { at: number; result: ListFilesResult }>;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private token = 0;
  /** Workspace of the rows in `state` (provisional rows never come from another workspace). */
  private stateWhere = '';

  /**
   * `isSupported`: the client's feature flag for `list_files` (false = known unsupported: answer
   * at once instead of after the debounce). A fetcher resolving null also means unsupported.
   */
  constructor(
    private readonly fetcher: ListFilesFetcher,
    private readonly opts: {
      debounceMs?: number;
      ttlMs?: number;
      limit?: number;
      now?: () => number;
      isSupported?: () => boolean | undefined;
      /** Share results between instances (the composer popover and the palette). */
      cache?: Map<string, { at: number; result: ListFilesResult }>;
    } = {},
  ) {
    this.cache = opts.cache ?? new Map();
  }

  get(): FileSearchState {
    return this.state;
  }

  subscribe(cb: () => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  /** Search (null query = closed popover → idle). Results for older queries are discarded. */
  search(query: string | null, where: FileSearchWhere): void {
    clearTimeout(this.timer);
    const token = ++this.token;
    if (query === null) return this.set(IDLE_FILES);
    if (this.opts.isSupported?.() === false) return this.set({ ...IDLE_FILES, status: 'unsupported', query });
    const wkey = whereKey(where);
    const hit = this.cached(wkey, query);
    if (hit) return this.set({ status: 'ready', query, files: hit.files, truncated: hit.truncated, provisional: false, error: null }, wkey);
    // Provisional rows while the daemon answers: an earlier result filtered and ranked for THIS
    // query (never another query's rows unfiltered, which Enter could insert).
    const base = this.bestPrefix(wkey, query);
    const src = base?.files ?? (this.stateWhere === wkey ? this.state.files : []);
    const files = src.filter((f) => fuzzyMatch(f.path, query)).sort((a, b) => fuzzyScore(b.path, query) - fuzzyScore(a.path, query));
    this.set({ status: 'loading', query, files, truncated: base ? base.truncated : true, provisional: true, error: null }, wkey);
    this.timer = setTimeout(() => void this.run(token, query, where, wkey), this.opts.debounceMs ?? 80);
  }

  /** Forget cached results (e.g. after a write/edit tool ran). */
  invalidate(): void {
    this.cache.clear();
  }

  /** Cancel the pending search (listeners stay; unsubscribing removes them). */
  dispose(): void {
    clearTimeout(this.timer);
    this.token++;
  }

  private async run(token: number, query: string, where: FileSearchWhere, wkey: string): Promise<void> {
    try {
      const r = await this.fetcher(query, where, this.opts.limit ?? 50);
      if (r === null) {
        if (token === this.token) this.set({ ...IDLE_FILES, status: 'unsupported', query });
        return;
      }
      this.cache.set(`${wkey}\u0000${query}`, { at: this.now(), result: r });
      if (this.cache.size > 200) this.cache.delete(this.cache.keys().next().value as string);
      if (token === this.token) this.set({ status: 'ready', query, files: r.files, truncated: r.truncated, provisional: false, error: null }, wkey);
    } catch (e) {
      // The rows kept are the provisional ones, already filtered for this query.
      if (token === this.token) this.set({ ...this.state, status: 'error', provisional: false, error: e instanceof Error ? e.message : String(e) });
    }
  }

  private cached(wkey: string, query: string): ListFilesResult | null {
    const c = this.cache.get(`${wkey}\u0000${query}`);
    if (!c) return null;
    if (this.now() - c.at > (this.opts.ttlMs ?? 10_000)) {
      this.cache.delete(`${wkey}\u0000${query}`);
      return null;
    }
    return c.result;
  }

  /**
   * The best cached result for a prefix of `query` to filter client-side: the longest complete
   * (not truncated) one, else the longest cached one (the `''` listing included). Filtering a
   * truncated list still yields true matches only, just maybe not all of them.
   */
  private bestPrefix(wkey: string, query: string): ListFilesResult | null {
    let partial: ListFilesResult | null = null;
    for (let n = query.length - 1; n >= 0; n--) {
      const r = this.cached(wkey, query.slice(0, n));
      if (!r) continue;
      if (!r.truncated) return r;
      partial ??= r;
    }
    return partial;
  }

  private now(): number {
    return this.opts.now?.() ?? Date.now();
  }

  private set(s: FileSearchState, wkey?: string): void {
    if (s === this.state) return;
    this.state = s;
    if (wkey !== undefined) this.stateWhere = wkey;
    this.listeners.forEach((cb) => cb());
  }
}

function whereKey(w: FileSearchWhere): string {
  return w.sessionId ? `s:${w.sessionId}` : `c:${w.cwd ?? ''}`;
}

// ---------------------------------------------------------------------------------------------
// session search

export interface SessionSearchState {
  status: SearchStatus;
  query: string;
  hits: readonly SearchHit[];
  /** 'daemon' (`search_sessions`, full-text) or 'local' (titles + loaded transcripts). */
  source: 'daemon' | 'local';
  error: string | null;
}

export const IDLE_SESSIONS: SessionSearchState = Object.freeze({ status: 'idle', query: '', hits: [], source: 'daemon', error: null }) as SessionSearchState;

const pendingSessions = new Map<string, SessionSearchState>();
const pendingFiles = new Map<string, FileSearchState>();

/**
 * The state for `query` only: on the render where the query has just changed the effect has not
 * run yet and the store still holds the previous query's results. Those are not shown (nor opened
 * by Enter): until the effect runs, the query is loading. Cached so `useSyncExternalStore` gets a
 * stable snapshot.
 */
export function sessionSearchStateFor(s: SessionSearchState, query: string | null): SessionSearchState {
  const q = (query ?? '').trim();
  if (!q) return IDLE_SESSIONS;
  if (s.query === q) return s;
  let pending = pendingSessions.get(q);
  if (!pending) {
    pending = Object.freeze({ status: 'loading', query: q, hits: [], source: s.source, error: null }) as SessionSearchState;
    pendingSessions.set(q, pending);
    if (pendingSessions.size > 8) pendingSessions.delete(pendingSessions.keys().next().value!);
  }
  return pending;
}

/** As `sessionSearchStateFor`, for files (`query` is the raw query the search was given). */
export function fileSearchStateFor(s: FileSearchState, query: string | null): FileSearchState {
  if (query === null) return IDLE_FILES;
  if (s.query === query) return s;
  let pending = pendingFiles.get(query);
  if (!pending) {
    pending = Object.freeze({ status: 'loading', query, files: [], truncated: true, provisional: false, error: null }) as FileSearchState;
    pendingFiles.set(query, pending);
    if (pendingFiles.size > 8) pendingFiles.delete(pendingFiles.keys().next().value!);
  }
  return pending;
}

export interface LocalCorpus {
  sessions(): Iterable<Session>;
  messages(sid: SessionId): readonly Message[];
}

export type SearchSessionsFetcher = (query: string, limit: number) => Promise<SearchHit[] | null>;

/**
 * `search_sessions` highlight ranges count Unicode scalar values (PROTOCOL_ADDITIONS "Backend
 * additions" #2); JS strings index UTF-16 units. Converts `[start, end)` scalar ranges into
 * UTF-16 offsets of the same snippet (clamped to it; empty or inverted ranges are dropped), so
 * `snippet.slice(start, end)` is exactly the highlighted text even around emoji.
 */
export function scalarRangesToUtf16(snippet: string, ranges: ReadonlyArray<readonly [number, number]>): Array<[number, number]> {
  if (!ranges.length) return [];
  const chars = Array.from(snippet);
  // offsets[i] = UTF-16 offset of scalar i (offsets[chars.length] = snippet.length).
  const offsets = new Array<number>(chars.length + 1);
  let at = 0;
  for (let i = 0; i < chars.length; i++) {
    offsets[i] = at;
    at += chars[i]!.length;
  }
  offsets[chars.length] = at;
  const out: Array<[number, number]> = [];
  for (const [a, b] of ranges) {
    const s = Math.max(0, Math.min(chars.length, Math.floor(a)));
    const e = Math.max(0, Math.min(chars.length, Math.floor(b)));
    if (e > s) out.push([offsets[s]!, offsets[e]!]);
  }
  return out;
}

/** Plain-text snippet around the first match, with `[start, end)` ranges of every match in it. */
export function makeSnippet(text: string, query: string, radius = 48): { snippet: string; highlights: Array<[number, number]> } | null {
  const lower = text.toLowerCase();
  const q = query.toLowerCase();
  const at = lower.indexOf(q);
  if (at < 0) return null;
  const from = Math.max(0, at - radius);
  const to = Math.min(text.length, at + q.length + radius * 2);
  const prefix = from > 0 ? '…' : '';
  const body = text.slice(from, to).replace(/\s+/g, ' ');
  // Ranges are computed on the normalized body.
  const snippet = prefix + body + (to < text.length ? '…' : '');
  const highlights: Array<[number, number]> = [];
  const lb = snippet.toLowerCase();
  for (let i = lb.indexOf(q); i >= 0 && highlights.length < 8; i = lb.indexOf(q, i + q.length)) highlights.push([i, i + q.length]);
  return { snippet, highlights };
}

/** Local fallback: titles first, then text/reasoning of loaded transcripts, newest sessions first. */
export function searchLocal(corpus: LocalCorpus, query: string, limit = 30): SearchHit[] {
  const q = query.trim();
  if (!q) return [];
  const hits: SearchHit[] = [];
  const sessions = [...corpus.sessions()].sort((a, b) => b.updated_at - a.updated_at);
  for (const s of sessions) {
    const t = makeSnippet(s.title, q, 200);
    if (t) {
      hits.push({ session_id: s.id, title: s.title, snippet: t.snippet, highlights: t.highlights, message_id: null, updated_at: s.updated_at });
      continue;
    }
    const msgs = corpus.messages(s.id);
    found: for (let i = msgs.length - 1; i >= 0; i--) {
      const m = msgs[i]!;
      for (const p of m.parts) {
        if (p.type !== 'text' && p.type !== 'reasoning') continue;
        const sn = makeSnippet(p.text, q);
        if (sn) {
          hits.push({ session_id: s.id, title: s.title, snippet: sn.snippet, highlights: sn.highlights, message_id: m.id, updated_at: s.updated_at });
          break found;
        }
      }
    }
    if (hits.length >= limit) break;
  }
  return hits.slice(0, limit);
}

export class SessionSearch {
  private state: SessionSearchState = IDLE_SESSIONS;
  private readonly listeners = new Set<() => void>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private token = 0;

  constructor(
    private readonly fetcher: SearchSessionsFetcher,
    private readonly corpus: LocalCorpus,
    private readonly opts: { debounceMs?: number; limit?: number; isSupported?: () => boolean | undefined } = {},
  ) {}

  get(): SessionSearchState {
    return this.state;
  }

  subscribe(cb: () => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  search(query: string | null): void {
    clearTimeout(this.timer);
    const token = ++this.token;
    const q = (query ?? '').trim();
    if (!q) return this.set(IDLE_SESSIONS);
    const limit = this.opts.limit ?? 30;
    if (this.opts.isSupported?.() === false) return this.set({ status: 'ready', query: q, hits: searchLocal(this.corpus, q, limit), source: 'local', error: null });
    // Hits of another query are not this query's: showing them while it loads (and letting Enter
    // act on one) opens a session that does not match what was typed.
    this.set({ ...this.state, status: 'loading', query: q, hits: this.state.query === q ? this.state.hits : [], error: null });
    this.timer = setTimeout(async () => {
      try {
        const hits = await this.fetcher(q, limit);
        if (hits === null) {
          if (token === this.token) this.set({ status: 'ready', query: q, hits: searchLocal(this.corpus, q, limit), source: 'local', error: null });
          return;
        }
        if (token === this.token) this.set({ status: 'ready', query: q, hits, source: 'daemon', error: null });
      } catch (e) {
        if (token === this.token) this.set({ status: 'error', query: q, hits: searchLocal(this.corpus, q, limit), source: 'local', error: e instanceof Error ? e.message : String(e) });
      }
    }, this.opts.debounceMs ?? 120);
  }

  /** Cancel the pending search (listeners stay; unsubscribing removes them). */
  dispose(): void {
    clearTimeout(this.timer);
    this.token++;
  }

  private set(s: SessionSearchState): void {
    this.state = s;
    this.listeners.forEach((cb) => cb());
  }
}
