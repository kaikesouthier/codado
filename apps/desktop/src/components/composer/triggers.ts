/**
 * Composer popover triggers (pure; unit-tested). `@` opens the file mention popover for the token
 * before the caret; `/` opens the command popover while the draft is a single `/word`.
 */
import type { FileSearchState } from '@/lib/search';

export interface MentionTrigger {
  /** Index of the `@`. */
  start: number;
  /** Text typed after the `@` (may be empty). */
  query: string;
}

/**
 * The @ popover reads "Searching…" until results for exactly `query` have settled: while the
 * search loads or shows provisional rows, and also before it started (idle, or still another
 * query's state in the render before the search effect runs). Enter and Tab then never send.
 */
export function isMentionPending(files: Pick<FileSearchState, 'status' | 'query' | 'provisional'>, query: string): boolean {
  if (files.provisional || files.query !== query) return true;
  return files.status !== 'ready' && files.status !== 'error' && files.status !== 'unsupported';
}

/** `@query` right before the caret, at the start or after whitespace / an opening bracket. */
export function detectMention(text: string, caret: number): MentionTrigger | null {
  const before = text.slice(0, caret);
  const m = /(^|[\s([{"'`])@([^\s@]*)$/.exec(before);
  if (!m) return null;
  return { start: before.length - m[2]!.length - 1, query: m[2]! };
}

/** Replace the `@query` token with `@path ` and return the new text and caret. */
export function applyMention(text: string, caret: number, trigger: MentionTrigger, path: string): { text: string; caret: number } {
  const needsQuote = /\s/.test(path);
  const token = needsQuote ? `@"${path}"` : `@${path}`;
  const after = text.slice(caret);
  const sep = after.startsWith(' ') ? '' : ' ';
  const next = `${text.slice(0, trigger.start)}${token}${sep}${after}`;
  return { text: next, caret: trigger.start + token.length + 1 };
}

/** `/word` (or `/server:prompt`) as the whole draft up to the caret (commands only make sense as the first token). */
export function detectSlash(text: string, caret: number): { query: string } | null {
  const before = text.slice(0, caret);
  const m = /^\/([\w:.-]*)$/.exec(before);
  if (!m) return null;
  if (text.slice(caret).trim()) return null;
  return { query: m[1]!.toLowerCase() };
}

/** Fuzzy subsequence score (higher is better; -1 = no match). Basename matches weigh more. */
export function fuzzyScore(candidate: string, query: string): number {
  if (!query) return 0;
  const c = candidate.toLowerCase();
  const q = query.toLowerCase();
  const direct = c.indexOf(q);
  if (direct >= 0) return 1000 - direct - (c.length - q.length) * 0.01;
  let ci = 0;
  let score = 0;
  let run = 0;
  for (const ch of q) {
    const i = c.indexOf(ch, ci);
    if (i < 0) return -1;
    run = i === ci ? run + 1 : 0;
    score += 1 + run * 2 - (i - ci) * 0.05;
    ci = i + 1;
  }
  return score;
}
