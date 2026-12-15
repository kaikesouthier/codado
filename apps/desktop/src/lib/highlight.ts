/**
 * Syntax highlighting client (SHARED CONTRACT, foundation): Shiki runs in a Web Worker
 * (../workers/shiki.worker.ts) and returns TOKENS, not HTML, so the transcript renders React
 * spans and never uses innerHTML. Colors are CSS variables (`var(--syn-kw)` …) from the
 * codado theme, so one result serves dark and light. Highlight only closed/final code blocks;
 * render plain mono with the same metrics while streaming (no height change on swap).
 *
 * - Small LRU cache bounded by entries and characters (a remounted block renders highlighted
 *   synchronously via `getCachedHighlight`).
 * - Identical in-flight requests share one worker job; `cancel()` drops the job only when every
 *   requester cancelled.
 * - If the worker cannot start or crashes, every waiting and future request resolves with plain
 *   lines (same shape), so the transcript never waits forever.
 * Owner: data lane.
 */

import { own } from './own';

export interface HighlightToken {
  content: string;
  /** CSS color value, e.g. `var(--syn-kw)`; undefined = inherit (`--syn-fg`). */
  color?: string;
  italic?: boolean;
  bold?: boolean;
}

/** One array of tokens per source line. */
export type HighlightLines = HighlightToken[][];

export interface HighlightJob {
  promise: Promise<HighlightLines>;
  /** Drop the job if it has not run yet (row unmounted). The promise then never settles. */
  cancel(): void;
}

type WorkerRequest = { type: 'hl'; id: number; code: string; lang: string } | { type: 'cancel'; id: number };
type WorkerResponse = { id: number; lines: HighlightLines } | { id: number; error: string };

/** The part of `Worker` the client uses (tests pass a fake). */
export interface HighlightWorkerLike {
  postMessage(msg: WorkerRequest): void;
  onmessage: ((e: MessageEvent<WorkerResponse>) => void) | null;
  onerror: ((e: ErrorEvent | Event) => void) | null;
  terminate?(): void;
}

/** Least-recently-used cache of highlighted blocks, bounded by entry count and total characters. */
export class HighlightCache {
  private readonly map = new Map<string, { lines: HighlightLines; size: number }>();
  private chars = 0;

  constructor(
    readonly maxEntries = 400,
    readonly maxChars = 2_000_000,
  ) {}

  get size(): number {
    return this.map.size;
  }

  get totalChars(): number {
    return this.chars;
  }

  get(key: string): HighlightLines | undefined {
    const hit = this.map.get(key);
    if (!hit) return undefined;
    // Refresh recency.
    this.map.delete(key);
    this.map.set(key, hit);
    return hit.lines;
  }

  set(key: string, lines: HighlightLines): void {
    const size = key.length;
    if (size > this.maxChars) return;
    const old = this.map.get(key);
    if (old) {
      this.map.delete(key);
      this.chars -= old.size;
    }
    this.map.set(key, { lines, size });
    this.chars += size;
    while (this.map.size > this.maxEntries || this.chars > this.maxChars) {
      const oldest = this.map.keys().next().value as string;
      this.chars -= this.map.get(oldest)!.size;
      this.map.delete(oldest);
    }
  }

  clear(): void {
    this.map.clear();
    this.chars = 0;
  }
}

/** Plain (unhighlighted) lines with the same shape, for fallbacks and tests. */
export function plainLines(code: string): HighlightLines {
  return code.split('\n').map((l) => [{ content: l }]);
}

const ALIAS: Record<string, string> = {
  rs: 'rust',
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  py: 'python',
  sh: 'bash',
  shell: 'bash',
  shellscript: 'bash',
  zsh: 'bash',
  console: 'bash',
  ps: 'powershell',
  ps1: 'powershell',
  pwsh: 'powershell',
  yml: 'yaml',
  md: 'markdown',
  'c++': 'cpp',
  cc: 'cpp',
  hpp: 'cpp',
  h: 'c',
  golang: 'go',
  patch: 'diff',
  kt: 'kotlin',
  rb: 'ruby',
  htm: 'html',
  svg: 'xml',
  txt: 'text',
  plaintext: 'text',
  plain: 'text',
  output: 'text',
  log: 'text',
};

/** Normalize fence languages to Shiki ids ("rs" → "rust", "sh" → "bash", "" → "text"). */
export function normalizeLang(lang: string): string {
  const l = lang.trim().toLowerCase();
  return own(ALIAS, l) ?? (l || 'text');
}

interface Waiting {
  key: string;
  refs: number;
  resolvers: Array<(l: HighlightLines) => void>;
}

export class HighlightClient {
  readonly cache: HighlightCache;
  private worker: HighlightWorkerLike | null = null;
  private broken = false;
  private nextId = 1;
  private readonly waiting = new Map<number, Waiting>();
  private readonly byKey = new Map<string, number>();

  constructor(
    private readonly createWorker: () => HighlightWorkerLike | null,
    cache: HighlightCache = new HighlightCache(),
  ) {
    this.cache = cache;
  }

  getCached(code: string, lang: string): HighlightLines | undefined {
    return this.cache.get(cacheKey(code, normalizeLang(lang)));
  }

  highlight(code: string, lang: string): HighlightJob {
    const l = normalizeLang(lang);
    const key = cacheKey(code, l);
    const hit = this.cache.get(key);
    if (hit) return { promise: Promise.resolve(hit), cancel: noop };
    const w = l === 'text' ? null : this.getWorker();
    if (!w) return { promise: Promise.resolve(plainLines(code)), cancel: noop };

    let id = this.byKey.get(key);
    let entry = id === undefined ? undefined : this.waiting.get(id);
    if (id === undefined || !entry) {
      id = this.nextId++;
      entry = { key, refs: 0, resolvers: [] };
      this.waiting.set(id, entry);
      this.byKey.set(key, id);
      w.postMessage({ type: 'hl', id, code, lang: l });
    }
    const jobId = id;
    const e = entry;
    e.refs++;
    let resolver: ((l: HighlightLines) => void) | null = null;
    const promise = new Promise<HighlightLines>((resolve) => {
      resolver = resolve;
      e.resolvers.push(resolve);
    });
    let done = false;
    return {
      promise,
      cancel: () => {
        if (done) return;
        done = true;
        const cur = this.waiting.get(jobId);
        if (cur !== e) return;
        e.refs--;
        e.resolvers = e.resolvers.filter((r) => r !== resolver);
        if (e.refs > 0) return;
        this.waiting.delete(jobId);
        if (this.byKey.get(e.key) === jobId) this.byKey.delete(e.key);
        try {
          w.postMessage({ type: 'cancel', id: jobId });
        } catch {
          /* worker gone */
        }
      },
    };
  }

  /** Requests waiting for the worker (tests, diagnostics). */
  get pending(): number {
    return this.waiting.size;
  }

  private getWorker(): HighlightWorkerLike | null {
    if (this.worker || this.broken) return this.worker;
    let w: HighlightWorkerLike | null = null;
    try {
      w = this.createWorker();
    } catch {
      w = null;
    }
    if (!w) {
      this.broken = true;
      return null;
    }
    w.onmessage = (e) => this.onMessage(e.data);
    w.onerror = () => this.fail();
    this.worker = w;
    return w;
  }

  private onMessage(data: WorkerResponse): void {
    const e = this.waiting.get(data.id);
    if (!e) return;
    this.waiting.delete(data.id);
    if (this.byKey.get(e.key) === data.id) this.byKey.delete(e.key);
    let lines: HighlightLines;
    if ('lines' in data) {
      lines = data.lines;
      this.cache.set(e.key, lines);
    } else {
      // A grammar failed: show the block plain rather than never.
      lines = plainLines(e.key.slice(e.key.indexOf('\u0000') + 1));
    }
    for (const r of e.resolvers) r(lines);
  }

  /** The worker crashed: resolve everything plain and stop using it. */
  private fail(): void {
    this.broken = true;
    try {
      this.worker?.terminate?.();
    } catch {
      /* ignore */
    }
    this.worker = null;
    const all = [...this.waiting.values()];
    this.waiting.clear();
    this.byKey.clear();
    for (const e of all) {
      const lines = plainLines(e.key.slice(e.key.indexOf('\u0000') + 1));
      for (const r of e.resolvers) r(lines);
    }
  }
}

function noop(): void {}

function cacheKey(code: string, lang: string): string {
  return `${lang}\u0000${code}`;
}

function createShikiWorker(): HighlightWorkerLike | null {
  if (typeof Worker === 'undefined') return null;
  return new Worker(new URL('../workers/shiki.worker.ts', import.meta.url), { type: 'module', name: 'shiki' }) as unknown as HighlightWorkerLike;
}

const defaultClient = new HighlightClient(createShikiWorker);

/** Synchronous cache hit (render highlighted immediately when a block remounts). */
export function getCachedHighlight(code: string, lang: string): HighlightLines | undefined {
  return defaultClient.getCached(code, lang);
}

/** Queue a block for highlighting (LIFO in the worker: the block that just scrolled in goes first). */
export function highlight(code: string, lang: string): HighlightJob {
  return defaultClient.highlight(code, lang);
}

/** Start the worker and warm the TypeScript grammar before the first real block (frontend-perf §7.6). */
export function warmHighlighter(): void {
  void defaultClient.highlight('const x: number = 1;', 'typescript').promise.catch(() => {});
}
