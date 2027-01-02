/**
 * Whether the browser pane is open, its width, and opening it by itself the first time the agent
 * browses in the focused session (Settings › Browser › "Show the browser": In the app).
 */
import { useEffect, useRef } from 'react';
import { useActivity, useServerEvents } from '@/lib/api';
import { store } from '@/lib/store/store';
import type { Event, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';

export const BROWSER_PANE_KEY = 'app:browser-pane';
export const CANVAS_PANE_KEY = 'app:canvas-pane';
const WIDTH_KEY = 'codado.browserPane.width';

export const PANE_MIN_W = 320;
export const PANE_DEFAULT_W = 560;
export const PANE_MAX_W = 1600;

export function useBrowserPaneOpen(): boolean {
  return useUiValue(BROWSER_PANE_KEY, false)[0];
}

export function isBrowserPaneOpen(): boolean {
  return getUiValue(BROWSER_PANE_KEY, false);
}

/** Header button, palette, Ctrl+Shift+B. */
export function toggleBrowserPane(force?: boolean): void {
  const open = force ?? !isBrowserPaneOpen();
  // One pane beside the conversation: the browser or the canvas.
  if (open) setUiValue(CANVAS_PANE_KEY, false);
  setUiValue(BROWSER_PANE_KEY, open);
}

export function clampPaneWidth(w: number): number {
  return Math.round(Math.min(PANE_MAX_W, Math.max(PANE_MIN_W, Number.isFinite(w) ? w : PANE_DEFAULT_W)));
}

export function readPaneWidth(): number {
  try {
    const raw = typeof localStorage === 'undefined' ? null : localStorage.getItem(WIDTH_KEY);
    return raw === null ? PANE_DEFAULT_W : clampPaneWidth(Number(raw));
  } catch {
    return PANE_DEFAULT_W;
  }
}

export function savePaneWidth(w: number): void {
  try {
    localStorage.setItem(WIDTH_KEY, String(clampPaneWidth(w)));
  } catch {
    /* storage full or blocked: the width lasts for this run */
  }
}

/** A `browser` call started running in this event's session (the part or the session's activity). */
export function browserCallStarted(ev: Event): SessionId | null {
  if ((ev.type === 'part_started' || ev.type === 'part_updated') && ev.part.type === 'tool_call' && ev.part.name === 'browser' && ev.part.state === 'running') return ev.session_id;
  if (ev.type === 'session_activity' && ev.kind === 'tool' && ev.tool === 'browser') return ev.session_id;
  return null;
}

/** Sessions the pane already opened for by itself this run: closing it is not undone by the next call. */
const autoOpened = new Set<SessionId>();

/** Tests. */
export function resetBrowserAutoOpen(): void {
  autoOpened.clear();
}

function autoOpen(sid: SessionId): void {
  if (autoOpened.has(sid) || store.settings.browserPane === 'window') return;
  autoOpened.add(sid);
  if (!isBrowserPaneOpen()) toggleBrowserPane(true);
}

/**
 * Open the pane the first time a `browser` call starts in the focused session (or the user brings
 * up a session whose agent is browsing right now), when the user wants the browser in the app.
 * Once per session per run: a pane the user closed stays closed.
 */
export function useBrowserAutoOpen(focused: SessionId | null): void {
  const ref = useRef(focused);
  useEffect(() => {
    ref.current = focused;
  }, [focused]);
  useServerEvents((ev) => {
    const sid = browserCallStarted(ev);
    if (sid && sid === ref.current) autoOpen(sid);
  });
  const activity = useActivity(focused);
  const browsing = activity?.kind === 'tool' && activity.tool === 'browser';
  useEffect(() => {
    if (focused && browsing) autoOpen(focused);
  }, [focused, browsing]);
}
