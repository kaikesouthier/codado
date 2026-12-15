/**
 * Display model for unified diffs (DESIGN.md §6.10 "Diff"): rows with old/new line numbers,
 * word-level highlights on paired removed/added lines, the new-side text (syntax-highlighted as
 * one block so tokens are right across lines) and split-view pairs. Pure. Lane "transcript".
 */
import { diffWordsWithSpace } from 'diff';
import type { HighlightToken } from '@/lib/highlight';
import { parseUnifiedDiff } from '@/lib/tools';
import { own } from '@/lib/own';

export type Mark = [start: number, end: number];

export interface DiffRow {
  kind: 'hunk' | 'add' | 'del' | 'ctx';
  text: string;
  oldNo: number | null;
  newNo: number | null;
  /** Changed character ranges (paired lines only). */
  marks: Mark[] | null;
  /** Line index into `newSide` (ctx / add rows) for syntax tokens. */
  newIndex: number | null;
}

export interface DiffModel {
  rows: DiffRow[];
  /** ctx + add lines joined: highlighted once, mapped back by `newIndex`. */
  newSide: string;
  added: number;
  removed: number;
}

/** Above this share of changed (non-space) characters a pair reads as a rewrite: no word marks. */
const REWRITE_RATIO = 0.4;
const MAX_WORD_DIFF_CHARS = 400;

function wordMarks(oldText: string, newText: string): { del: Mark[]; add: Mark[] } | null {
  if (oldText.length > MAX_WORD_DIFF_CHARS || newText.length > MAX_WORD_DIFF_CHARS) return null;
  const changes = diffWordsWithSpace(oldText, newText);
  const del: Mark[] = [];
  const add: Mark[] = [];
  let o = 0;
  let n = 0;
  let changed = 0;
  for (const c of changes) {
    const len = c.value.length;
    const solid = c.value.replace(/\s+/g, '').length;
    if (c.added) {
      add.push([n, n + len]);
      n += len;
      changed += solid;
    } else if (c.removed) {
      del.push([o, o + len]);
      o += len;
      changed += solid;
    } else {
      o += len;
      n += len;
    }
  }
  const total = Math.max(1, oldText.replace(/\s+/g, '').length + newText.replace(/\s+/g, '').length);
  if (changed / total > REWRITE_RATIO) return null;
  // Whitespace-only marks are noise.
  const keep = (text: string) => (m: Mark) => text.slice(m[0], m[1]).trim().length > 0;
  return { del: del.filter(keep(oldText)), add: add.filter(keep(newText)) };
}

export function buildDiffModel(diff: string): DiffModel {
  const lines = parseUnifiedDiff(diff).filter((l) => l.kind !== 'meta');
  const rows: DiffRow[] = [];
  const newSide: string[] = [];
  let added = 0;
  let removed = 0;
  for (const l of lines) {
    const row: DiffRow = { kind: l.kind as DiffRow['kind'], text: l.text, oldNo: l.oldNo, newNo: l.newNo, marks: null, newIndex: null };
    if (l.kind === 'ctx' || l.kind === 'add') {
      row.newIndex = newSide.length;
      newSide.push(l.text);
    }
    if (l.kind === 'add') added++;
    else if (l.kind === 'del') removed++;
    rows.push(row);
  }
  // Pair runs of removed lines with the added run right after them.
  for (let i = 0; i < rows.length; ) {
    if (rows[i]!.kind !== 'del') {
      i++;
      continue;
    }
    const delStart = i;
    while (i < rows.length && rows[i]!.kind === 'del') i++;
    const addStart = i;
    while (i < rows.length && rows[i]!.kind === 'add') i++;
    const pairs = Math.min(addStart - delStart, i - addStart);
    for (let k = 0; k < pairs; k++) {
      const d = rows[delStart + k]!;
      const a = rows[addStart + k]!;
      const m = wordMarks(d.text, a.text);
      if (m) {
        d.marks = m.del;
        a.marks = m.add;
      }
    }
  }
  return { rows, newSide: newSide.join('\n'), added, removed };
}

export interface SplitRow {
  kind: 'hunk' | 'pair';
  hunk?: DiffRow;
  left: DiffRow | null;
  right: DiffRow | null;
}

/** Side-by-side rows: context on both sides, removed runs left, added runs right. */
export function toSplitRows(rows: readonly DiffRow[]): SplitRow[] {
  const out: SplitRow[] = [];
  for (let i = 0; i < rows.length; ) {
    const r = rows[i]!;
    if (r.kind === 'hunk') {
      out.push({ kind: 'hunk', hunk: r, left: null, right: null });
      i++;
    } else if (r.kind === 'ctx') {
      out.push({ kind: 'pair', left: r, right: r });
      i++;
    } else {
      const dels: DiffRow[] = [];
      const adds: DiffRow[] = [];
      while (i < rows.length && rows[i]!.kind === 'del') dels.push(rows[i++]!);
      while (i < rows.length && rows[i]!.kind === 'add') adds.push(rows[i++]!);
      for (let k = 0; k < Math.max(dels.length, adds.length); k++) out.push({ kind: 'pair', left: dels[k] ?? null, right: adds[k] ?? null });
    }
  }
  return out;
}

export interface Segment extends HighlightToken {
  mark?: boolean;
}

/** Split syntax tokens at word-mark boundaries (marks are char ranges of the line). */
export function mergeMarks(tokens: readonly HighlightToken[] | null, text: string, marks: readonly Mark[] | null): Segment[] {
  const base: HighlightToken[] = tokens && tokens.length ? (tokens as HighlightToken[]) : [{ content: text }];
  if (!marks || !marks.length) return base;
  const out: Segment[] = [];
  let pos = 0;
  let mi = 0;
  for (const t of base) {
    let s = t.content;
    let start = pos;
    while (s.length) {
      while (mi < marks.length && marks[mi]![1] <= start) mi++;
      const m = marks[mi];
      let take: number;
      let marked = false;
      if (!m || m[0] >= start + s.length) take = s.length;
      else if (m[0] > start) take = m[0] - start;
      else {
        marked = true;
        take = Math.min(s.length, m[1] - start);
      }
      out.push(marked ? { ...t, content: s.slice(0, take), mark: true } : { ...t, content: s.slice(0, take) });
      s = s.slice(take);
      start += take;
    }
    pos += t.content.length;
  }
  return out;
}

const EXT_LANG: Record<string, string> = {
  rs: 'rust',
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  tsx: 'tsx',
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  jsx: 'jsx',
  py: 'python',
  toml: 'toml',
  json: 'json',
  jsonc: 'jsonc',
  md: 'markdown',
  css: 'css',
  html: 'html',
  go: 'go',
  sql: 'sql',
  sh: 'bash',
  bash: 'bash',
  zsh: 'bash',
  yml: 'yaml',
  yaml: 'yaml',
  c: 'c',
  h: 'c',
  cpp: 'cpp',
  cc: 'cpp',
  hpp: 'cpp',
  java: 'java',
  kt: 'kotlin',
  swift: 'swift',
  rb: 'ruby',
  php: 'php',
  lua: 'lua',
  zig: 'zig',
  xml: 'xml',
  ini: 'ini',
  ps1: 'powershell',
  diff: 'diff',
};

/** Shiki language for a file path ("crates/x/files.rs" → "rust"); "text" when unknown. */
export function langFromPath(path: string | null | undefined): string {
  if (!path) return 'text';
  const base = path.replace(/\\/g, '/').split('/').pop() ?? '';
  if (/^dockerfile/i.test(base)) return 'docker';
  const ext = base.includes('.') ? base.slice(base.lastIndexOf('.') + 1).toLowerCase() : '';
  return own(EXT_LANG, ext) ?? 'text';
}
