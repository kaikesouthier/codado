/**
 * App-level view routing (lane "ui"): which main view shows (session / home / settings), overlay
 * state (palette, model picker, inspector sheet, menus) and session navigation helpers (open,
 * split, MRU, next-needs-you). Kept in the shared uiState store so any component can read or
 * change it without prop drilling.
 */
import { setActiveSession, setSplitSession } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';

export type MainView = 'session' | 'home' | 'settings';
/** One page of Settings (DESIGN.md §6.19): the nav item, the page title and this id are one thing. */
export type SettingsSection = 'providers' | 'search' | 'browser' | 'desktop' | 'mcp' | 'defaults' | 'agents' | 'memory' | 'safety' | 'daemon' | 'appearance' | 'notifications' | 'keyboard';
export const SETTINGS_SECTIONS: readonly SettingsSection[] = ['providers', 'search', 'browser', 'desktop', 'mcp', 'defaults', 'agents', 'memory', 'safety', 'daemon', 'appearance', 'notifications', 'keyboard'];

/**
 * Ids of the pages before the 2026-12 regrouping, still accepted wherever an id comes from outside
 * this build (a stored value, a test): General is gone (its rows live on Appearance and Daemon &
 * about), Models & defaults and Permissions became Session defaults, About joined the daemon page.
 */
const LEGACY_SECTIONS: Record<string, { section: SettingsSection | null; row?: string }> = {
  general: { section: null },
  models: { section: 'defaults' },
  permissions: { section: 'defaults', row: 'permission-mode' },
  about: { section: 'daemon', row: 'about' },
};

/** A section id (current or legacy) as a page and an optional row; null keeps the page that is open. */
export function normalizeSettingsSection(id: string | null | undefined): { section: SettingsSection | null; row?: string } {
  if (id && (SETTINGS_SECTIONS as readonly string[]).includes(id)) return { section: id as SettingsSection };
  return (id && LEGACY_SECTIONS[id]) || { section: null };
}

export const ROUTE_KEY = 'app:view';
export const SETTINGS_SECTION_KEY = 'app:settings-section';
export const PALETTE_KEY = 'app:palette-open';
export const PALETTE_SCOPE_KEY = 'app:palette-scope';
export const MODEL_PICKER_KEY = 'app:model-picker';
/** Inspector overlay sheet (< 1360 px), closed by default. */
export const INSPECTOR_SHEET_KEY = 'app:inspector-sheet';
/** Inspector tab (overview / files / jobs). */
export const INSPECTOR_TAB_KEY = 'app:inspector-tab';
/** Split view: which pane is active ('main' | 'split'). */
export const ACTIVE_PANE_KEY = 'app:active-pane';
/** Header permission-mode menu (Ctrl Shift M opens it). */
export const MODE_MENU_KEY = 'app:mode-menu';
/** Below 1100 px: the full sidebar shown as an overlay sheet over the rail ("Expand sidebar"). */
export const SIDEBAR_OVERLAY_KEY = 'app:sidebar-overlay';
/** The approval bar (other sessions' requests) is open: the full card shows instead of one line. */
export const TRAY_OPEN_KEY = 'app:tray-open';
/** Home view: the selected project (cwd) for the new session. */
export const HOME_CWD_KEY = 'app:home-cwd';
/** Title editor: start renaming (F2, /rename). Value = session id. */
export const RENAME_KEY = 'app:rename';
/** Queued tab: the queued message being edited inline (↑ in an empty composer). */
export const QUEUE_EDIT_KEY = (sid: SessionId) => `app:queue-edit:${sid}`;
/** Home composer's permission-mode menu (/mode on Home). */
export const HOME_MODE_MENU_KEY = 'app:home-mode-menu';
/** Since-you-left digest dismissed at (epoch ms). */
export const AWAY_DISMISSED_KEY = 'app:away-dismissed';
/** Sidebar filter (All / Active / Unread, plus the status bar's error filter). */
export const SIDEBAR_VIEW_KEY = 'app:sb-view';
export const SIDEBAR_GROUP_KEY = 'app:sb-group';
export const SIDEBAR_SORT_KEY = 'app:sb-sort';

export type SidebarView = 'all' | 'active' | 'unread' | 'error' | 'archived';
export type PaneId = 'main' | 'split';
export type InspectorTab = 'overview' | 'files' | 'jobs';

export function useMainView(): MainView {
  return useUiValue<MainView>(ROUTE_KEY, 'session')[0];
}

export function setMainView(view: MainView): void {
  setUiValue(ROUTE_KEY, view);
}

export function getMainView(): MainView {
  return getUiValue<MainView>(ROUTE_KEY, 'session');
}

/**
 * The last deliberate `openSettings` request (a new object every time): the page shows `row`
 * (scrolled into view and flashed once), and Providers focuses a key field that needs one.
 */
export const SETTINGS_REQUEST_KEY = 'app:settings-request';
export interface SettingsRequest {
  section: SettingsSection;
  row?: string;
  at: number;
}

/** The project folder Settings was opened for (a banner of the other pane); null = the open session's. */
export const SETTINGS_FOLDER_KEY = 'app:settings-folder';

/** Set by [`openAddProvider`] until the Providers page has opened its dialog. */
export const ADD_PROVIDER_KEY = 'app:add-provider';

/** Settings › Providers with the "Add a provider" dialog open. */
export function openAddProvider(): void {
  setUiValue(ADD_PROVIDER_KEY, true);
  openSettings('providers', 'add-provider');
}

/** The settings page on screen (Providers until another one was opened). */
export function useSettingsSection(): SettingsSection {
  const [stored] = useUiValue<string>(SETTINGS_SECTION_KEY, 'providers');
  return normalizeSettingsSection(stored).section ?? 'providers';
}

/**
 * Open Settings. Without a section it returns to the page open last (Providers the first time);
 * with one (a current or legacy id) it opens that page, and `row` scrolls to one row and flashes it.
 * `folder`: the project the page is about, when it is not the open session's.
 */
export function openSettings(section?: SettingsSection | string, row?: string, folder?: string): void {
  const target = normalizeSettingsSection(section);
  setUiValue<string | null>(SETTINGS_FOLDER_KEY, folder ?? null);
  if (target.section) {
    setUiValue(SETTINGS_SECTION_KEY, target.section);
    setUiValue<SettingsRequest>(SETTINGS_REQUEST_KEY, { section: target.section, row: row ?? target.row, at: Date.now() });
  }
  setUiValue(ROUTE_KEY, 'settings');
}

export function usePaletteOpen(): [boolean, (open: boolean) => void] {
  return useUiValue(PALETTE_KEY, false);
}

export type PaletteScope = 'all' | 'sessions' | 'actions' | 'files';

export function openPalette(scope: PaletteScope = 'all'): void {
  setUiValue(PALETTE_SCOPE_KEY, scope);
  setUiValue(PALETTE_KEY, true);
}

/** Model picker anchor: closed, opened from the composer (opens upward) or the header pill (downward). */
export type ModelPickerState = { open: false } | { open: true; from: 'composer' | 'header'; target?: 'session' | 'home' | 'default'; /** Opens on the models for agents. */ agents?: boolean };

const PICKER_CLOSED: ModelPickerState = { open: false };

export function useModelPicker(): [ModelPickerState, (s: ModelPickerState) => void] {
  return useUiValue<ModelPickerState>(MODEL_PICKER_KEY, PICKER_CLOSED);
}

export function openModelPicker(from: 'composer' | 'header', target?: 'session' | 'home' | 'default', agents = false): void {
  setUiValue<ModelPickerState>(MODEL_PICKER_KEY, { open: true, from, target, ...(agents ? { agents } : {}) });
}

// ---------------------------------------------------------------------------------------------
// panes and session navigation

export function getActivePane(): PaneId {
  return getUiValue<PaneId>(ACTIVE_PANE_KEY, 'main');
}

export function setActivePane(pane: PaneId): void {
  setUiValue(ACTIVE_PANE_KEY, pane);
}

export function useActivePane(): PaneId {
  return useUiValue<PaneId>(ACTIVE_PANE_KEY, 'main')[0];
}

/** Session ids in the order the sidebar (or rail) shows them (Ctrl 1…9). */
/** The sessions the sidebar (or rail) draws, in order; null until one has rendered. */
let sidebarOrder: readonly SessionId[] | null = null;

export function setSidebarOrder(ids: readonly SessionId[]): void {
  sidebarOrder = ids;
}

export function getSidebarOrder(): readonly SessionId[] {
  return sidebarOrder ?? [];
}

/** Whether a sidebar has reported its order (an empty order then means "nothing visible"). */
export function hasSidebarOrder(): boolean {
  return sidebarOrder !== null;
}

/** Most recently used sessions, newest first (Ctrl Tab). */
let mru: SessionId[] = [];

export function touchMru(sid: SessionId): void {
  mru = [sid, ...mru.filter((id) => id !== sid)].slice(0, 50);
}

export function getMru(): readonly SessionId[] {
  return mru;
}

export function forgetSession(sid: SessionId): void {
  mru = mru.filter((id) => id !== sid);
}

/**
 * Open a session in the session view. With a split open, it goes to the active pane (or focuses
 * the pane that already shows it); `split: true` puts it in the other pane (Ctrl ⏎ in the palette,
 * "Open in split" in a row menu).
 */
export function openSession(sid: SessionId, opts: { split?: boolean; keepMru?: boolean } = {}): void {
  setMainView('session');
  if (!opts.keepMru) touchMru(sid);
  if (opts.split) {
    if (currentActive() === sid) return;
    setSplitSession(sid);
    setActivePane('split');
    return;
  }
  const split = currentSplit();
  if (split) {
    if (split === sid) return setActivePane('split');
    if (currentActive() === sid) return setActivePane('main');
    if (getActivePane() === 'split') return setSplitSession(sid);
  }
  setActiveSession(sid);
  setActivePane('main');
}

/** Close the split pane (Ctrl W). Never stops a session. */
export function closeSplit(pane: PaneId = getActivePane()): void {
  const split = currentSplit();
  if (!split) return;
  if (pane === 'main') setActiveSession(split);
  setSplitSession(null);
  setActivePane('main');
}

/** Go to Home (New session), optionally preselecting a project. */
export function goHome(cwd?: string | null): void {
  if (cwd) setUiValue(HOME_CWD_KEY, cwd);
  setMainView('home');
}

// Late-bound readers of the store's ui state (bound by GlobalShortcuts, the one component allowed
// to read the store directly) so this module stays free of the store import.
let readActive: () => SessionId | null = () => null;
let readSplit: () => SessionId | null = () => null;

export function bindPaneReaders(active: () => SessionId | null, split: () => SessionId | null): void {
  readActive = active;
  readSplit = split;
}

export function currentActive(): SessionId | null {
  return readActive();
}

export function currentSplit(): SessionId | null {
  return readSplit();
}

/** The session shown in the focused pane (header, inspector and shortcuts follow it). */
export function focusedSessionId(): SessionId | null {
  const split = currentSplit();
  if (getMainView() !== 'session') return null;
  return split && getActivePane() === 'split' ? split : currentActive();
}
