/**
 * Incremental streaming markdown (docs/research/frontend-perf.md §3.1, §7.5).
 *
 * The verified finished-block rule: a top-level block is final only when it is followed by at
 * least two more non-space blocks AND the stable prefix ends at a blank line; documents containing
 * link reference definitions are always fully re-lexed. With that rule the incremental token
 * stream equals a full `marked.lexer()` at every prefix (34k random-chunk checks in the research).
 * Final blocks are converted once and keep object identity; only the tail is re-lexed per frame.
 * Owner: data lane (contract: ./types.ts).
 */
import { Lexer, type Token, type Tokens } from 'marked';
import { own } from '../own';
import type { Block, Inline, ListItem, MarkdownState, ParseOptions, ParseResult, TableAlign } from './types';

const LINK_DEF = /^ {0,3}\[[^\]]+\]:/m;
const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})/;
const FENCE_LAST_LINE = /\n {0,3}(`{3,}|~{3,})[ \t]*\n?$/;

/** A fenced block's raw ends with a closing fence of the same character, at least as long as the opening one. */
export function fenceClosed(raw: string): boolean {
  const open = FENCE_OPEN.exec(raw);
  if (!open) return false;
  const close = FENCE_LAST_LINE.exec(raw);
  if (!close || close.index < open[0].length) return false;
  return close[1]![0] === open[1]![0] && close[1]!.length >= open[1]!.length;
}

/**
 * Does `text` contain a link reference definition? After an append only the new tail can complete
 * one (a new match must end in it), so the full scan runs only when the tail contains "]:".
 * `appended`: `text` extends `prev.src` (checked once per call by the caller).
 */
function hasLinkDef(text: string, prev: MarkdownState | null, appended: boolean): boolean {
  const n = prev?.defFree ?? 0;
  if (appended && n > 0 && n <= prev!.src.length && text.indexOf(']:', n - 1) < 0) return false;
  return LINK_DEF.test(text);
}

function lex(src: string): Token[] {
  return new Lexer({ gfm: true }).lex(src);
}

/**
 * An independent flat copy of `s`. marked's token strings are slices of the string they were lexed
 * from, and committed blocks live for the whole stream: lexing a slice of the full text would pin
 * each frame's flattened copy of the whole answer (memory growing with the square of its length).
 */
function detached(s: string): string {
  return (' ' + s).slice(1);
}

const ENTITY: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' };

/** marked keeps character references as written; React needs the decoded text. */
export function decodeEntities(s: string): string {
  if (s.indexOf('&') < 0) return s;
  return s.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (m, e: string) => {
    if (e[0] === '#') {
      const cp = e[1] === 'x' || e[1] === 'X' ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10);
      return Number.isFinite(cp) && cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : m;
    }
    return own(ENTITY, e.toLowerCase()) ?? m;
  });
}

function inlines(tokens: Token[] | undefined): Inline[] {
  if (!tokens) return [];
  const out: Inline[] = [];
  for (const t of tokens) {
    switch (t.type) {
      case 'text': {
        const tt = t as Tokens.Text;
        if (tt.tokens && tt.tokens.length) out.push(...inlines(tt.tokens));
        else out.push({ type: 'text', text: decodeEntities(tt.text) });
        break;
      }
      case 'escape':
        out.push({ type: 'text', text: (t as Tokens.Escape).text });
        break;
      case 'strong':
        out.push({ type: 'strong', children: inlines((t as Tokens.Strong).tokens) });
        break;
      case 'em':
        out.push({ type: 'em', children: inlines((t as Tokens.Em).tokens) });
        break;
      case 'del':
        out.push({ type: 'del', children: inlines((t as Tokens.Del).tokens) });
        break;
      case 'codespan':
        out.push({ type: 'code', text: decodeEntities((t as Tokens.Codespan).text) });
        break;
      case 'link': {
        const l = t as Tokens.Link;
        out.push({ type: 'link', href: l.href, title: l.title ?? null, children: inlines(l.tokens) });
        break;
      }
      case 'image': {
        const im = t as Tokens.Image;
        out.push({ type: 'image', src: im.href, alt: decodeEntities(im.text), title: im.title ?? null });
        break;
      }
      case 'br':
        out.push({ type: 'br' });
        break;
      case 'html':
        out.push({ type: 'html', text: (t as Tokens.HTML).text });
        break;
      default:
        if (typeof t.raw === 'string' && t.raw) out.push({ type: 'text', text: t.raw });
    }
  }
  return out;
}

function splitInfo(lang: string | undefined): { lang: string; meta: string } {
  const info = (lang ?? '').trim();
  const i = info.search(/\s/);
  return i < 0 ? { lang: info, meta: '' } : { lang: info.slice(0, i), meta: info.slice(i + 1).trim() };
}

/** Convert one block token. Returns null for tokens that render nothing (space, def). */
function toBlock(t: Token, key: string, final: boolean): Block | null {
  switch (t.type) {
    case 'space':
    case 'def':
      return null;
    case 'paragraph':
      return { type: 'paragraph', key, final, raw: t.raw, children: inlines((t as Tokens.Paragraph).tokens) };
    case 'text': {
      const tt = t as Tokens.Text;
      return { type: 'paragraph', key, final, raw: t.raw, children: tt.tokens ? inlines(tt.tokens) : [{ type: 'text', text: decodeEntities(tt.text) }] };
    }
    case 'heading': {
      const h = t as Tokens.Heading;
      return { type: 'heading', key, final, raw: t.raw, depth: Math.min(6, Math.max(1, h.depth)) as 1 | 2 | 3 | 4 | 5 | 6, children: inlines(h.tokens) };
    }
    case 'code': {
      const c = t as Tokens.Code;
      const { lang, meta } = splitInfo(c.lang);
      const closed = final || (c.codeBlockStyle !== 'indented' && fenceClosed(t.raw));
      return { type: 'code', key, final, raw: t.raw, lang, meta, text: c.text, closed };
    }
    case 'list': {
      const l = t as Tokens.List;
      const items: ListItem[] = l.items.map((it, i) => ({
        task: it.task,
        checked: !!it.checked,
        blocks: children(it.tokens, `${key}.${i}`, final),
      }));
      return { type: 'list', key, final, raw: t.raw, ordered: l.ordered, start: typeof l.start === 'number' ? l.start : 1, loose: l.loose, items };
    }
    case 'table': {
      const tb = t as Tokens.Table;
      return {
        type: 'table',
        key,
        final,
        raw: t.raw,
        align: tb.align as TableAlign[],
        header: tb.header.map((c) => inlines(c.tokens)),
        rows: tb.rows.map((r) => r.map((c) => inlines(c.tokens))),
      };
    }
    case 'blockquote':
      return { type: 'quote', key, final, raw: t.raw, blocks: children((t as Tokens.Blockquote).tokens, key, final) };
    case 'hr':
      return { type: 'rule', key, final, raw: t.raw };
    case 'html':
      return { type: 'html', key, final, raw: t.raw, text: (t as Tokens.HTML).text };
    default:
      return t.raw?.trim() ? { type: 'paragraph', key, final, raw: t.raw, children: [{ type: 'text', text: t.raw }] } : null;
  }
}

function children(tokens: Token[] | undefined, parentKey: string, final: boolean): Block[] {
  const out: Block[] = [];
  for (const t of tokens ?? []) {
    if (t.type === 'checkbox') continue;
    const b = toBlock(t, `${parentKey}.${out.length}`, final);
    if (b) out.push(b);
  }
  return out;
}

function convert(tokens: Token[], startIndex: number, final: boolean): Block[] {
  const out: Block[] = [];
  let i = startIndex;
  for (const t of tokens) {
    const b = toBlock(t, `b${i}`, final);
    if (b) {
      out.push(b);
      i++;
    }
  }
  return out;
}

const EMPTY_STATE: MarkdownState = { src: '', stableLen: 0, stable: [] };

/**
 * Parse `text` incrementally. Pass the previous result's `state` (or null). Appends reuse the
 * committed prefix; any non-append edit starts over. `{ final: true }` for finished text.
 */
export function parseIncremental(text: string, prev: MarkdownState | null, opts: ParseOptions = {}): ParseResult {
  if (opts.final) {
    const blocks = convert(lex(text), 0, true);
    return { blocks, state: { src: text, stableLen: text.length, stable: blocks } };
  }
  // One prefix comparison per call (it is O(length)): does `text` extend the previous source?
  const appended = !!prev && text.length >= prev.src.length && text.startsWith(prev.src);
  if (hasLinkDef(text, prev, appended)) {
    // Reference links need the whole document: re-lex everything, nothing is final.
    return { blocks: convert(lex(text), 0, false), state: { ...EMPTY_STATE, src: text } };
  }
  let st = prev ?? EMPTY_STATE;
  // The committed prefix is reused only after an append (any other edit starts over).
  if (st.stableLen > 0 && (!appended || text.length < st.stableLen)) st = EMPTY_STATE;

  const toks = lex(detached(text.slice(st.stableLen)));
  let seen = 0;
  let commit = 0;
  for (let i = toks.length - 1; i >= 0; i--) {
    if (toks[i]!.type !== 'space' && ++seen === 2) {
      commit = i;
      break;
    }
  }
  let len = 0;
  for (let i = 0; i < commit; i++) len += toks[i]!.raw.length;
  // The stable prefix must end at a blank line.
  while (commit > 0 && !text.startsWith('\n\n', st.stableLen + len - 2)) len -= toks[--commit]!.raw.length;

  const stable = commit > 0 ? st.stable.concat(convert(toks.slice(0, commit), st.stable.length, true)) : st.stable;
  const tail = convert(toks.slice(commit), stable.length, false);
  return { blocks: tail.length ? stable.concat(tail) : stable, state: { src: text, stableLen: st.stableLen + len, stable, defFree: text.length } };
}

/** Parse complete text (finished messages). Cache the result per Part object on the caller side. */
export function parseMarkdown(text: string): Block[] {
  return parseIncremental(text, null, { final: true }).blocks;
}

const parsedByOwner = new WeakMap<object, { text: string; blocks: Block[] }>();

/**
 * `parseMarkdown` cached per owner object (the store keeps a Part's identity while it is
 * unchanged, so remounted rows of finished messages never re-lex). Re-parses if the text differs.
 */
export function parseMarkdownCached(owner: object, text: string): Block[] {
  const hit = parsedByOwner.get(owner);
  if (hit && hit.text === text) return hit.blocks;
  const blocks = parseMarkdown(text);
  parsedByOwner.set(owner, { text, blocks });
  return blocks;
}

/**
 * Test/diagnostic helper: the non-incremental parse of `text` as a streaming tail (every block
 * non-final). `parseIncremental` must produce the same blocks, ignoring `final` and `closed`.
 */
export function parseFullStreaming(text: string): Block[] {
  return convert(lex(text), 0, false);
}
