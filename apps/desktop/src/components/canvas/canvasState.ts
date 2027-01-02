/**
 * The canvas pane's state (docs/CANVAS_PLAN.md): open or not, and what the session's agent has
 * designed, read from its `canvas` calls and the pages and drawings it wrote. Opens by itself the first time the agent looks at a
 * design in the focused session.
 */
import { useEffect, useRef } from 'react';
import { useActivity, useServerEvents, useStoreValue } from '@/lib/api';
import { store } from '@/lib/store/store';
import type { AttachmentMeta, Event, Message, SessionId, ToolCallPart } from '@/lib/protocol/types';
import { metadataOf, parseToolInput } from '@/lib/tools';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { BROWSER_PANE_KEY, CANVAS_PANE_KEY } from '../browser/paneState';

/** One picture of a look. */
export interface DesignShot {
  /** "desktop", "phone", "1080x1350". */
  size: string;
  width: number;
  height: number;
  /** The step it was taken after ("click .menu"). */
  after?: string;
  image: AttachmentMeta;
}

/** One look of the agent at a design. */
export interface DesignLook {
  callId: string;
  shots: DesignShot[];
  problems: number;
}

export interface Design {
  /** The file, or a development page's address. */
  path: string;
  title: string;
  /** Empty for a page the agent wrote and never looked at. */
  looks: DesignLook[];
  /** When its last look was, counted over the conversation's looks; 0: never. */
  lookedAt: number;
}

interface CanvasMetadata {
  canvas?: { path?: unknown; title?: unknown; problems?: unknown; shots?: unknown };
}

/** The look a finished `canvas` call took, or null (its guide, an error). */
export function lookOf(part: ToolCallPart): { path: string; title: string; look: DesignLook } | null {
  if (part.name !== 'canvas' || part.state !== 'completed' || !part.output) return null;
  const md = metadataOf<CanvasMetadata>(part).canvas;
  if (!md || typeof md.path !== 'string' || !Array.isArray(md.shots)) return null;
  const images = new Map(part.output.attachments.map((a) => [a.id as string, a]));
  const shots: DesignShot[] = [];
  for (const s of md.shots as Array<Record<string, unknown>>) {
    const image = images.get(String(s?.attachment_id));
    if (image && typeof s.size === 'string' && typeof s.width === 'number' && typeof s.height === 'number') shots.push({ size: s.size, width: s.width, height: s.height, image, ...(typeof s.after === 'string' ? { after: s.after } : {}) });
  }
  if (!shots.length) return null;
  return { path: md.path, title: typeof md.title === 'string' ? md.title : '', look: { callId: part.call_id, shots, problems: typeof md.problems === 'number' ? md.problems : 0 } };
}

/**
 * `raw` as an absolute path in the session's folder, or null when it is outside it or hidden there:
 * the canvas refuses those (electron/canvas-files.ts, which also follows links). Only the spelling
 * is looked at. An agent in a git worktree has that as its session's folder.
 */
function inFolder(raw: string, cwd: string): string | null {
  const win = /^[a-z]:[\\/]/i.test(cwd);
  const slashes = (p: string) => (win ? p.replace(/\\/g, '/') : p);
  const [path, folder] = [slashes(raw), slashes(cwd)];
  if (!win && !folder.startsWith('/')) return null;
  const absolute = win ? /^[a-z]:\//i.test(path) : path.startsWith('/');
  if (path.startsWith('//') || (win && !absolute && /^(?:\/|[a-z]:)/i.test(path))) return null;
  const parts = (p: string) => {
    const out: string[] = [];
    for (const s of p.split('/')) {
      if (s === '..') out.pop();
      else if (s && s !== '.') out.push(s);
    }
    return out;
  };
  const root = parts(folder);
  const file = parts(absolute ? path : `${folder}/${path}`);
  const same = (a: string | undefined, b: string) => a === b || (win && a?.toLowerCase() === b.toLowerCase());
  if (file.length <= root.length || !root.every((s, i) => same(file[i], s))) return null;
  if (file.slice(root.length).some((s) => s.startsWith('.'))) return null;
  return win ? file.join('\\') : `/${file.join('/')}`;
}

/** A framework's template is no page by itself. */
const TEMPLATE = /\.component\.html?$|(?:^|[\\/])(?:templates|layouts|partials|_includes)[\\/]/i;

/** The page or drawing a finished `write` or `edit` left in the session's folder, or null. */
export function writtenDesign(part: ToolCallPart, cwd?: string | null): string | null {
  if ((part.name !== 'write' && part.name !== 'edit') || part.state !== 'completed') return null;
  const md = metadataOf<{ path?: unknown }>(part).path;
  const raw = typeof md === 'string' && md ? md : parseToolInput(part)?.path;
  if (typeof raw !== 'string' || !/\.(?:html?|svg)$/i.test(raw) || TEMPLATE.test(raw)) return null;
  return cwd ? inFolder(raw, cwd) : null;
}

/** One file has one key, however its path is written. */
const keyOf = (path: string) => {
  const p = path.replace(/\\/g, '/').replace(/\/\.\//g, '/');
  return /^[a-z]:/i.test(p) ? p.toLowerCase() : p;
};

/** Every design of a conversation, the one worked on last first; its looks oldest first. */
export function designsOf(messages: Iterable<Message>, cwd?: string | null): Design[] {
  const by = new Map<string, Design>();
  let looks = 0;
  for (const m of messages) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call') continue;
      const l = lookOf(p);
      const path = l?.path ?? writtenDesign(p, cwd);
      if (!path) continue;
      const key = keyOf(path);
      const d = by.get(key) ?? { path, title: '', looks: [], lookedAt: 0 };
      if (l) {
        d.path = l.path;
        if (l.title) d.title = l.title;
        d.looks.push(l.look);
        d.lookedAt = ++looks;
      }
      by.delete(key);
      by.set(key, d);
    }
  }
  return [...by.values()].reverse();
}

const doneKey = (sid: SessionId | null) => `canvas:${sid ?? ''}:done`;
const NO_DESIGNS: Design[] = [];

function sessionDesigns(sid: SessionId | null): Design[] {
  const e = sid ? store.sessions.get(sid) : undefined;
  return e ? designsOf(e.order.map((id) => e.msgs.get(id)).filter((m): m is Message => !!m), e.meta.cwd) : NO_DESIGNS;
}

/** The session's designs; recomputed when one is looked at or written, or messages come or go. */
export function useDesigns(sid: SessionId | null): Design[] {
  const [done, setDone] = useUiValue(doneKey(sid), 0);
  useServerEvents((ev) => {
    if (sid && ev.type === 'part_updated' && ev.session_id === sid && ev.part.type === 'tool_call' && (lookOf(ev.part) || writtenDesign(ev.part, store.sessions.get(sid)?.meta.cwd))) setDone(getUiValue(doneKey(sid), 0) + 1);
  });
  return useStoreValue(
    sid ? [`o:${sid}`] : [],
    () => sessionDesigns(sid),
    [sid, done],
  );
}

export function useHasDesigns(sid: SessionId | null | undefined): boolean {
  return useDesigns(sid ?? null).length > 0;
}

/** The design the agent looked at last. */
const lookedAtLast = (designs: readonly Design[]): Design | undefined => designs.reduce<Design | undefined>((a, d) => (d.lookedAt > (a?.lookedAt ?? 0) ? d : a), undefined);

/** Changes when the agent looks at a design, never when it only writes one. */
const newestOf = (designs: readonly Design[]): string => lookedAtLast(designs)?.looks.at(-1)?.callId ?? '';

interface Pick {
  path: string;
  /** What was newest then: the pick holds until the agent moves on. */
  at: string;
}
const pickKey = (sid: SessionId) => `canvas:${sid}:pick`;

/**
 * The design on show, and choosing one: the user's choice, else the one worked on last when the
 * pane opened. It stays until the agent looks at a design; one it only writes takes nobody away.
 */
export function usePickedDesign(sid: SessionId, designs: Design[]): [Design | undefined, (path: string) => void] {
  const [pick, setPick] = useUiValue<Pick | null>(pickKey(sid), null);
  const at = newestOf(designs);
  const held = useRef<Pick | null>(null);
  const find = (p: Pick | null) => (p && p.at === at ? designs.find((d) => keyOf(d.path) === keyOf(p.path)) : undefined);
  const looked = held.current && held.current.at !== at ? lookedAtLast(designs) : undefined;
  const shown = find(pick) ?? find(held.current) ?? looked ?? designs[0];
  const path = shown?.path;
  useEffect(() => {
    held.current = path ? { path, at } : null;
  }, [path, at]);
  return [shown, (path) => setPick({ path, at })];
}

/** Shows one design of the session in the pane (a card under an answer, its name in the text). */
export function openDesign(sid: SessionId, path: string): void {
  setUiValue<Pick | null>(pickKey(sid), { path, at: newestOf(sessionDesigns(sid)) });
  toggleCanvasPane(true);
}

/** The design a file name in an answer means, or null. */
export function designNamed(name: string, designs: readonly Design[]): Design | null {
  const n = keyOf(name.trim()).replace(/^\.\//, '');
  return n ? (designs.find((d) => keyOf(d.path) === n || keyOf(d.path).toLowerCase().endsWith(`/${n.toLowerCase()}`)) ?? null) : null;
}

export function useCanvasPaneOpen(): boolean {
  return useUiValue(CANVAS_PANE_KEY, false)[0];
}

/** Header button, palette, Ctrl+Shift+D. */
export function toggleCanvasPane(force?: boolean): void {
  const open = force ?? !getUiValue(CANVAS_PANE_KEY, false);
  if (open) setUiValue(BROWSER_PANE_KEY, false);
  setUiValue(CANVAS_PANE_KEY, open);
}

/** A `canvas` call that shows something started in this event's session (reading the guide does not count). */
export function canvasCallStarted(ev: Event): SessionId | null {
  if ((ev.type === 'part_started' || ev.type === 'part_updated') && ev.part.type === 'tool_call' && ev.part.name === 'canvas' && ev.part.state === 'running' && /"(?:path|url|file|file_path)"\s*:/.test(ev.part.input)) return ev.session_id;
  return null;
}

/** Sessions the pane opened for by itself this run: closing it is not undone by the next look. */
const autoOpened = new Set<SessionId>();

/** Tests. */
export function resetCanvasAutoOpen(): void {
  autoOpened.clear();
}

export function useCanvasAutoOpen(focused: SessionId | null): void {
  const ref = useRef(focused);
  useEffect(() => {
    ref.current = focused;
  }, [focused]);
  const open = (sid: SessionId) => {
    if (autoOpened.has(sid)) return;
    autoOpened.add(sid);
    toggleCanvasPane(true);
  };
  useServerEvents((ev) => {
    const sid = canvasCallStarted(ev);
    if (sid && sid === ref.current) open(sid);
  });
  // The user brings up a session whose agent is at it right now.
  const designed = useHasDesigns(focused);
  const activity = useActivity(focused);
  const looking = activity?.kind === 'tool' && activity.tool === 'canvas' && designed;
  useEffect(() => {
    if (focused && looking) open(focused);
  }, [focused, looking]);
}
