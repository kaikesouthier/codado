/**
 * Window-size breakpoints (DESIGN.md §3.2) and inspector toggling. One shared resize listener;
 * components subscribe through `useBreakpoint` / `useWindowWidth` (useSyncExternalStore).
 */
import { useLayoutEffect, useSyncExternalStore, type RefObject } from 'react';
import { setAppSettings, useAppSettings, useSplitSessionId } from '@/lib/api';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { INSPECTOR_SHEET_KEY } from './route';

export type Breakpoint = 'wide' | 'medium' | 'narrow';

/** ≥ 1360 wide (docked inspector), 1100–1359 medium (overlay sheet), < 1100 narrow (rail). */
export function breakpointOf(width: number): Breakpoint {
  return width >= 1360 ? 'wide' : width >= 1100 ? 'medium' : 'narrow';
}

/** Split view needs two 560 px panes: disabled below 1240 px (DESIGN.md §6.21). */
export const SPLIT_MIN_WIDTH = 1240;

const listeners = new Set<() => void>();
let width = typeof window === 'undefined' ? 1440 : window.innerWidth;
let attached = false;

function attach() {
  if (attached || typeof window === 'undefined') return;
  attached = true;
  // The window may have been resized between module load and the first subscriber.
  width = window.innerWidth;
  window.addEventListener('resize', () => {
    const w = window.innerWidth;
    if (w === width) return;
    width = w;
    listeners.forEach((l) => l());
  });
}

function subscribe(cb: () => void): () => void {
  attach();
  listeners.add(cb);
  return () => listeners.delete(cb);
}

export function getWindowWidth(): number {
  return typeof window === 'undefined' ? width : window.innerWidth;
}

export function useWindowWidth(): number {
  return useSyncExternalStore(subscribe, () => width, () => width);
}

export function useBreakpoint(): Breakpoint {
  const w = useWindowWidth();
  return breakpointOf(w);
}

/**
 * Whether the inspector can dock: ≥ 1360 px, and with a split only when two ~560 px panes still fit
 * next to it (otherwise it becomes the overlay sheet).
 */
export function inspectorCanDock(width: number, sidebarCollapsed: boolean, split: boolean): boolean {
  if (breakpointOf(width) !== 'wide') return false;
  if (!split) return true;
  return width - (sidebarCollapsed ? 56 : 264) - 304 >= 2 * 560 + 1;
}

/** Last docking decision of the rendered frame (Ctrl I / header button follow it). */
let canDockNow = true;

/** Whether the inspector is visible right now (docked when it can dock + setting on; sheet otherwise). */
export function useInspectorVisible(): { docked: boolean; sheet: boolean } {
  const width = useWindowWidth();
  const settings = useAppSettings();
  const split = useSplitSessionId();
  const [sheet] = useUiValue(INSPECTOR_SHEET_KEY, false);
  const canDock = inspectorCanDock(width, settings.sidebarCollapsed, !!split);
  canDockNow = canDock;
  if (canDock) return { docked: settings.inspectorOpen, sheet: false };
  return { docked: false, sheet };
}

/** Ctrl I / header button: toggles the docked inspector (when it can dock) or the overlay sheet. */
export function toggleInspector(inspectorOpen: boolean, force?: boolean): void {
  if (canDockNow && breakpointOf(getWindowWidth()) === 'wide') {
    void setAppSettings({ inspectorOpen: force ?? !inspectorOpen });
  } else {
    setUiValue(INSPECTOR_SHEET_KEY, force ?? !getUiValue(INSPECTOR_SHEET_KEY, false));
  }
}

export function closeInspectorSheet(): void {
  setUiValue(INSPECTOR_SHEET_KEY, false);
}

/**
 * Write the element's width to `--stage-w` (ResizeObserver) so `.col` centers identically in every
 * engine (DESIGN.md §3.3). Used by the session stage and Home.
 */
export function useStageWidthVar(ref: RefObject<HTMLElement | null>): void {
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const set = (w: number) => el.style.setProperty('--stage-w', `${Math.round(w)}px`);
    set(el.getBoundingClientRect().width);
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(([entry]) => {
      if (entry) set(entry.contentRect.width);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
}
