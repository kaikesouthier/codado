/**
 * The Shiki side of highlighting, shared by the worker (./shiki.worker.ts) and tests: the `codado`
 * theme built from tokens.css (DESIGN.md §4.1 Syntax: --syn-fg, --syn-kw, --syn-fn, --syn-type,
 * --syn-str, --syn-num, --syn-macro, --syn-comment, --syn-punct, --syn-attr), the lazily loaded
 * grammars, and the conversion of Shiki tokens to the HighlightLines contract. Colors stay CSS
 * variables, so one result serves the dark (default) and the light theme. Owner: data lane.
 */
import type { LanguageInput, ThemedToken, ThemeRegistration } from 'shiki/core';
import type { HighlightLines, HighlightToken } from '../lib/highlight';

export const syn = (name: string): string => `var(--syn-${name})`;

/** Theme from tokens.css; every color is a `var(--syn-*)` so `[data-theme]` switches it for free. */
export const codadoTheme: ThemeRegistration = {
  name: 'codado',
  type: 'dark',
  fg: syn('fg'),
  bg: 'transparent',
  settings: [
    { settings: { foreground: syn('fg') } },
    { scope: ['comment', 'punctuation.definition.comment', 'string.comment'], settings: { foreground: syn('comment'), fontStyle: 'italic' } },
    {
      scope: ['keyword', 'storage', 'storage.type', 'storage.modifier', 'keyword.control', 'keyword.other', 'variable.language.this', 'variable.language.self'],
      settings: { foreground: syn('kw') },
    },
    { scope: ['entity.name.function', 'support.function', 'meta.function-call.generic', 'variable.function'], settings: { foreground: syn('fn') } },
    {
      scope: [
        'entity.name.type',
        'entity.name.class',
        'entity.name.struct',
        'entity.name.enum',
        'entity.name.interface',
        'entity.name.namespace',
        'support.type',
        'support.class',
        'entity.other.inherited-class',
        'storage.type.primitive',
        'support.type.primitive',
      ],
      settings: { foreground: syn('type') },
    },
    // Quotes are part of the string (not punctuation), like every mainstream theme.
    { scope: ['string', 'string.quoted', 'string.template', 'markup.inline.raw', 'punctuation.definition.string', 'string punctuation.definition.string'], settings: { foreground: syn('str') } },
    // `{}` / `${…}` placeholders inside strings.
    {
      scope: ['punctuation.definition.interpolation', 'punctuation.definition.template-expression', 'constant.other.placeholder', 'constant.character.format.placeholder'],
      settings: { foreground: syn('macro') },
    },
    { scope: ['constant.numeric', 'constant.language', 'constant.character', 'constant.other', 'support.constant'], settings: { foreground: syn('num') } },
    {
      scope: ['entity.name.function.macro', 'support.function.macro', 'meta.preprocessor', 'keyword.control.directive', 'entity.name.tag', 'meta.attribute.rust'],
      settings: { foreground: syn('macro') },
    },
    { scope: ['punctuation', 'meta.brace', 'keyword.operator', 'punctuation.separator', 'punctuation.terminator'], settings: { foreground: syn('punct') } },
    {
      scope: ['entity.other.attribute-name', 'meta.attribute', 'support.type.property-name', 'variable.other.property', 'meta.object-literal.key'],
      settings: { foreground: syn('attr') },
    },
    { scope: ['variable', 'variable.parameter', 'variable.other'], settings: { foreground: syn('fg') } },
    { scope: ['markup.heading', 'markup.bold'], settings: { fontStyle: 'bold' } },
    { scope: ['markup.italic'], settings: { fontStyle: 'italic' } },
    { scope: ['markup.inserted'], settings: { foreground: syn('str') } },
    { scope: ['markup.deleted'], settings: { foreground: syn('num') } },
  ],
};

type LangLoader = () => Promise<{ default: LanguageInput }>;

/** Grammars bundled as separate chunks, loaded on first use (ids as produced by `normalizeLang`). */
export const SHIKI_LANGS: Readonly<Record<string, LangLoader>> = {
  typescript: () => import('shiki/langs/typescript.mjs'),
  tsx: () => import('shiki/langs/tsx.mjs'),
  javascript: () => import('shiki/langs/javascript.mjs'),
  jsx: () => import('shiki/langs/jsx.mjs'),
  rust: () => import('shiki/langs/rust.mjs'),
  python: () => import('shiki/langs/python.mjs'),
  bash: () => import('shiki/langs/bash.mjs'),
  powershell: () => import('shiki/langs/powershell.mjs'),
  json: () => import('shiki/langs/json.mjs'),
  jsonc: () => import('shiki/langs/jsonc.mjs'),
  toml: () => import('shiki/langs/toml.mjs'),
  yaml: () => import('shiki/langs/yaml.mjs'),
  markdown: () => import('shiki/langs/markdown.mjs'),
  diff: () => import('shiki/langs/diff.mjs'),
  css: () => import('shiki/langs/css.mjs'),
  html: () => import('shiki/langs/html.mjs'),
  go: () => import('shiki/langs/go.mjs'),
  sql: () => import('shiki/langs/sql.mjs'),
  c: () => import('shiki/langs/c.mjs'),
  cpp: () => import('shiki/langs/cpp.mjs'),
  java: () => import('shiki/langs/java.mjs'),
  kotlin: () => import('shiki/langs/kotlin.mjs'),
  swift: () => import('shiki/langs/swift.mjs'),
  ruby: () => import('shiki/langs/ruby.mjs'),
  php: () => import('shiki/langs/php.mjs'),
  docker: () => import('shiki/langs/docker.mjs'),
  dockerfile: () => import('shiki/langs/docker.mjs'),
  xml: () => import('shiki/langs/xml.mjs'),
  ini: () => import('shiki/langs/ini.mjs'),
  lua: () => import('shiki/langs/lua.mjs'),
  zig: () => import('shiki/langs/zig.mjs'),
};

const FG = syn('fg');

/** Shiki tokens → the contract's lines: default-colored tokens inherit; adjacent same-style tokens merge. */
export function toHighlightLines(tokens: ThemedToken[][]): HighlightLines {
  return tokens.map((line) => {
    const out: HighlightToken[] = [];
    for (const t of line) {
      const color = t.color && t.color.toLowerCase() !== FG ? t.color : undefined;
      const style = t.fontStyle ?? 0;
      const italic = style > 0 && (style & 1) === 1 ? true : undefined;
      const bold = style > 0 && (style & 2) === 2 ? true : undefined;
      const prev = out[out.length - 1];
      if (prev && prev.color === color && prev.italic === italic && prev.bold === bold) {
        prev.content += t.content;
        continue;
      }
      const tok: HighlightToken = { content: t.content };
      if (color) tok.color = color;
      if (italic) tok.italic = true;
      if (bold) tok.bold = true;
      out.push(tok);
    }
    return out;
  });
}
