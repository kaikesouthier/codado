/**
 * The canvas pane: what the agent is designing, live, beside the conversation. The page runs in a
 * sandboxed frame that main serves from the workspace (electron/canvas-files.ts) and reloads when
 * one of its files changes. Below it, every version the agent looked at. "Point" puts what the user
 * clicks in the page into the message they are writing. Where there is no live page (a development
 * server's page, a file outside the workspace, the web preview of this app) the last picture shows.
 */
import { Crosshair, FolderOpen, Maximize2, Minimize2, Palette, RotateCw, X } from 'lucide-react';
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from 'react';
import { useAttachmentUrl, useSession } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import type { AttachmentMeta, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { IconButton, Lightbox, Menu, Segmented, Tooltip, cx } from '../common';
import { clampPaneWidth, readPaneWidth, savePaneWidth } from '../browser/paneState';
import { ResizeHandle } from '../browser/BrowserPane';
import { draftKey } from '../composer/send';
import { useDesigns, usePickedDesign, type Design, type DesignLook, type DesignShot } from './canvasState';

/** How often the live page's files are looked at for changes. */
const POLL_MS = 700;

export interface Frame {
  width: number;
  height: number;
  /** Shown as a whole (a poster, a phone), not stretched to the pane's height. */
  whole: boolean;
}

const PRESETS: Record<string, Frame> = {
  desktop: { width: 1440, height: 900, whole: false },
  tablet: { width: 820, height: 1180, whole: false },
  phone: { width: 390, height: 844, whole: true },
};

/** The sizes offered: the three screens, plus what the agent last looked at when it is another. */
export function sizesOf(look: DesignLook | undefined): string[] {
  const own = (look?.shots ?? []).map((s) => s.size).filter((s) => !(s in PRESETS));
  return [...new Set([...own, ...Object.keys(PRESETS)])];
}

export function frameOf(size: string, look: DesignLook | undefined): Frame {
  const preset = PRESETS[size];
  if (preset) return preset;
  const shot = look?.shots.find((s) => s.size === size);
  const m = /^(\d+)x(\d+)$/.exec(size);
  return { width: m ? Number(m[1]) : (shot?.width ?? 1440), height: m ? Number(m[2]) : (shot?.height ?? 900), whole: true };
}

/** How a frame sits in the pane: its scale, and its height in its own pixels. */
export function place(f: Frame, paneW: number, paneH: number): { scale: number; height: number } {
  if (paneW <= 0 || paneH <= 0) return { scale: 1, height: f.height };
  const scale = f.whole ? Math.min(1, paneW / f.width, paneH / f.height) : Math.min(1, paneW / f.width);
  return { scale, height: f.whole ? f.height : Math.round(paneH / scale) };
}

const isAddress = (path: string) => /^https?:/i.test(path);
const nameOf = (path: string) => (isAddress(path) ? path.replace(/^https?:\/\//i, '') : (path.split(/[\\/]/).pop() ?? path));

const SIZE_LABEL: Record<string, string> = { desktop: 'Desktop', laptop: 'Laptop', tablet: 'Tablet', phone: 'Phone' };
const sizeLabel = (s: string) => SIZE_LABEL[s] ?? s.replace('x', ' × ');

/** What the user pointed at, as text for the message. */
export function pointedText(file: string, size: string, selector: string, text: string): string {
  const clean = (s: string, n: number) => s.replace(/[\u0000-\u001f`]+/g, ' ').trim().slice(0, n);
  const words = clean(text, 80);
  return `In ${file}${size in PRESETS && size !== 'desktop' ? ` on ${size}` : ''}, \`${clean(selector, 200)}\`${words ? ` ("${words}")` : ''}: `;
}

interface PageMessage {
  codado: 'canvas';
  type: string;
  selector?: unknown;
  text?: unknown;
  more?: unknown;
  x?: unknown;
  y?: unknown;
}

export interface CanvasPaneProps {
  sessionId: SessionId;
  onClose: () => void;
  /** Room the pane always leaves beside it, in px. */
  reserve: number;
}

export function CanvasPane({ sessionId, onClose, reserve }: CanvasPaneProps) {
  const cwd = useSession(sessionId)?.cwd ?? null;
  const designs = useDesigns(sessionId);
  const [design, setPicked] = usePickedDesign(sessionId, designs);
  const latest = design?.looks[design.looks.length - 1];

  const [width, setWidth] = useState(readPaneWidth);
  const [size, setSize] = useState<string | null>(null);
  useEffect(() => setSize(null), [design?.path]);
  const sizes = sizesOf(latest);
  const shown = size && sizes.includes(size) ? size : (latest?.shots[0]?.size ?? 'desktop');
  const offered = sizes.includes(shown) ? sizes : [shown, ...sizes];

  // A version the user looks back at; null = the page as it is now.
  const [version, setVersion] = useState<number | null>(null);
  useEffect(() => setVersion(null), [design?.path, design?.looks.length]);
  const old = design && version !== null ? design.looks[version] : undefined;

  const [reloads, setReloads] = useState(0);
  const live = useLivePage(design, cwd, reloads);
  const [pointing, setPointing] = useState(false);
  useEffect(() => setPointing(false), [live.url, old, shown]);

  const onWidth = (w: number, done: boolean) => {
    setWidth(w);
    if (done) savePaneWidth(clampPaneWidth(w));
  };
  const onPicked = useCallback(
    (selector: string, text: string, more: boolean) => {
      if (!more) setPointing(false);
      if (!design) return;
      const key = draftKey(sessionId);
      const cur = getUiValue<string>(key, '');
      setUiValue(key, `${cur}${cur && !cur.endsWith('\n') ? '\n' : ''}${pointedText(nameOf(design.path), shown, selector, text)}`);
      if (more) return;
      const box = document.querySelector<HTMLTextAreaElement>('[data-focus-zone$="-composer"] textarea, textarea[data-focus-zone$="-composer"]');
      box?.focus();
      requestAnimationFrame(() => box?.setSelectionRange(box.value.length, box.value.length));
    },
    [design, sessionId, shown],
  );

  // Over the whole window below the header, and back.
  const [large, setLarge] = useState(false);
  const expand = large ? 'Back beside the chat' : 'Fill the window';
  useEffect(() => {
    if (!large) return;
    const on = (e: globalThis.KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      e.preventDefault();
      setLarge(false);
    };
    window.addEventListener('keydown', on);
    return () => window.removeEventListener('keydown', on);
  }, [large]);

  const reveal = getBridge().kind === 'electron' && design && !isAddress(design.path);

  return (
    <aside
      aria-label="Canvas"
      data-focus-zone="canvas"
      style={large ? undefined : { width, maxWidth: `calc(100% - ${reserve}px)` }}
      className={cx('flex min-h-0 flex-col bg-app', large ? 'fixed inset-x-0 top-(--header-h) bottom-0 z-40' : 'relative min-w-72 shrink-0 border-l border-border-subtle')}
    >
      {large ? null : <ResizeHandle width={width} onWidth={onWidth} label="Resize the canvas" />}
      <div className="flex h-10.5 shrink-0 items-center gap-1 border-b border-border-subtle pr-1.5 pl-3">
        <div className="min-w-0 flex-1">
          {designs.length > 1 && design ? (
            <Menu
              trigger={
                <button type="button" title={design.path} className="-ml-1.5 block max-w-full truncate rounded-sm px-1.5 py-0.5 text-sm font-medium text-fg hover:bg-hover focus-visible:outline-2 focus-visible:outline-focus">
                  {nameOf(design.path)} <span aria-hidden className="text-fg-3">▾</span>
                </button>
              }
              items={designs.map((d) => ({ label: nameOf(d.path), checked: d.path === design.path, onSelect: () => setPicked(d.path) }))}
            />
          ) : (
            <span title={design?.path} className="block truncate text-sm font-medium text-fg">
              {design ? nameOf(design.path) : 'Canvas'}
            </span>
          )}
        </div>
        {design ? (
          <>
            {live.url && !old ? (
              <>
                <IconButton label={pointing ? 'Stop pointing' : 'Point at something to talk about it'} size={28} aria-pressed={pointing} onClick={() => setPointing((p) => !p)}>
                  <Crosshair size={15} strokeWidth={1.75} />
                </IconButton>
                <IconButton label="Reload" size={28} onClick={() => setReloads((n) => n + 1)}>
                  <RotateCw size={14} strokeWidth={1.75} />
                </IconButton>
              </>
            ) : null}
            {reveal ? (
              <IconButton label="Show the file in its folder" size={28} onClick={() => void getBridge().revealPath(design.path)}>
                <FolderOpen size={15} strokeWidth={1.75} />
              </IconButton>
            ) : null}
            <IconButton label={expand} size={28} aria-pressed={large} onClick={() => setLarge((l) => !l)}>
              {large ? <Minimize2 size={14} strokeWidth={1.75} /> : <Maximize2 size={14} strokeWidth={1.75} />}
            </IconButton>
          </>
        ) : null}
        <IconButton label="Close the canvas" shortcut="Ctrl Shift D" size={28} onClick={onClose}>
          <X size={15} strokeWidth={1.75} />
        </IconButton>
      </div>
      {design && (latest || live.url) ? (
        <>
          <div className="flex shrink-0 items-center gap-2 overflow-x-auto px-3 py-2">
            <Segmented label="Window size" value={shown} onChange={setSize} items={offered.map((s) => ({ value: s, label: sizeLabel(s) }))} />
            {pointing ? (
              <span role="status" className="truncate text-xs text-fg-2">
                Click what you want to talk about. Shift-click for several, Esc stops.
              </span>
            ) : null}
          </div>
          <Stage frame={frameOf(shown, latest)}>
            {(scale, height) =>
              live.url && !old ? (
                <LivePage key={live.url} url={live.url} version={live.version} frame={frameOf(shown, latest)} scale={scale} height={height} pointing={pointing} onPicked={onPicked} onStop={() => setPointing(false)} onEscape={() => setLarge(false)} />
              ) : !latest ? null : (
                <Pictures look={old ?? latest} size={shown} width={frameOf(shown, latest).width * scale} />
              )
            }
          </Stage>
          <Versions looks={design.looks} current={version} live={!!live.url} onPick={setVersion} />
        </>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 p-8 text-center text-sm text-fg-2">
          <Palette size={20} strokeWidth={1.5} aria-hidden className="text-fg-3" />
          <p className="max-w-64">{design ? (live.tried ? "This file can't be shown here: it is gone, or outside the session's folder." : 'Opening…') : "Ask for a page, a poster, a logo or a screen. It shows here while the agent works on it."}</p>
        </div>
      )}
    </aside>
  );
}

/** The live page's address, and a version that changes with its files. */
function useLivePage(design: Design | undefined, cwd: string | null, reloads: number): { url: string | null; version: string; tried: boolean } {
  const path = design && !isAddress(design.path) ? design.path : null;
  const [page, setPage] = useState<{ path: string; url: string; version: number } | null>(null);
  const [tried, setTried] = useState<string | null>(null);
  useEffect(() => {
    const show = getBridge().canvasShow;
    if (!path || !cwd || !show) {
      setTried(path);
      return setPage(null);
    }
    let on = true;
    show(path, cwd).then(
      (r) => on && setPage(r && { path, ...r }),
      () => on && setPage(null),
    ).finally(() => on && setTried(path));
    return () => {
      on = false;
    };
  }, [path, cwd]);
  const url = page && page.path === path ? page.url : null;
  useEffect(() => {
    const ask = getBridge().canvasVersion;
    if (!url || !ask) return;
    let pending = false;
    const timer = setInterval(() => {
      if (pending || document.hidden) return;
      pending = true;
      ask(url)
        .then((v) => {
          if (v !== null) setPage((p) => (p && p.url === url && p.version !== v ? { ...p, version: v } : p));
        })
        .catch(() => {})
        .finally(() => {
          pending = false;
        });
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [url]);
  return { url, version: `${reloads}.${page?.version ?? 0}`, tried: tried === path };
}

/** The area the design sits in; measures itself and says how large to draw it. */
function Stage({ frame, children }: { frame: Frame; children: (scale: number, height: number) => ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  const [box, setBox] = useState({ w: 0, h: 0 });
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setBox({ w: el.clientWidth - 24, h: el.clientHeight - 12 });
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const { scale, height } = place(frame, box.w, box.h);
  return (
    <div ref={ref} className="relative min-h-0 flex-1 overflow-auto bg-app px-3 pb-3">
      {children(scale, height)}
    </div>
  );
}

function LivePage({
  url,
  version,
  frame,
  scale,
  height,
  pointing,
  onPicked,
  onStop,
  onEscape,
}: {
  url: string;
  version: string;
  frame: Frame;
  scale: number;
  height: number;
  pointing: boolean;
  onPicked: (selector: string, text: string, more: boolean) => void;
  onStop: () => void;
  /** Esc pressed in the page, which did nothing with it. */
  onEscape: () => void;
}) {
  const ref = useRef<HTMLIFrameElement>(null);
  const scroll = useRef({ x: 0, y: 0 });
  const point = useRef(pointing);
  const say = (m: object) => ref.current?.contentWindow?.postMessage({ codado: 'canvas', ...m }, '*');
  useEffect(() => {
    point.current = pointing;
    say({ type: 'point', on: pointing });
    if (pointing) ref.current?.focus();
  }, [pointing]);
  // The page is another program's: only these messages count, and only text comes out of them.
  useEffect(() => {
    const on = (ev: MessageEvent) => {
      const m = ev.data as PageMessage | null;
      if (ev.source !== ref.current?.contentWindow || !m || m.codado !== 'canvas') return;
      if (m.type === 'ready') {
        if (scroll.current.y || scroll.current.x) say({ type: 'scroll', ...scroll.current });
        if (point.current) say({ type: 'point', on: true });
      } else if (m.type === 'scroll') scroll.current = { x: Number(m.x) || 0, y: Number(m.y) || 0 };
      else if (m.type === 'cancel') onStop();
      else if (m.type === 'escape') onEscape();
      else if (m.type === 'picked' && point.current && typeof m.selector === 'string') onPicked(m.selector, typeof m.text === 'string' ? m.text : '', m.more === true);
    };
    window.addEventListener('message', on);
    return () => window.removeEventListener('message', on);
  }, [onPicked, onStop, onEscape]);
  useKeptFocus(ref, point);
  // A change of the files loads the page again in place.
  const first = useRef(version);
  const n = useRef(0);
  if (first.current !== version) {
    first.current = version;
    n.current += 1;
  }
  return (
    <div className="mx-auto overflow-hidden rounded-md bg-white shadow-pop ring-1 ring-border-subtle" style={{ width: frame.width * scale, height: height * scale }}>
      <iframe
        ref={ref}
        title="The design, live"
        src={n.current ? `${url}${url.includes('?') ? '&' : '?'}v=${n.current}` : url}
        sandbox="allow-scripts allow-forms"
        referrerPolicy="no-referrer"
        style={{ width: frame.width, height, transform: `scale(${scale})`, transformOrigin: '0 0', border: 0, display: 'block', colorScheme: 'light' }}
      />
    </div>
  );
}

/**
 * A page that takes the keyboard by itself (`input.focus()` on load, so at every change of its
 * files) gives it back: whoever was typing goes on. A press in the page or Tab gives it for real.
 */
function useKeptFocus(ref: RefObject<HTMLIFrameElement | null>, pointing: RefObject<boolean>): void {
  useEffect(() => {
    let before: Element | null = document.activeElement;
    let typed = 0;
    let tabbed = 0;
    let over = false;
    const onFocus = (e: FocusEvent) => {
      if (e.target instanceof Element && e.target !== ref.current) before = e.target;
    };
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Tab') tabbed = Date.now();
      else typed = Date.now();
    };
    const onMove = (e: PointerEvent) => {
      over = e.target === ref.current;
    };
    const onBlur = () =>
      setTimeout(() => {
        const now = Date.now();
        if (!ref.current || document.activeElement !== ref.current || pointing.current || now - tabbed < 500) return;
        // The press itself is the page's alone to see: where the mouse is tells.
        if (over && now - typed > 1000) return;
        if (before instanceof HTMLElement && before.isConnected && before !== document.body) before.focus();
        else ref.current.blur();
      }, 0);
    document.addEventListener('focusin', onFocus);
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('pointerover', onMove, true);
    window.addEventListener('blur', onBlur);
    return () => {
      document.removeEventListener('focusin', onFocus);
      window.removeEventListener('keydown', onKey, true);
      window.removeEventListener('pointerover', onMove, true);
      window.removeEventListener('blur', onBlur);
    };
  }, [ref, pointing]);
}

/** The pictures of one look at a size (several when the whole page was taken). */
function Pictures({ look, size, width }: { look: DesignLook; size: string; width: number }) {
  const shots = look.shots.filter((s) => s.size === size);
  const list = shots.length ? shots : look.shots.filter((s) => s.size === look.shots[0]!.size);
  const [viewer, setViewer] = useState<number | null>(null);
  return (
    <div className="mx-auto" style={{ width }}>
      {list.map((s, i) => (
        // Pieces of one long page belong together; what a step showed stands on its own.
        <figure key={s.image.id} className={cx('m-0 overflow-hidden shadow-pop ring-1 ring-border-subtle', s.after ? 'mt-4 rounded-md' : 'first:rounded-t-md')} style={{ maxWidth: s.width }}>
          {s.after ? <figcaption className="truncate border-b border-border-subtle bg-raised px-2.5 py-1.5 text-xs text-fg-2">After {s.after}</figcaption> : null}
          <Picture shot={s} onOpen={() => setViewer(i)} />
        </figure>
      ))}
      {viewer !== null ? <Lightbox images={list.map((s) => s.image)} index={viewer} onIndexChange={setViewer} onClose={() => setViewer(null)} /> : null}
    </div>
  );
}

function Picture({ shot, onOpen }: { shot: DesignShot; onOpen: () => void }) {
  const url = useAttachmentUrl(shot.image);
  return (
    <button type="button" aria-label={`Open the picture at ${sizeLabel(shot.size)}${shot.after ? ` after ${shot.after}` : ''}`} onClick={onOpen} className="block w-full cursor-zoom-in bg-sunken focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus" style={{ aspectRatio: `${shot.width} / ${shot.height}` }}>
      {url ? <img src={url} alt="" draggable={false} className="block size-full" /> : null}
    </button>
  );
}

/** What the agent saw each time, oldest first, and the page as it is now. */
function Versions({ looks, current, live, onPick }: { looks: DesignLook[]; current: number | null; live: boolean; onPick: (i: number | null) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (ref.current) ref.current.scrollLeft = ref.current.scrollWidth;
  }, [looks.length]);
  if (looks.length < 2 && !(live && looks.length)) return null;
  const last = live ? looks.length : looks.length - 1;
  const at = current ?? last;
  const pick = (i: number) => onPick(i >= last ? null : Math.max(0, i));
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    e.preventDefault();
    const to = Math.min(last, Math.max(0, at + (e.key === 'ArrowRight' ? 1 : -1)));
    pick(to);
    ref.current?.querySelectorAll('button')[to]?.focus();
  };
  return (
    <div ref={ref} role="group" aria-label="Versions" onKeyDown={onKeyDown} className="flex shrink-0 items-end gap-2 overflow-x-auto border-t border-border-subtle px-3 py-2">
      {looks.map((l, i) => (
        <Tooltip key={l.callId} side="top" content={`Version ${i + 1}${l.problems ? `, ${l.problems} ${l.problems === 1 ? 'thing' : 'things'} to fix` : ''}`}>
          <button type="button" tabIndex={at === i ? 0 : -1} aria-label={`Version ${i + 1}`} aria-pressed={at === i} onClick={() => pick(i)} className={thumb(at === i)}>
            <Thumb image={l.shots[0]!.image} />
          </button>
        </Tooltip>
      ))}
      {live ? (
        <button type="button" tabIndex={at === last ? 0 : -1} aria-pressed={at === last} onClick={() => onPick(null)} className={cx(thumb(at === last), 'flex items-center justify-center gap-1.5 text-xs font-medium text-fg-2')}>
          <span aria-hidden className="size-1.5 rounded-full bg-st-running" />
          Live
        </button>
      ) : null}
    </div>
  );
}

const thumb = (on: boolean) =>
  cx('h-11 w-16 shrink-0 overflow-hidden rounded-sm bg-sunken focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus', on ? 'ring-2 ring-accent' : 'opacity-75 ring-1 ring-border hover:opacity-100');

function Thumb({ image }: { image: AttachmentMeta }) {
  const url = useAttachmentUrl(image);
  return url ? <img src={url} alt="" draggable={false} className="block size-full object-cover object-top" /> : null;
}
