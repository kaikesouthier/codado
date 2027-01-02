/**
 * The canvas pane's state (docs/CANVAS_PLAN.md): open or not, and what the session's agent has
 * designed, read from its `canvas` calls. Opens by itself the first time the agent looks at a
 * design in the focused session.
 */
import { useEffect, useRef } from 'react';
import { useActivity, useServerEvents, useStoreValue } from '@/lib/api';
import { store } from '@/lib/store/store';
import type { AttachmentMeta, Event, Message, SessionId, ToolCallPart } from '@/lib/protocol/types';
import { metadataOf } from '@/lib/tools';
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
  looks: DesignLook[];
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

/** Every design of a conversation, the one looked at last first; its looks oldest first. */
export function designsOf(messages: Iterable<Message>): Design[] {
  const by = new Map<string, Design>();
  for (const m of messages) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call') continue;
      const l = lookOf(p);
      if (!l) continue;
      const d = by.get(l.path) ?? { path: l.path, title: '', looks: [] };
      if (l.title) d.title = l.title;
      d.looks.push(l.look);
      by.delete(l.path);
      by.set(l.path, d);
    }
  }
  return [...by.values()].reverse();
}

const doneKey = (sid: SessionId | null) => `canvas:${sid ?? ''}:done`;
const NO_DESIGNS: Design[] = [];

/** The session's designs; recomputed when a `canvas` call ends or messages come or go. */
export function useDesigns(sid: SessionId | null): Design[] {
  const [done, setDone] = useUiValue(doneKey(sid), 0);
  useServerEvents((ev) => {
    if (sid && ev.type === 'part_updated' && ev.session_id === sid && ev.part.type === 'tool_call' && ev.part.name === 'canvas' && ev.part.state === 'completed') setDone(getUiValue(doneKey(sid), 0) + 1);
  });
  return useStoreValue(
    sid ? [`o:${sid}`] : [],
    () => {
      const e = sid ? store.sessions.get(sid) : undefined;
      return e ? designsOf(e.order.map((id) => e.msgs.get(id)).filter((m): m is Message => !!m)) : NO_DESIGNS;
    },
    [sid, done],
  );
}

export function useHasDesigns(sid: SessionId | null | undefined): boolean {
  return useDesigns(sid ?? null).length > 0;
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
