/**
 * ANSI → styled segments for terminal output (DESIGN.md §4.1 "Terminal"). SGR colors map onto the
 * --term-* tokens: bright variants share the token, bold = 700, black/white map to fg/dim so
 * nothing disappears in either theme, 256-color and truecolor clamp to the nearest token, and
 * backgrounds are dropped. Other escape sequences (cursor moves, OSC titles) are stripped, and a
 * carriage return keeps only what was written last on the line (progress bars). Pure.
 * Lane "transcript".
 */

export type TermColor = 'fg' | 'dim' | 'green' | 'red' | 'yellow' | 'blue' | 'magenta' | 'cyan';

export interface TermSpan {
  text: string;
  color?: TermColor;
  bold?: boolean;
  italic?: boolean;
}

export type TermLine = TermSpan[];

// eslint-disable-next-line no-control-regex
const ESC_ANY = /\x1b/;
// eslint-disable-next-line no-control-regex
const OSC = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;
// eslint-disable-next-line no-control-regex
const CSI = /\x1b\[([0-9;?]*)([@-~])/g;
// eslint-disable-next-line no-control-regex
const OTHER_ESC = /\x1b[@-Z\\-_]|[\x00-\x08\x0b\x0c\x0e-\x1a\x1c-\x1f\x7f]/g;

const BASIC: TermColor[] = ['fg', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'dim'];

/** Reference RGB of each token (dark palette) for clamping 256-color / truecolor. */
const RGB: Array<[TermColor, number, number, number]> = [
  ['red', 240, 137, 124],
  ['green', 132, 207, 152],
  ['yellow', 232, 192, 110],
  ['blue', 163, 176, 247],
  ['magenta', 212, 160, 232],
  ['cyan', 127, 207, 214],
  ['fg', 220, 215, 206],
  ['dim', 142, 136, 125],
];

function nearest(r: number, g: number, b: number): TermColor {
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  // Grays: bright → fg, dark → dim.
  if (max - min < 24) return max > 150 ? 'fg' : 'dim';
  let best: TermColor = 'fg';
  let bestD = Infinity;
  for (const [name, R, G, B] of RGB) {
    if (name === 'fg' || name === 'dim') continue;
    const d = (r - R) ** 2 + (g - G) ** 2 + (b - B) ** 2;
    if (d < bestD) {
      bestD = d;
      best = name;
    }
  }
  return best;
}

function color256(n: number): TermColor {
  if (n < 8) return BASIC[n]!;
  if (n < 16) return BASIC[n - 8]!;
  if (n >= 232) return n >= 244 ? 'fg' : 'dim';
  const i = n - 16;
  const v = (c: number) => (c === 0 ? 0 : 55 + c * 40);
  return nearest(v(Math.floor(i / 36)), v(Math.floor(i / 6) % 6), v(i % 6));
}

interface Sgr {
  color?: TermColor;
  bold?: boolean;
  dim?: boolean;
  italic?: boolean;
}

function applySgr(state: Sgr, params: string): Sgr {
  const codes = params === '' ? [0] : params.split(';').map((x) => (x === '' ? 0 : Number(x)));
  const s: Sgr = { ...state };
  for (let i = 0; i < codes.length; i++) {
    const c = codes[i]!;
    if (c === 0) {
      delete s.color;
      delete s.bold;
      delete s.dim;
      delete s.italic;
    } else if (c === 1) s.bold = true;
    else if (c === 2) s.dim = true;
    else if (c === 3) s.italic = true;
    else if (c === 22) {
      delete s.bold;
      delete s.dim;
    } else if (c === 23) delete s.italic;
    else if (c >= 30 && c <= 37) s.color = BASIC[c - 30];
    else if (c >= 90 && c <= 97) s.color = BASIC[c - 90];
    else if (c === 39) delete s.color;
    else if (c === 38 || c === 48) {
      const mode = codes[i + 1];
      if (mode === 5) {
        if (c === 38) s.color = color256(codes[i + 2] ?? 7);
        i += 2;
      } else if (mode === 2) {
        if (c === 38) s.color = nearest(codes[i + 2] ?? 0, codes[i + 3] ?? 0, codes[i + 4] ?? 0);
        i += 4;
      }
    }
    // 40–47, 100–107 (backgrounds), 4 (underline), 5 (blink)…: dropped.
  }
  return s;
}

function toSpan(text: string, s: Sgr): TermSpan {
  const span: TermSpan = { text };
  const color = s.dim && !s.color ? 'dim' : s.color;
  if (color) span.color = color;
  if (s.bold) span.bold = true;
  if (s.italic) span.italic = true;
  return span;
}

/** Collapse `\r` overwrites: the text after the last carriage return wins (CRLF is a newline). */
function resolveCR(line: string): string {
  if (line.indexOf('\r') < 0) return line;
  const segs = line.split('\r');
  let out = '';
  for (const seg of segs) out = seg + out.slice(seg.length);
  return out;
}

/** Split output into lines (no trailing empty line), resolving carriage returns. */
export function splitLines(text: string): string[] {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
  return lines.map(resolveCR);
}

export function hasAnsi(text: string): boolean {
  return ESC_ANY.test(text);
}

/** Parse lines with SGR state carried across lines. */
export function parseAnsiLines(lines: readonly string[]): TermLine[] {
  let state: Sgr = {};
  const out: TermLine[] = [];
  for (const raw of lines) {
    const line = raw.replace(OSC, '');
    const spans: TermSpan[] = [];
    let last = 0;
    CSI.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = CSI.exec(line))) {
      if (m.index > last) {
        const t = line.slice(last, m.index).replace(OTHER_ESC, '');
        if (t) spans.push(toSpan(t, state));
      }
      if (m[2] === 'm') state = applySgr(state, m[1] ?? '');
      last = m.index + m[0].length;
    }
    const rest = line.slice(last).replace(OTHER_ESC, '');
    if (rest) spans.push(toSpan(rest, state));
    out.push(spans);
  }
  return out;
}

/**
 * Light colorizer for plain (non-TTY) output of common tools, so a captured `cargo test` or
 * Playwright run reads like a terminal: "ok"/"✓" green, "FAILED"/"error"/panics red,
 * "warning" yellow. Only used when the output has no ANSI codes of its own.
 */
interface Rule {
  re: RegExp;
  color: TermColor;
  bold?: boolean;
  /** 'line' colors the whole line; 'word' colors capture 2 (capture 1 is the prefix). */
  mode: 'line' | 'word';
}

const RULES: Rule[] = [
  { re: /^(?:error(?:\[[A-Z]\d+\])?\b|thread '.*' panicked|FAIL(?:ED)?\b|✗ |× )/, color: 'red', mode: 'line' },
  { re: /^warning(?:\[[^\]]*\])?:/, color: 'yellow', mode: 'line' },
  { re: /^(.*\.\.\. )(ok)$/, color: 'green', mode: 'word' },
  { re: /^(.*\.\.\. )(FAILED|failed)$/, color: 'red', bold: true, mode: 'word' },
  { re: /^(.*\.\.\. )(ignored)$/, color: 'yellow', mode: 'word' },
  { re: /^(test result: )(ok)\b/, color: 'green', mode: 'word' },
  { re: /^(test result: )(FAILED)\b/, color: 'red', bold: true, mode: 'word' },
  { re: /^(\s*)(✓|✔|√)/, color: 'green', mode: 'word' },
  { re: /^(\s*)(✘|✗|×)/, color: 'red', mode: 'word' },
];

export function colorizePlain(line: string): TermLine {
  for (const { re, color, bold, mode } of RULES) {
    const m = re.exec(line);
    if (!m) continue;
    if (mode === 'line') return [{ text: line, color }];
    const pre = m[1] ?? '';
    const hit = m[2] ?? '';
    const out: TermLine = [];
    if (pre) out.push({ text: pre });
    out.push(bold ? { text: hit, color, bold: true } : { text: hit, color });
    const rest = line.slice(pre.length + hit.length);
    if (rest) out.push({ text: rest });
    return out;
  }
  return line ? [{ text: line }] : [];
}

/** Parse a block of lines for display (ANSI when present, else the plain colorizer). */
export function parseTerminal(lines: readonly string[], ansi: boolean): TermLine[] {
  return ansi ? parseAnsiLines(lines) : lines.map(colorizePlain);
}

/** Text without escape sequences (Copy, char counts). */
export function stripAnsi(text: string): string {
  if (!hasAnsi(text)) return text;
  return text.replace(OSC, '').replace(CSI, '').replace(OTHER_ESC, '');
}
