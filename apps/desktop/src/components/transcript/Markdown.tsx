import { Check, ImageIcon } from 'lucide-react';
import { createContext, memo, useContext, useMemo, useRef, useState, type MouseEvent, type ReactNode } from 'react';
import { dataUrlType, RASTER_DATA_TYPES, useLocalImage } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { own } from '@/lib/own';
import { parseIncremental, parseMarkdown, type Block, type Inline, type MarkdownState } from '@/lib/markdown';
import { pushToast } from '../app/toastStore';
import { designNamed, openDesign, useDesigns } from '../canvas/canvasState';
import { Lightbox, cx } from '../common';
import { CodeBlock } from './CodeBlock';
import { useTranscript } from './context';

export interface MarkdownProps {
  text: string;
  /** The text is still streaming: incremental parse, only the tail block re-renders. */
  streaming?: boolean;
  /** `muted`: UI sans 14 px in text-2 (expanded thinking, help text). */
  tone?: 'default' | 'muted';
  className?: string;
  /** Cache the finished parse per object (e.g. the Part); otherwise an LRU keyed by the text. */
  cacheKey?: object;
  /** Working directory to resolve relative image paths against. */
  cwd?: string;
}

const MarkdownCwdContext = createContext<string | undefined>(undefined);

const finalByText = new Map<string, Block[]>();
const finalByKey = new WeakMap<object, { text: string; blocks: Block[] }>();

function parseFinal(text: string, cacheKey?: object): Block[] {
  if (cacheKey) {
    const hit = finalByKey.get(cacheKey);
    if (hit && hit.text === text) return hit.blocks;
  }
  let b = finalByText.get(text);
  if (!b) {
    b = parseMarkdown(text);
    if (finalByText.size >= 400) finalByText.delete(finalByText.keys().next().value as string);
    finalByText.set(text, b);
  }
  if (cacheKey) finalByKey.set(cacheKey, { text, blocks: b });
  return b;
}

/**
 * Markdown → React elements (DESIGN.md §6.8): serif `--prose-size`/`--lh-prose`; headings in the
 * UI sans; text-3 list markers; inline code chips; code blocks with Shiki tokens once closed;
 * tables with right-aligned tabular numbers and inline share bars. Model text is untrusted: raw
 * HTML renders as text, links open in the OS browser (bridge.openExternal), remote images are
 * never fetched. While streaming only the tail block re-parses (frontend-perf §7.5).
 */
export function Markdown({ text, streaming = false, tone = 'default', className, cacheKey, cwd }: MarkdownProps) {
  const transcriptCtx = useTranscript();
  const activeCwd = cwd ?? transcriptCtx?.cwd;
  const state = useRef<MarkdownState | null>(null);
  const blocks = useMemo(() => {
    if (!streaming) {
      state.current = null;
      return parseFinal(text, cacheKey);
    }
    const r = parseIncremental(text, state.current);
    state.current = r.state;
    return r.blocks;
  }, [text, streaming, cacheKey]);
  return (
    <MarkdownCwdContext.Provider value={activeCwd}>
      <div className={cx('tx-prose', tone === 'muted' && 'tx-prose-muted', className)}>
        {blocks.map((b) => (
          <MemoBlock key={b.key} block={b} />
        ))}
      </div>
    </MarkdownCwdContext.Provider>
  );
}

const MemoBlock = memo(function MemoBlock({ block }: { block: Block }) {
  return <BlockView block={block} />;
});

function BlockView({ block: b }: { block: Block }): ReactNode {
  switch (b.type) {
    case 'paragraph':
      return <p>{inlines(b.children)}</p>;
    case 'heading': {
      const Tag = b.depth === 1 ? 'h1' : b.depth === 2 ? 'h2' : b.depth === 3 ? 'h3' : 'h4';
      return <Tag className={`tx-h tx-h${Math.min(b.depth, 4)}`}>{inlines(b.children)}</Tag>;
    }
    case 'list': {
      const Tag = b.ordered ? 'ol' : 'ul';
      const task = b.items.some((it) => it.task);
      return (
        <Tag className={cx(b.loose && 'tx-loose', task && 'tx-tasks')} start={b.ordered && b.start !== 1 ? b.start : undefined}>
          {b.items.map((it, i) => (
            <li key={i} className={it.task ? 'tx-task' : undefined}>
              {it.task ? (
                <span className={cx('tx-check', it.checked && 'is-on')} role="img" aria-label={it.checked ? 'Done' : 'Not done'}>
                  {it.checked ? <Check size={11} strokeWidth={2.5} /> : null}
                </span>
              ) : null}
              {it.blocks.map((c) => (
                <BlockView key={c.key} block={c} />
              ))}
            </li>
          ))}
        </Tag>
      );
    }
    case 'code':
      return <CodeBlock lang={b.lang} meta={b.meta} code={b.text} closed={b.closed} />;
    case 'table':
      return <TableView block={b} />;
    case 'quote':
      return (
        <blockquote>
          {b.blocks.map((c) => (
            <BlockView key={c.key} block={c} />
          ))}
        </blockquote>
      );
    case 'rule':
      return <hr />;
    case 'html':
      // Raw HTML from the model is shown as text, never parsed.
      return <p className="tx-md-html">{b.text}</p>;
  }
}

// ---------------------------------------------------------------------------------------------
// tables

const NUMERIC = /^[-+−]?[$€£]?\d[\d,.]*\s?(%|ms|s|m|h|k|M|KB|MB|GB|x|×)?$/;
const PERCENT = /^(\d+(?:\.\d+)?)\s?%$/;

function plainText(list: Inline[]): string {
  let s = '';
  for (const n of list) {
    if (n.type === 'text' || n.type === 'code' || n.type === 'html') s += n.text;
    else if (n.type === 'strong' || n.type === 'em' || n.type === 'del' || n.type === 'link') s += plainText(n.children);
  }
  return s;
}

type TableBlock = Extract<Block, { type: 'table' }>;

function TableView({ block: b }: { block: TableBlock }) {
  // Numeric columns align right with tabular figures; an all-percent column gets inline bars.
  const cols = b.header.length;
  const meta = useMemo(() => {
    const out: Array<{ align: 'left' | 'center' | 'right'; bars: number[] | null }> = [];
    for (let c = 0; c < cols; c++) {
      const texts = b.rows.map((r) => plainText(r[c] ?? []).trim()).filter(Boolean);
      const numeric = texts.length > 0 && texts.every((t) => NUMERIC.test(t));
      const pct = texts.length > 1 && texts.length === b.rows.length && texts.every((t) => PERCENT.test(t)) ? texts.map((t) => Number(PERCENT.exec(t)![1])) : null;
      const al = b.align[c];
      out.push({ align: al ?? (numeric ? 'right' : 'left'), bars: pct });
    }
    return out;
  }, [b, cols]);
  return (
    <div className="tx-table-wrap">
      <table className="tx-table">
        <thead>
          <tr>
            {b.header.map((h, i) => (
              <th key={i} className={alignClass(meta[i]?.align)} style={meta[i]?.bars ? { width: 180 } : undefined}>
                {inlines(h)}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {b.rows.map((r, ri) => (
            <tr key={ri}>
              {r.map((c, ci) => {
                const m = meta[ci];
                const bars = m?.bars;
                const max = bars ? Math.max(...bars, 1) : 1;
                return (
                  <td key={ci} className={alignClass(m?.align)}>
                    {bars ? <span className="tx-bar" aria-hidden style={{ width: Math.max(2, Math.round((bars[ri]! / max) * 100)) }} /> : null}
                    {inlines(c)}
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function alignClass(a: 'left' | 'center' | 'right' | undefined): string | undefined {
  return a === 'right' ? 'tx-r' : a === 'center' ? 'tx-c' : undefined;
}

// ---------------------------------------------------------------------------------------------
// inlines

function isWebUrl(href: string): boolean {
  return /^https?:\/\//i.test(href);
}

/** The host a web link goes to, in its ASCII form (a look-alike IDN shows as `xn--…`); null when it has none. */
export function linkHost(href: string): string | null {
  try {
    return new URL(href).host || null;
  } catch {
    return null;
  }
}

/** A link's tooltip: the model's title, if any, never in place of the address. */
function linkTitle(title: string | null | undefined, href: string): string {
  return title && title !== href ? `${title}\n${href}` : href;
}

/** Links the shell hands to the OS: http(s) with a host, and mailto (electron/platform.ts `safeExternalUrl`). */
export function isOpenableLink(href: string): boolean {
  try {
    const u = new URL(href);
    if (u.protocol === 'http:' || u.protocol === 'https:') return !!u.hostname;
    return u.protocol === 'mailto:';
  } catch {
    return false;
  }
}

/** A link the bridge did not open says why (E-15), instead of a click that does nothing. */
export function linkNotOpened(href: string): void {
  const shown = href.length > 120 ? `${href.slice(0, 119)}…` : href;
  const copy = { label: 'Copy link', onClick: () => void navigator.clipboard?.writeText(href).catch(() => {}) };
  if (isOpenableLink(href)) {
    pushToast({ kind: 'info', key: 'link-not-opened', title: "Couldn't open the link", body: shown, actions: [copy], ttl: 6000 });
    return;
  }
  pushToast({
    kind: 'info',
    key: 'link-not-opened',
    title: 'Link not opened',
    body: `codado opens only web (http, https) and mailto links: ${shown}`,
    actions: [copy],
    ttl: 6000,
  });
}

/** Open a link in the OS browser (web and mailto only; anything else says why). Shared with tool previews. */
export function openLink(e: MouseEvent, href: string) {
  e.preventDefault();
  e.stopPropagation();
  if (!href || href.startsWith('#')) return;
  // The bridge opens web and mailto links in the OS (main refuses every other scheme) and
  // resolves false when it did not open one.
  void getBridge()
    .openExternal(href)
    .then(
      (opened) => {
        if (!opened) linkNotOpened(href);
      },
      () => linkNotOpened(href),
    );
}

export function InlineCode({ text }: { text: string }) {
  return <code className={cx('tx-code', text.length > 40 && 'is-long')}>{text}</code>;
}

/** A page or drawing named in an answer: opens in the canvas when it is one of the session's designs. */
function DesignName({ text }: { text: string }) {
  const { sessionId } = useTranscript();
  const design = designNamed(text, useDesigns(sessionId));
  if (!sessionId || !design) return <InlineCode text={text} />;
  return (
    <button type="button" className="tx-design-name" title="Open in the canvas" onClick={() => openDesign(sessionId, design.path)}>
      <InlineCode text={text} />
    </button>
  );
}

/** `inLink`: inside a link's text, where an image is part of the link (its click opens the link only). */
export function inlines(list: Inline[], inLink = false): ReactNode[] {
  return list.map((n, i) => {
    switch (n.type) {
      case 'text':
        return n.text;
      case 'strong':
        return <strong key={i}>{inlines(n.children, inLink)}</strong>;
      case 'em':
        return <em key={i}>{inlines(n.children, inLink)}</em>;
      case 'del':
        return <del key={i}>{inlines(n.children, inLink)}</del>;
      case 'code':
        return !inLink && /^[^\s<>|*?]+\.(?:html?|svg)$/i.test(n.text) ? <DesignName key={i} text={n.text} /> : <InlineCode key={i} text={n.text} />;
      case 'link':
        return (
          <a key={i} href={n.href} title={linkTitle(n.title, n.href)} onClick={(e) => openLink(e, n.href)} onAuxClick={(e) => openLink(e, n.href)} className="tx-link">
            {inlines(n.children, true)}
          </a>
        );
      case 'image':
        return <MarkdownImage key={i} src={n.src} alt={n.alt} title={n.title} inLink={inLink} />;
      case 'br':
        return <br key={i} />;
      case 'html':
        return n.text;
    }
  });
}

/**
 * The file name Save suggests: the source's own name (with its extension), else the alt text plus
 * the data URL's type (only raster `data:` URLs are shown, `RASTER_DATA_TYPES`, so the extension
 * always matches the bytes).
 */
export function imageFileName(src: string, realPath: string | null, alt?: string): string {
  if (/^data:/i.test(src)) {
    const mime = dataUrlType(src) ?? '';
    const base = (alt || 'image').replace(/[\\/:*?"<>|]+/g, ' ').trim().slice(0, 80) || 'image';
    return `${base}.${own(RASTER_DATA_TYPES, mime) ?? 'png'}`;
  }
  const fromPath = realPath ?? decodePercent(src.split(/[?#]/)[0] ?? '');
  return fromPath.split(/[\\/]/).pop() || 'image.png';
}

/** `my%20shot.png` → `my shot.png`; text that is not valid percent-encoding stays as written. */
function decodePercent(s: string): string {
  if (!s.includes('%')) return s;
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

/**
 * A markdown image: web URLs are never fetched (a link with the alt text); a local path is read
 * through the bridge (inside the session's workspace only; see `useLocalImage`) and opens the
 * lightbox on click; anything refused shows as its alt text. Inside a link the image is part of
 * the link: no lightbox button, its click opens the link.
 */
export function MarkdownImage({ src, alt, title, cwd: directCwd, inLink = false }: { src: string; alt?: string; title?: string | null; cwd?: string; inLink?: boolean }) {
  const contextCwd = useContext(MarkdownCwdContext);
  const cwd = directCwd ?? contextCwd;
  const isWeb = isWebUrl(src);
  const local = useLocalImage(isWeb ? null : src, cwd);
  const [viewer, setViewer] = useState(false);

  if (isWeb) {
    // The label is the model's alt text, so the chip also names the host a click opens.
    const host = linkHost(src);
    return inLink ? (
      <span className="tx-img-link" title={linkTitle(title, src)}>
        <ImageIcon size={12} strokeWidth={1.75} aria-hidden />
        {alt || 'image'}
      </span>
    ) : (
      <a href={src} title={linkTitle(title, src)} onClick={(e) => openLink(e, src)} className="tx-img-link">
        <ImageIcon size={12} strokeWidth={1.75} aria-hidden />
        {alt || 'image'}
        {host ? <span className="tx-img-host">{host}</span> : null}
      </a>
    );
  }

  if (!local) {
    // A data: URL that is not shown (SVG, …) is not worth printing whole.
    const shown = /^data:/i.test(src) ? (dataUrlType(src) ?? 'image') : src;
    return (
      <span className="tx-img-link" title={shown}>
        <ImageIcon size={12} strokeWidth={1.75} aria-hidden />
        {alt || shown}
      </span>
    );
  }

  const name = alt || title || imageFileName(src, local.path) || 'image';
  if (inLink) return <img src={local.url} alt={alt || name} className="tx-md-image is-inline" decoding="async" />;

  return (
    <>
      <span className="tx-md-image-wrap">
        <button type="button" className="tx-md-image-btn" onClick={() => setViewer(true)} title={title ?? `${name} (click to expand)`}>
          <img src={local.url} alt={alt || name} className="tx-md-image" decoding="async" />
        </button>
        {alt ? <span className="tx-md-image-caption">{alt}</span> : null}
      </span>
      {viewer ? <Lightbox src={local.url} title={name} sourcePath={local.path} downloadName={imageFileName(src, local.path, alt)} onClose={() => setViewer(false)} /> : null}
    </>
  );
}
