/// <reference lib="webworker" />
/**
 * Shiki in a Web Worker (frontend-perf §7.6): JavaScript regex engine (no WASM), grammars loaded
 * on first use, LIFO queue with cancellation (the block that just scrolled in goes first), one
 * block per task so cancels are honored between blocks. Emits tokens with CSS-variable colors from
 * the `codado` theme (./shiki-theme.ts, tokens.css --syn-*), never HTML.
 * Owner: data lane (contract: src/lib/highlight.ts).
 */
import { createHighlighterCore, type HighlighterCore } from 'shiki/core';
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript';
import { codadoTheme, SHIKI_LANGS, toHighlightLines } from './shiki-theme';

type Request = { type: 'hl'; id: number; code: string; lang: string } | { type: 'cancel'; id: number };
type Job = { id: number; code: string; lang: string };

/** Blocks longer than this are returned plain (a 1 MB log in a fence must not stall the queue). */
const MAX_CHARS = 200_000;

let highlighter: Promise<HighlighterCore> | null = null;
const loaded = new Map<string, Promise<boolean>>();
const queue: Job[] = [];
const cancelled = new Set<number>();
let busy = false;

function getHighlighter(): Promise<HighlighterCore> {
  highlighter ??= createHighlighterCore({ themes: [codadoTheme], langs: [], engine: createJavaScriptRegexEngine() });
  return highlighter;
}

function ensureLang(h: HighlighterCore, lang: string): Promise<boolean> {
  let p = loaded.get(lang);
  if (!p) {
    const load = Object.hasOwn(SHIKI_LANGS, lang) ? SHIKI_LANGS[lang] : undefined;
    p = load
      ? load()
          .then((m) => h.loadLanguage(m.default))
          .then(() => true)
      : Promise.resolve(false);
    // A failed grammar load is not cached: the next block retries.
    p.catch(() => loaded.delete(lang));
    loaded.set(lang, p);
  }
  return p;
}

const plain = (code: string) => code.split('\n').map((l) => [{ content: l }]);

async function run(job: Job): Promise<void> {
  try {
    if (job.code.length > MAX_CHARS) return postMessage({ id: job.id, lines: plain(job.code) });
    const h = await getHighlighter();
    if (!(await ensureLang(h, job.lang))) return postMessage({ id: job.id, lines: plain(job.code) });
    if (cancelled.delete(job.id)) return;
    const { tokens } = h.codeToTokens(job.code, { lang: job.lang, theme: 'codado' });
    postMessage({ id: job.id, lines: toHighlightLines(tokens) });
  } catch (e) {
    postMessage({ id: job.id, error: String(e) });
  }
}

async function pump(): Promise<void> {
  if (busy) return;
  busy = true;
  try {
    for (let job = queue.pop(); job; job = queue.pop()) {
      if (cancelled.delete(job.id)) continue;
      await run(job);
      // Yield between blocks so cancel messages are processed.
      await new Promise((r) => setTimeout(r, 0));
    }
  } finally {
    busy = false;
    // Cancels that arrived for jobs already finished would otherwise accumulate.
    if (!queue.length) cancelled.clear();
  }
}

self.onmessage = (e: MessageEvent<Request>) => {
  const d = e.data;
  if (d.type === 'hl') {
    queue.push({ id: d.id, code: d.code, lang: d.lang });
    void pump();
  } else {
    const i = queue.findIndex((j) => j.id === d.id);
    if (i >= 0) queue.splice(i, 1);
    else cancelled.add(d.id);
  }
};
