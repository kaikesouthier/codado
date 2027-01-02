/**
 * The terminal panel's state: open or not, its height, each session's terminals and the one shown.
 * The terminals themselves run in the daemon, so they outlive the panel and the window.
 */
import { useCallback, useEffect } from 'react';
import { terminalClose, terminalList, terminalOpen, terminalRun, useConnection, useServerEvents } from '@/lib/api';
import type { SessionId, TerminalInfo, TerminalShell } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { pushToast } from '../app/toastStore';

export const TERMINAL_PANEL_KEY = 'app:terminal-panel';
const HEIGHT_KEY = 'codado.terminalPanel.height';
const listKey = (sid: SessionId) => `terminal:${sid}:list`;
const activeKey = (sid: SessionId) => `terminal:${sid}:active`;

export const PANEL_MIN_H = 120;
export const PANEL_DEFAULT_H = 280;
export const PANEL_MAX_H = 1200;

/** The size a terminal opens with before the panel has measured itself. */
let lastSize = { cols: 100, rows: 16 };

export function rememberSize(cols: number, rows: number): void {
  lastSize = { cols, rows };
}

export interface SessionTerminals {
  terminals: TerminalInfo[];
  shells: TerminalShell[];
  loaded: boolean;
}

const NONE: SessionTerminals = { terminals: [], shells: [], loaded: false };

export function useTerminalPanelOpen(): boolean {
  return useUiValue(TERMINAL_PANEL_KEY, false)[0];
}

export function isTerminalPanelOpen(): boolean {
  return getUiValue(TERMINAL_PANEL_KEY, false);
}

export function clampHeight(h: number): number {
  return Math.round(Math.min(PANEL_MAX_H, Math.max(PANEL_MIN_H, Number.isFinite(h) ? h : PANEL_DEFAULT_H)));
}

export function readHeight(): number {
  try {
    const raw = localStorage.getItem(HEIGHT_KEY);
    return raw === null ? PANEL_DEFAULT_H : clampHeight(Number(raw));
  } catch {
    return PANEL_DEFAULT_H;
  }
}

export function saveHeight(h: number): void {
  try {
    localStorage.setItem(HEIGHT_KEY, String(clampHeight(h)));
  } catch {
    /* storage full or blocked: the height lasts for this run */
  }
}

/** Puts the keyboard in the terminal on screen, or in the one about to be. */
let focusWaiting = false;
let focusNow: (() => void) | null = null;

export function focusTerminal(): void {
  focusWaiting = true;
  focusNow?.();
}

/** The terminal on screen takes the keyboard through this (at once if it was asked for already). */
export function onFocusTerminal(focus: () => void): () => void {
  const take = () => {
    focusWaiting = false;
    focus();
  };
  focusNow = take;
  if (focusWaiting) take();
  return () => {
    if (focusNow === take) focusNow = null;
  };
}

/** Puts the keyboard back in the message box of the session on screen. */
export function focusComposer(): void {
  const zone = document.querySelector<HTMLElement>('[data-active-pane] [data-focus-zone$="-composer"]') ?? document.querySelector<HTMLElement>('[data-focus-zone="main-composer"]');
  (zone?.matches('textarea') ? zone : zone?.querySelector<HTMLElement>('textarea'))?.focus();
}

/** Header button, palette, Ctrl+`. Opening it for a session without a terminal opens one. */
export function toggleTerminalPanel(sid: SessionId | null, force?: boolean): void {
  const open = force ?? !isTerminalPanelOpen();
  if (!open) {
    const inside = document.activeElement?.closest('[data-focus-zone="terminal"]');
    setUiValue(TERMINAL_PANEL_KEY, false);
    if (inside) focusComposer();
    return;
  }
  setUiValue(TERMINAL_PANEL_KEY, true);
  focusTerminal();
  if (sid) {
    void refreshTerminals(sid).then((l) => {
      if (l && !l.terminals.length) void openTerminal(sid);
    });
  }
}

function getList(sid: SessionId): SessionTerminals {
  return getUiValue(listKey(sid), NONE);
}

export function activeTerminal(list: SessionTerminals, id: string | null): TerminalInfo | null {
  return list.terminals.find((t) => t.id === id) ?? list.terminals.at(-1) ?? null;
}

export function setActiveTerminal(sid: SessionId, id: string): void {
  setUiValue(activeKey(sid), id);
}

/** Brings a terminal on screen with the keyboard in it. */
function show(sid: SessionId, id: string): void {
  const list = getList(sid);
  const shown = activeTerminal(list, getUiValue<string | null>(activeKey(sid), null))?.id === id;
  setActiveTerminal(sid, id);
  // Another one is on screen until the panel has drawn this one: not that one.
  if (!shown) focusNow = null;
  focusTerminal();
}

function upsert(t: TerminalInfo): void {
  const list = getList(t.session_id);
  const at = list.terminals.findIndex((o) => o.id === t.id);
  const terminals = at < 0 ? [...list.terminals, t] : list.terminals.map((o) => (o.id === t.id ? t : o));
  setUiValue(listKey(t.session_id), { ...list, terminals });
}

function removed(sid: SessionId, id: string): void {
  const list = getList(sid);
  if (!list.terminals.some((t) => t.id === id)) return;
  const at = list.terminals.findIndex((t) => t.id === id);
  const terminals = list.terminals.filter((t) => t.id !== id);
  // Closing the one on screen shows its neighbour.
  if (getUiValue<string | null>(activeKey(sid), null) === id) setUiValue(activeKey(sid), (terminals[at] ?? terminals[at - 1])?.id ?? null);
  setUiValue(listKey(sid), { ...list, terminals });
}

/** What the daemon has; null when it has no terminals at all (an older one) or cannot be asked. */
export async function refreshTerminals(sid: SessionId): Promise<SessionTerminals | null> {
  try {
    const r = await terminalList(sid);
    if (!r) return null;
    const list = { ...r, loaded: true };
    setUiValue(listKey(sid), list);
    return list;
  } catch {
    return null;
  }
}

function failed(title: string, e: unknown, sessionId: SessionId): void {
  pushToast({ kind: 'error', title, body: e instanceof Error ? e.message : String(e), sessionId, ttl: 7000 });
}

const opening = new Set<SessionId>();

export async function openTerminal(sid: SessionId, shell: string | null = null): Promise<void> {
  if (opening.has(sid)) return;
  opening.add(sid);
  try {
    const t = await terminalOpen(sid, shell, lastSize);
    if (!t) return;
    upsert(t);
    show(sid, t.id);
  } catch (e) {
    failed("Couldn't open a terminal", e, sid);
  } finally {
    opening.delete(sid);
  }
}

/** `shown`: its session is the one the panel shows; the panel closes with its last terminal. */
export async function closeTerminal(t: TerminalInfo, shown = true): Promise<void> {
  removed(t.session_id, t.id);
  if (shown && !getList(t.session_id).terminals.length) toggleTerminalPanel(null, false);
  try {
    await terminalClose(t.id);
  } catch {
    // Gone already (the daemon restarted).
  }
}

/** The Run button: the command goes to an idle terminal of that shell, or to a new one. */
export async function runInTerminal(sid: SessionId, command: string, shell: string): Promise<boolean> {
  const list = getList(sid).loaded ? getList(sid) : await refreshTerminals(sid);
  // Most commands work in any shell: without the one the block names, the default runs it.
  const use = list?.shells.some((s) => s.id === shell) ? shell : null;
  setUiValue(TERMINAL_PANEL_KEY, true);
  try {
    const t = await terminalRun(sid, command, use, lastSize);
    if (!t) return false;
    upsert(t);
    show(sid, t.id);
    return true;
  } catch (e) {
    failed("Couldn't run the command", e, sid);
    return false;
  }
}

/** A session's terminals, kept current while the component is mounted. */
export function useSessionTerminals(sid: SessionId): { list: SessionTerminals; active: TerminalInfo | null } {
  const [list] = useUiValue(listKey(sid), NONE);
  const [active] = useUiValue<string | null>(activeKey(sid), null);
  const connected = useConnection().status === 'connected';
  useEffect(() => {
    if (connected) void refreshTerminals(sid);
  }, [sid, connected]);
  useServerEvents(
    useCallback((ev) => {
      if (ev.type !== 'terminal_state') return;
      const t = ev.terminal;
      if (ev.closed) return removed(t.session_id, t.id);
      upsert(t);
      // `exit` typed at a prompt closes its tab; anything else stays to be read.
      if (!t.running && t.exit_code === 0) void closeTerminal(t, t.session_id === sid);
    }, [sid]),
  );
  return { list, active: activeTerminal(list, active) };
}
