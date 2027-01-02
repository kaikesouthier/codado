import { useEffect } from 'react';
import {
  abort,
  addAttachments,
  getMessages,
  pickAttachments,
  respondPermission,
  setAppSettings,
  setEffort,
  setSplitSession,
  useActiveSessionId,
  useSplitSessionId,
} from '@/lib/api';
import { isAgentSession, isHiddenSession } from '@/lib/agents';
import { getBridge } from '@/lib/bridge';
import { sessionGlyph } from '@/lib/derive';
import { findModel, modelRefOf } from '@/lib/format';
import type { Effort, ModelInfo, ModelRef, PermissionDecision, PermissionRequest, SessionId } from '@/lib/protocol/types';
import { store } from '@/lib/store/store';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { nextEffort } from '../composer/EffortSegment';
import { effortFor, HOME_COMPOSER, HOME_EFFORT_KEY, HOME_MODEL_KEY } from '../composer/target';
import { toggleBrowserPane } from '../browser/paneState';
import { toggleCanvasPane } from '../canvas/canvasState';
import { toggleTerminalPanel } from '../terminal/terminalState';
import { breakpointOf, getWindowWidth, SPLIT_MIN_WIDTH, toggleInspector } from './layout';
import {
  bindPaneReaders,
  closeSplit,
  currentActive,
  currentSplit,
  focusedSessionId,
  getMainView,
  getMru,
  getSidebarOrder,
  goHome,
  hasSidebarOrder,
  HOME_MODE_MENU_KEY,
  MODE_MENU_KEY,
  openModelPicker,
  openPalette,
  openSession,
  openSettings,
  PALETTE_KEY,
  RENAME_KEY,
  setActivePane,
  SIDEBAR_OVERLAY_KEY,
  setMainView,
  touchMru,
} from './route';
import { pushToast } from './toastStore';

/*
 * The global keyboard map (DESIGN.md §7) plus the imperative helpers that need the store directly
 * (README: GlobalShortcuts is the one component allowed to read it): session navigation, stop
 * safety, approval targeting.
 */

bindPaneReaders(
  () => store.ui.activeSessionId,
  () => store.ui.splitSessionId,
);

// ---------------------------------------------------------------------------------------------
// session navigation

function sortedSessionIds(): SessionId[] {
  return [...store.sessions.values()].filter((e) => !isHiddenSession(e.meta) && !store.isDeleting(e.meta.id)).sort((a, b) => b.meta.updated_at - a.meta.updated_at).map((e) => e.meta.id);
}

function glyphOf(sid: SessionId, now = Date.now()) {
  const e = store.sessions.get(sid);
  return e ? sessionGlyph(e, store.ui.unread.has(sid), now) : 'idle';
}

/** Sessions that need you, oldest pending request first. */
export function needsYouIds(): SessionId[] {
  const now = Date.now();
  return [...store.sessions.values()]
    .filter((e) => !store.isDeleting(e.meta.id) && sessionGlyph(e, store.ui.unread.has(e.meta.id), now) === 'needs_you')
    .sort((a, b) => (a.permissions[0]?.created_at ?? a.meta.updated_at) - (b.permissions[0]?.created_at ?? b.meta.updated_at))
    .map((e) => e.meta.id);
}

function cycleTo(ids: SessionId[]): boolean {
  if (!ids.length) return false;
  const cur = focusedSessionId();
  const i = cur ? ids.indexOf(cur) : -1;
  const next = ids[(i + 1) % ids.length]!;
  if (next === cur && ids.length === 1 && getMainView() === 'session') return false;
  openSession(next);
  return true;
}

/** Ctrl J: next session that needs you. */
export function jumpToNextNeedsYou(): boolean {
  return cycleTo(needsYouIds());
}

/** Ctrl Shift J: next unread session. */
export function jumpToNextUnread(): boolean {
  return cycleTo(sortedSessionIds().filter((id) => store.ui.unread.has(id)));
}

/** Status bar "N error": cycle through sessions in error. */
export function jumpToNextError(): boolean {
  return cycleTo(sortedSessionIds().filter((id) => glyphOf(id) === 'error'));
}

/** Ctrl 1…9 count the rows the sidebar draws (collapsed groups excluded); before any sidebar rendered, recency. */
function sidebarIds(): readonly SessionId[] {
  if (!hasSidebarOrder()) return sortedSessionIds();
  return getSidebarOrder().filter((id) => store.sessions.has(id));
}

// ---------------------------------------------------------------------------------------------
// turn timing and stop safety (DESIGN.md §6.14 "Stop safety")

export function turnStartedAt(sid: SessionId): number | null {
  const e = store.sessions.get(sid);
  if (!e) return null;
  if (e.activity?.turn_started_at) return e.activity.turn_started_at;
  const msgs = getMessages(sid);
  let lastUser = -1;
  for (let i = msgs.length - 1; i >= 0; i--) {
    if (msgs[i]!.role === 'user') {
      lastUser = i;
      break;
    }
  }
  return msgs.slice(lastUser + 1).find((m) => m.role === 'assistant')?.created_at ?? null;
}

export function isRunning(sid: SessionId | null | undefined): boolean {
  const s = sid ? store.sessions.get(sid)?.meta.status : undefined;
  return s === 'running' || s === 'awaiting_permission';
}

export const STOP_ARMED_KEY = 'app:stop-armed';
let armTimer: ReturnType<typeof setTimeout> | undefined;

/**
 * Esc: stop the turn. After 60 s of running the first Esc only arms ("Press Esc again to stop",
 * 2 s) and the second stops. Returned queued messages go back into the composer draft.
 */
export function requestStop(sid: SessionId, opts: { force?: boolean; keepAgents?: boolean } = {}): 'armed' | 'stopped' | 'idle' {
  if (!isRunning(sid)) return 'idle';
  const started = turnStartedAt(sid);
  const armed = getUiValue<{ sid: SessionId; at: number } | null>(STOP_ARMED_KEY, null);
  const longRun = started != null && Date.now() - started > 60_000;
  if (!opts.force && longRun && !(armed && armed.sid === sid && Date.now() - armed.at < 2000)) {
    setUiValue(STOP_ARMED_KEY, { sid, at: Date.now() });
    clearTimeout(armTimer);
    armTimer = setTimeout(() => setUiValue(STOP_ARMED_KEY, null), 2000);
    return 'armed';
  }
  clearTimeout(armTimer);
  setUiValue(STOP_ARMED_KEY, null);
  // `abort` puts the returned messages' attachments back as chips; their text goes into the draft
  // (an attachment-only message adds no blank paragraph).
  void (opts.keepAgents ? abort(sid, { keepAgents: true }) : abort(sid))
    .then((returned) => {
      const restored = returned
        .map((q) => q.text.trim())
        .filter(Boolean)
        .join('\n\n');
      if (!restored) return;
      const key = `draft:${sid}`;
      const draft = getUiValue<string>(key, '');
      setUiValue(key, draft.trim() ? `${draft.trimEnd()}\n\n${restored}` : restored);
    })
    .catch((e) => console.warn('[codado] stop failed', e));
  return 'stopped';
}

// ---------------------------------------------------------------------------------------------
// approvals (DESIGN.md §6.11 focus rule)

/** When each request first appeared on this client (400 ms guard). Snapshot-loaded ones have no entry. */
const firstSeen = new Map<string, number>();
store.tap((ev) => {
  if (ev.type === 'permission_requested') firstSeen.set(ev.request.id, Date.now());
  else if (ev.type === 'permission_resolved') firstSeen.delete(ev.request_id);
});

/** The request approval keys act on: the in-session card first, else the tray's oldest request. */
export function permissionTarget(sid: SessionId | null): PermissionRequest | null {
  if (sid) {
    const own = store.sessions.get(sid)?.permissions[0];
    if (own) return own;
  }
  let oldest: PermissionRequest | null = null;
  for (const e of store.sessions.values()) {
    if (e.meta.id === sid || store.isDeleting(e.meta.id)) continue;
    for (const r of e.permissions) if (!oldest || r.created_at < oldest.created_at) oldest = r;
  }
  return oldest;
}

export const PERM_NOTE_KEY = (requestId: string) => `perm-note:${requestId}`;

/** Act on the target request; false when there is none or it appeared < 400 ms ago. */
export function actOnPermission(sid: SessionId | null, decision: PermissionDecision | 'note'): boolean {
  const req = permissionTarget(sid);
  if (!req) return false;
  const seen = firstSeen.get(req.id);
  if (seen != null && Date.now() - seen < 400) return false;
  if (decision === 'note') {
    // The card opens its one-line note field (transcript lane reads this key).
    setUiValue(PERM_NOTE_KEY(req.id), true);
    if (req.session_id !== sid) openSession(req.session_id);
    return true;
  }
  void respondPermission(req.id, decision).catch((e) => console.warn('[codado] respond permission failed', e));
  return true;
}

// ---------------------------------------------------------------------------------------------
// misc commands

export function cycleEffort(sid: SessionId): void {
  const e = store.sessions.get(sid);
  if (!e) return;
  const model = store.models.find((m) => `${m.provider}/${m.id}` === e.meta.model);
  const levels = model?.effort_levels ?? [];
  if (!levels.length) return;
  const i = levels.indexOf(e.meta.effort);
  void setEffort(sid, levels[(i + 1) % levels.length]!).catch(() => {});
}

/** The Home composer's model and effort, as `useComposerTarget(null)` resolves them (non-hook). */
export function homeModelAndEffort(): { modelInfo: ModelInfo | undefined; effort: Effort } {
  const models = store.models;
  const config = store.config;
  const ref = getUiValue<ModelRef | null>(HOME_MODEL_KEY, null) ?? config?.default_model ?? (models[0] ? modelRefOf(models[0]) : null);
  const modelInfo = findModel(models, ref);
  return { modelInfo, effort: effortFor(modelInfo, getUiValue<Effort | null>(HOME_EFFORT_KEY, null) ?? config?.default_effort ?? 'high') };
}

/** Ctrl E on Home: cycle the new session's effort (the Home composer's segment). */
export function cycleHomeEffort(): void {
  const { modelInfo, effort } = homeModelAndEffort();
  const next = nextEffort(modelInfo, effort);
  if (next) setUiValue(HOME_EFFORT_KEY, next);
}

export async function copyLastAssistantMessage(sid: SessionId): Promise<boolean> {
  const msgs = getMessages(sid);
  for (let i = msgs.length - 1; i >= 0; i--) {
    const m = msgs[i]!;
    if (m.role !== 'assistant') continue;
    const text = m.parts
      .filter((p) => p.type === 'text')
      .map((p) => (p as { text: string }).text)
      .join('\n\n')
      .trim();
    if (!text) continue;
    try {
      await navigator.clipboard.writeText(text);
      pushToast({ kind: 'info', title: 'Copied the last reply', ttl: 2500 });
      return true;
    } catch {
      return false;
    }
  }
  return false;
}

export function toggleSplit(): void {
  if (currentSplit()) {
    closeSplit('split');
    return;
  }
  if (getWindowWidth() < SPLIT_MIN_WIDTH) {
    pushToast({ kind: 'info', title: 'Split view needs a wider window', body: 'Make the window at least 1240 px wide.', ttl: 3500 });
    return;
  }
  const active = currentActive();
  // Without history: the most recent top-level session (an agent runs and updates often, but is
  // opened from its parent's strip or the sidebar), else any.
  const recent = sortedSessionIds().filter((id) => id !== active);
  const other =
    getMru().find((id) => id !== active && store.sessions.has(id)) ?? recent.find((id) => !isAgentSession(store.sessions.get(id)!.meta)) ?? recent[0];
  if (!other) return;
  setMainView('session');
  setSplitSession(other);
  setActivePane('split');
}

export function newSessionInCurrentProject(): void {
  const sid = focusedSessionId();
  goHome(sid ? store.sessions.get(sid)?.meta.cwd : undefined);
}

export async function newSessionInFolder(): Promise<void> {
  const dir = await getBridge().pickFolder({ title: 'Start a session in…' });
  if (dir) goHome(dir);
}

/** Attach files to the composer on screen (Ctrl U, paste fallback). */
export function attachToFocusedComposer(files?: File[]): void {
  const view = getMainView();
  const sid = view === 'session' ? focusedSessionId() : null;
  const key = sid ?? HOME_COMPOSER;
  if (files) addAttachments(key, files, { sessionId: sid });
  else void pickAttachments(key, sid).catch((e) => console.warn('[codado] attach failed', e));
}

/** Interface size range (DESIGN.md §4.2 / §8: usable at 200 %). The shell clamps to 0.5-2 as the outer limit. */
export const ZOOM_MIN = 0.9;
export const ZOOM_MAX = 2;
/** Ctrl = / Ctrl - walk this ladder (200 % in a few presses). */
export const ZOOM_STEPS: readonly number[] = [0.9, 1, 1.1, 1.25, 1.5, 1.75, 2];

/**
 * The largest interface size that keeps the CSS viewport at least 720x450 (the frame stays usable:
 * header, transcript and composer). Never below 100 %.
 */
export function maxZoom(z: number = store.settings.zoom): number {
  if (typeof window === 'undefined' || !window.innerWidth || !window.innerHeight) return ZOOM_MAX;
  return Math.max(1, Math.min(ZOOM_MAX, (window.innerWidth * z) / 720, (window.innerHeight * z) / 450));
}

/** The next ladder step up (within `cap`) or down from `z`; `null` resets to 100 %. Never moves the wrong way. Pure. */
export function nextZoom(z: number, dir: 1 | -1 | null, cap: number = ZOOM_MAX): number {
  if (dir === null) return 1;
  if (dir > 0) return ZOOM_STEPS.find((s) => s > z + 1e-3 && s <= cap + 1e-3) ?? z;
  return [...ZOOM_STEPS].reverse().find((s) => s < z - 1e-3) ?? z;
}

function zoomBy(dir: 1 | -1 | null) {
  const z = store.settings.zoom;
  const next = nextZoom(z, dir, maxZoom(z));
  if (next !== z) void setAppSettings({ zoom: next });
}

const ZONES = ['sidebar', 'main-transcript', 'main-composer', 'split-transcript', 'split-composer', 'terminal', 'browser', 'canvas', 'inspector'] as const;

function cycleFocus(dir: 1 | -1) {
  const zones = ZONES.map((z) => document.querySelector<HTMLElement>(`[data-focus-zone="${z}"]`)).filter((z): z is HTMLElement => !!z);
  if (!zones.length) return;
  const cur = zones.findIndex((z) => z.contains(document.activeElement));
  const next = zones[(cur + dir + zones.length) % zones.length]!;
  const target =
    next.matches('textarea, input')
      ? next
      : next.querySelector<HTMLElement>('textarea, [aria-current="page"], a[href], button:not([disabled]), [tabindex="0"]') ?? next;
  if (!target.hasAttribute('tabindex') && !target.matches('a, button, input, textarea, select')) target.tabIndex = -1;
  target.focus();
  const pane = next.dataset.focusZone?.startsWith('split') ? 'split' : next.dataset.focusZone?.startsWith('main') ? 'main' : null;
  if (pane) setActivePane(pane);
}

/** A modal (palette, model picker, review sheet, confirm, lightbox) is open: the app behind it is inert. */
export function modalOpen(): boolean {
  return !!document.querySelector('[role="dialog"][data-modal], [role="alertdialog"][data-modal]');
}

/** A popover, dialog or sheet is open: Esc closes it instead of stopping the turn (DESIGN.md §7). */
function overlayOpen(): boolean {
  return !!document.querySelector('[role="dialog"], [role="alertdialog"][data-modal], [role="menu"], [data-radix-popper-content-wrapper] [role="listbox"], [data-sheet]');
}

function isEditable(el: Element | null): boolean {
  return !!el && (el.matches('input, textarea, select, [contenteditable=""], [contenteditable="true"]') || !!(el as HTMLElement).isContentEditable);
}

// ---------------------------------------------------------------------------------------------
// the key map

let cycling = false;
let cycleIndex = 0;

export function handleGlobalKey(e: KeyboardEvent): void {
  if (e.defaultPrevented || e.isComposing) return;
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  const target = e.target instanceof Element ? e.target : null;
  const editing = isEditable(target);
  const focused = focusedSessionId();
  const done = () => e.preventDefault();

  // Swallow browser keys that would reload or print in production builds.
  if (import.meta.env.PROD && ((mod && (key === 'r' || key === 'p')) || e.key === 'F5' || (mod && e.shiftKey && key === 'i'))) return done();

  // A modal owns the keyboard (it handles Esc / arrows / Enter / Tab itself): never navigate,
  // switch sessions, open Settings / Home or stack another dialog behind or on top of it.
  if (modalOpen()) {
    // Ctrl K stays the palette's toggle: it closes the palette, never opens one over another modal.
    if (mod && !e.altKey && !e.shiftKey && key === 'k' && getUiValue(PALETTE_KEY, false)) {
      done();
      setUiValue(PALETTE_KEY, false);
      return;
    }
    // Interface size is harmless under a modal.
    if (mod && !e.altKey && (e.key === '=' || e.key === '+' || e.key === '-' || e.key === '_' || (e.key === '0' && !e.shiftKey))) {
      done();
      zoomBy(e.key === '0' ? null : e.key === '=' || e.key === '+' ? 1 : -1);
    }
    return;
  }

  // Approval keys. A card or the tray on screen handles Alt+Enter / A / D / N itself (capture
  // phase, ./transcript/permissionKeys), so reaching here means no request is visible (Home,
  // Settings, a collapsed tray): never decide on something the user cannot see. Alt+N still opens
  // the request's note field, which brings its session on screen.
  if (e.altKey && !mod && !e.shiftKey) {
    const decision = e.key === 'Enter' ? 'allow_once' : key === 'a' ? 'allow_always' : key === 'd' ? 'deny' : key === 'n' ? 'note' : null;
    if (decision === 'note') {
      if (actOnPermission(getMainView() === 'session' ? focused : null, 'note')) done();
      return;
    }
    if (decision) return;
  }

  if (mod && !e.altKey) {
    if (key === 'k' && !e.shiftKey) {
      done();
      if (getUiValue(PALETTE_KEY, false)) setUiValue(PALETTE_KEY, false);
      else openPalette('all');
      return;
    }
    if (key === 'f' && e.shiftKey) return done(), openPalette('sessions');
    if (key === 'n') {
      done();
      if (e.shiftKey) void newSessionInFolder();
      else newSessionInCurrentProject();
      return;
    }
    if (/^[1-9]$/.test(e.key) && !e.shiftKey) {
      const id = sidebarIds()[Number(e.key) - 1];
      if (id) {
        done();
        openSession(id);
      }
      return;
    }
    if (e.key === 'Tab') {
      done();
      const list = getMru().filter((id) => store.sessions.has(id));
      const ids = list.length > 1 ? list : sortedSessionIds();
      if (ids.length < 2) return;
      cycleIndex = cycling ? cycleIndex + (e.shiftKey ? -1 : 1) : e.shiftKey ? -1 : 1;
      cycling = true;
      openSession(ids[((cycleIndex % ids.length) + ids.length) % ids.length]!, { keepMru: true });
      return;
    }
    if (key === 'j') {
      done();
      const ok = e.shiftKey ? jumpToNextUnread() : jumpToNextNeedsYou();
      if (!ok) pushToast({ kind: 'info', title: e.shiftKey ? 'No unread sessions' : 'Nothing needs you right now', ttl: 2000 });
      return;
    }
    if (key === 'b' && !e.shiftKey) {
      done();
      // Below 1100 px the rail is forced: Ctrl B shows the sidebar as an overlay sheet instead.
      if (breakpointOf(getWindowWidth()) === 'narrow' && getMainView() !== 'settings') setUiValue(SIDEBAR_OVERLAY_KEY, !getUiValue(SIDEBAR_OVERLAY_KEY, false));
      else void setAppSettings({ sidebarCollapsed: !store.settings.sidebarCollapsed });
      return;
    }
    if (key === 'i' && !e.shiftKey) return done(), toggleInspector(store.settings.inspectorOpen);
    if (key === 'b' && e.shiftKey) {
      done();
      // The browser pane (also from inside it: the pane leaves this key to the app).
      if (store.settings.browserPane !== 'window' && getMainView() === 'session' && focused) toggleBrowserPane();
      return;
    }
    if (key === 'd' && e.shiftKey) {
      done();
      if (getMainView() === 'session' && focused) toggleCanvasPane();
      return;
    }
    if ((e.code === 'Backquote' || e.key === '`') && !e.shiftKey) {
      done();
      if (getMainView() === 'session' && focused) toggleTerminalPanel(focused);
      return;
    }
    if (e.key === '\\') return done(), toggleSplit();
    if (key === 'w' && !e.shiftKey) {
      done();
      if (currentSplit()) closeSplit();
      return;
    }
    if (e.key === ',') return done(), openSettings();
    if (e.key === '=' || e.key === '+') return done(), zoomBy(1);
    if (e.key === '-' || e.key === '_') return done(), zoomBy(-1);
    if (e.key === '0' && !e.shiftKey) return done(), zoomBy(null);
    if (key === 'c' && e.shiftKey && focused) return done(), void copyLastAssistantMessage(focused);
    if (key === 'm' && e.shiftKey) {
      // The permission mode menu of the composer on screen (the session's, or Home's for the new session).
      const view = getMainView();
      if (view === 'session' && focused) return done(), setUiValue(MODE_MENU_KEY, true);
      if (view === 'home') return done(), setUiValue(HOME_MODE_MENU_KEY, true);
    }
    if (key === 'm' && !e.shiftKey) return done(), openModelPicker('composer', focused && getMainView() === 'session' ? 'session' : 'home');
    if (key === 'e' && !e.shiftKey) {
      // Cycle the effort of the composer on screen (Settings: nothing).
      const view = getMainView();
      if (view === 'session' && focused) return done(), cycleEffort(focused);
      if (view === 'home') return done(), cycleHomeEffort();
    }
    if (key === 'u' && !e.shiftKey) return done(), attachToFocusedComposer();
  }

  if (!mod && !e.altKey) {
    if (e.key === 'F6') return done(), cycleFocus(e.shiftKey ? -1 : 1);
    if (e.key === 'F2' && !editing && focused && getMainView() === 'session') return done(), setUiValue(RENAME_KEY, focused);
    if (e.key === 'Escape' && !editing && !overlayOpen() && getMainView() === 'session' && focused && isRunning(focused)) {
      done();
      requestStop(focused);
    }
  }
}

function handleKeyUp(e: KeyboardEvent) {
  if ((e.key === 'Control' || e.key === 'Meta') && cycling) {
    cycling = false;
    cycleIndex = 0;
    const cur = focusedSessionId();
    if (cur) touchMru(cur);
  }
}

/** Global keyboard map (DESIGN.md §7). Renders nothing. */
export function GlobalShortcuts() {
  const active = useActiveSessionId();
  const split = useSplitSessionId();

  // MRU follows whatever opened a session (sidebar, palette, notification, boot).
  useEffect(() => {
    if (active && !cycling) touchMru(active);
  }, [active]);
  useEffect(() => {
    if (split && !cycling) touchMru(split);
  }, [split]);

  // Keep the split usable: close it when the window gets too narrow for two 560 px panes.
  useEffect(() => {
    const onResize = () => {
      if (currentSplit() && getWindowWidth() < SPLIT_MIN_WIDTH) closeSplit('split');
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  useEffect(() => {
    window.addEventListener('keydown', handleGlobalKey);
    window.addEventListener('keyup', handleKeyUp);
    const onBlur = () => {
      cycling = false;
      cycleIndex = 0;
    };
    window.addEventListener('blur', onBlur);
    return () => {
      window.removeEventListener('keydown', handleGlobalKey);
      window.removeEventListener('keyup', handleKeyUp);
      window.removeEventListener('blur', onBlur);
    };
  }, []);
  return null;
}

