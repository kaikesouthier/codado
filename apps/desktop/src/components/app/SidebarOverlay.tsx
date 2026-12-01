import { useEffect, useRef } from 'react';
import { useActiveSessionId, useSplitSessionId } from '@/lib/api';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { Sidebar } from '../sidebar/Sidebar';
import { SIDEBAR_OVERLAY_KEY, useMainView } from './route';

export function closeSidebarOverlay(): void {
  setUiValue(SIDEBAR_OVERLAY_KEY, false);
}

/**
 * Below 1100 px the sidebar cannot dock (DESIGN.md §3.2), so the rail's "Expand sidebar" (and
 * Ctrl B) shows the full sidebar as an overlay sheet over the rail: `--z-sheet`, no scrim, slides
 * in like the inspector sheet. Closes on Esc, an outside click, or once a session (or another view)
 * opens; focus moves into it and returns to where it was.
 */
export function SidebarOverlay() {
  const [open] = useUiValue(SIDEBAR_OVERLAY_KEY, false);
  if (!open) return null;
  return <OverlayBody />;
}

function OverlayBody() {
  const ref = useRef<HTMLDivElement>(null);
  const active = useActiveSessionId();
  const split = useSplitSessionId();
  const view = useMainView();
  const opened = useRef({ active, split, view });

  // Opening something closes the sheet (the row click already did what the user wanted).
  useEffect(() => {
    const o = opened.current;
    if (o.active !== active || o.split !== split || o.view !== view) closeSidebarOverlay();
  }, [active, split, view]);

  useEffect(() => {
    const restore = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const el = ref.current;
    // The open row (or the roving tab stop), never the collapse button: its tooltip would pop up.
    const first = el?.querySelector<HTMLElement>('a[data-row][aria-current="page"]') ?? el?.querySelector<HTMLElement>('a[data-row][tabindex="0"]') ?? el?.querySelector<HTMLElement>('nav button, nav a');
    first?.focus({ preventScroll: true });
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (document.querySelector('[role="dialog"],[role="menu"]')) return;
      e.preventDefault();
      closeSidebarOverlay();
    };
    const onDown = (e: PointerEvent) => {
      const t = e.target as Element | null;
      if (!ref.current || !t || ref.current.contains(t)) return;
      if (t.closest('[data-radix-popper-content-wrapper],[role="dialog"],[role="menu"]')) return;
      closeSidebarOverlay();
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown, true);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown, true);
      // Only when focus would otherwise fall to <body> (an outside click put it somewhere on purpose).
      const a = document.activeElement;
      const lost = !a || a === document.body || (el?.contains(a) ?? false);
      if (lost && restore?.isConnected && !el?.contains(restore)) restore.focus({ preventScroll: true });
    };
  }, []);

  return (
    <div ref={ref} data-sheet="sidebar" className="ui-sheet-left absolute top-0 bottom-(--statusbar-h) left-0 z-(--z-sheet) flex shadow-pop">
      <Sidebar overlay />
    </div>
  );
}
